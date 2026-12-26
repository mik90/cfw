//! iceoryx2 logging capture and scheduled flush adapters.
use crate::capture::IpcCapture;
use crate::events::Iox2EventSubscriber;
use crate::subscriber::Iox2Subscriber;
use ::logging::{Capture, FlushTrigger, flush::FlushBackend};
use callback::loggable::Loggable;
use iceoryx2::prelude::ZeroCopySend;

pub trait Iox2LoggingCaptureExt<'a> {
    fn ipc<T>(subscriber: Iox2Subscriber<T>) -> Capture<'a>
    where
        T: Loggable + std::fmt::Debug + ZeroCopySend + Send + Sync + 'static;
}
impl<'a> Iox2LoggingCaptureExt<'a> for Capture<'a> {
    fn ipc<T>(subscriber: Iox2Subscriber<T>) -> Capture<'a>
    where
        T: Loggable + std::fmt::Debug + ZeroCopySend + Send + Sync + 'static,
    {
        Capture::from_serialized(Box::new(IpcCapture::new(subscriber)))
    }
}

impl FlushBackend for Iox2EventSubscriber<'_> {
    fn channel(&self) -> &callback::ChannelName {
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

pub trait Iox2FlushTriggerExt<'a> {
    fn ipc(subscriber: Iox2EventSubscriber<'a>) -> FlushTrigger<'a>;
}
impl<'a> Iox2FlushTriggerExt<'a> for FlushTrigger<'a> {
    fn ipc(subscriber: Iox2EventSubscriber<'a>) -> FlushTrigger<'a> {
        FlushTrigger::from_backend(Box::new(subscriber))
    }
}
