#![cfg(feature = "iceoryx2")]
use callback::iox2::{
    EventRecord, Iox2Event, Iox2NotifyOutput, Iox2OptionalInput, Iox2Output, Iox2Runtime,
    Iox2SpanInput,
};
use callback::time::FrameworkTime;
use callback_graph::{GraphBuilder, GraphPlan};
use callback_macros::callback;
use exact_replay_executor::{ExactReplayExecutor, OutputCapture, ReplayBindings, ReplayLog};
use iceoryx2::prelude::ZeroCopySend;
use logging::{
    Capture, CapturePlan, ExecutionLogOptions, ExecutionLogPlan, LogSession, ReplaySource,
};
use std::{
    io::Write,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
struct Bytes(Arc<Mutex<Vec<u8>>>);
impl Write for Bytes {
    fn write(&mut self, value: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(value);
        Ok(value.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn at(n: i64) -> FrameworkTime {
    FrameworkTime::from_nanos(n)
}
#[repr(C)]
#[derive(Debug, Default, serde::Serialize, serde::Deserialize, ZeroCopySend)]
struct Value {
    value: u64,
}
struct Observe;
#[callback]
impl Observe {
    fn run(
        &self,
        first: Iox2OptionalInput<u64>,
        second: Iox2OptionalInput<u64>,
        event: Iox2Event,
        mut output: Iox2Output<Value>,
        notify: Iox2NotifyOutput,
    ) {
        assert_eq!(
            event.records().collect::<Vec<_>>(),
            [(iceoryx2::prelude::EventId::new(9), 5)]
        );
        output.value = first.value().unwrap() + second.value().unwrap() + event.count();
        output.send();
        notify.send();
    }
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn ipc_inputs_are_endpoint_local_events_are_restored_once_and_outputs_stay_local() {
    let bytes = Bytes::default();
    let runtime = Iox2Runtime::new().unwrap();
    let input_name = format!("exact_input_{}", std::process::id());
    let output_name = format!("exact_output_{}", std::process::id());
    let notify_name = format!("exact_notify_{}", std::process::id());
    let mirror = callback::iox2::event_mirror_channel(&input_name);
    {
        let mut plan = GraphPlan::with_iox2_runtime(runtime.clone());
        let first = plan.ipc_subscriber::<u64>(&input_name, 1).unwrap();
        let second = plan.ipc_subscriber::<u64>(&input_name, 1).unwrap();
        let first_source = plan
            .iox2::<u64>(&input_name)
            .unwrap()
            .publisher_with_notification(1, callback::iox2::Iox2Notification::Silent);
        let second_source = plan
            .iox2::<u64>(&input_name)
            .unwrap()
            .publisher_with_notification(1, callback::iox2::Iox2Notification::Silent);
        let event = plan.event(&input_name, 4).unwrap();
        let event_injection = plan.native::<EventRecord>(&mirror).unwrap().publisher(1);
        let output = plan.ipc_publisher::<Value>(&output_name, 1).unwrap();
        let notify = plan.notifier_with_id(&notify_name, 17).unwrap();
        let capture_input = plan.ipc_subscriber::<u64>(&input_name, 2).unwrap();
        let capture_output = plan.ipc_subscriber::<Value>(&output_name, 1).unwrap();
        let capture_mirror = CapturePlan::declare(plan.native::<EventRecord>(&mirror).unwrap(), 4);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let first_source = Arc::new(Mutex::new(
            bindings
                .ipc::<u64>(&input_name)
                .unwrap()
                .take_publisher(&first_source)
                .unwrap(),
        ));
        let second_source = Arc::new(Mutex::new(
            bindings
                .ipc::<u64>(&input_name)
                .unwrap()
                .take_publisher(&second_source)
                .unwrap(),
        ));
        let event_source = Arc::new(Mutex::new(
            bindings
                .native::<EventRecord>(&mirror)
                .unwrap()
                .take_publisher(&event_injection)
                .unwrap(),
        ));
        let mut graph = GraphBuilder::with_channel_names([
            input_name.as_str(),
            output_name.as_str(),
            notify_name.as_str(),
            mirror.as_str(),
        ]);
        graph.add_scheduled_callback(
            "observe",
            callback_graph::CallbackSchedule::on_start()
                .with_execution_duration(std::time::Duration::ZERO),
            || {
                let declaration = ObserveDeclaration::from_keys(
                    first.clone(),
                    second.clone(),
                    event.clone(),
                    output.clone(),
                    notify.clone(),
                );
                Ok(Observe.bind(
                    declaration,
                    bindings.ipc::<u64>(&input_name)?,
                    bindings.ipc::<u64>(&input_name)?,
                    bindings.events(&input_name)?,
                    bindings.ipc::<Value>(&output_name)?,
                    bindings.events(&notify_name)?,
                )?)
            },
        );
        let graph = graph
            .build()
            .unwrap()
            .with_sources(bindings.take_event_sources().unwrap());
        let log_plan = ExecutionLogPlan::for_graph(&graph, ExecutionLogOptions::new(4)).unwrap();
        let log_storage = log_plan.allocate().unwrap();
        let (graph, metadata, log_captures) = log_storage.attach(graph).unwrap();
        let mut simulation = testing::UnitTestExecutor::new_with_graph(
            graph,
            testing::UnitTestExecutorConfig {
                start_time: at(1),
                ..Default::default()
            },
        );
        simulation
            .schedule_at(at(1), move |time| {
                let mut publisher = first_source.lock().map_err(|e| e.to_string())?;
                publisher.loan(7).map_err(|e| format!("{e:?}"))?.send();
                publisher.flush(time);
                Ok(())
            })
            .unwrap();
        simulation
            .schedule_at(at(1), move |time| {
                let mut publisher = second_source.lock().map_err(|e| e.to_string())?;
                publisher.loan(11).map_err(|e| format!("{e:?}"))?.send();
                publisher.flush(time);
                Ok(())
            })
            .unwrap();
        simulation
            .schedule_at(at(1), move |time| {
                let mut publisher = event_source.lock().map_err(|e| e.to_string())?;
                publisher
                    .publish(EventRecord {
                        event_id: iceoryx2::prelude::EventId::new(9),
                        count: 5,
                    })
                    .map_err(|e| format!("{e:?}"))?;
                publisher.flush(time);
                Ok(())
            })
            .unwrap();
        simulation.run_until_idle(8).unwrap();
        let mut captures = vec![
            Capture::ipc(
                bindings
                    .ipc::<u64>(&input_name)
                    .unwrap()
                    .take_subscriber(&capture_input)
                    .unwrap(),
            ),
            Capture::ipc(
                bindings
                    .ipc::<Value>(&output_name)
                    .unwrap()
                    .take_subscriber(&capture_output)
                    .unwrap(),
            ),
            capture_mirror
                .bind(bindings.native::<EventRecord>(&mirror).unwrap())
                .unwrap(),
        ];
        captures.extend(log_captures);
        let log = LogSession::new(
            logging::log_file_json::JsonLogFileWriter::new(bytes.clone()),
            captures,
        )
        .with_execution_log(metadata)
        .unwrap();
        log.finish().unwrap();
    }
    let log = ReplayLog::from_reader(
        &logging::log_file_json::JsonLogFileReader::from_reader(bytes.0.lock().unwrap().as_slice())
            .unwrap(),
    )
    .unwrap();
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let first = plan.ipc_subscriber::<u64>(&input_name, 1).unwrap();
    let second = plan.ipc_subscriber::<u64>(&input_name, 1).unwrap();
    let event = plan.event(&input_name, 4).unwrap();
    let output = plan.ipc_publisher::<Value>(&output_name, 1).unwrap();
    let notify = plan.notifier_with_id(&notify_name, 17).unwrap();
    let replay_event = plan.native::<EventRecord>(&mirror).unwrap().publisher(1);
    let probe_key = plan.ipc_subscriber::<Value>(&output_name, 1).unwrap();
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    bindings
        .set_ipc_output_delivery(
            &output_name,
            0,
            false,
            callback::iox2::OutputDelivery::Local,
        )
        .unwrap();
    bindings
        .set_ipc_output_delivery(&notify_name, 0, true, callback::iox2::OutputDelivery::Local)
        .unwrap();
    let mut endpoints = ReplayBindings::new();
    endpoints
        .add_input(
            "observe",
            0,
            ReplaySource::iox2_input(
                bindings
                    .ipc::<u64>(&input_name)
                    .unwrap()
                    .replay_input(&first)
                    .unwrap(),
            ),
        )
        .unwrap();
    endpoints
        .add_input(
            "observe",
            1,
            ReplaySource::iox2_input(
                bindings
                    .ipc::<u64>(&input_name)
                    .unwrap()
                    .replay_input(&second)
                    .unwrap(),
            ),
        )
        .unwrap();
    endpoints
        .add_input(
            "observe",
            2,
            ReplaySource::native(
                bindings
                    .native::<EventRecord>(&mirror)
                    .unwrap()
                    .take_publisher(&replay_event)
                    .unwrap(),
            ),
        )
        .unwrap();
    endpoints
        .add_output(
            "observe",
            0,
            bindings
                .ipc::<Value>(&output_name)
                .unwrap()
                .configure_publisher(&output, |p| OutputCapture::ipc(p, 2))
                .unwrap(),
        )
        .unwrap();
    let probe = bindings
        .ipc::<Value>(&output_name)
        .unwrap()
        .take_subscriber(&probe_key)
        .unwrap();
    let mut graph = GraphBuilder::with_channel_names([
        input_name.as_str(),
        output_name.as_str(),
        notify_name.as_str(),
        mirror.as_str(),
    ]);
    graph.add_callback("observe", || {
        let declaration = ObserveDeclaration::from_keys(
            first.clone(),
            second.clone(),
            event.clone(),
            output.clone(),
            notify.clone(),
        );
        Ok(Observe.bind(
            declaration,
            bindings.ipc::<u64>(&input_name)?,
            bindings.ipc::<u64>(&input_name)?,
            bindings.events(&input_name)?,
            bindings.ipc::<Value>(&output_name)?,
            bindings.events(&notify_name)?,
        )?)
    });
    assert!(
        ExactReplayExecutor::new(graph.build().unwrap(), log, endpoints)
            .unwrap()
            .run()
            .unwrap()
            .is_exact()
    );
    probe.update();
    assert!(
        Iox2SpanInput::new(&probe).is_empty(),
        "exact replay must not emit live IPC data"
    );
}
