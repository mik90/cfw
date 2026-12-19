//! iceoryx2 data publishers and output loans.
use super::runtime::Iox2Runtime;
use super::types::OutputDelivery;
use super::wire::{WireHeader, WireMessage};
use callback::{message::MessageHeader, time::FrameworkTime};
use iceoryx2::{
    port::{notifier::Notifier, publisher::Publisher as DataPublisher},
    prelude::*,
    sample_mut::SampleMut,
    service::ipc_threadsafe,
};
use std::{
    fmt::Debug,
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
    pub(super) channel: String,
    pub(super) publisher_index: u32,
    pub(super) capacity: usize,
    pub(super) port: DataPublisher<ipc_threadsafe::Service, WireMessage<T>, ()>,
    pub(super) notifier: Option<Notifier<ipc_threadsafe::Service>>,
    pub(super) pending: Vec<SampleMut<ipc_threadsafe::Service, WireMessage<T>, ()>>,
    pub(super) observers: Vec<IpcPublishObserver<T>>,
    pub(super) delivery: OutputDelivery,
    pub(super) runtime: Arc<Iox2Runtime>,
}
type IpcPublishObserver<T> = Box<dyn FnMut(MessageHeader, &T) + Send>;
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2Publisher<T> {
    pub fn publisher_index(&self) -> u32 {
        self.publisher_index
    }
    pub fn observe(&mut self, observer: impl FnMut(MessageHeader, &T) + Send + 'static) {
        self.observers.push(Box::new(observer));
    }
    pub fn delivery(&self) -> OutputDelivery {
        self.delivery
    }
    pub fn visit_pending_headers(&self, mut visit: impl FnMut(MessageHeader)) {
        for (index, sample) in self.pending.iter().enumerate() {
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
        if self.delivery == OutputDelivery::Local {
            return Err(Iox2LoanError::CannotSendToNative);
        }
        self.port
            .loan_uninit()
            .map_err(Iox2LoanError::Loan)?
            .write_payload(WireMessage::new(header, value))
            .send()
            .map_err(Iox2LoanError::Send)?;
        Ok(())
    }
    pub fn channel_name(&self) -> &str {
        &self.channel
    }
    pub fn discard_pending(&mut self) {
        self.pending.clear();
    }
    pub fn flush(&mut self, timestamp: FrameworkTime) {
        for (index, mut sample) in self.pending.drain(..).enumerate() {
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
        if self.pending.len() >= self.capacity {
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
        self.publisher.pending.push(self.sample);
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

    pub fn channel_name(&self, index: usize) -> Option<&str> {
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
