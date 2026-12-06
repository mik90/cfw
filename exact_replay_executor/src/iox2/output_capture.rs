//! iceoryx2 output capture construction.
use crate::OutputCapture;
use callback::loggable::Loggable;
use callback_graph::capture::output::observe_ipc;

impl OutputCapture {
    #[cfg(feature = "iceoryx2")]
    pub fn ipc<T>(publisher: &mut callback::iox2::Iox2Publisher<T>, capacity: usize) -> Self
    where
        T: Loggable + std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    {
        let capture = Self::new(
            publisher.channel_name().to_owned(),
            std::any::type_name::<T>().to_owned(),
            capacity,
        );
        observe_ipc(publisher, capture.sink());
        capture
    }
}
