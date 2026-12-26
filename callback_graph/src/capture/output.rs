//! Publisher-local output observation for planned bindings.
use crate::{BuildError, GraphBindings};
use callback::{
    Publisher,
    loggable::{LogSerializer, Loggable, SerializeError},
    message::{Message, MessageHeader},
};

/// Receives serialized outputs observed at a publisher before fan-out.
pub trait OutputSink: Send + 'static {
    fn serializer(&self) -> LogSerializer {
        LogSerializer::default()
    }
    fn set_serializer(&mut self, _serializer: LogSerializer) {}
    fn captured(&mut self, header: MessageHeader, payload: Vec<u8>);
    fn failed(&mut self, error: SerializeError);
}

type AttachFn =
    dyn for<'a> FnOnce(&GraphBindings<'a>, Box<dyn OutputSink>) -> Result<(), BuildError>;

/// Deferred attachment of an output sink to a planned publisher.
#[must_use = "an output binding does nothing until it is attached"]
pub struct OutputBinding(Box<AttachFn>);

impl OutputBinding {
    pub fn new<F>(attach: F) -> Self
    where
        F: for<'a> FnOnce(&GraphBindings<'a>, Box<dyn OutputSink>) -> Result<(), BuildError>
            + 'static,
    {
        Self(Box::new(attach))
    }

    /// Install the sink on the planned publisher.
    pub fn attach(
        self,
        bindings: &GraphBindings<'_>,
        sink: Box<dyn OutputSink>,
    ) -> Result<(), BuildError> {
        (self.0)(bindings, sink)
    }
}

/// Observe one native publisher, serializing each output into `sink`.
pub fn observe_native<'a, T: Loggable + Send + Sync + 'a>(
    publisher: &mut Publisher<'a, T>,
    mut sink: Box<dyn OutputSink>,
) {
    publisher.observe(move |message| forward(sink.as_mut(), message));
}

pub fn forward<T: Loggable>(sink: &mut dyn OutputSink, message: &Message<T>) {
    let mut payload = Vec::new();
    match message.message.serialize(&sink.serializer(), &mut payload) {
        Ok(()) => sink.captured(message.header, payload),
        Err(error) => sink.failed(error),
    }
}
