use callback::{ChannelPlan, loggable::Loggable, message::MessageHeader, time::FrameworkTime};
use logging::{CapturePlan, ReplaySourcePlan};

struct Wire(u64);
impl Loggable for Wire {
    type Context<'a> = ();
    fn serialize(
        &self,
        _serializer: &callback::loggable::LogSerializer,
        writer: &mut dyn std::io::Write,
    ) -> Result<(), callback::loggable::SerializeError> {
        writer.write_all(&self.0.to_le_bytes())?;
        Ok(())
    }
    fn deserialize_with_ctx<'a>(
        _serializer: &callback::loggable::LogSerializer,
        bytes: &[u8],
        _: (),
    ) -> Result<Self, callback::loggable::DeserializeError>
    where
        Self: 'a,
    {
        Ok(Self(u64::from_le_bytes(
            bytes.try_into().map_err(|_| "expected eight bytes")?,
        )))
    }
}
#[test]
fn custom_codec_and_nonclone_payload_work_without_serde() {
    let mut plan = ChannelPlan::<Wire>::new("wire");
    let replay = ReplaySourcePlan::declare(&mut plan, 1);
    let capture = CapturePlan::declare(&mut plan, 1);
    let storage = plan.allocate().unwrap();
    let bindings = storage.bind();
    let mut replay = replay.bind(&bindings).unwrap();
    let mut capture = capture.bind(&bindings).unwrap();
    let header = MessageHeader {
        published_at: FrameworkTime::from_nanos(123),
        publisher_index: 7,
        batch_index: 3,
    };
    assert!(replay.inject(header, &[1]).is_err());
    replay.inject(header, &42_u64.to_le_bytes()).unwrap();
    let messages = capture.drain_to_vec().unwrap();
    assert_eq!(messages[0].0, header);
    assert_eq!(
        Wire::deserialize(&callback::loggable::LogSerializer::Json, &messages[0].1)
            .unwrap()
            .0,
        42
    );
}

#[cfg(feature = "serde")]
#[test]
fn forwarded_decode_retains_source_arena_without_cloning_payload_or_owning_log() {
    use callback::{
        Forwarded,
        loggable::{MessageLog, ReplayMessageLog},
    };
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Source(String);
    let mut plan = ChannelPlan::new("source");
    let publisher = plan.publisher(1);
    let tap = plan.subscriber(1);
    let source_storage = plan.allocate().unwrap();
    let source_bindings = source_storage.bind();
    let mut publisher = source_bindings.take_publisher(&publisher).unwrap();
    let tap = source_bindings.take_subscriber(&tap).unwrap();
    publisher.publish(Source("not Clone".into())).unwrap();
    publisher.flush(FrameworkTime::from_nanos(5));
    tap.update();
    let source = tap.input_forwardable().pop().unwrap();
    let forward = Forwarded::new(true, source.clone());
    let mut encoded = Vec::new();
    forward
        .serialize(&callback::loggable::LogSerializer::Json, &mut encoded)
        .unwrap();
    assert!(
        !String::from_utf8(encoded.clone())
            .unwrap()
            .contains("not Clone")
    );

    let mut plan = ChannelPlan::new("forward");
    let replay = ReplaySourcePlan::declare(&mut plan, 1);
    let capture = CapturePlan::declare(&mut plan, 1);
    let retained_key = plan.subscriber(1);
    let destination_storage = plan.allocate().unwrap();
    let bindings = destination_storage.bind();
    let retained = bindings.take_subscriber(&retained_key).unwrap();
    {
        let log = ReplayMessageLog::new(vec![source.clone()]);
        let mut replay = replay
            .bind_with_decoder(&bindings, move |bytes| {
                Forwarded::<
                        bool,
                        callback::ArenaReaderPtr<'_, callback::message::Message<Source>>,
                    >::deserialize_with_ctx(&callback::loggable::LogSerializer::Json, bytes, &log)
            })
            .unwrap();
        replay
            .inject(MessageHeader::new(FrameworkTime::from_nanos(10)), &encoded)
            .unwrap();
    }
    assert_eq!(
        capture.bind(&bindings).unwrap().drain_to_vec().unwrap()[0].1,
        encoded
    );
    retained.update();
    let message = retained.input_forwardable().pop().unwrap();
    assert_eq!(message.message.forwarded_messages.message.0, "not Clone");
    assert!(message.message.message);
    let ambiguous = ReplayMessageLog::new(vec![source.clone(), source.clone()]);
    assert!(ambiguous.lookup(&source.header).is_none());
}
