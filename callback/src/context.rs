use alloc::sync::Arc;

use crate::callback_name::CallbackName;
use crate::executor::ExecutorStopSignal;
use crate::string_interner::{CallbackId, CallbackNameInterner, ChannelNameInterner};
use crate::time::FrameworkTime;
use core::fmt;

/// Executor-provided time, names, and stop control for one callback invocation.
#[derive(Clone)]
pub struct Context<'execution> {
    pub now: FrameworkTime,
    pub channel_names: &'execution ChannelNameInterner,
    pub callback_names: &'execution CallbackNameInterner,
    callback_name: &'execution Arc<CallbackName>,
    callback_id: CallbackId,
    stop_signal: &'execution dyn ExecutorStopSignal,
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Context")
            .field("now", &self.now)
            .field("channel_names", &self.channel_names)
            .field("callback_names", &self.callback_names)
            .field("callback_name", &self.callback_name)
            .field("callback_id", &self.callback_id)
            .finish_non_exhaustive()
    }
}

impl<'execution> Context<'execution> {
    pub fn new(
        now: FrameworkTime,
        callback_name: &'execution Arc<CallbackName>,
        callback_id: CallbackId,
        channel_names: &'execution ChannelNameInterner,
        callback_names: &'execution CallbackNameInterner,
        stop_signal: &'execution dyn ExecutorStopSignal,
    ) -> Self {
        Self {
            now,
            channel_names,
            callback_names,
            callback_name,
            callback_id,
            stop_signal,
        }
    }
    /// Name this callback was registered under in the graph.
    pub fn callback_name(&self) -> &CallbackName {
        self.callback_name
    }
    /// Interned ID of this callback in the graph's callback-name table.
    pub fn callback_id(&self) -> CallbackId {
        self.callback_id
    }
    /// Shared registration name for guards that need an owned handle.
    ///
    /// `Arc` is used rather than `Rc` so the handle can cross executor worker
    /// threads. A worker-local `Rc` table would avoid atomic refcount updates,
    /// but keeping those tables consistent across executors is not worth it.
    pub fn callback_name_shared(&self) -> &Arc<CallbackName> {
        self.callback_name
    }
    pub fn now(&self) -> FrameworkTime {
        self.now
    }
    pub fn channel_names(&self) -> &ChannelNameInterner {
        self.channel_names
    }
    pub fn callback_names(&self) -> &CallbackNameInterner {
        self.callback_names
    }
    /// Ask the executor running this callback to stop. The current callback
    /// finishes normally; no new work is scheduled afterwards.
    pub fn request_stop(&self) {
        self.stop_signal.request_stop();
    }
}

/// Per-invocation RAII wrapper installed by `#[callback(inject = ...)]`.
///
/// The named type is a factory; the returned guard lives for the duration of
/// one callback `run` and drops when it finishes or unwinds.
pub trait CallbackInjection {
    type Guard<'context>;

    fn enter<'context>(context: &'context Context<'_>) -> Self::Guard<'context>;
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// Test utility for creating contexts
    pub struct ContextBuilder {
        pub now: FrameworkTime,
        pub callback_name: Arc<CallbackName>,
        pub callback_id: CallbackId,
        pub channel_names: ChannelNameInterner,
        pub callback_names: CallbackNameInterner,
        pub stop_signal: crate::executor::NoopStopSignal,
    }

    impl Default for ContextBuilder {
        fn default() -> Self {
            let callback_name = Arc::new(CallbackName::from("callback"));
            let mut callback_names = CallbackNameInterner::default();
            let callback_id = callback_names.intern(callback_name.as_str());
            Self {
                now: FrameworkTime::INVALID,
                callback_name,
                callback_id,
                channel_names: ChannelNameInterner::default(),
                callback_names,
                stop_signal: crate::executor::NoopStopSignal,
            }
        }
    }

    impl ContextBuilder {
        pub fn with_time(time: FrameworkTime) -> Self {
            Self {
                now: time,
                ..Default::default()
            }
        }
        pub fn build(&'_ self) -> Context<'_> {
            Context::new(
                self.now,
                &self.callback_name,
                self.callback_id,
                &self.channel_names,
                &self.callback_names,
                &self.stop_signal,
            )
        }
    }
}
