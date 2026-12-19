//! iceoryx2 data subscribers, input views, and replay injection.
use super::publisher::Iox2LoanError;
use super::runtime::Iox2Runtime;
use super::wire::WireMessage;
use callback::message::{Message, MessageHeader};
use iceoryx2::{
    port::subscriber::Subscriber as DataSubscriber, prelude::*, sample::Sample,
    service::ipc_threadsafe,
};
use std::{
    cell::{RefCell, RefMut},
    collections::VecDeque,
    fmt::Debug,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Iox2Subscriber<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    pub(super) sources: Option<Vec<u32>>,
    pub(super) channel: String,
    pub(super) capacity: usize,
    pub(super) keep_across_runs: bool,
    pub(super) port: DataSubscriber<ipc_threadsafe::Service, WireMessage<T>, ()>,
    pub(super) read: RefCell<VecDeque<Received<T>>>,
    pub(super) replay: Option<ReplayQueue<T>>,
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
    pub(super) channel: String,
    pub(super) capacity: usize,
    pub(super) queue: ReplayQueue<T>,
}
impl<T> Iox2ReplayInput<T> {
    pub fn channel_name(&self) -> &str {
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
    pub fn visit_headers(&self, mut visit: impl FnMut(MessageHeader)) {
        for sample in self.read.borrow().iter() {
            visit(sample.as_message().header);
        }
    }
    pub fn channel_name(&self) -> &str {
        &self.channel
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
            return;
        }
        for _ in 0..self.capacity {
            match self.port.receive() {
                Ok(Some(sample)) => {
                    if self
                        .sources
                        .as_ref()
                        .is_some_and(|sources| !sources.contains(&sample.header.publisher_index))
                    {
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
pub struct Iox2SpanInput<'a, T: Debug + ZeroCopySend + Send + Sync + 'static>(
    Iox2OptionalInput<'a, T>,
);
impl<'a, T: Debug + ZeroCopySend + Send + Sync + 'static> Iox2SpanInput<'a, T> {
    pub fn new(subscriber: &'a Iox2Subscriber<T>) -> Self {
        Self(Iox2OptionalInput::new(subscriber))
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

    pub fn channel_name(&self, index: usize) -> Option<&str> {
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
