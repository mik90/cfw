use crate::executor::ExecutorStopSignal;
use crate::string_interner::{CallbackNameInterner, ChannelNameInterner};
use crate::time::FrameworkTime;
use core::fmt;

/// Executor-provided time, names, and stop control for one callback invocation.
#[derive(Clone)]
pub struct Context<'execution> {
    pub now: FrameworkTime,
    pub channel_names: &'execution ChannelNameInterner,
    pub callback_names: &'execution CallbackNameInterner,
    stop_signal: &'execution dyn ExecutorStopSignal,
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Context")
            .field("now", &self.now)
            .field("channel_names", &self.channel_names)
            .field("callback_names", &self.callback_names)
            .finish_non_exhaustive()
    }
}

impl<'execution> Context<'execution> {
    pub fn new(
        now: FrameworkTime,
        channel_names: &'execution ChannelNameInterner,
        callback_names: &'execution CallbackNameInterner,
        stop_signal: &'execution dyn ExecutorStopSignal,
    ) -> Self {
        Self {
            now,
            channel_names,
            callback_names,
            stop_signal,
        }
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

#[cfg(test)]
pub mod testing {
    use super::*;

    /// Test utility for creating contexts
    pub struct ContextBuilder {
        pub now: FrameworkTime,
        pub channel_names: ChannelNameInterner,
        pub callback_names: CallbackNameInterner,
        pub stop_signal: crate::executor::NoopStopSignal,
    }

    impl Default for ContextBuilder {
        fn default() -> Self {
            Self {
                now: FrameworkTime::INVALID,
                channel_names: ChannelNameInterner::default(),
                callback_names: CallbackNameInterner::default(),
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
                &self.channel_names,
                &self.callback_names,
                &self.stop_signal,
            )
        }
    }
}
