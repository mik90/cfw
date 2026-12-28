#![cfg(feature = "serde")]
use callback::{ChannelPlan, loggable::LogSerializer, message::MessageHeader, time::FrameworkTime};
use callback_graph::GraphBuilder;
use logging::{CapturePlan, LogFileWriter, LoggingScope};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Payload {
    number: u64,
    raw: Vec<u8>,
}

fn temp_path(name: &str, extension: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "cfw_{name}_{}_{}.{extension}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn session_open_writes_and_replays_postcard_file_by_extension() {
    let path = temp_path("postcard_session", "postcard");
    let payload = Payload {
        number: 42,
        raw: b"line\nwith\0bytes".to_vec(),
    };
    {
        let mut plan = ChannelPlan::<Payload>::new("data");
        let publisher = plan.publisher(1);
        let capture_plan = CapturePlan::declare_triggering(&mut plan, 2);
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind();
        let mut publisher = bindings.take_publisher(&publisher).unwrap();
        let capture = capture_plan.bind(&bindings).unwrap();
        let logger = LoggingScope::open(&path, vec![capture], 1).unwrap();
        publisher.publish(payload.clone()).unwrap();
        publisher.flush(FrameworkTime::from_nanos(7));
        let graph = logger
            .attach_simulation(GraphBuilder::new().build().unwrap())
            .unwrap();
        let mut simulation = simulation_executor::SimulationState::new(graph).unwrap();
        simulation.step().unwrap();
    }
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"CFWPOST\x01"));

    let reader = logging::create_log_reader(&path).unwrap();
    assert_eq!(reader.serializer(), LogSerializer::Postcard);
    assert_eq!(reader.len(), 1);
    let entry = reader.entry(0).unwrap();
    assert_eq!(entry.channel_name, "data");
    assert_eq!(
        reader
            .serializer()
            .deserialize::<Payload>(entry.serialized_body)
            .unwrap(),
        payload
    );
    let tables = reader.intern_tables().unwrap();
    assert!(tables.channels.lookup_by_value("data").is_some());

    let mut sorted = logging::SortedLogStreamReader::from_path(&path, 1).unwrap();
    assert_eq!(sorted.serializer(), LogSerializer::Postcard);
    assert_eq!(sorted.len(), 1);
    assert_eq!(
        sorted
            .serializer()
            .deserialize::<Payload>(&sorted.next_entry().unwrap().unwrap().serialized_body)
            .unwrap(),
        payload
    );
    assert!(
        sorted
            .intern_tables()
            .unwrap()
            .channels
            .lookup_by_value("data")
            .is_some()
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn session_postcard_capture_uses_configured_serializer() {
    #[derive(Clone, Default)]
    struct Writer(Arc<Mutex<Vec<Vec<u8>>>>);
    impl LogFileWriter for Writer {
        fn store_message(
            &mut self,
            _: &str,
            _: &MessageHeader,
            body: &[u8],
        ) -> Result<(), logging::BoxedLogError> {
            self.0.lock().unwrap().push(body.to_vec());
            Ok(())
        }
        fn write_artifact(&mut self, _: &str, _: &[u8]) -> Result<(), logging::BoxedLogError> {
            Ok(())
        }
    }

    let mut plan = ChannelPlan::<Payload>::new("data");
    let publisher = plan.publisher(1);
    let capture_plan = CapturePlan::declare_triggering(&mut plan, 2);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let mut publisher = bindings.take_publisher(&publisher).unwrap();
    let capture = capture_plan.bind(&bindings).unwrap();
    let writer = Writer::default();
    let logging = LoggingScope::new(writer.clone(), vec![capture], 1)
        .with_serializer(LogSerializer::Postcard);
    let payload = Payload {
        number: 9,
        raw: vec![0, b'\n', 255],
    };
    publisher.publish(payload.clone()).unwrap();
    publisher.flush(FrameworkTime::from_nanos(1));
    let graph = logging
        .attach_simulation(GraphBuilder::new().build().unwrap())
        .unwrap();
    let mut simulation = simulation_executor::SimulationState::new(graph).unwrap();
    simulation.step().unwrap();
    drop(simulation);
    let messages = writer.0.lock().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        LogSerializer::Postcard
            .deserialize::<Payload>(&messages[0])
            .unwrap(),
        payload
    );
}

#[test]
fn replay_feed_decodes_postcard_payloads_with_reader_serializer() {
    use logging::{OwnedLogEntry, ReplayFeed, ReplaySourcePlan, SortedLogStreamReader};

    let body = LogSerializer::Postcard
        .to_vec(&Payload {
            number: 7,
            raw: b"x\ny".to_vec(),
        })
        .unwrap();
    let mut plan = ChannelPlan::<Payload>::new("input");
    let source = ReplaySourcePlan::declare(&mut plan, 1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let source = source.bind(&bindings).unwrap();
    let header = MessageHeader::new(FrameworkTime::from_nanos(5));
    let reader = SortedLogStreamReader::from_entries_with_serializer(
        vec![OwnedLogEntry {
            header,
            channel_name: "input".into(),
            serialized_body: body.clone(),
        }],
        HashMap::new(),
        LogSerializer::Postcard,
    )
    .unwrap();
    let mut feed = ReplayFeed::new(reader, [source], std::collections::HashSet::new()).unwrap();
    feed.inject_due(FrameworkTime::from_nanos(5)).unwrap();
    assert!(feed.exhausted());
}
