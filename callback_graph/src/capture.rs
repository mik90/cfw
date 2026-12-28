//! Lifetime-preserving serialization capabilities for planned captures.
pub mod output;

use crate::{BuildError, GraphBindings, GraphPlan};
use callback::{
    ChannelName, Subscriber, SubscriberPolicy,
    execution_log_schema::TransportId,
    loggable::{LogSerializer, Loggable},
    message::MessageHeader,
};
use std::{collections::HashSet, marker::PhantomData};

pub use output::{OutputBinding, OutputSink};

pub type CaptureError = Box<dyn std::error::Error + Send + Sync>;
pub type CaptureVisitor<'a> = dyn FnMut(MessageHeader, &[u8]) -> Result<(), CaptureError> + 'a;

#[derive(Debug, Clone, Copy)]
pub enum CaptureFailureKind {
    Overflow,
    Serialization,
    Write,
    Receive,
}
#[derive(Debug)]
pub struct CaptureFailure {
    pub kind: CaptureFailureKind,
    pub header: Option<MessageHeader>,
    pub error: String,
}
impl std::fmt::Display for CaptureFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}
impl std::error::Error for CaptureFailure {}
pub fn failure(
    kind: CaptureFailureKind,
    header: Option<MessageHeader>,
    error: impl ToString,
) -> CaptureError {
    Box::new(CaptureFailure {
        kind,
        header,
        error: error.to_string(),
    })
}

/// An already-bound serialized subscriber; payloads never pass through Any.
pub trait SerializedCapture: Send {
    fn channel_name(&self) -> &ChannelName;
    fn channel(&self) -> &str;
    fn payload_type(&self) -> &'static str;
    fn transport(&self) -> TransportId;
    fn capacity(&self) -> usize;
    fn reader_len(&self) -> usize;
    fn pending_len(&self) -> usize;
    fn drain(&mut self, visit: &mut CaptureVisitor<'_>) -> Result<(), CaptureError>;
    fn set_serializer(&mut self, _serializer: LogSerializer) {}
    /// Cumulative writer drops, reader drops and transport receive errors.
    fn loss_counts(&self) -> (usize, usize, usize);
}

pub struct NativeCapture<'a, T> {
    subscriber: Subscriber<'a, T>,
    scratch: Vec<u8>,
    serializer: LogSerializer,
}
impl<'a, T> NativeCapture<'a, T> {
    pub fn new(subscriber: Subscriber<'a, T>) -> Self {
        Self {
            subscriber,
            scratch: Vec::new(),
            serializer: LogSerializer::default(),
        }
    }
}
impl<T: Loggable + Send + Sync> SerializedCapture for NativeCapture<'_, T> {
    fn channel_name(&self) -> &ChannelName {
        self.subscriber.channel_name()
    }
    fn channel(&self) -> &str {
        self.subscriber.channel_name().as_str()
    }
    fn payload_type(&self) -> &'static str {
        core::any::type_name::<T>()
    }
    fn transport(&self) -> TransportId {
        TransportId::NATIVE
    }
    fn capacity(&self) -> usize {
        self.subscriber.capacity()
    }
    fn reader_len(&self) -> usize {
        self.subscriber.reader_len()
    }
    fn pending_len(&self) -> usize {
        self.subscriber.pending_len()
    }
    fn set_serializer(&mut self, serializer: LogSerializer) {
        self.serializer = serializer;
    }
    fn loss_counts(&self) -> (usize, usize, usize) {
        (
            self.subscriber.writer_drops(),
            self.subscriber.reader_drops(),
            0,
        )
    }
    fn drain(&mut self, visit: &mut CaptureVisitor<'_>) -> Result<(), CaptureError> {
        self.subscriber.update();
        let messages: Vec<_> = self.subscriber.input_forwardable().drain().collect();
        let (writer, reader, _) = self.loss_counts();
        if writer != 0 || reader != 0 {
            return Err(failure(
                CaptureFailureKind::Overflow,
                None,
                format!(
                    "capture '{}' overflowed (writer {writer}, reader {reader})",
                    self.channel()
                ),
            ));
        }
        for message in messages {
            self.scratch.clear();
            message
                .message
                .serialize(&self.serializer, &mut self.scratch)
                .map_err(|e| failure(CaptureFailureKind::Serialization, Some(message.header), e))?;
            visit(message.header, &self.scratch)
                .map_err(|e| failure(CaptureFailureKind::Write, Some(message.header), e))?;
        }
        Ok(())
    }
}

pub type CaptureBinding = Box<
    dyn for<'a> FnOnce(&GraphBindings<'a>) -> Result<Box<dyn SerializedCapture + 'a>, BuildError>,
>;

#[derive(Clone, Copy)]
pub struct CaptureDeclaration {
    pub declare_output:
        fn(&mut GraphPlan, &super::endpoints::PlannedEndpoint) -> Result<OutputBinding, BuildError>,
    pub declare: fn(&mut GraphPlan, &str, usize) -> Result<CaptureBinding, BuildError>,
}

fn native_output<T: Loggable + Send + Sync + 'static>(
    plan: &mut GraphPlan,
    endpoint: &super::endpoints::PlannedEndpoint,
) -> Result<OutputBinding, BuildError> {
    let publisher = plan
        .native::<T>(&endpoint.channel)?
        .publisher_key(endpoint.index);
    let channel = endpoint.channel.clone();
    Ok(OutputBinding::new(move |bindings, sink| {
        bindings
            .native::<T>(&channel)?
            .configure_publisher(&publisher, |publisher| {
                output::observe_native(publisher, sink);
            })?;
        Ok(())
    }))
}
fn native<T: Loggable + Send + Sync + 'static>(
    plan: &mut GraphPlan,
    channel: &str,
    capacity: usize,
) -> Result<CaptureBinding, BuildError> {
    let subscriber = plan.native::<T>(channel)?.subscriber_with_policy(
        capacity,
        SubscriberPolicy {
            trigger: false,
            keep_across_runs: true,
        },
    );
    let channel = channel.to_owned();
    Ok(Box::new(move |bindings| {
        Ok(Box::new(NativeCapture::new(
            bindings
                .native::<T>(&channel)?
                .take_subscriber(&subscriber)?,
        )))
    }))
}

/// All subscribers are declared before storage allocation and bound afterwards.
pub struct CapturePlan {
    bindings: Vec<CaptureBinding>,
    channels: Vec<callback::ChannelName>,
}
impl CapturePlan {
    pub fn channels(&self) -> &[callback::ChannelName] {
        &self.channels
    }
    pub fn bind<'a>(
        self,
        bindings: &GraphBindings<'a>,
    ) -> Result<Vec<Box<dyn SerializedCapture + 'a>>, BuildError> {
        self.bindings
            .into_iter()
            .map(|bind| bind(bindings))
            .collect()
    }
}
impl GraphPlan {
    /// Register a custom codec or a manually declared native loggable channel.
    pub fn register_loggable_native<T: Loggable + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> Result<(), BuildError> {
        if !self.channels.contains_key(channel) {
            return Err(BuildError(format!("unknown channel '{channel}'")));
        }
        self.native::<T>(channel)?;
        self.register_capture_declaration(
            channel,
            CaptureDeclaration {
                declare: native::<T>,
                declare_output: native_output::<T>,
            },
        )
    }
    pub fn loggable_channels(&self) -> impl Iterator<Item = &str> {
        self.channels
            .iter()
            .filter(|(_, channel)| channel.capture.is_some())
            .map(|(name, _)| name.as_str())
    }
    /// Call after registering callbacks, before allocating their storage.
    /// Exclusions refer to resolved channel names; unmatched exclusions are harmless.
    pub fn declare_captures(
        &mut self,
        capacity: usize,
        excluded: &HashSet<callback::ChannelName>,
    ) -> Result<CapturePlan, BuildError> {
        if capacity == 0 {
            return Err(BuildError("capture capacity must be nonzero".into()));
        }
        let channels: Vec<_> = self
            .loggable_channels()
            .filter(|name| !excluded.contains(*name))
            .map(callback::ChannelName::new)
            .collect();
        let bindings = channels
            .iter()
            .map(|channel| {
                let declare = self
                    .channels
                    .get(channel.as_str())
                    .unwrap()
                    .capture
                    .unwrap()
                    .declare;
                declare(self, channel, capacity)
            })
            .collect::<Result<_, _>>()?;
        Ok(CapturePlan { bindings, channels })
    }
}

/// Stable inherent/trait method resolution probes concrete macro payload types.
pub struct CaptureProbe<T>(PhantomData<fn() -> T>);
impl<T> Default for CaptureProbe<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}
pub trait MaybeCapture {
    fn register_native(&self, _plan: &mut GraphPlan, _channel: &str) -> Result<(), BuildError> {
        Ok(())
    }
}
impl<T> MaybeCapture for CaptureProbe<T> {}
impl<T: Loggable + Send + Sync + 'static> CaptureProbe<T> {
    pub fn register_native(&self, plan: &mut GraphPlan, channel: &str) -> Result<(), BuildError> {
        plan.register_loggable_native::<T>(channel)
    }
}
