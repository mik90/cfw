use callback::callback;
use callback::{message::MessageHeader, time::FrameworkTime};
use callback_graph::{CallbackSchedule, GraphBuilder, ThreadPoolConfigList};
use callback_iox2::*;
use logging::{OwnedLogEntry, ReplaySourcePlan, SortedLogStreamReader};
use simulation_executor::{LogSimulation, LogSimulationOptions, SimulationConfig};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

fn at(n: i64) -> FrameworkTime {
    FrameworkTime::from_nanos(n)
}
fn entry(n: i64, channel: &str, body: &[u8]) -> OwnedLogEntry {
    OwnedLogEntry {
        header: MessageHeader::new(at(n)),
        channel_name: channel.into(),
        serialized_body: body.into(),
    }
}
fn event_reader(channel: &str, ordinal: usize) -> SortedLogStreamReader {
    use callback::execution_log_schema::*;
    let mirror = callback_iox2::event_mirror_channel(channel);
    let descriptor = ExecutionDescriptor {
        callbacks: vec![CallbackDescriptor {
            mode: ExecutionLogMode::Full,
            name: "absent".into(),
            endpoints: vec![EndpointDescriptor {
                ordinal,
                channel: mirror.clone(),
                direction: Direction::Received,
                transport: callback::execution_log_schema::TransportId::NATIVE,
                kind: callback::execution_log_schema::TransportKind::Message,
                payload_type: std::any::type_name::<callback_iox2::EventRecord>().into(),
                publisher_index: None,
            }],
            skip_replay: false,
        }],
        logged_channels: vec![mirror.clone()],
    };
    let event = callback_iox2::EventRecord {
        event_id: callback_iox2::EventId::new(10),
        count: 1,
    };
    let bytes = serde_json::to_vec(&(10_u64, 1_u64)).unwrap();
    let _ = event;
    SortedLogStreamReader::from_entries(
        vec![entry(10, mirror.as_str(), &bytes)],
        descriptor_artifacts(&descriptor),
    )
    .unwrap()
}
fn descriptor_artifacts(
    descriptor: &callback::execution_log_schema::ExecutionDescriptor,
) -> HashMap<String, Vec<u8>> {
    let mut tables = logging::InternTables::default();
    for callback in &descriptor.callbacks {
        tables.callbacks.intern(&callback.name);
        for endpoint in &callback.endpoints {
            tables.channels.intern(&endpoint.channel);
        }
    }
    HashMap::from([
        (
            callback::execution_log_schema::EXECUTION_LOG_DESCRIPTOR_ARTIFACT.into(),
            serde_json::to_vec(descriptor).unwrap(),
        ),
        (
            logging::INTERN_TABLES_ARTIFACT.into(),
            serde_json::to_vec(&tables).unwrap(),
        ),
    ])
}
#[test]
fn events_validate_descriptors_targets_and_channel_filters() {
    let empty = || GraphBuilder::new().build().unwrap();
    // Without a replay source the feed refuses to construct.
    assert!(
        LogSimulation::new(empty(), event_reader("events", 9), [])
            .err()
            .unwrap()
            .to_string()
            .contains("no replay source")
    );
    let mirror = callback_iox2::event_mirror_channel("events");
    let mut denied = LogSimulation::with_options(
        empty(),
        event_reader("events", 0),
        [],
        LogSimulationOptions {
            denylist: HashSet::from([mirror]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(denied.input_exhausted());
    assert!(denied.step().unwrap().idle);
}

mod ipc {
    use super::*;
    use callback::{Context, RequiredInput, execution_log_schema::*};
    use callback_graph::GraphPlan;
    use callback_iox2::{EventRecord, Iox2Event, Iox2OptionalInput, Iox2Runtime};
    use std::sync::{Arc, Mutex};
    type Trace = Arc<Mutex<Vec<(&'static str, FrameworkTime, u64, u64)>>>;
    struct Observe {
        name: &'static str,
        trace: Trace,
    }
    #[callback]
    impl Observe {
        fn run(
            &self,
            event: Iox2Event,
            #[cfw(trigger = false)] gate: RequiredInput<u64>,
            data: Iox2OptionalInput<u64>,
            context: &Context,
        ) {
            assert_eq!(data.value(), Some(&42));
            self.trace
                .lock()
                .unwrap()
                .push((self.name, context.now(), event.count(), *gate));
        }
    }
    #[test]
    #[cfg_attr(miri, ignore = "requires OS shared memory and IPC")]
    fn mirrored_events_survive_gating_and_broadcast_to_every_subscriber() {
        let runtime = Iox2Runtime::new().unwrap();
        let name = format!("log_sim_recipients_{}", std::process::id());
        let mirror = callback_iox2::event_mirror_channel(&name);
        let mut plan = GraphPlan::with_iox2_runtime(runtime);
        let event_a = plan.event(&name, 4).unwrap();
        let event_b = plan.event(&name, 4).unwrap();
        let gate_a = plan.native::<u64>("gate").unwrap().subscriber(1);
        let gate_b = plan.native::<u64>("gate").unwrap().subscriber(1);
        let data_a = plan.ipc_subscriber::<u64>(&name, 1).unwrap();
        let data_b = plan.ipc_subscriber::<u64>(&name, 1).unwrap();
        let data_source = plan.ipc_publisher::<u64>(&name, 1).unwrap();
        let event_injection = plan.native::<EventRecord>(&mirror).unwrap().publisher(1);
        let source = ReplaySourcePlan::declare(plan.native::<u64>("gate").unwrap(), 1);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let trace: Trace = Default::default();
        let mut graph = GraphBuilder::with_channel_names([name.as_str(), mirror.as_str(), "gate"]);
        // Current graph indices differ from the log: resolve by callback name.
        for (callback, event, gate, data) in [
            ("b", event_b, gate_b, data_b),
            ("a", event_a, gate_a, data_a),
        ] {
            let name = name.clone();
            let trace = trace.clone();
            let bindings = &bindings;
            graph.add_scheduled_callback(
                callback,
                CallbackSchedule::input_triggered()
                    .with_execution_duration(Duration::from_nanos(2)),
                move || {
                    let declaration = ObserveDeclaration::from_keys(event, gate, data);
                    Ok(Observe {
                        name: callback,
                        trace: trace.clone(),
                    }
                    .bind(
                        declaration,
                        bindings.events(&name)?,
                        bindings.native::<u64>("gate")?,
                        bindings.ipc::<u64>(&name)?,
                    )?)
                },
            );
        }
        let mut graph = graph.build().unwrap();
        bindings.build_plugin_runtimes(&mut graph).unwrap();
        let descriptor = ExecutionDescriptor {
            callbacks: ["a", "b"]
                .into_iter()
                .map(|callback| CallbackDescriptor {
                    mode: ExecutionLogMode::Full,
                    name: callback.into(),
                    endpoints: vec![
                        EndpointDescriptor {
                            ordinal: 0,
                            channel: mirror.clone(),
                            direction: Direction::Received,
                            transport: callback::execution_log_schema::TransportId::NATIVE,
                            kind: callback::execution_log_schema::TransportKind::Message,
                            payload_type: std::any::type_name::<EventRecord>().into(),
                            publisher_index: None,
                        },
                        EndpointDescriptor {
                            ordinal: 1,
                            channel: "gate".into(),
                            direction: Direction::Received,
                            transport: callback::execution_log_schema::TransportId::NATIVE,
                            kind: callback::execution_log_schema::TransportKind::Message,
                            payload_type: "u64".into(),
                            publisher_index: None,
                        },
                        EndpointDescriptor {
                            ordinal: 2,
                            channel: name.clone().into(),
                            direction: Direction::Received,
                            transport: callback_iox2::IOX2_DATA,
                            kind: callback::execution_log_schema::TransportKind::Message,
                            payload_type: "u64".into(),
                            publisher_index: None,
                        },
                    ],
                    skip_replay: false,
                })
                .collect(),
            logged_channels: vec!["gate".into(), name.clone().into(), mirror.clone()],
        };
        let event_bytes = serde_json::to_vec(&(0_u64, 3_u64)).unwrap();
        let rows = vec![
            entry(10, &name, b"42"),
            entry(10, &mirror, &event_bytes),
            entry(15, "gate", b"7"),
        ];
        let log =
            SortedLogStreamReader::from_entries(rows, descriptor_artifacts(&descriptor)).unwrap();
        let mut simulation = LogSimulation::with_options(
            graph,
            log,
            [
                source
                    .bind(bindings.native::<u64>("gate").unwrap())
                    .unwrap(),
                logging::ReplaySource::iox2(
                    bindings
                        .ipc::<u64>(&name)
                        .unwrap()
                        .take_publisher(&data_source)
                        .unwrap(),
                ),
                logging::ReplaySource::native(
                    bindings
                        .native::<EventRecord>(&mirror)
                        .unwrap()
                        .take_publisher(&event_injection)
                        .unwrap(),
                ),
            ],
            LogSimulationOptions {
                simulation: Some(SimulationConfig {
                    start_time: at(10),
                    virtual_pool_threads: ThreadPoolConfigList::try_from([2]).unwrap(),
                    node_executor_thread_count: std::num::NonZeroUsize::new(2).unwrap(),
                    poll_external_events: false,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(simulation.step().unwrap().executed.is_empty());
        assert_eq!(simulation.current_time(), at(15));
        assert!(trace.lock().unwrap().is_empty());
        simulation.run_until_idle(5).unwrap();
        let mut actual = trace.lock().unwrap().clone();
        actual.sort_by_key(|value| value.0);
        assert_eq!(actual, [("a", at(15), 3, 7), ("b", at(15), 3, 7)]);
    }
}
