//! Shutdown notification service for the live readiness loop.
use callback::{
    StorageError,
    wake::{Wake, WakeHandle},
};
use callback_iox2::Iox2Runtime;
use iceoryx2::{
    port::{listener::Listener, notifier::Notifier},
    prelude::*,
    service::ipc_threadsafe,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub struct Iox2Shutdown {
    pub listener: Listener<ipc_threadsafe::Service>,
    pub wake: WakeHandle,
    pub runtime: Arc<Iox2Runtime>,
}

impl Iox2Shutdown {
    pub fn new(runtime: Arc<Iox2Runtime>) -> Result<Self, StorageError> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = ServiceName::new(&format!(
            "cfw_stop_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
        .map_err(|error| StorageError::Transport(error.to_string()))?;
        let (listener, notifier) = runtime.create_event_ports(&name)?;
        Ok(Self {
            listener,
            wake: Arc::new(ShutdownWake { notifier }),
            runtime,
        })
    }
}

struct ShutdownWake {
    notifier: Notifier<ipc_threadsafe::Service>,
}

impl Wake for ShutdownWake {
    fn wake(&self) {
        let _ = self.notifier.notify();
    }

    fn readiness_changed(&self) {
        // Shutdown is notified once; readiness changes never apply.
    }
}
