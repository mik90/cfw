//! iceoryx2 serialized capture and capture registration.
use crate::{
    BuildError, GraphPlan,
    capture::{
        CaptureBinding, CaptureDeclaration, CaptureError, CaptureFailureKind, CaptureProbe,
        CaptureVisitor, OutputBinding, SerializedCapture, failure,
    },
};
use callback::{iox2::Iox2Subscriber, loggable::Loggable};
use iceoryx2::prelude::ZeroCopySend;
use std::fmt::Debug;

pub struct IpcCapture<T: Debug + ZeroCopySend + Send + Sync + 'static>(pub Iox2Subscriber<T>);
impl<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static> SerializedCapture
    for IpcCapture<T>
{
    fn channel(&self) -> &str {
        self.0.channel_name()
    }
    fn loss_counts(&self) -> (usize, usize, usize) {
        (0, 0, self.0.receive_errors())
    }
    fn drain(&mut self, visit: &mut CaptureVisitor<'_>) -> Result<(), CaptureError> {
        self.0.update();
        if self.0.receive_errors() != 0 {
            return Err(failure(
                CaptureFailureKind::Receive,
                None,
                "IPC capture receive error",
            ));
        }
        let mut result = Ok(());
        self.0.inspect_messages(|_, message| {
            if result.is_ok() {
                result = (|| {
                    let mut body = Vec::new();
                    message.message.serialize(&mut body).map_err(|e| {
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
    endpoint: &super::super::endpoints::PlannedEndpoint,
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
) -> Result<CaptureBinding, BuildError> {
    let subscriber = plan.iox2::<T>(channel)?.subscriber(capacity);
    let channel = channel.to_owned();
    Ok(Box::new(move |bindings| {
        Ok(Box::new(IpcCapture(
            bindings.ipc::<T>(&channel)?.take_subscriber(&subscriber)?,
        )))
    }))
}
impl GraphPlan {
    pub fn register_loggable_ipc<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static>(
        &mut self,
        channel: &str,
    ) -> Result<(), BuildError> {
        if !self.channels.contains_key(channel) {
            return Err(BuildError(format!("unknown channel '{channel}'")));
        }
        self.iox2::<T>(channel)?;
        self.channels
            .get_mut(channel)
            .unwrap()
            .capture
            .get_or_insert(CaptureDeclaration {
                declare: declare::<T>,
                declare_output: declare_output::<T>,
            });
        Ok(())
    }
}
impl<T: Loggable + Debug + ZeroCopySend + Send + Sync + 'static> CaptureProbe<T> {
    pub fn register_iox2(&self, plan: &mut GraphPlan, channel: &str) -> Result<(), BuildError> {
        plan.register_loggable_ipc::<T>(channel)
    }
}

/// Observe one IPC publisher, serializing each output into `sink`.
pub fn observe_ipc<T>(
    publisher: &mut callback::iox2::Iox2Publisher<T>,
    mut sink: Box<dyn crate::capture::OutputSink>,
) where
    T: Loggable + std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
{
    publisher.observe(move |message| {
        crate::capture::output::forward(sink.as_mut(), message);
    });
}
