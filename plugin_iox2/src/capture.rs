//! iceoryx2 serialized capture and capture registration.
use crate::plan::Iox2GraphBindingsExt;
use crate::plan::Iox2GraphPlanExt;
use callback::{
    ChannelName,
    execution_log_schema::TransportId,
    loggable::{LogSerializer, Loggable},
    message::MessageHeader,
};
use callback_graph::capture::{
    CaptureBinding, CaptureDeclaration, CaptureError, CaptureFailureKind, CaptureVisitor,
    OutputBinding, OutputSink, SerializedCapture, failure,
};
use callback_graph::{BuildError, GraphPlan};
use callback_iox2::Iox2Subscriber;
use iceoryx2::prelude::ZeroCopySend;
use std::fmt::Debug;
use std::marker::PhantomData;

pub struct IpcCapture<T: Debug + ZeroCopySend + Send + Sync + 'static> {
    pub subscriber: Iox2Subscriber<T>,
    serializer: LogSerializer,
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> IpcCapture<T> {
    pub fn new(subscriber: Iox2Subscriber<T>) -> Self {
        Self {
            subscriber,
            serializer: LogSerializer::default(),
        }
    }
}
impl<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static> SerializedCapture
    for IpcCapture<T>
{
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
        callback_iox2::IOX2_DATA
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
        (0, 0, self.subscriber.receive_errors())
    }
    fn update(&mut self) {
        self.subscriber.update();
    }
    fn clear(&mut self) {
        self.subscriber.clear();
    }
    fn finish(&mut self) {
        self.subscriber.finish_iteration();
    }
    fn set_waker(&mut self, _wake: callback::wake::WakeHandle) {}
    fn triggers_execution(&self) -> bool {
        false
    }
    fn requests_execution(&self) -> bool {
        false
    }
    fn visit_headers(&self, visit: &mut dyn FnMut(MessageHeader)) {
        self.subscriber.visit_headers(visit);
    }
    fn drain(&mut self, visit: &mut CaptureVisitor<'_>) -> Result<(), CaptureError> {
        self.subscriber.update();
        if self.subscriber.receive_errors() != 0 {
            return Err(failure(
                CaptureFailureKind::Receive,
                None,
                "IPC capture receive error",
            ));
        }
        let mut result = Ok(());
        self.subscriber.inspect_messages(|_, message| {
            if result.is_ok() {
                result = (|| {
                    let mut body = Vec::new();
                    message
                        .message
                        .serialize(&self.serializer, &mut body)
                        .map_err(|e| {
                            failure(CaptureFailureKind::Serialization, Some(message.header), e)
                        })?;
                    visit(message.header, &body)
                        .map_err(|e| failure(CaptureFailureKind::Write, Some(message.header), e))
                })();
            }
        });
        result
    }
}

fn declare_output<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static>(
    plan: &mut GraphPlan,
    endpoint: &callback_graph::endpoints::PlannedEndpoint,
) -> Result<OutputBinding, BuildError> {
    let publisher = plan
        .iox2::<T>(&endpoint.channel)?
        .publisher_key(endpoint.index);
    let channel = endpoint.channel.clone();
    Ok(OutputBinding::new(move |bindings, sink| {
        bindings
            .ipc::<T>(&channel)?
            .configure_publisher(&publisher, |publisher| {
                observe_ipc(publisher, sink);
            })?;
        Ok(())
    }))
}
fn declare<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static>(
    plan: &mut GraphPlan,
    channel: &str,
    capacity: usize,
    _trigger: bool,
) -> Result<CaptureBinding, BuildError> {
    let subscriber = plan.iox2::<T>(channel)?.subscriber(capacity);
    let channel = channel.to_owned();
    Ok(Box::new(move |bindings| {
        Ok(Box::new(IpcCapture::new(
            bindings.ipc::<T>(&channel)?.take_subscriber(&subscriber)?,
        )))
    }))
}

pub trait Iox2CapturePlanExt {
    fn register_loggable_ipc<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> Result<(), BuildError>;
}
impl Iox2CapturePlanExt for GraphPlan {
    fn register_loggable_ipc<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> Result<(), BuildError> {
        if !self.channel_exists(channel) {
            return Err(BuildError(format!("unknown channel '{channel}'")));
        }
        self.iox2::<T>(channel)?;
        self.register_capture_declaration(
            channel,
            CaptureDeclaration {
                declare: declare::<T>,
                declare_output: declare_output::<T>,
                supports_trigger: false,
            },
        )
    }
}

pub struct CaptureProbe<T>(PhantomData<fn() -> T>);
impl<T> Default for CaptureProbe<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}
pub trait MaybeCapture {
    fn register_iox2(&self, _plan: &mut GraphPlan, _channel: &str) -> Result<(), BuildError> {
        Ok(())
    }
}
impl<T> MaybeCapture for CaptureProbe<T> {}
impl<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static> CaptureProbe<T> {
    pub fn register_iox2(&self, plan: &mut GraphPlan, channel: &str) -> Result<(), BuildError> {
        plan.register_loggable_ipc::<T>(channel)
    }
}

/// Observe one IPC publisher, serializing each output into `sink`.
pub fn observe_ipc<T>(
    publisher: &mut callback_iox2::Iox2Publisher<T>,
    mut sink: Box<dyn OutputSink>,
) where
    T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static,
{
    publisher.observe(move |header: MessageHeader, payload: &T| {
        let mut body = Vec::new();
        match payload.serialize(&sink.serializer(), &mut body) {
            Ok(()) => sink.captured(header, body),
            Err(error) => sink.failed(error),
        }
    });
}
