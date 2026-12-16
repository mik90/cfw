#![doc = include_str!("../README.md")]

pub mod builder;
pub mod testing_subscriber;
mod testing_time;
pub mod unit_test_executor;
pub use crate::testing_time::TimeSource;
pub use builder::{
    Capture, CaptureSources, ExecutionDuration, FixtureBinding, FixtureDeclaration, InputPump,
    Queue, TestInput, TestOutput, TestPlugin, UnitTestExecutorBuilder, UnitTestStorage,
};
pub use callback_graph::BuildError as TestBuildError;
pub use simulation_executor::{StepError, callback_execution::BatchFailure};
pub use unit_test_executor::{
    DEFAULT_TEST_SUBSCRIBER_CAPACITY, DroppedMessages, StepResult, TestPublisher, TestSubscriber,
    UnitTestExecutor, UnitTestExecutorConfig,
};
