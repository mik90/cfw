//! iceoryx2 replay source declaration and input injection.
use crate::{
    BuildError, GraphPlan,
    endpoints::PlannedEndpoint,
    replay::{DecodeProbe, ReplaySource, SourceBinding, SourceDeclaration},
};
use callback::{iox2::Iox2Notification, loggable::Loggable};
use iceoryx2::prelude::ZeroCopySend;
use std::fmt::Debug;

fn declare<T>(
    plan: &mut GraphPlan,
    channel: &str,
    capacity: usize,
) -> Result<SourceBinding, BuildError>
where
    T: Debug + ZeroCopySend + Send + Sync + 'static,
    for<'ctx> T: Loggable<Context<'ctx> = ()>,
{
    let publisher = plan
        .iox2::<T>(channel)?
        .publisher_with_notification(capacity, Iox2Notification::Silent);
    let channel = channel.to_owned();
    Ok(Box::new(move |bindings| {
        Ok(ReplaySource::iox2(
            bindings.ipc::<T>(&channel)?.take_publisher(&publisher)?,
        ))
    }))
}
fn inject_input<T>(
    plan: &mut GraphPlan,
    endpoint: &PlannedEndpoint,
    _capacity: usize,
) -> Result<SourceBinding, BuildError>
where
    T: Debug + ZeroCopySend + Send + Sync + 'static,
    for<'ctx> T: Loggable<Context<'ctx> = ()>,
{
    let subscriber = plan
        .iox2::<T>(&endpoint.channel)?
        .subscriber_key(endpoint.index);
    let channel = endpoint.channel.clone();
    Ok(Box::new(move |bindings| {
        Ok(ReplaySource::iox2_input(
            bindings.ipc::<T>(&channel)?.replay_input(&subscriber)?,
        ))
    }))
}
impl GraphPlan {
    pub fn register_replay_iox2<T>(&mut self, channel: &str) -> Result<(), BuildError>
    where
        T: Debug + ZeroCopySend + Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        if !self.channels.contains_key(channel) {
            return Err(BuildError(format!("unknown channel '{channel}'")));
        }
        self.iox2::<T>(channel)?;
        self.channels
            .get_mut(channel)
            .unwrap()
            .replay
            .get_or_insert(SourceDeclaration {
                declare: declare::<T>,
                inject_input: inject_input::<T>,
            });
        Ok(())
    }
}
impl<T: Debug + ZeroCopySend + Send + Sync + 'static> DecodeProbe<T>
where
    for<'ctx> T: Loggable<Context<'ctx> = ()>,
{
    pub fn register_iox2(&self, plan: &mut GraphPlan, channel: &str) -> Result<(), BuildError> {
        plan.register_replay_iox2::<T>(channel)
    }
}

impl<'a> ReplaySource<'a> {
    /// Publish silently; replay drivers inject counted events separately.
    pub fn iox2<T>(publisher: callback::iox2::Iox2Publisher<T>) -> Self
    where
        T: std::fmt::Debug + iceoryx2::prelude::ZeroCopySend + Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        Self {
            channel: publisher.channel_name().into(),
            payload_type: std::any::type_name::<T>(),
            inject: Box::new(move |header, bytes| {
                publisher
                    .publish_with_header(header, T::deserialize(bytes)?)
                    .map_err(|e| format!("iox2 replay publication failed: {e:?}").into())
            }),
        }
    }

    pub fn iox2_input<T>(mut input: callback::iox2::Iox2ReplayInput<T>) -> Self
    where
        T: Send + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        Self {
            channel: input.channel_name().into(),
            payload_type: std::any::type_name::<T>(),
            inject: Box::new(move |header, bytes| {
                input
                    .inject(header, T::deserialize(bytes)?)
                    .map_err(|e| format!("iox2 replay input failed: {e:?}").into())
            }),
        }
    }
}
