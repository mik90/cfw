//! Registered endpoint metadata and wiring.
use crate::{BuildError, GraphPlan};
use callback::{Direction, Transport};

#[derive(Clone)]
pub struct PlannedEndpoint {
    configured: bool,
    pub forwardable: bool,
    pub name: Option<String>,
    pub channel: callback::ChannelName,
    pub direction: Direction,
    pub transport: Transport,
    /// Rust type of the payload
    pub payload_type: &'static str,
    pub index: usize,
    pub capacity: usize,
}
impl PlannedEndpoint {
    pub fn new<T>(
        channel: &str,
        direction: Direction,
        transport: Transport,
        index: usize,
        capacity: usize,
    ) -> Self {
        Self {
            configured: false,
            forwardable: false,
            name: None,
            channel: channel.into(),
            direction,
            transport,
            payload_type: std::any::type_name::<T>(),
            index,
            capacity,
        }
    }

    pub fn is_output(&self) -> bool {
        self.direction == Direction::Published
    }
}
impl GraphPlan {
    /// Registered callback names, including callbacks without endpoints.
    pub fn callback_names(&self) -> impl Iterator<Item = &str> {
        self.callbacks_to_endpoints.keys().map(|name| name.as_str())
    }

    /// Endpoints in declaration order for a registered callback.
    pub fn callback_endpoints(&self, callback: &str) -> Result<&[PlannedEndpoint], BuildError> {
        self.callbacks_to_endpoints
            .get(callback)
            .map(|range| &self.endpoints[range.clone()])
            .ok_or_else(|| BuildError(format!("unknown callback '{callback}'")))
    }

    /// Whether this endpoint already has an exclusive external wiring attachment.
    pub fn endpoint_is_configured(
        &self,
        callback: &str,
        ordinal: usize,
        output: bool,
    ) -> Result<bool, BuildError> {
        Ok(self.endpoint(callback, ordinal, output)?.configured)
    }

    fn claim_endpoint(
        &mut self,
        callback: &str,
        ordinal: usize,
        output: bool,
    ) -> Result<(), BuildError> {
        let range = self
            .callbacks_to_endpoints
            .get(callback)
            .ok_or_else(|| BuildError(format!("unknown callback '{callback}'")))?
            .clone();
        let endpoint = self.endpoints[range]
            .iter_mut()
            .filter(|endpoint| endpoint.is_output() == output)
            .nth(ordinal)
            .ok_or_else(|| {
                BuildError(format!("unknown endpoint '{callback}' ordinal {ordinal}"))
            })?;
        if endpoint.configured {
            return Err(BuildError(format!(
                "endpoint '{callback}' ordinal {ordinal} already configured"
            )));
        }
        endpoint.configured = true;
        Ok(())
    }

    pub fn can_inject_input(&self, callback: &str, ordinal: usize) -> Result<bool, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, false)?;
        Ok(self
            .channels
            .get(&endpoint.channel)
            .is_some_and(|channel| channel.replay.is_some()))
    }

    pub fn can_observe_output(&self, callback: &str, ordinal: usize) -> Result<bool, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, true)?;
        Ok(self
            .channels
            .get(&endpoint.channel)
            .is_some_and(|channel| channel.capture.is_some()))
    }

    /// Replace one input's sources with an isolated serialized injection endpoint.
    /// Other subscribers on the channel retain their original wiring.
    pub fn inject_input(
        &mut self,
        callback: &str,
        ordinal: usize,
        capacity: usize,
    ) -> Result<super::replay::SourceBinding, BuildError> {
        if capacity == 0 || u32::try_from(capacity).is_err() {
            return Err(BuildError(
                "injection capacity must be in 1..=u32::MAX".into(),
            ));
        }
        let endpoint = self.endpoint(callback, ordinal, false)?;
        let declare = self
            .channels
            .get(&endpoint.channel)
            .and_then(|channel| channel.replay)
            .ok_or_else(|| {
                BuildError(format!(
                    "channel '{}': no context-free decoder",
                    endpoint.channel
                ))
            })?
            .inject_input;
        if endpoint.configured {
            return Err(BuildError(format!(
                "endpoint '{callback}' ordinal {ordinal} already configured"
            )));
        }
        let binding = declare(self, &endpoint, capacity)?;
        self.claim_endpoint(callback, ordinal, false)?;
        Ok(binding)
    }

    /// Attach a serialized observer to a particular publisher before binding callbacks.
    pub fn observe_output(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<super::capture::OutputBinding, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, true)?;
        let declare = self
            .channels
            .get(&endpoint.channel)
            .and_then(|channel| channel.capture)
            .ok_or_else(|| BuildError(format!("channel '{}': no serializer", endpoint.channel)))?
            .declare_output;
        if endpoint.configured {
            return Err(BuildError(format!(
                "endpoint '{callback}' ordinal {ordinal} already configured"
            )));
        }
        let binding = declare(self, &endpoint)?;
        self.claim_endpoint(callback, ordinal, true)?;
        Ok(binding)
    }

    pub fn endpoint(
        &self,
        callback: &str,
        ordinal: usize,
        output: bool,
    ) -> Result<PlannedEndpoint, BuildError> {
        self.callbacks_to_endpoints
            .get(callback)
            .and_then(|endpoints| {
                self.endpoints[endpoints.clone()]
                    .iter()
                    .filter(|endpoint| endpoint.is_output() == output)
                    .nth(ordinal)
            })
            .cloned()
            .ok_or_else(|| {
                BuildError(format!(
                    "unknown registered endpoint '{callback}' ordinal {ordinal}"
                ))
            })
    }
    /// Typed key access for explicit per-endpoint configuration alongside automatic planning.
    pub fn native_input_key<T: Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<callback::SubscriberKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, false)?;
        if endpoint.transport != Transport::Native {
            return Err(BuildError("expected native data input".into()));
        }
        Ok(self
            .native::<T>(&endpoint.channel)?
            .subscriber_key(endpoint.index))
    }
    pub fn native_output_key<T: Send + Sync + 'static>(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<callback::PublisherKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, true)?;
        if endpoint.transport != Transport::Native {
            return Err(BuildError("expected native data output".into()));
        }
        Ok(self
            .native::<T>(&endpoint.channel)?
            .publisher_key(endpoint.index))
    }
    #[cfg(feature = "iceoryx2")]
    pub fn ipc_input_key<
        T: std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    >(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<callback::iox2::Iox2SubscriberKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, false)?;
        if endpoint.transport != Transport::Iox2Data {
            return Err(BuildError("expected IPC data input".into()));
        }
        Ok(self
            .iox2::<T>(&endpoint.channel)?
            .subscriber_key(endpoint.index))
    }
    #[cfg(feature = "iceoryx2")]
    pub fn ipc_output_key<
        T: std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
    >(
        &mut self,
        callback: &str,
        ordinal: usize,
    ) -> Result<callback::iox2::Iox2PublisherKey<T>, BuildError> {
        let endpoint = self.endpoint(callback, ordinal, true)?;
        if endpoint.transport != Transport::Iox2Data {
            return Err(BuildError("expected IPC data output".into()));
        }
        Ok(self
            .iox2::<T>(&endpoint.channel)?
            .publisher_key(endpoint.index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::OutputSink;
    use callback::{
        SubscriberPolicy,
        loggable::{DeserializeError, Loggable, SerializeError},
        message::MessageHeader,
        time::FrameworkTime,
    };
    use std::sync::{Arc, Mutex};

    type Captured = Arc<Mutex<Vec<(MessageHeader, Vec<u8>)>>>;

    #[derive(Clone, Default)]
    struct TestSink(Captured);
    impl OutputSink for TestSink {
        fn captured(&mut self, header: MessageHeader, payload: Vec<u8>) {
            self.0.lock().unwrap().push((header, payload));
        }
        fn failed(&mut self, error: SerializeError) {
            panic!("output capture failed: {error}");
        }
    }

    struct Value(u8);
    impl Loggable for Value {
        type Context<'a> = ();
        fn serialize(&self, writer: &mut dyn std::io::Write) -> Result<(), SerializeError> {
            writer.write_all(&[self.0])?;
            Ok(())
        }
        fn deserialize_with_ctx<'a>(bytes: &[u8], _: ()) -> Result<Self, DeserializeError>
        where
            Self: 'a,
        {
            Ok(Self(*bytes.first().ok_or("empty value")?))
        }
    }

    #[test]
    fn input_injection_is_endpoint_local_and_can_only_be_attached_once() {
        let mut plan = GraphPlan::default();
        let publisher = plan.native::<Value>("data").unwrap().publisher(1);
        let first = plan
            .subscriber::<Value>("data", 2, SubscriberPolicy::default())
            .unwrap();
        let second = plan
            .subscriber::<Value>("data", 2, SubscriberPolicy::default())
            .unwrap();
        plan.callbacks_to_endpoints.insert("reader".into(), 0..2);
        plan.register_replay_native::<Value>("data").unwrap();
        assert!(plan.inject_input("reader", 0, 0).is_err());
        assert!(!plan.endpoint_is_configured("reader", 0, false).unwrap());
        let source = plan.inject_input("reader", 0, 2).unwrap();
        let publisher_count = plan.topology().channels[0].publishers.len();
        assert!(plan.inject_input("reader", 0, 2).is_err());
        assert_eq!(
            plan.topology().channels[0].publishers.len(),
            publisher_count
        );

        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let mut source = source(&bindings).unwrap();
        let channel = bindings.native::<Value>("data").unwrap();
        let mut publisher = channel.take_publisher(&publisher).unwrap();
        let first = channel.take_subscriber(&first).unwrap();
        let second = channel.take_subscriber(&second).unwrap();
        let now = FrameworkTime::from_nanos(1);
        publisher.publish(Value(3)).unwrap();
        publisher.flush(now);
        source.inject(MessageHeader::new(now), &[7]).unwrap();
        first.update();
        second.update();
        let received: Vec<_> = first
            .input_forwardable()
            .drain()
            .map(|message| message.message.0)
            .collect();
        assert_eq!(received, [7]);
        let received: Vec<_> = second
            .input_forwardable()
            .drain()
            .map(|message| message.message.0)
            .collect();
        assert_eq!(received, [3, 7]);
    }

    #[test]
    fn output_observation_is_publisher_local_and_preserves_delivery() {
        let mut plan = GraphPlan::default();
        let first = plan.publisher::<Value>("data", 1).unwrap();
        let second = plan.publisher::<Value>("data", 1).unwrap();
        plan.callbacks_to_endpoints.insert("writer".into(), 0..2);
        let input = plan.native::<Value>("data").unwrap().subscriber(2);
        plan.register_loggable_native::<Value>("data").unwrap();
        let capture = plan.observe_output("writer", 0).unwrap();
        assert!(plan.observe_output("writer", 0).is_err());
        let storage = plan.allocate().unwrap();
        let bindings = storage.bind().unwrap();
        let captured = TestSink::default();
        capture
            .attach(&bindings, Box::new(captured.clone()))
            .unwrap();
        let channel = bindings.native::<Value>("data").unwrap();
        let mut first = channel.take_publisher(&first).unwrap();
        let mut second = channel.take_publisher(&second).unwrap();
        let input = channel.take_subscriber(&input).unwrap();
        let now = FrameworkTime::from_nanos(1);
        first.publish(Value(3)).unwrap();
        first.flush(now);
        second.publish(Value(7)).unwrap();
        second.flush(now);
        let captured = captured.0.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].1, [3]);
        input.update();
        let received: Vec<_> = input
            .input_forwardable()
            .drain()
            .map(|message| message.message.0)
            .collect();
        assert_eq!(received, [3, 7]);
    }
}
