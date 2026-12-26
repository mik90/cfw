//! iceoryx2 data subscribers, input views, and replay injection.
use super::publisher::Iox2LoanError;
use super::runtime::Iox2Runtime;
use super::wire::WireMessage;
use callback::ChannelName;
use callback::message::{Message, MessageHeader};
use iceoryx2::{
    port::subscriber::Subscriber as DataSubscriber, prelude::*, sample::Sample,
    service::ipc_threadsafe,
};
use std::{
    cell::{Cell, RefCell, RefMut},
    collections::VecDeque,
    fmt::Debug,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Iox2Subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    pub(super) sources: Option<Vec<u32>>,
    pub(super) channel: ChannelName,
    pub(super) capacity: usize,
    pub(super) keep_across_runs: bool,
    pub(super) port: DataSubscriber<ipc_threadsafe::Service, WireMessage<T>, ()>,
    pub(super) read: RefCell<VecDeque<Received<T>>>,
    pub(super) replay: Option<ReplayQueue<T>>,
    pub(super) prepared_len: Cell<usize>,
    pub(super) receive_errors: AtomicUsize,
    pub(super) _runtime: Arc<Iox2Runtime>,
}
type ReplayQueue<T> = Arc<Mutex<VecDeque<Box<Message<T>>>>>;
pub(super) enum Received<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    Transport(Sample<ipc_threadsafe::Service, WireMessage<T>, ()>),
    Replay(Box<Message<T>>),
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Received<T> {
    fn as_message(&self) -> &Message<T> {
        match self {
            Self::Transport(value) => value.as_framework_message(),
            Self::Replay(value) => value,
        }
    }
}

/// An endpoint-local replay queue. It bypasses middleware delivery so multiple
/// callback inputs on one IPC channel can restore different recorded snapshots.
pub struct Iox2ReplayInput<T> {
    pub(super) channel: ChannelName,
    pub(super) capacity: usize,
    pub(super) queue: ReplayQueue<T>,
}
impl<T> Iox2ReplayInput<T> {
    pub fn channel_name(&self) -> &ChannelName {
        &self.channel
    }
    pub fn inject(&mut self, header: MessageHeader, value: T) -> Result<(), Iox2LoanError> {
        let mut queue = self.queue.lock().unwrap();
        if queue.len() >= self.capacity {
            return Err(Iox2LoanError::LoanCapacityReached);
        }
        queue.push_back(Box::new(Message {
            header,
            message: value,
        }));
        Ok(())
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2Subscriber<T> {
    pub fn clear(&self) {
        self.read.borrow_mut().clear();
        self.prepared_len.set(0);
        if let Some(queue) = &self.replay {
            queue.lock().unwrap().clear();
        }
    }
    /// Drop retained messages after a successful invocation when configured.
    pub fn finish_iteration(&self) {
        if !self.keep_across_runs {
            self.read.borrow_mut().clear();
        }
    }
    /// Consume the message exposed by a required input unless the callback
    /// already consumed it.
    pub fn finish_required_iteration(&self) {
        if !self.keep_across_runs {
            let mut read = self.read.borrow_mut();
            if read.len() == self.prepared_len.get() {
                read.pop_front();
            }
        }
    }
    pub fn visit_headers(&self, mut visit: impl FnMut(MessageHeader)) {
        for sample in self.read.borrow().iter() {
            visit(sample.as_message().header);
        }
    }
    /// Visit only the message exposed by a required input.
    pub fn visit_front_header(&self, mut visit: impl FnMut(MessageHeader)) {
        if let Some(message) = self.read.borrow().front() {
            visit(message.as_message().header);
        }
    }
    /// Whether the prepared read buffer contains a message.
    pub fn is_ready(&self) -> bool {
        !self.read.borrow().is_empty()
    }
    /// Whether a message is buffered or available from the transport without
    /// consuming it.
    pub fn is_available(&self) -> bool {
        if !self.read.borrow().is_empty() {
            return true;
        }
        match &self.replay {
            Some(queue) => !queue.lock().unwrap().is_empty(),
            None => self.port.has_samples().unwrap_or(false),
        }
    }
    /// Buffered messages plus a non-consuming hint for incoming transport data.
    pub fn pending_len(&self) -> usize {
        let buffered = self.read.borrow().len()
            + self
                .replay
                .as_ref()
                .map_or(0, |queue| queue.lock().unwrap().len());
        if self.replay.is_none() && self.port.has_samples().unwrap_or(false) {
            buffered + 1
        } else {
            buffered
        }
    }
    pub fn channel_name(&self) -> &ChannelName {
        &self.channel
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn reader_len(&self) -> usize {
        self.read.borrow().len()
    }
    pub fn receive_errors(&self) -> usize {
        self.receive_errors.load(Ordering::Relaxed)
    }
    /// Inspect and consume the prepared batch without requiring Clone. References
    /// cannot escape the visitor, and unwinding releases all remaining samples.
    pub fn inspect_messages(&self, mut inspect: impl FnMut(usize, &Message<T>)) -> usize {
        let batch = core::mem::take(&mut *self.read.borrow_mut());
        let count = batch.len();
        for (index, sample) in batch.into_iter().enumerate() {
            inspect(index, sample.as_message());
        }
        count
    }
    pub fn update(&self) {
        let mut read = self.read.borrow_mut();
        if let Some(queue) = &self.replay {
            for message in core::mem::take(&mut *queue.lock().unwrap()) {
                if read.len() == self.capacity {
                    read.pop_front();
                }
                read.push_back(Received::Replay(message));
            }
        } else {
            for _ in 0..self.capacity {
                match self.port.receive() {
                    Ok(Some(sample)) => {
                        if self.sources.as_ref().is_some_and(|sources| {
                            !sources.contains(&sample.header.publisher_index)
                        }) {
                            continue;
                        }
                        if read.len() == self.capacity {
                            read.pop_front();
                        }
                        read.push_back(Received::Transport(sample));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        self.receive_errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        self.prepared_len.set(read.len());
    }
}
pub struct Iox2OptionalInput<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    read: RefMut<'a, VecDeque<Received<T>>>,
}
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2OptionalInput<'a, T> {
    pub fn new(subscriber: &'a Iox2Subscriber<T>) -> Self {
        Self {
            read: subscriber.read.borrow_mut(),
        }
    }
    pub fn value(&self) -> Option<&T> {
        self.read
            .back()
            .map(|message| &message.as_message().message)
    }
    pub fn header(&self) -> Option<&MessageHeader> {
        self.read.back().map(|message| &message.as_message().header)
    }
    pub fn inputs(&self) -> impl Iterator<Item = &Message<T>> {
        self.read.iter().map(|message| message.as_message())
    }
    pub fn len(&self) -> usize {
        self.read.len()
    }
    pub fn is_empty(&self) -> bool {
        self.read.is_empty()
    }
    /// Drops the front queued message and reports whether one existed.
    pub fn pop(&mut self) -> bool {
        self.read.pop_front().is_some()
    }
    pub fn clear(&mut self) {
        self.read.pop_front();
    }
}
/// An optional iceoryx2 single-message input endpoint that consumes one message per run.
pub struct Iox2Optional<T: Debug + ZeroCopySend + Send + Sync + 'static>(pub Iox2Subscriber<T>);

/// A required iceoryx2 input endpoint whose prepared queue must be non-empty.
pub struct Iox2Required<T: Debug + ZeroCopySend + Send + Sync + 'static>(pub Iox2Subscriber<T>);

/// A required iceoryx2 input view constructed only after readiness is checked.
pub struct Iox2RequiredInput<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    read: RefMut<'a, VecDeque<Received<T>>>,
}
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2RequiredInput<'a, T> {
    pub fn new(subscriber: &'a Iox2Subscriber<T>) -> Self {
        let read = subscriber.read.borrow_mut();
        assert!(!read.is_empty(), "required iox2 input is empty");
        Self { read }
    }

    pub fn value(&self) -> &T {
        &self
            .read
            .front()
            .expect("required iox2 input is empty")
            .as_message()
            .message
    }

    pub fn header(&self) -> &MessageHeader {
        &self
            .read
            .front()
            .expect("required iox2 input is empty")
            .as_message()
            .header
    }

    pub fn clear(&mut self) {
        self.read.pop_front();
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> core::ops::Deref
    for Iox2RequiredInput<'_, T>
{
    type Target = T;

    fn deref(&self) -> &T {
        self.value()
    }
}

pub struct Iox2SpanInput<'a, T: Debug + ZeroCopySend + Send + Sync + 'static>(
    Iox2OptionalInput<'a, T>,
);
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2SpanInput<'a, T> {
    pub fn new(subscriber: &'a Iox2Subscriber<T>) -> Self {
        Self(Iox2OptionalInput::new(subscriber))
    }
    pub fn value(&self) -> Option<&T> {
        self.0
            .read
            .front()
            .map(|message| &message.as_message().message)
    }
    pub fn header(&self) -> Option<&MessageHeader> {
        self.0
            .read
            .front()
            .map(|message| &message.as_message().header)
    }
    pub fn inputs(&self) -> impl Iterator<Item = &Message<T>> {
        self.0.inputs()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn pop(&mut self) -> bool {
        self.0.pop()
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// A required iceoryx2 span endpoint whose prepared queue must have at least
/// `min_count` messages.
pub struct Iox2RequiredSpan<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    subscriber: Iox2Subscriber<T>,
    min_count: usize,
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2RequiredSpan<T> {
    pub fn new(subscriber: Iox2Subscriber<T>, min_count: usize) -> Self {
        assert!(min_count > 0, "required span min_count must be positive");
        assert!(
            min_count <= subscriber.capacity(),
            "required span min_count exceeds subscriber capacity"
        );
        Self {
            subscriber,
            min_count,
        }
    }
    pub fn subscriber(&self) -> &Iox2Subscriber<T> {
        &self.subscriber
    }
    pub fn min_count(&self) -> usize {
        self.min_count
    }
}

/// A required iceoryx2 span view constructed only after `min_count` messages
/// are prepared.
pub struct Iox2RequiredSpanInput<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    span: Iox2SpanInput<'a, T>,
    min_count: usize,
}
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2RequiredSpanInput<'a, T> {
    pub fn new(subscriber: &'a Iox2Subscriber<T>, min_count: usize) -> Self {
        let span = Iox2SpanInput::new(subscriber);
        assert!(
            span.len() >= min_count,
            "required span has fewer than min_count prepared messages"
        );
        Self { span, min_count }
    }
    pub fn min_count(&self) -> usize {
        self.min_count
    }
    pub fn value(&self) -> Option<&T> {
        self.span.value()
    }
    pub fn header(&self) -> Option<&MessageHeader> {
        self.span.header()
    }
    pub fn inputs(&self) -> impl Iterator<Item = &Message<T>> {
        self.span.inputs()
    }
    pub fn len(&self) -> usize {
        self.span.len()
    }
    pub fn is_empty(&self) -> bool {
        self.span.is_empty()
    }
    pub fn pop(&mut self) -> bool {
        self.span.pop()
    }
    pub fn clear(&mut self) {
        self.span.clear();
    }
}

/// Borrowed view over a variable-count group of iceoryx2 input channels.
pub struct Iox2RepeatedInput<'input, T: Debug + ZeroCopySend + Send + Sync + 'static> {
    subscribers: &'input [Iox2Subscriber<T>],
}

impl<'input, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2RepeatedInput<'input, T> {
    pub fn new(subscribers: &'input [Iox2Subscriber<T>]) -> Self {
        Self { subscribers }
    }

    pub fn len(&self) -> usize {
        self.subscribers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subscribers.is_empty()
    }

    pub fn channel_name(&self, index: usize) -> Option<&ChannelName> {
        self.subscribers
            .get(index)
            .map(Iox2Subscriber::channel_name)
    }

    pub fn get(&self, index: usize) -> Option<Iox2OptionalInput<'input, T>> {
        self.subscribers.get(index).map(Iox2OptionalInput::new)
    }

    pub fn iter(&self) -> impl Iterator<Item = Iox2OptionalInput<'input, T>> + 'input {
        self.subscribers.iter().map(Iox2OptionalInput::new)
    }
}
