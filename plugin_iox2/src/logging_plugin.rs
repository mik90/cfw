//! iceoryx2 logging capture and scheduled flush adapters.
use crate::capture::IpcCapture;
use ::logging::{Capture, FlushTrigger, flush::FlushBackend};
use callback::loggable::Loggable;
use callback_iox2::{Iox2EventSubscriber, Iox2Subscriber};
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

struct Iox2FlushBackend<'a>(Iox2EventSubscriber<'a>);

impl FlushBackend for Iox2FlushBackend<'_> {
    fn channel(&self) -> &callback::ChannelName {
        self.0.channel_name()
    }
    fn capacity(&self) -> usize {
        self.0.capacity()
    }
    fn pending(&self) -> bool {
        self.0.has_pending()
    }
    fn ready(&self) -> bool {
        let mut ready = false;
        self.0.visit_records(|record| ready |= record.count != 0);
        ready
    }
    fn update(&self) {
        Iox2EventSubscriber::update(&self.0);
    }
    fn clear(&self) {
        Iox2EventSubscriber::clear(&self.0);
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        <Iox2EventSubscriber<'_> as callback::InputEndpoint>::set_waker(&mut self.0, wake);
    }
}

pub trait Iox2FlushTriggerExt<'a> {
    fn ipc(subscriber: Iox2EventSubscriber<'a>) -> FlushTrigger<'a>;
}
impl<'a> Iox2FlushTriggerExt<'a> for FlushTrigger<'a> {
    fn ipc(subscriber: Iox2EventSubscriber<'a>) -> FlushTrigger<'a> {
        FlushTrigger::from_backend(Box::new(Iox2FlushBackend(subscriber)))
    }
}
