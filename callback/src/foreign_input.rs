//! Producers that feed native input channels from outside the graph.
//!
//! A foreign input is an ordinary native channel whose publisher is taken by
//! user code instead of a callback. [`ForeignInputSource`] is the lifecycle the
//! live executor runs for such a producer; [`ForeignInputPublisher`] is the
//! write handle it owns.
use crate::executor::ExecutorStopToken;
use crate::time::FrameworkTime;
use crate::{LoanError, Publisher};
use alloc::boxed::Box;

/// Error returned by [`ForeignInputSource::run`].
pub type ForeignInputError = Box<dyn core::error::Error + Send + Sync>;
/// Error returned by [`ForeignInputSource::stop`].
pub type ForeignInputStopError = Box<dyn core::error::Error + Send + Sync>;

/// A live producer for one or more foreign input channels.
///
/// The source is constructed with its publishers when it is attached to a
/// graph. The live executor then moves it to a framework-owned scoped thread,
/// calls [`Self::run`], and then [`Self::stop`]. Construction is the start
/// phase: fail there to report a build error before any thread exists.
pub trait ForeignInputSource: Send {
    /// Thread name and diagnostic label.
    fn name(&self) -> &str;

    /// Publish until `stop` is requested. Sources that block on their own
    /// primitive should register a wakeup with
    /// [`ExecutorStopToken::on_stop`] before blocking.
    fn run(&mut self, stop: &dyn ExecutorStopToken) -> Result<(), ForeignInputError>;

    /// Release resources after `run` returns. The default relies on `Drop`.
    fn stop(&mut self) -> Result<(), ForeignInputStopError> {
        Ok(())
    }
}

/// Publishes foreign values onto a native input channel.
pub struct ForeignInputPublisher<'graph_storage, T> {
    publisher: Publisher<'graph_storage, T>,
}

impl<'graph_storage, T> ForeignInputPublisher<'graph_storage, T> {
    pub fn new(publisher: Publisher<'graph_storage, T>) -> Self {
        Self { publisher }
    }

    /// Publish one value and flush it with an explicit timestamp.
    // Only exposed if we're on a non-std platform or unit testing.
    #[cfg(any(not(feature = "std"), test))]
    pub fn send_with_time(&mut self, value: T, at: FrameworkTime) -> Result<(), LoanError> {
        self.publisher.publish(value)?;
        self.publisher.flush(at);
        Ok(())
    }

    /// Publish one value and flush it with the current wall-clock time.
    // Std due to the requirement on wall clock.
    #[cfg(feature = "std")]
    pub fn send(&mut self, value: T) -> Result<(), LoanError> {
        self.publisher.publish(value)?;
        self.publisher.flush(FrameworkTime::from_wall_clock());
        Ok(())
    }

    /// Underlying publisher for loans, custom headers, or batching.
    pub fn publisher(&mut self) -> &mut Publisher<'graph_storage, T> {
        &mut self.publisher
    }
}
