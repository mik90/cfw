//! iceoryx2 capture construction.
use crate::Capture;
use callback::{iox2::Iox2Subscriber, loggable::Loggable};

// These bounds are expressed via the subscriber's concrete type; transport
// payload requirements match callback's public middleware endpoint API.
impl<'a> Capture<'a> {
    pub fn ipc<T>(subscriber: Iox2Subscriber<T>) -> Self
    where
        T: Loggable + std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    {
        Self::from_serialized(Box::new(callback_graph::capture::IpcCapture(subscriber)))
    }
}
