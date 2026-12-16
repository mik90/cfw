//! iceoryx2 exact-replay output capture extension.
use crate::capture::observe_ipc;
use crate::publisher::Iox2Publisher;
use callback::loggable::Loggable;
use exact_replay_executor::OutputCapture;
use iceoryx2::prelude::ZeroCopySend;

pub trait Iox2OutputCaptureExt {
    fn ipc<T>(publisher: &mut Iox2Publisher<T>, capacity: usize) -> OutputCapture
    where
        T: Loggable + std::fmt::Debug + ZeroCopySend + Send + Sync + 'static;
}
impl Iox2OutputCaptureExt for OutputCapture {
    fn ipc<T>(publisher: &mut Iox2Publisher<T>, capacity: usize) -> OutputCapture
    where
        T: Loggable + std::fmt::Debug + ZeroCopySend + Send + Sync + 'static,
    {
        let capture = OutputCapture::new(
            publisher.channel_name().to_owned(),
            std::any::type_name::<T>().to_owned(),
            capacity,
        );
        observe_ipc(publisher, capture.sink());
        capture
    }
}
