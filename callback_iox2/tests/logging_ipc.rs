use callback::callback;
use callback::{
    RequiredInput, execution_log_schema::Outcome, loggable::LogSerializer, message::MessageHeader,
    time::FrameworkTime,
};
use callback_graph::{
    CallbackRegistration, CallbackSchedule, GraphBuilder, GraphPlan, ThreadPoolConfigList,
};
use callback_iox2::*;
use callback_iox2::{
    EventRecord, Iox2Event, Iox2NotifyOutput, Iox2OptionalInput, Iox2Output, Iox2Runtime,
};
use iceoryx2::prelude::{EventId, ZeroCopySend};
use logging::{Capture, CapturePlan, ExecutionLogOptions, ExecutionLogPlan, ReplaySource};
use std::time::Duration;

#[repr(C)]
#[derive(Debug, Default, serde::Serialize, serde::Deserialize, ZeroCopySend)]
struct Payload {
    value: u64,
}
struct Counter;
#[callback]
impl Counter {
    fn run(&mut self, mut output: callback::OutputDefault<u64>) {
        *output = 1;
        output.send();
    }
}
struct Observe;
#[callback]
impl Observe {
    fn run(
        &self,
        input: Iox2OptionalInput<u64>,
        event: Iox2Event,
        #[cfw(trigger = false)] gate: RequiredInput<u64>,
        mut output: Iox2Output<Payload>,
        notify: Iox2NotifyOutput,
    ) {
        assert_eq!(event.count(), 5);
        output.value = input.value().unwrap() + *gate;
        output.send();
        notify.send();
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
            metadata.descriptor.callbacks[0].mode,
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

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn recording_preserves_counted_events_gated_inputs_and_output_notifier_ids() {
    let runtime = Iox2Runtime::new().unwrap();
    let name = format!("recording_input_{}", std::process::id());
    let output_channel = format!("recording_output_{}", std::process::id());
    let notify_channel = format!("recording_notify_{}", std::process::id());
    let mirror = callback_iox2::event_mirror_channel(&name);
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let data_input = plan.ipc_subscriber::<u64>(&name, 1).unwrap();
    let data_injection = plan.ipc_publisher::<u64>(&name, 1).unwrap();
    let event = plan.event(&name, 4).unwrap();
    let gate_input = plan.native::<u64>("gate").unwrap().subscriber(1);
    let gate_output = plan.native::<u64>("gate").unwrap().publisher(1);
    let output = plan.ipc_publisher::<Payload>(&output_channel, 1).unwrap();
    let capture_key = plan.ipc_subscriber::<Payload>(&output_channel, 1).unwrap();
    let notifier = plan.notifier_with_id(&notify_channel, 17).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut graph = GraphBuilder::with_channel_names([
        name.as_str(),
        output_channel.as_str(),
        notify_channel.as_str(),
        mirror.as_str(),
        "gate",
    ]);
    graph.add_scheduled_callback(
        "observe",
        CallbackSchedule::input_triggered().with_execution_duration(Duration::from_nanos(2)),
        || {
            let declaration = ObserveDeclaration::from_keys(
                data_input.clone(),
                event.clone(),
                gate_input.clone(),
                output.clone(),
                notifier.clone(),
            );
            Ok(Observe.bind(
                declaration,
                bindings.ipc::<u64>(&name)?,
                bindings.events(&name)?,
                bindings.native::<u64>("gate")?,
                bindings.ipc::<Payload>(&output_channel)?,
                bindings.events(&notify_channel)?,
            )?)
        },
    );
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(2)).unwrap();
    let log_storage = log_plan.allocate().unwrap();
    let (graph, metadata, mut log_captures) = log_storage.attach(graph).unwrap();
    let mut simulation = simulation_executor::SimulationState::with_config(
        graph,
        simulation_executor::SimulationConfig {
            start_time: FrameworkTime::from_nanos(10),
            ..Default::default()
        },
    )
    .unwrap();
    let mut replay = ReplaySource::iox2(
        bindings
            .ipc::<u64>(&name)
            .unwrap()
            .take_publisher(&data_injection)
            .unwrap(),
    );
    replay.set_serializer(LogSerializer::Postcard);
    let injected = LogSerializer::Postcard.to_vec(&42_u64).unwrap();
    replay
        .inject(MessageHeader::new(FrameworkTime::from_nanos(7)), &injected)
        .unwrap();
    simulation
        .schedule_event(FrameworkTime::from_nanos(10), &name, EventId::new(9), 5)
        .unwrap();
    assert!(simulation.step().unwrap().executed.is_empty());
    assert!(
        log_captures[0].drain_to_vec().unwrap().is_empty(),
        "gated callbacks did not execute"
    );
    let mut publisher = bindings
        .native::<u64>("gate")
        .unwrap()
        .take_publisher(&gate_output)
        .unwrap();
    simulation
        .schedule_at(FrameworkTime::from_nanos(20), move |time| {
            publisher.publish(3).map_err(|e| format!("{e:?}"))?;
            publisher.flush(time);
            Ok(())
        })
        .unwrap();
    assert!(simulation.step().unwrap().executed.is_empty());
    assert_eq!(simulation.step().unwrap().executed, [0]);
    let rows = log_captures[0].drain_to_vec().unwrap();
    let records: Vec<callback::execution_log_schema::ExecutionRecord> = rows
        .iter()
        .map(|(_, body)| serde_json::from_slice(body).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.outcome, Outcome::Committed);
    assert_eq!(record.execution_time.to_nanoseconds(), 20);
    assert_eq!(
        record
            .inputs
            .iter()
            .map(|m| (m.ordinal, m.header.published_at.to_nanoseconds()))
            .collect::<Vec<_>>(),
        [(0, 7), (1, 10), (2, 20)]
    );
    assert_eq!(
        metadata.descriptor.callbacks[0].endpoints[1]
            .channel
            .as_str(),
        mirror.as_str()
    );
    assert_eq!(
        metadata.descriptor.callbacks[0].endpoints[1].transport,
        callback::TransportId::NATIVE
    );
    let mut capture = Capture::ipc(
        bindings
            .ipc::<Payload>(&output_channel)
            .unwrap()
            .take_subscriber(&capture_key)
            .unwrap(),
    );
    capture.set_serializer(LogSerializer::Postcard);
    let messages = capture.drain_to_vec().unwrap();
    assert_eq!(
        LogSerializer::Postcard
            .deserialize::<Payload>(&messages[0].1)
            .unwrap()
            .value,
        45
    );
    assert_eq!(messages[0].0.published_at.to_nanoseconds(), 20);
    assert!(simulation.step().unwrap().executed.is_empty());
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn live_readiness_records_arrivals_using_the_injected_clock() {
    struct Fixed;
    impl callback::executor::TimeSource for Fixed {
        fn now(&self) -> FrameworkTime {
            FrameworkTime::from_nanos(100)
        }
    }
    let runtime = Iox2Runtime::new().unwrap();
    let name = format!("recording_live_input_{}", std::process::id());
    let output_channel = format!("recording_live_output_{}", std::process::id());
    let notify_channel = format!("recording_live_notify_{}", std::process::id());
    let mirror = callback_iox2::event_mirror_channel(&name);
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let data_input = plan.ipc_subscriber::<u64>(&name, 1).unwrap();
    let data_publisher = plan.ipc_publisher::<u64>(&name, 1).unwrap();
    let event = plan.event(&name, 4).unwrap();
    let notifier = plan.notifier_with_id(&notify_channel, 17).unwrap();
    let external_notifier = plan.notifier_with_id(&name, 9).unwrap();
    let gate_input = plan.native::<u64>("gate").unwrap().subscriber(1);
    let gate_output = plan.native::<u64>("gate").unwrap().publisher(1);
    let output = plan.ipc_publisher::<Payload>(&output_channel, 1).unwrap();
    let mirror_capture =
        CapturePlan::declare(plan.native::<EventRecord>(mirror.as_str()).unwrap(), 4);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let mut graph = GraphBuilder::with_channel_names([
        name.as_str(),
        output_channel.as_str(),
        notify_channel.as_str(),
        mirror.as_str(),
        "gate",
    ]);
    graph.add_callback("observe", || {
        let declaration = ObserveDeclaration::from_keys(
            data_input.clone(),
            event.clone(),
            gate_input.clone(),
            output.clone(),
            notifier.clone(),
        );
        Ok(Observe.bind(
            declaration,
            bindings.ipc::<u64>(&name)?,
            bindings.events(&name)?,
            bindings.native::<u64>("gate")?,
            bindings.ipc::<Payload>(&output_channel)?,
            bindings.events(&notify_channel)?,
        )?)
    });
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(4)).unwrap();
    let log_storage = log_plan.allocate().unwrap();
    let (graph, _metadata, mut log_captures) = log_storage.attach(graph).unwrap();
    ReplaySource::iox2(
        bindings
            .ipc::<u64>(&name)
            .unwrap()
            .take_publisher(&data_publisher)
            .unwrap(),
    )
    .inject(MessageHeader::new(FrameworkTime::from_nanos(7)), b"42")
    .unwrap();
    let mut publisher = bindings
        .native::<u64>("gate")
        .unwrap()
        .take_publisher(&gate_output)
        .unwrap();
    publisher.publish(3).unwrap();
    publisher.flush(FrameworkTime::from_nanos(7));
    let mut notifier = bindings
        .events(&name)
        .unwrap()
        .take_notifier(&external_notifier)
        .unwrap();
    for _ in 0..5 {
        Iox2NotifyOutput::new(&mut notifier).send();
        notifier.flush(FrameworkTime::from_nanos(7));
    }
    let executor = live_executor::LiveExecutor::new_multi_pool_with_time(
        ThreadPoolConfigList::try_from([1]).unwrap(),
        graph,
        Fixed,
    )
    .unwrap();
    let records = executor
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
                    "callback never executed"
                );
                std::thread::yield_now();
            }
        })
        .unwrap();
    let records: Vec<callback::execution_log_schema::ExecutionRecord> = records
        .iter()
        .map(|(_, body)| serde_json::from_slice(body).unwrap())
        .collect();
    assert_eq!(records[0].outcome, Outcome::Committed);
    let mut mirror_capture = mirror_capture
        .bind(bindings.native::<EventRecord>(mirror.as_str()).unwrap())
        .unwrap();
    mirror_capture.set_serializer(LogSerializer::Postcard);
    let arrivals = mirror_capture.drain_to_vec().unwrap();
    assert_eq!(arrivals.len(), 1);
    assert_eq!(arrivals[0].0.published_at, FrameworkTime::from_nanos(100));
    let (event_id, count): (u64, u64) =
        LogSerializer::Postcard.deserialize(&arrivals[0].1).unwrap();
    assert_eq!((event_id, count), (9, 5));
}
