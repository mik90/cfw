//! iceoryx2 data publishers and output loans.
use super::runtime::Iox2Runtime;
use super::types::OutputDelivery;
use super::wire::{WireHeader, WireMessage};
use callback::{ChannelName, TakeEntry, message::MessageHeader, time::FrameworkTime};
use iceoryx2::{
    port::{notifier::Notifier, publisher::Publisher as DataPublisher},
    prelude::*,
    sample_mut::SampleMut,
    sample_mut_uninit::SampleMutUninit,
    service::ipc_threadsafe,
};
use std::{
    cell::{Cell, RefCell},
    fmt::Debug,
    mem::MaybeUninit,
    ops::{Deref, DerefMut},
    sync::Arc,
};

/// Failure while creating or publishing an iceoryx2 output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Iox2LoanError {
    LoanCapacityReached,
    /// Immediate IPC publication requires transport delivery.
    CannotSendToNative,
    Loan(iceoryx2::port::LoanError),
    Send(iceoryx2::port::SendError),
}

pub struct Iox2Publisher<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    pub(super) channel: ChannelName,
    pub(super) publisher_index: u32,
    pub(super) capacity: usize,
    pub(super) port: DataPublisher<ipc_threadsafe::Service, WireMessage<T>, ()>,
    pub(super) notifier: Option<Notifier<ipc_threadsafe::Service>>,
    pub(super) pending: RefCell<Vec<SampleMut<ipc_threadsafe::Service, WireMessage<T>, ()>>>,
    pub(super) observers: Vec<IpcPublishObserver<T>>,
    pub(super) delivery: OutputDelivery,
    pub(super) runtime: Arc<Iox2Runtime>,
}
type IpcPublishObserver<T> = Box<dyn FnMut(MessageHeader, &T) + Send>;
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2Publisher<T> {
    pub fn publisher_index(&self) -> u32 {
        self.publisher_index
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn observe(&mut self, observer: impl FnMut(MessageHeader, &T) + Send + 'static) {
        self.observers.push(Box::new(observer));
    }
    pub fn delivery(&self) -> OutputDelivery {
        self.delivery
    }
    pub fn visit_pending_headers(&self, mut visit: impl FnMut(MessageHeader)) {
        for (index, sample) in self.pending.borrow().iter().enumerate() {
            let mut header = sample.header.to_header();
            header.publisher_index = self.publisher_index;
            header.batch_index = u32::try_from(index).expect("publisher batch index overflow");
            visit(header);
        }
    }
    /// Publish timestamped data without an event notification, for deterministic
    /// simulation/replay that schedules counted events independently.
    pub fn publish_with_header(
        &self,
        header: MessageHeader,
        value: T,
    ) -> Result<(), Iox2LoanError> {
        self.publish_with_header_count(header, value).map(|_| ())
    }

    /// Like [`Self::publish_with_header`], returning how many subscribers
    /// accepted the sample.
    pub fn publish_with_header_count(
        &self,
        header: MessageHeader,
        value: T,
    ) -> Result<usize, Iox2LoanError> {
        if self.delivery == OutputDelivery::Local {
            return Err(Iox2LoanError::CannotSendToNative);
        }
        self.port
            .loan_uninit()
            .map_err(Iox2LoanError::Loan)?
            .write_payload(WireMessage::new(header, value))
            .send()
            .map_err(Iox2LoanError::Send)
    }
    pub fn channel_name(&self) -> &ChannelName {
        &self.channel
    }
    pub fn discard_pending(&mut self) {
        self.pending.borrow_mut().clear();
    }
    pub fn flush(&mut self, timestamp: FrameworkTime) {
        let mut pending = self.pending.borrow_mut();
        for (index, mut sample) in pending.drain(..).enumerate() {
            let header = MessageHeader {
                published_at: timestamp,
                publisher_index: self.publisher_index,
                batch_index: u32::try_from(index).expect("publisher batch index overflow"),
            };
            sample.header = WireHeader::from_header(header);
            for observer in &mut self.observers {
                observer(header, &sample.message);
            }
            if self.delivery == OutputDelivery::Local {
                continue;
            }
            sample.send().expect("iceoryx2 send failed");
            if let Some(notifier) = &self.notifier {
                notifier.notify().expect("iceoryx2 notification failed");
            }
        }
    }
    pub fn loan(&mut self, value: T) -> Result<Iox2Output<'_, T>, Iox2LoanError> {
        if self.pending.borrow().len() >= self.capacity {
            return Err(Iox2LoanError::LoanCapacityReached);
        }
        let sample = self
            .port
            .loan_uninit()
            .map_err(Iox2LoanError::Loan)?
            .write_payload(WireMessage::new(MessageHeader::default(), value));
        Ok(Iox2Output {
            publisher: self,
            sample,
        })
    }

    /// Borrow this publisher for a span of simultaneously outstanding entries.
    /// Sent outputs join the ordinary pending queue in send order.
    pub fn span(&mut self) -> Iox2OutputSpan<'_, T> {
        Iox2OutputSpan {
            publisher: self,
            outstanding: Cell::new(0),
        }
    }
}
pub struct Iox2Output<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    publisher: &'a mut Iox2Publisher<T>,
    sample: SampleMut<ipc_threadsafe::Service, WireMessage<T>, ()>,
}
impl<'a, T: Debug + ZeroCopySend + Send + Sync + Default + 'static> Iox2Output<'a, T> {
    pub fn new_default(publisher: &'a mut Iox2Publisher<T>) -> Result<Self, Iox2LoanError> {
        publisher.loan(T::default())
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2Output<'_, T> {
    pub fn value(&self) -> &T {
        &self.sample.message
    }

    pub fn value_mut(&mut self) -> &mut T {
        &mut self.sample.message
    }

    pub fn send(self) {
        self.publisher.pending.borrow_mut().push(self.sample);
    }
}

/// A callback-local span borrowing one iceoryx2 publisher. Each entry owns a
/// distinct iceoryx2 loan. Outstanding and sent entries share the publisher's
/// quota.
pub struct Iox2OutputSpan<'output, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    publisher: &'output Iox2Publisher<T>,
    outstanding: Cell<usize>,
}

impl<'output, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2OutputSpan<'output, T> {
    /// Takes an uninitialized entry, or returns `None` when the span is full.
    pub fn take_entry_uninit(&self) -> Option<Iox2OutputSpanEntryUninit<'_, 'output, T>> {
        match self.try_take_entry_uninit() {
            TakeEntry::Taken(entry) => Some(entry),
            TakeEntry::Full => None,
            TakeEntry::ArenaExhausted => {
                panic!("span entry allocation exceeded planned publisher capacity")
            }
        }
    }

    /// Takes an uninitialized entry, reporting the full-span and allocation
    /// failure cases explicitly.
    pub fn try_take_entry_uninit(&self) -> TakeEntry<Iox2OutputSpanEntryUninit<'_, 'output, T>> {
        let pending_len = self.publisher.pending.borrow().len();
        if pending_len.saturating_add(self.outstanding.get()) >= self.publisher.capacity {
            return TakeEntry::Full;
        }
        let mut sample = match self.publisher.port.loan_uninit() {
            Ok(sample) => sample,
            Err(_) => return TakeEntry::ArenaExhausted,
        };
        let header = WireHeader::from_header(MessageHeader::default());
        // SAFETY: WireMessage<T> is repr(C) with WireHeader first. The message
        // field remains uninitialized until `write` succeeds.
        unsafe {
            sample
                .payload_mut()
                .as_mut_ptr()
                .cast::<WireHeader>()
                .write(header);
        }
        self.outstanding.set(self.outstanding.get() + 1);
        TakeEntry::Taken(Iox2OutputSpanEntryUninit {
            sample,
            reservation: Iox2OutputReservation { span: self },
        })
    }

    /// Takes an entry initialized with `value`, or returns `None` when full.
    pub fn take_entry(&self, value: T) -> Option<Iox2OutputSpanEntry<'_, 'output, T>> {
        match self.try_take_entry(value) {
            TakeEntry::Taken(entry) => Some(entry),
            TakeEntry::Full => None,
            TakeEntry::ArenaExhausted => {
                panic!("span entry allocation exceeded planned publisher capacity")
            }
        }
    }

    /// Takes an entry initialized with `value`, reporting outcomes explicitly.
    pub fn try_take_entry(&self, value: T) -> TakeEntry<Iox2OutputSpanEntry<'_, 'output, T>> {
        match self.try_take_entry_uninit() {
            TakeEntry::Taken(entry) => TakeEntry::Taken(entry.write(value)),
            TakeEntry::Full => TakeEntry::Full,
            TakeEntry::ArenaExhausted => TakeEntry::ArenaExhausted,
        }
    }
}

/// Result wrapper reserved for symmetry with native span output entries.
pub struct Iox2OutputReservation<'span, 'output, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    span: &'span Iox2OutputSpan<'output, T>,
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Drop for Iox2OutputReservation<'_, '_, T> {
    fn drop(&mut self) {
        self.span.outstanding.set(self.span.outstanding.get() - 1);
    }
}

/// An uninitialized iceoryx2 span entry whose payload may be written in place.
pub struct Iox2OutputSpanEntryUninit<
    'span,
    'output,
    T: Debug + ZeroCopySend + Send + Sync + 'static,
> {
    sample: SampleMutUninit<ipc_threadsafe::Service, MaybeUninit<WireMessage<T>>, ()>,
    reservation: Iox2OutputReservation<'span, 'output, T>,
}
impl<'span, 'output, T: Debug + ZeroCopySend + Send + Sync + 'static>
    Iox2OutputSpanEntryUninit<'span, 'output, T>
{
    pub fn payload_uninit(&mut self) -> &mut MaybeUninit<T> {
        let base = self.sample.payload_mut().as_mut_ptr();
        // SAFETY: WireHeader is initialized; the message field is still
        // uninitialized and exposed as MaybeUninit<T>.
        let message = unsafe { core::ptr::addr_of_mut!((*base).message) }.cast::<MaybeUninit<T>>();
        // SAFETY: `message` points at the live sample's uninitialized T field.
        unsafe { &mut *message }
    }

    pub fn write(mut self, value: T) -> Iox2OutputSpanEntry<'span, 'output, T> {
        self.payload_uninit().write(value);
        // SAFETY: write initialized the message and the header was initialized
        // when the entry was taken.
        unsafe { self.assume_init() }
    }

    /// # Safety
    /// The entire `T` payload must be initialized.
    pub unsafe fn assume_init(self) -> Iox2OutputSpanEntry<'span, 'output, T> {
        let Self {
            sample,
            reservation,
        } = self;
        // SAFETY: the header was initialized on take and the caller initialized T.
        let sample = unsafe { sample.assume_init() };
        Iox2OutputSpanEntry {
            sample,
            reservation,
        }
    }
}

/// An initialized iceoryx2 span entry. Sending moves the sample into the
/// publisher's pending batch; dropping it releases the loan.
#[must_use = "this is an initialized output and if you don't intend on calling send(), you should explicitly discard it"]
pub struct Iox2OutputSpanEntry<'span, 'output, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    sample: SampleMut<ipc_threadsafe::Service, WireMessage<T>, ()>,
    reservation: Iox2OutputReservation<'span, 'output, T>,
}
impl<'span, 'output, T: Debug + ZeroCopySend + Send + Sync + 'static>
    Iox2OutputSpanEntry<'span, 'output, T>
{
    pub fn value(&self) -> &T {
        &self.sample.message
    }

    pub fn value_mut(&mut self) -> &mut T {
        &mut self.sample.message
    }

    pub fn send(self) {
        let Self {
            sample,
            reservation,
        } = self;
        reservation.span.publisher.pending.borrow_mut().push(sample);
        drop(reservation);
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Deref for Iox2OutputSpanEntry<'_, '_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value()
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> DerefMut for Iox2OutputSpanEntry<'_, '_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value_mut()
    }
}

/// Borrowed mutable view over a variable-count group of iceoryx2 output channels.
pub struct Iox2RepeatedOutput<'output, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    publishers: &'output mut [Iox2Publisher<T>],
}

impl<'output, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2RepeatedOutput<'output, T> {
    pub fn new(publishers: &'output mut [Iox2Publisher<T>]) -> Self {
        Self { publishers }
    }

    pub fn len(&self) -> usize {
        self.publishers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.publishers.is_empty()
    }

    pub fn channel_name(&self, index: usize) -> Option<&ChannelName> {
        self.publishers.get(index).map(Iox2Publisher::channel_name)
    }
}

impl<'output, T: Debug + ZeroCopySend + Send + Sync + Default + 'static>
    Iox2RepeatedOutput<'output, T>
{
    pub fn get_mut(&mut self, index: usize) -> Option<Iox2Output<'_, T>> {
        let publisher = self.publishers.get_mut(index)?;
        Some(Iox2Output::new_default(publisher).expect("callback output loan failed"))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = Iox2Output<'_, T>> + '_ {
        self.publishers.iter_mut().map(|publisher| {
            Iox2Output::new_default(publisher).expect("callback output loan failed")
        })
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Deref for Iox2Output<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.sample.message
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> DerefMut for Iox2Output<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.sample.message
    }
}
