use callback::{ChannelPlan, LoanError, Publisher};
use callback_graph::{CallbackSchedule, GraphBuilder, ThreadPoolConfigList};
use simulation_executor::{SimulationConfig, SimulationState, StepError};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

struct Counted(Arc<AtomicUsize>);
impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn sender<'a>(
    publisher: Publisher<'a, Counted>,
    drops: &Arc<AtomicUsize>,
    fail: u8,
) -> callback::testing::FakePublisherCallback<'a, Counted> {
    let drops = drops.clone();
    callback::testing::FakePublisherCallback {
        publisher,
        body: Box::new(move |publisher, _| {
            publisher.publish(Counted(drops.clone()))?;
            assert!(fail != 2, "callback panicked");
            if fail == 1 {
                return Err(LoanError::LoanCapacityReached);
            }
            Ok(())
        }),
        ordinal: 0,
        panic_on_flush: false,
    }
}

#[test]
fn body_error_panic_and_post_execution_timing_failure_cancel_the_whole_batch() {
    for fail in [1, 2, 3] {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut plan = ChannelPlan::new("output");
        let first = plan.publisher(1);
        let second = plan.publisher(1);
        let capture_key = plan.subscriber(2);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind();
        let capture = bindings.take_subscriber(&capture_key).unwrap();
        let mut builder = GraphBuilder::new();
        builder.add_scheduled_callback(
            "first",
            CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
            || Ok(sender(bindings.take_publisher(&first)?, &drops, 0)),
        );
        let schedule = if fail == 3 {
            CallbackSchedule::on_start().with_execution_duration(Duration::MAX)
        } else {
            CallbackSchedule::on_start().with_execution_duration(Duration::ZERO)
        };
        builder.add_scheduled_callback("second", schedule, || {
            Ok(sender(bindings.take_publisher(&second)?, &drops, fail))
        });
        let mut simulation = SimulationState::with_config(
            builder.build().unwrap(),
            SimulationConfig {
                virtual_pool_threads: ThreadPoolConfigList::try_from([2]).unwrap(),
                node_executor_thread_count: std::num::NonZeroUsize::new(2).unwrap(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(simulation.step().is_err());
        assert!(matches!(simulation.step(), Err(StepError::Poisoned)));
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        capture.update();
        assert!(capture.input_forwardable().pop().is_none());
        drop(simulation);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }
}

#[test]
fn panic_during_commit_preserves_already_published_messages_and_cancels_remaining_loans() {
    struct CommitPanic<'a>(Publisher<'a, Counted>, Arc<AtomicUsize>);
    impl callback::Callback for CommitPanic<'_> {
        fn outputs_are_local(&self) -> bool {
            true
        }
        fn reset_inputs(&mut self) -> Result<(), callback::CallbackError> {
            Err(callback::CallbackError::ResetUnsupported)
        }
        fn has_triggering_inputs(&self) -> bool {
            false
        }
        fn required_input_slots(&self) -> usize {
            0
        }
        fn recording_endpoints(
            &self,
        ) -> Option<Vec<callback::execution_log_schema::EndpointDescriptor>> {
            None
        }
        fn visit_prepared_messages(
            &self,
            _visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
        ) {
        }
        fn visit_pending_messages(
            &self,
            _visit: &mut dyn FnMut(callback::execution_log_schema::LoggedMessage),
        ) {
        }
        fn set_waker(&mut self, _wake: callback::wake::WakeHandle) {}
        fn has_pending_triggering_inputs(&self) -> bool {
            false
        }
        fn visit_channel_names(&self, _visit: &mut dyn FnMut(&str)) {}
        fn update_inputs(&mut self) {}
        fn required_inputs_available(&self) -> bool {
            self.required_inputs_ready()
        }
        fn required_inputs_ready(&self) -> bool {
            true
        }
        fn required_input_count(&self) -> Option<usize> {
            None
        }
        fn visit_readiness_snapshots(
            &self,
            _visit: &mut dyn FnMut(callback::ReadinessSnapshot<'_>),
        ) {
        }
        fn run(&mut self, _: &callback::Context) -> Result<(), LoanError> {
            self.0.publish(Counted(self.1.clone()))
        }
        fn finish_inputs(&mut self) {}
        fn flush_outputs(&mut self, _: callback::time::FrameworkTime) {
            panic!("flush failed");
        }
        fn discard_outputs(&mut self) {
            self.0.discard_pending();
        }
    }
    let drops = Arc::new(AtomicUsize::new(0));
    let mut plan = ChannelPlan::new("output");
    let first = plan.publisher(1);
    let second = plan.publisher(1);
    let capture_key = plan.subscriber(2);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let capture = bindings.take_subscriber(&capture_key).unwrap();
    let mut builder = GraphBuilder::new();
    builder.add_scheduled_callback(
        "first",
        CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
        || Ok(sender(bindings.take_publisher(&first)?, &drops, 0)),
    );
    builder.add_scheduled_callback(
        "second",
        CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
        || {
            Ok(CommitPanic(
                bindings.take_publisher(&second)?,
                drops.clone(),
            ))
        },
    );
    let mut simulation = SimulationState::with_config(
        builder.build().unwrap(),
        SimulationConfig {
            virtual_pool_threads: ThreadPoolConfigList::try_from([2]).unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(simulation.step(), Err(StepError::Panicked)));
    drop(simulation);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    capture.update();
    let retained = capture.input_forwardable().pop().unwrap();
    drop(capture);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(retained);
    assert_eq!(drops.load(Ordering::SeqCst), 2);
}
