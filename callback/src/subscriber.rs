use base::arena::ArenaReaderPtr;
use base::double_buffer::{DoubleBuffer, ReadBufferGuard, WriteBufferHandle};

use crate::ChannelName;
use crate::message::{Message, MessageHeader};
use crate::once::OnceLock;
use crate::readiness::CallbackReadiness;
use crate::wake::{InputWake, WakeHandle, WakeRegistration};
use alloc::sync::Arc;
use core::cell::Cell;

/// A typed subscriber retaining messages for the storage lifetime.
pub struct Subscriber<'graph_storage, MessageType> {
    buffer: DoubleBuffer<'graph_storage, Message<MessageType>>,
    channel: ChannelName,
    wake: WakeRegistration,
    policy: SubscriberPolicy,
    /// Read-buffer length after the last prepare. Required inputs use it to
    /// consume one exposed message only when the callback did not consume it.
    prepared_len: Cell<usize>,
    /// Scheduler readiness slot for a required input.
    required: Option<RequiredBinding>,
}

#[derive(Clone)]
struct RequiredBinding {
    tracker: Arc<CallbackReadiness>,
    slot: usize,
}

impl<'graph_storage, MessageType> core::fmt::Debug for Subscriber<'graph_storage, MessageType> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Subscriber")
            .field(
                "each_buffer_capacity",
                &self.buffer.single_buffer_capacity(),
            )
            .field("channel", &self.channel)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubscriberPolicy {
    pub trigger: bool,
    pub keep_across_runs: bool,
}
impl Default for SubscriberPolicy {
    fn default() -> Self {
        Self {
            trigger: false,
            keep_across_runs: true,
        }
    }
}

impl<'graph_storage, MessageType> Subscriber<'graph_storage, MessageType> {
    pub fn new(capacity: usize) -> Self {
        Self::with_policy(capacity, SubscriberPolicy::default())
    }
    pub fn with_policy(capacity: usize, policy: SubscriberPolicy) -> Self {
        Self {
            buffer: DoubleBuffer::new(capacity),
            channel: ChannelName::new(""),
            wake: Arc::new(OnceLock::new()),
            policy,
            prepared_len: Cell::new(0),
            required: None,
        }
    }

    pub(crate) fn writer(&self) -> SubscriberWriter<'graph_storage, MessageType> {
        SubscriberWriter {
            queue: self.buffer.write_buffer(),
            wake: self.wake.clone(),
            trigger: self.policy.trigger,
        }
    }

    pub(crate) fn set_channel_name(&mut self, name: &str) {
        self.channel = name.into();
    }

    pub fn channel_name(&self) -> &ChannelName {
        &self.channel
    }

    /// Maximum messages retained in each buffer half.
    pub fn capacity(&self) -> usize {
        self.buffer.single_buffer_capacity()
    }

    /// Install the executor's waker. Called once during executor setup, before
    /// workers run. Some execution paths intentionally omit wakers (manual
    /// bindings, benchmarks, exact replay) and rely on explicit readiness checks;
    /// publishers in those setups queue without notifying. A publisher racing
    /// this call observes `None` and also relies on the initial/readiness path.
    pub fn set_waker(&mut self, wake: WakeHandle) {
        assert!(
            self.wake.set(InputWake::Plain(wake)).is_ok(),
            "subscriber already attached to an executor"
        );
    }

    pub(crate) fn set_required_waker(
        &mut self,
        wake: WakeHandle,
        tracker: Arc<CallbackReadiness>,
        slot: usize,
    ) {
        assert!(
            self.required.is_none(),
            "required input bound more than once"
        );
        assert!(
            self.wake
                .set(InputWake::Required {
                    wake,
                    tracker: tracker.clone(),
                    slot,
                })
                .is_ok(),
            "subscriber already attached to an executor"
        );
        let binding = RequiredBinding { tracker, slot };
        if self.has_pending() {
            binding.tracker.set(slot);
        }
        self.required = Some(binding);
    }

    fn clear_required_bit(&self) {
        if let Some(required) = &self.required {
            required.tracker.clear(required.slot);
        }
    }

    fn sync_retained_required_bit(&self) {
        let Some(required) = &self.required else {
            return;
        };
        if self.has_pending() {
            required.tracker.set(required.slot);
            return;
        }
        required.tracker.clear(required.slot);
        // A publication racing the clear must remain visible to later required
        // arrivals, which only wake the callback once every slot is ready.
        if self.has_pending() {
            required.tracker.set(required.slot);
        }
    }

    /// Whether the read buffer or write buffer has elements
    pub fn has_pending(&self) -> bool {
        !self.buffer.read_buffer().is_empty() || !self.buffer.write_buffer().is_empty()
    }

    /// Total messages retained in the read and write buffers.
    pub fn pending_len(&self) -> usize {
        self.buffer.read_buffer().len() + self.buffer.write_buffer().len()
    }

    /// Messages retained in the read buffer.
    pub fn reader_len(&self) -> usize {
        self.buffer.read_buffer().len()
    }

    pub fn requests_execution(&self) -> bool {
        let has_new_publication = !self.buffer.write_buffer().is_empty();
        // Input wasn't consumed and will be discarded after this run.
        let has_unused_input_in_queue =
            !self.policy.keep_across_runs && !self.buffer.read_buffer().is_empty();
        self.policy.trigger && (has_new_publication || has_unused_input_in_queue)
    }

    /// Whether this input can request execution when new messages arrive.
    pub fn triggers_execution(&self) -> bool {
        self.policy.trigger
    }

    pub fn finish_iteration(&self) {
        if !self.policy.keep_across_runs {
            let mut guard = self.buffer.read_buffer();
            while !guard.is_empty() {
                guard.pop_front();
            }
        }
        self.sync_retained_required_bit();
    }

    /// Consume the single message exposed by a required input, unless the
    /// callback already consumed it.
    pub fn finish_required_iteration(&self) {
        if !self.policy.keep_across_runs {
            let mut read = self.buffer.read_buffer();
            if read.len() == self.prepared_len.get() {
                read.pop_front();
            }
        }
        self.sync_retained_required_bit();
    }

    /// Move pending publications into the bounded read buffer.
    pub fn update(&self) {
        self.buffer.drain_writer_to_reader();
        self.prepared_len.set(self.buffer.read_buffer().len());
        self.sync_retained_required_bit();
    }

    pub fn clear(&self) {
        self.clear_required_bit();
        self.buffer.clear();
    }

    pub fn input_readonly(&self) -> Input<'_, 'graph_storage, MessageType, crate::input::ReadOnly> {
        Input {
            guard: self.buffer.read_buffer(),
            capability: core::marker::PhantomData,
        }
    }

    pub fn input_forwardable(
        &self,
    ) -> Input<'_, 'graph_storage, MessageType, crate::input::Forwardable> {
        Input {
            guard: self.buffer.read_buffer(),
            capability: core::marker::PhantomData,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.read_buffer().is_empty()
    }

    /// How many messages were dropped on the writer side and never got a chance to be
    /// exposed to the callback.
    /// These may occur if a callback isn't able to be run enough due to either triggering semantics
    /// or a lack of available CPU time.
    pub fn writer_drops(&self) -> usize {
        self.buffer.writer_drops()
    }

    /// How many messages were dropped on the reader buffer but had a chance to be exposed to the callback.
    /// These are not generally concerning if `keep_across_runs` is false, since writer buffer data will overwrite
    /// reader buffer data whenever the callback comes in.
    pub fn reader_drops(&self) -> usize {
        self.buffer.read_buffer().drops()
    }

    pub fn visit_headers(&self, mut visit: impl FnMut(crate::message::MessageHeader)) {
        for message in self.buffer.read_buffer().as_slice() {
            visit(message.header);
        }
    }

    /// Visit only the message exposed by a required input.
    pub fn visit_front_header(&self, mut visit: impl FnMut(crate::message::MessageHeader)) {
        if let Some(message) = self.buffer.read_buffer().front() {
            visit(message.header);
        }
    }
}

/// Allows publishers to write to a subscriber
pub(crate) struct SubscriberWriter<'graph_storage, T> {
    queue: WriteBufferHandle<'graph_storage, Message<T>>,
    wake: WakeRegistration,
    trigger: bool,
}

impl<'graph_storage, T> core::fmt::Debug for SubscriberWriter<'graph_storage, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SubscriberWriter")
            .field("queue_length", &self.queue.len())
            .field("trigger", &self.trigger)
            .finish_non_exhaustive()
    }
}

impl<'graph_storage, T> SubscriberWriter<'graph_storage, T> {
    pub(crate) fn write(&self, ptr: base::arena::ArenaPtr<'graph_storage, Message<T>>) {
        self.queue.write(ptr);
        // Not every execution setup installs a waker. Synchronous/manual drivers
        // (direct bindings, benchmarks, exact replay) queue messages and check
        // readiness explicitly instead of waiting for a notification. Delivery
        // is already complete; in that mode only the wake is intentionally
        // omitted.
        if let Some(wake) = self.wake.get() {
            match wake {
                InputWake::Plain(wake) => {
                    if self.trigger {
                        wake.wake();
                    } else {
                        wake.readiness_changed();
                    }
                }
                InputWake::Required {
                    wake,
                    tracker,
                    slot,
                } => {
                    if tracker.arrived(*slot) {
                        if self.trigger {
                            wake.wake();
                        } else {
                            wake.readiness_changed();
                        }
                    }
                }
            }
        }
    }
}

/// The buffer guard's borrow is independent of retained message lifetimes.
pub struct Input<'input, 'graph_storage, MessageType, Modifiers = crate::input::ReadOnly> {
    guard: ReadBufferGuard<'input, 'graph_storage, Message<MessageType>>,
    capability: core::marker::PhantomData<Modifiers>,
}

impl<'graph_storage, MessageType, Modifiers> Input<'_, 'graph_storage, MessageType, Modifiers> {
    pub fn full_message(&self) -> Option<&Message<MessageType>> {
        self.guard.front()
    }

    pub fn value(&self) -> Option<&MessageType> {
        self.full_message().map(|message| &message.message)
    }

    pub fn header(&self) -> Option<&MessageHeader> {
        self.full_message().map(|message| &message.header)
    }

    /// Inspect all prepared messages, including headers, without consuming them.
    /// References cannot outlive this view or overlap a consuming operation.
    pub fn inputs(
        &self,
    ) -> impl ExactSizeIterator<Item = &Message<MessageType>> + DoubleEndedIterator {
        self.guard.iter()
    }

    pub fn len(&self) -> usize {
        self.guard.len()
    }

    pub fn is_empty(&self) -> bool {
        self.guard.is_empty()
    }

    pub fn clear(&mut self) {
        self.guard.pop_front();
    }
}

impl<'input, MessageType> Input<'input, '_, MessageType, crate::input::ReadOnly> {
    /// Consumed handles are limited to the input borrow. Use Forwardable to
    /// transfer ownership into a storage-lived output.
    pub fn pop(&mut self) -> Option<ArenaReaderPtr<'input, Message<MessageType>>> {
        self.guard.pop_front_ptr().map(ArenaReaderPtr::new)
    }

    #[expect(
        clippy::map_identity,
        reason = "The return annotation shortens each handle to the input borrow"
    )]
    pub fn drain(
        &mut self,
    ) -> impl Iterator<Item = ArenaReaderPtr<'input, Message<MessageType>>> + '_ {
        self.guard
            .drain_contiguous()
            .map(|ptr| -> ArenaReaderPtr<'input, Message<MessageType>> { ptr })
    }
}

impl<'graph_storage, MessageType>
    Input<'_, 'graph_storage, MessageType, crate::input::Forwardable>
{
    pub fn pop(&mut self) -> Option<ArenaReaderPtr<'graph_storage, Message<MessageType>>> {
        self.guard.pop_front_ptr().map(ArenaReaderPtr::new)
    }

    pub fn drain(
        &mut self,
    ) -> impl Iterator<Item = ArenaReaderPtr<'graph_storage, Message<MessageType>>> + '_ {
        self.guard.drain_contiguous()
    }

    /// Consume a prepared message, retaining its source arena slot.
    pub fn forward(&mut self) -> Option<ArenaReaderPtr<'graph_storage, Message<MessageType>>> {
        self.pop()
    }

    pub fn forward_all(
        &mut self,
    ) -> impl Iterator<Item = ArenaReaderPtr<'graph_storage, Message<MessageType>>> + '_ {
        self.drain()
    }
}
