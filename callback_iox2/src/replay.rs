//! iceoryx2 replay source declaration and input injection.
use crate::channel::Iox2Notification;
use crate::plan::{Iox2GraphBindingsExt, Iox2GraphPlanExt};
use crate::publisher::Iox2Publisher;
use crate::subscriber::Iox2ReplayInput;
use callback::loggable::Loggable;
use callback_graph::endpoints::PlannedEndpoint;
use callback_graph::replay::{ReplaySource, SourceBinding, SourceDeclaration};
use callback_graph::{BuildError, GraphPlan};
use iceoryx2::prelude::ZeroCopySend;
use std::fmt::Debug;
use std::marker::PhantomData;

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
        let publisher = bindings.ipc::<T>(&channel)?.take_publisher(&publisher)?;
        Ok(i_iox2_source(publisher))
    }))
}

fn declare_input<T>(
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
        let input = bindings.ipc::<T>(&channel)?.replay_input(&subscriber)?;
        Ok(i_iox2_input_source(input))
    }))
}

fn i_iox2_source<'a, T>(publisher: Iox2Publisher<T>) -> ReplaySource<'a>
where
    T: Debug + ZeroCopySend + Send + Sync + 'static,
    for<'ctx> T: Loggable<Context<'ctx> = ()>,
{
    let channel = publisher.channel_name().clone();
    let payload_type = std::any::type_name::<T>();
    ReplaySource::from_injection_with_serializer(
        channel,
        payload_type,
        move |serializer, header, bytes| {
            publisher
                .publish_with_header(header, T::deserialize(&serializer, bytes)?)
                .map_err(|e| format!("iox2 replay publication failed: {e:?}").into())
        },
    )
}

fn i_iox2_input_source<'a, T>(mut input: Iox2ReplayInput<T>) -> ReplaySource<'a>
where
    T: Send + 'static,
    for<'ctx> T: Loggable<Context<'ctx> = ()>,
{
    let channel = input.channel_name().clone();
    let payload_type = std::any::type_name::<T>();
    ReplaySource::from_injection_with_serializer(
        channel,
        payload_type,
        move |serializer, header, bytes| {
            input
                .inject(header, T::deserialize(&serializer, bytes)?)
                .map_err(|e| format!("iox2 replay input failed: {e:?}").into())
        },
    )
}

pub trait Iox2ReplayPlanExt {
    fn register_replay_iox2<T>(&mut self, channel: &str) -> Result<(), BuildError>
    where
        T: Debug + ZeroCopySend + Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>;
}
impl Iox2ReplayPlanExt for GraphPlan {
    fn register_replay_iox2<T>(&mut self, channel: &str) -> Result<(), BuildError>
    where
        T: Debug + ZeroCopySend + Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        if !self.channel_exists(channel) {
            return Err(BuildError(format!("unknown channel '{channel}'")));
        }
        self.iox2::<T>(channel)?;
        self.register_replay_declaration(
            channel,
            SourceDeclaration {
                declare: declare::<T>,
                inject_input: declare_input::<T>,
            },
        )
    }
}

pub trait Iox2ReplaySourceExt {
    fn iox2<T>(publisher: Iox2Publisher<T>) -> Self
    where
        T: Debug + ZeroCopySend + Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>;
    fn iox2_input<T>(input: Iox2ReplayInput<T>) -> Self
    where
        T: Send + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>;
}
impl Iox2ReplaySourceExt for ReplaySource<'_> {
    fn iox2<T>(publisher: Iox2Publisher<T>) -> Self
    where
        T: Debug + ZeroCopySend + Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        i_iox2_source(publisher)
    }
    fn iox2_input<T>(input: Iox2ReplayInput<T>) -> Self
    where
        T: Send + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        i_iox2_input_source(input)
    }
}

pub struct DecodeProbe<T>(PhantomData<fn() -> T>);
impl<T> Default for DecodeProbe<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}
pub trait MaybeDecode {
    fn register_iox2(&self, _plan: &mut GraphPlan, _channel: &str) -> Result<(), BuildError> {
        Ok(())
    }
}
impl<T> MaybeDecode for DecodeProbe<T> {}
impl<T> DecodeProbe<T>
where
    T: Debug + ZeroCopySend + Send + Sync + 'static,
    for<'ctx> T: Loggable<Context<'ctx> = ()>,
{
    pub fn register_iox2(&self, plan: &mut GraphPlan, channel: &str) -> Result<(), BuildError> {
        plan.register_replay_iox2::<T>(channel)
    }
}
