#![doc = include_str!("../README.md")]

pub mod builder;
pub mod testing_subscriber;
mod testing_time;
pub mod unit_test_executor;
use crate::testing_time::TimeSource;
pub use builder::{
    CaptureSources, ExecutionDuration, TestInput, TestOutput, UnitTestExecutorBuilder,
    UnitTestStorage,
};
#[cfg(feature = "iceoryx2")]
pub use builder::{DEFAULT_IPC_TEST_SUBSCRIBER_CAPACITY, TestNotifier};
pub use callback_graph::BuildError as TestBuildError;
pub use simulation_executor::{StepError, callback_execution::BatchFailure};
pub use unit_test_executor::{
    DEFAULT_TEST_SUBSCRIBER_CAPACITY, DroppedMessages, StepResult, TestPublisher, TestSubscriber,
    UnitTestExecutor, UnitTestExecutorConfig,
};
#[cfg(feature = "iceoryx2")]
pub use unit_test_executor::{Iox2TestNotifier, Iox2TestPublisher, Iox2TestSubscriber};
