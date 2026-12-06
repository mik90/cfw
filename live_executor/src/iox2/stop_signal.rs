//! iceoryx2 event routing and external event injection.
use crate::StopSignal;
use callback::CallbackName;
use std::collections::BTreeMap;

/// Event targets borrow callback publishers; the router lives only while the
/// executor graph storage is alive.
#[cfg(feature = "iceoryx2")]
#[derive(Debug)]
pub(crate) struct EventRouter<'graph_storage> {
    pub targets:
        BTreeMap<CallbackName, BTreeMap<usize, callback::iox2::Iox2EventTarget<'graph_storage>>>,
}

impl StopSignal<'_> {
    #[cfg(feature = "iceoryx2")]
    pub fn inject_event(
        &self,
        callback: &str,
        ordinal: usize,
        channel: &str,
        at: callback::time::FrameworkTime,
        id: usize,
        count: u64,
    ) -> Result<(), String> {
        if self.is_stopped() {
            return Err("executor is stopped".into());
        }
        let target = self
            .events
            .get()
            .and_then(|router| router.targets.get(callback))
            .and_then(|targets| targets.get(&ordinal))
            .ok_or_else(|| format!("unknown event recipient '{callback}' subscriber {ordinal}"))?;
        if target.channel != channel {
            return Err(format!(
                "event recipient '{callback}' expects '{}', got '{channel}'",
                target.channel
            ));
        }
        target.inject(at, iceoryx2::prelude::EventId::new(id), count);
        Ok(())
    }
}
