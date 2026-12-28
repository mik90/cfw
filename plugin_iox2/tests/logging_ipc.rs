use callback::callback;
use callback::{execution_log_schema::Outcome, time::FrameworkTime};
use callback_graph::{CallbackRegistration, CallbackSchedule, GraphPlan, ThreadPoolConfigList};
use callback_iox2::Iox2Runtime;
use logging::{ExecutionLogOptions, ExecutionLogPlan};
use plugin_iox2::*;
use std::time::Duration;

struct Counter;
#[callback]
impl Counter {
    fn run(&mut self, mut output: callback::OutputDefault<u64>) {
        *output = 1;
        output.send();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn iox2_execution_log_records_and_reports_overflow_sequence_gaps() {
    use callback::execution_log_schema::EXECUTION_LOG_CHANNEL;

    let runtime = Iox2Runtime::new().unwrap();
    {
        let mut plan = GraphPlan::default();
        CallbackRegistration::new(
            "counter",
            Counter,
            CallbackSchedule::periodic(Duration::from_nanos(10))
                .with_execution_duration(Duration::ZERO),
        )
        .register(&mut plan)
        .unwrap();
        let storage = plan.allocate().unwrap();
        let graph = storage.build().unwrap();
        let log_plan = ExecutionLogPlan::for_graph(
            &graph,
            ExecutionLogOptions::new(1).with_iox2_execution_log(runtime.clone()),
        )
        .unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let (graph, metadata, mut log_captures) = log_storage.attach(graph).unwrap();
        assert_eq!(
            metadata.descriptor().callbacks[0].mode,
            callback::execution_log_schema::ExecutionLogMode::Full
        );
        let mut simulation = simulation_executor::SimulationState::with_config(
            graph,
            simulation_executor::SimulationConfig {
                poll_external_events: false,
                ..Default::default()
            },
        )
        .unwrap();

        let mut executions = 0;
        while executions < 1 {
            executions += simulation.step().unwrap().executed.len();
        }
        let rows = log_captures[0].drain_to_vec().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(log_captures[0].channel(), EXECUTION_LOG_CHANNEL);
        let record: callback::execution_log_schema::ExecutionRecord =
            serde_json::from_slice(&rows[0].1).unwrap();
        assert_eq!(record.outcome, Outcome::Committed);
        assert_eq!(record.outputs.len(), 1);

        while executions < 3 {
            executions += simulation.step().unwrap().executed.len();
        }
        let error = log_captures[0].drain_to_vec().unwrap_err();
        let failure = error
            .downcast_ref::<callback_graph::capture::CaptureFailure>()
            .expect("capture overflow is reported as a capture failure");
        assert!(matches!(
            failure.kind,
            callback_graph::capture::CaptureFailureKind::Overflow
        ));
        assert!(failure.error.contains("missed records"));
    }

    struct FixedTime;
    impl callback::executor::TimeSource for FixedTime {
        fn now(&self) -> FrameworkTime {
            FrameworkTime::from_nanos(0)
        }
    }
    let mut plan = GraphPlan::default();
    CallbackRegistration::new(
        "live_counter",
        Counter,
        CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
    )
    .register(&mut plan)
    .unwrap();
    let storage = plan.allocate().unwrap();
    let graph = storage.build().unwrap();
    let log_plan = ExecutionLogPlan::for_graph(
        &graph,
        ExecutionLogOptions::new(2).with_iox2_execution_log(runtime),
    )
    .unwrap();
    let log_storage = log_plan.allocate().unwrap();
    let (graph, _metadata, mut log_captures) = log_storage.attach(graph).unwrap();
    let executor = live_executor::LiveExecutor::new_multi_pool_with_time(
        ThreadPoolConfigList::try_from([1]).unwrap(),
        graph,
        FixedTime,
    )
    .unwrap();
    let rows = executor
        .run_with(|stop| {
            let start = std::time::Instant::now();
            loop {
                let rows = log_captures[0].drain_to_vec().unwrap();
                if !rows.is_empty() {
                    stop.request_stop();
                    break rows;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "live callback never published an execution log record"
                );
                std::thread::yield_now();
            }
        })
        .unwrap();
    let record: callback::execution_log_schema::ExecutionRecord =
        serde_json::from_slice(&rows[0].1).unwrap();
    assert_eq!(record.outcome, Outcome::Committed);
    assert_eq!(record.outputs.len(), 1);
}
