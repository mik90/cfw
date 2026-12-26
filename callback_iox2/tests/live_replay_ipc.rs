use callback::callback;
use callback::{
    Output, RequiredInput, execution_log_schema::*, message::MessageHeader, time::FrameworkTime,
};
use callback_graph::{GraphBuilder, GraphPlan};
use callback_iox2::*;
use callback_iox2::{
    EventRecord, Iox2ChannelConfig, Iox2Event, Iox2Notification, Iox2OptionalInput, Iox2Output,
    Iox2Runtime,
};
use live_replay_executor::{LiveReplayConfig, LiveReplayExecutor};
use logging::{CapturePlan, OwnedLogEntry, ReplaySource, ReplaySourcePlan, SortedLogStreamReader};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

struct Producer;
#[callback]
impl Producer {
    fn run(&self, #[cfw(trigger = true)] input: RequiredInput<u64>, mut output: Iox2Output<u64>) {
        std::thread::sleep(Duration::from_millis(5));
        *output = *input * 2;
        output.send();
    }
}
type Trace = Arc<Mutex<Vec<(&'static str, u64)>>>;
struct Receive {
    name: &'static str,
    trace: Trace,
}
#[callback]
impl Receive {
    fn run(&self, event: Iox2Event, input: Iox2OptionalInput<u64>, output: Output<u64>) {
        self.trace.lock().unwrap().push((self.name, event.count()));
        output.write(input.value().unwrap() + event.count()).send();
    }
}
fn row(time: i64, channel: &str, bytes: &[u8]) -> OwnedLogEntry {
    OwnedLogEntry {
        header: MessageHeader::new(FrameworkTime::from_nanos(time)),
        channel_name: channel.into(),
        serialized_body: bytes.into(),
    }
}
fn event_bytes(id: u64, count: u64) -> Vec<u8> {
    serde_json::to_vec(&(id, count)).unwrap()
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn eof_drain_waits_for_computed_ipc_notifications_and_downstream_callbacks() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = format!("live_replay_middle_{}", std::process::id());
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    let (input_key, source) = {
        let input = plan.native::<u64>("input").unwrap();
        let key = input.subscriber_with_policy(
            1,
            callback::SubscriberPolicy {
                trigger: true,
                keep_across_runs: true,
            },
        );
        (key, ReplaySourcePlan::declare(input, 1))
    };
    let (middle_subscriber, middle_publisher) = {
        let middle = plan.iox2::<u64>(&channel).unwrap();
        (middle.subscriber(1), middle.publisher(1))
    };
    let event = plan.event(&channel, 1).unwrap();
    let (output_key, capture) = {
        let output = plan.native::<u64>("output").unwrap();
        let key = output.publisher(1);
        (key, CapturePlan::declare(output, 1))
    };
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let trace: Trace = Default::default();
    let mut graph = GraphBuilder::with_channel_names(["input", "output", channel.as_str()]);
    graph.add_callback("producer", || {
        let declaration =
            ProducerDeclaration::from_keys(input_key.clone(), middle_publisher.clone());
        Ok(Producer.bind(
            declaration,
            bindings.native::<u64>("input")?,
            bindings.ipc::<u64>(&channel)?,
        )?)
    });
    graph.add_callback("receive", || {
        let declaration = ReceiveDeclaration::from_keys(
            event.clone(),
            middle_subscriber.clone(),
            output_key.clone(),
        );
        Ok(Receive {
            name: "receive",
            trace: trace.clone(),
        }
        .bind(
            declaration,
            bindings.events(&channel)?,
            bindings.ipc::<u64>(&channel)?,
            bindings.native::<u64>("output")?,
        )?)
    });
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let reader =
        SortedLogStreamReader::from_entries(vec![row(0, "input", b"21")], HashMap::new()).unwrap();
    let completion = LiveReplayExecutor::new(
        graph,
        reader,
        [source
            .bind(bindings.native::<u64>("input").unwrap())
            .unwrap()],
        LiveReplayConfig::default(),
    )
    .unwrap()
    .run()
    .unwrap();
    assert!(completion.drained);
    assert_eq!(*trace.lock().unwrap(), [("receive", 1)]);
    assert_eq!(
        capture
            .bind(bindings.native::<u64>("output").unwrap())
            .unwrap()
            .drain_to_vec()
            .unwrap()[0]
            .1,
        b"43"
    );
}

#[test]
#[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
fn recorded_events_broadcast_on_the_mirror_channel() {
    let runtime = Iox2Runtime::new().unwrap();
    let channel = format!("live_replay_injection_{}", std::process::id());
    let mirror = callback_iox2::event_mirror_channel(&channel);
    let mut plan = GraphPlan::with_iox2_runtime(runtime);
    plan.set_ipc_service_limits(
        &channel,
        Iox2ChannelConfig {
            max_notifiers: 1,
            ..Default::default()
        },
    );
    let (data_a, data_b) = {
        let data = plan.iox2::<u64>(&channel).unwrap();
        (data.subscriber(1), data.subscriber(1))
    };
    let data_publisher = plan
        .iox2::<u64>(&channel)
        .unwrap()
        .publisher_with_notification(1, Iox2Notification::Silent);
    let event_a = plan.event(&channel, 4).unwrap();
    let event_b = plan.event(&channel, 4).unwrap();
    let (output_a, output_b) = {
        let output = plan.native::<u64>("output").unwrap();
        (output.publisher(1), output.publisher(1))
    };
    let event_source = {
        let mirror_plan = plan.native::<EventRecord>(mirror.as_str()).unwrap();
        ReplaySourcePlan::declare(mirror_plan, 1)
    };
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind().unwrap();
    let trace: Trace = Default::default();
    let mut graph = GraphBuilder::with_channel_names(["output", channel.as_str(), mirror.as_str()]);
    graph.add_callback("a", || {
        let declaration =
            ReceiveDeclaration::from_keys(event_a.clone(), data_a.clone(), output_a.clone());
        Ok(Receive {
            name: "a",
            trace: trace.clone(),
        }
        .bind(
            declaration,
            bindings.events(&channel)?,
            bindings.ipc::<u64>(&channel)?,
            bindings.native::<u64>("output")?,
        )?)
    });
    graph.add_callback("b", || {
        let declaration =
            ReceiveDeclaration::from_keys(event_b.clone(), data_b.clone(), output_b.clone());
        Ok(Receive {
            name: "b",
            trace: trace.clone(),
        }
        .bind(
            declaration,
            bindings.events(&channel)?,
            bindings.ipc::<u64>(&channel)?,
            bindings.native::<u64>("output")?,
        )?)
    });
    let mut graph = graph.build().unwrap();
    bindings.build_plugin_runtimes(&mut graph).unwrap();
    let descriptor = ExecutionDescriptor {
        callbacks: ["a", "b"]
            .into_iter()
            .map(|name| CallbackDescriptor {
                mode: callback::execution_log_schema::ExecutionLogMode::Full,
                name: name.into(),
                endpoints: vec![
                    EndpointDescriptor {
                        ordinal: 0,
                        channel: channel.clone().into(),
                        direction: Direction::Received,
                        transport: callback_iox2::IOX2_DATA,
                        kind: callback::execution_log_schema::TransportKind::Message,
                        payload_type: "u64".into(),
                        publisher_index: None,
                    },
                    EndpointDescriptor {
                        ordinal: 1,
                        channel: mirror.clone(),
                        direction: Direction::Received,
                        transport: callback::TransportId::NATIVE,
                        kind: callback::execution_log_schema::TransportKind::Message,
                        payload_type: std::any::type_name::<EventRecord>().into(),
                        publisher_index: None,
                    },
                ],
                skip_replay: false,
            })
            .collect(),
        logged_channels: vec![channel.clone().into(), mirror.clone()],
    };
    let rows = vec![
        row(0, &channel, b"42"),
        row(0, &mirror, &event_bytes(0, 3)),
        row(0, &mirror, &event_bytes(0, 5)),
    ];
    let reader = SortedLogStreamReader::from_entries(
        rows,
        HashMap::from([
            (
                EXECUTION_LOG_DESCRIPTOR_ARTIFACT.into(),
                serde_json::to_vec(&descriptor).unwrap(),
            ),
            (
                logging::INTERN_TABLES_ARTIFACT.into(),
                serde_json::to_vec(&serde_json::json!({
                    "channels": [channel, mirror], "callbacks": ["a", "b"]
                }))
                .unwrap(),
            ),
        ]),
    )
    .unwrap();
    let completion = LiveReplayExecutor::new(
        graph,
        reader,
        [
            ReplaySource::iox2(
                bindings
                    .ipc::<u64>(&channel)
                    .unwrap()
                    .take_publisher(&data_publisher)
                    .unwrap(),
            ),
            event_source
                .bind(bindings.native::<EventRecord>(mirror.as_str()).unwrap())
                .unwrap(),
        ],
        LiveReplayConfig::default(),
    )
    .unwrap()
    .run()
    .unwrap();
    assert!(completion.drained);
    // Invocations may split the two recorded records; both subscribers see all
    // of them regardless.
    let mut totals = std::collections::BTreeMap::new();
    for (name, count) in trace.lock().unwrap().iter() {
        *totals.entry(*name).or_default() += count;
    }
    assert_eq!(
        totals,
        std::collections::BTreeMap::from([("a", 8), ("b", 8)])
    );
}
