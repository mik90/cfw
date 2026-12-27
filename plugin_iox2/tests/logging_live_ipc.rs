use callback::callback;
use callback::{
    RequiredInput, execution_log_schema::Outcome, loggable::LogSerializer, message::MessageHeader,
    time::FrameworkTime,
};
use callback_graph::{GraphBuilder, GraphPlan, ThreadPoolConfigList};
use callback_iox2::{
    EventRecord, Iox2Event, Iox2NotifyOutput, Iox2OptionalInput, Iox2Output, Iox2Runtime,
};
use iceoryx2::prelude::ZeroCopySend;
use logging::{CapturePlan, ExecutionLogOptions, ExecutionLogPlan, ReplaySource};
use plugin_iox2::*;
use std::time::Duration;

#[repr(C)]
#[derive(Debug, Default, serde::Serialize, serde::Deserialize, ZeroCopySend)]
struct Payload {
    value: u64,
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
