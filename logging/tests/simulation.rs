use callback::callback;
use callback::{
    OutputDefault, OutputSpan, execution_log_schema::EXECUTION_LOG_CHANNEL, message::MessageHeader,
};
use callback_graph::{
    CallbackRegistration, CallbackSchedule, GraphPlan, PoolIndex, ThreadPoolConfigList,
};
use logging::{
    CaptureOptions, ExecutionLogOptions, ExecutionLogPlan, GraphCapturePlan, LogFileWriter,
    LoggingScope,
};
use simulation_executor::{SimulationConfig, SimulationState};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
struct Writer(Arc<Mutex<Vec<String>>>);
impl LogFileWriter for Writer {
    fn store_message(
        &mut self,
        channel: &str,
        _: &MessageHeader,
        _: &[u8],
    ) -> Result<(), logging::BoxedLogError> {
        self.0.lock().unwrap().push(channel.into());
        Ok(())
    }
    fn write_artifact(&mut self, _: &str, _: &[u8]) -> Result<(), logging::BoxedLogError> {
        Ok(())
    }
}

struct Emit;
#[callback]
impl Emit {
    fn run(&self, #[cfw(channel = "data")] mut output: OutputDefault<u64>) {
        *output = 7;
        output.send();
    }
}

struct Burst;
#[callback]
impl Burst {
    fn run(&self, #[cfw(capacity = 2)] output: OutputSpan<u64>) {
        output.take_entry(1).unwrap().send();
        output.take_entry(2).unwrap().send();
    }
}

fn simulation_config() -> SimulationConfig {
    SimulationConfig {
        virtual_pool_threads: ThreadPoolConfigList::try_from([1, 1]).unwrap(),
        poll_external_events: false,
        ..Default::default()
    }
}

#[test]
fn input_triggered_logger_drains_data_and_flushes_passive_loopback_without_retriggering() {
    let mut plan = GraphPlan::default();
    CallbackRegistration::new(
        "source",
        Emit,
        CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
    )
    .register(&mut plan)
    .unwrap();
    let captures = GraphCapturePlan::declare(&mut plan, &CaptureOptions::simulation()).unwrap();
    let storage = plan.allocate().unwrap();
    let (graph, bindings) = storage.bind_and_build().unwrap();
    let captures = captures.bind(&bindings).unwrap();

    let writer = Writer::default();
    let logger = LoggingScope::new(writer.clone(), captures, 1).in_pool(PoolIndex::new(1));
    let status = logger.status();
    let callback_names = logger.callback_names();
    let execution_log_options = ExecutionLogOptions::for_simulation(&graph, &callback_names);
    assert_eq!(
        execution_log_options.execution_log_capacity,
        (graph.metadata().callback_names.len() + callback_names.len()) * 2
    );
    let execution_log = ExecutionLogPlan::for_graph_with_planned_callbacks(
        &graph,
        execution_log_options,
        &callback_names,
    )
    .unwrap();
    let log_storage = execution_log.allocate().unwrap();
    let bound = log_storage.bind().unwrap();
    let logger = logger.with_execution_log_bound(bound).unwrap();
    let graph = logger.attach_simulation(graph).unwrap();
    {
        let mut simulation = SimulationState::with_config(graph, simulation_config()).unwrap();
        assert_eq!(simulation.step().unwrap().executed, [0]);
        assert_eq!(simulation.step().unwrap().executed, [1]);
        let idle = simulation.step().unwrap();
        assert!(idle.idle);
        assert!(idle.executed.is_empty());
    }
    assert!(status.errors().is_empty());
    let messages = writer.0.lock().unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|channel| channel.as_str() == "data")
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|channel| channel.as_str() == EXECUTION_LOG_CHANNEL)
            .count(),
        2
    );
}

#[test]
fn simulation_capture_capacity_sums_all_publishers_and_doubles_loopbacks() {
    let build = |options: CaptureOptions| -> (usize, bool) {
        let mut plan = GraphPlan::default();
        for name in ["a", "b"] {
            let mut registration = CallbackRegistration::new(
                name,
                Burst,
                CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
            );
            registration.output_channel("output", "shared");
            registration.register(&mut plan).unwrap();
        }
        let captures = GraphCapturePlan::declare(&mut plan, &options).unwrap();
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let capture = captures.bind(&bindings).unwrap().remove(0);
        (capture.capacity(), capture.triggers_execution())
    };

    assert_eq!(build(CaptureOptions::simulation()), (4, true));
    assert_eq!(
        build(CaptureOptions::simulation().loopback("shared")),
        (8, false)
    );
}

#[test]
fn multi_producer_step_is_logged_without_overflow_in_one_flush() {
    let mut plan = GraphPlan::default();
    for name in ["a", "b"] {
        let mut registration = CallbackRegistration::new(
            name,
            Burst,
            CallbackSchedule::on_start().with_execution_duration(Duration::ZERO),
        );
        registration.output_channel("output", "shared");
        registration.register(&mut plan).unwrap();
    }
    let captures = GraphCapturePlan::declare(&mut plan, &CaptureOptions::simulation()).unwrap();
    let storage = plan.allocate().unwrap();
    let (graph, bindings) = storage.bind_and_build().unwrap();
    let captures = captures.bind(&bindings).unwrap();
    let writer = Writer::default();
    let logger = LoggingScope::new(writer.clone(), captures, 1).in_pool(PoolIndex::new(1));
    let status = logger.status();
    let graph = logger.attach_simulation(graph).unwrap();
    {
        let config = SimulationConfig {
            virtual_pool_threads: ThreadPoolConfigList::try_from([2, 1]).unwrap(),
            poll_external_events: false,
            ..Default::default()
        };
        let mut simulation = SimulationState::with_config(graph, config).unwrap();
        assert_eq!(simulation.step().unwrap().executed, [0, 1]);
        assert_eq!(simulation.step().unwrap().executed, [2]);
        assert!(simulation.step().unwrap().idle);
    }
    assert!(status.errors().is_empty());
    assert_eq!(
        writer
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|channel| channel.as_str() == "shared")
            .count(),
        4
    );
}
