//! iceoryx2 capture construction.
use crate::Capture;
use callback::{iox2::Iox2EventSubscriber, iox2::Iox2Subscriber, loggable::Loggable};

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

impl crate::scheduled::FlushBackend for Iox2EventSubscriber<'_> {
    fn channel(&self) -> &str {
        self.channel_name()
    }
    fn pending(&self) -> bool {
        self.has_pending()
    }
    fn ready(&self) -> bool {
        let mut ready = false;
        self.visit_records(|record| ready |= record.count != 0);
        ready
    }
    fn update(&self) {
        Iox2EventSubscriber::update(self);
    }
    fn clear(&self) {
        Iox2EventSubscriber::clear(self);
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        <Iox2EventSubscriber<'_> as callback::InputEndpoint>::set_waker(self, wake);
    }
}

impl<'a> crate::scheduled::FlushTrigger<'a> {
    pub fn ipc(subscriber: Iox2EventSubscriber<'a>) -> Self {
        Self(Box::new(subscriber))
    }
}
