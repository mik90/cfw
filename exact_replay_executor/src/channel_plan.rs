use crate::{ExactReplayStepError, OutputCapture};
use callback::{
    ChannelBindings, ChannelPlan, PublisherKey, StorageError, SubscriberKey,
    loggable::{LogSerializer, Loggable},
    message::MessageHeader,
};
use logging::{BoxedLogError, ReplaySource};
use std::collections::HashMap;

type Decoder<'a, T> =
    std::sync::Arc<dyn Fn(LogSerializer, &[u8]) -> Result<T, BoxedLogError> + Send + Sync + 'a>;
/// Bounded arena storage for forwarded-source resolution, declared in the same
/// source channel plan before allocating the graph.
pub struct SourceCachePlan<T> {
    publisher: PublisherKey<T>,
    subscriber: SubscriberKey<T>,
    capacity: usize,
}
impl<T> SourceCachePlan<T> {
    pub fn declare(plan: &mut ChannelPlan<T>, capacity: usize) -> Result<Self, StorageError> {
        let publisher = plan.publisher(1);
        plan.reserve_retained(&publisher, capacity)?;
        let subscriber = plan.subscriber(1);
        plan.restrict_subscriber_sources(&subscriber, std::slice::from_ref(&publisher))?;
        Ok(Self {
            publisher,
            subscriber,
            capacity,
        })
    }
    pub fn bind<'a>(
        self,
        bindings: &ChannelBindings<'a, T>,
    ) -> Result<SourceCache<'a, T>, callback::EndpointError>
    where
        T: Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        self.bind_decoder(
            bindings,
            std::sync::Arc::new(move |serializer, bytes| T::deserialize(&serializer, bytes)),
        )
    }
    pub fn bind_with_decoder<'a>(
        self,
        bindings: &ChannelBindings<'a, T>,
        decode: impl Fn(&[u8]) -> Result<T, BoxedLogError> + Send + Sync + 'a,
    ) -> Result<SourceCache<'a, T>, callback::EndpointError>
    where
        T: Send + Sync + 'a,
    {
        self.bind_decoder(bindings, std::sync::Arc::new(move |_, bytes| decode(bytes)))
    }
    fn bind_decoder<'a>(
        self,
        bindings: &ChannelBindings<'a, T>,
        decode: Decoder<'a, T>,
    ) -> Result<SourceCache<'a, T>, callback::EndpointError> {
        Ok(SourceCache {
            data: std::sync::Arc::new(std::sync::Mutex::new(CacheData {
                publisher: bindings.take_publisher(&self.publisher)?,
                subscriber: bindings.take_subscriber(&self.subscriber)?,
                messages: Vec::new(),
                capacity: self.capacity,
            })),
            decode,
        })
    }
}
struct CacheData<'a, T> {
    publisher: callback::Publisher<'a, T>,
    subscriber: callback::Subscriber<'a, T>,
    messages: Vec<base::arena::ArenaReaderPtr<'a, callback::message::Message<T>>>,
    capacity: usize,
}
impl<'a, T> callback::loggable::MessageLog<'a, T> for CacheData<'a, T> {
    fn lookup(
        &self,
        header: &MessageHeader,
    ) -> Option<base::arena::ArenaReaderPtr<'a, callback::message::Message<T>>> {
        self.messages.iter().find(|m| m.header == *header).cloned()
    }
}
pub struct SourceCache<'a, T> {
    data: std::sync::Arc<std::sync::Mutex<CacheData<'a, T>>>,
    decode: Decoder<'a, T>,
}
impl<'a, T> callback::loggable::MessageLog<'a, T> for SourceCache<'a, T> {
    fn lookup(
        &self,
        header: &MessageHeader,
    ) -> Option<base::arena::ArenaReaderPtr<'a, callback::message::Message<T>>> {
        callback::loggable::MessageLog::lookup(&*self.data.lock().ok()?, header)
    }
}
impl<T> Clone for SourceCache<'_, T> {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            decode: self.decode.clone(),
        }
    }
}
impl<'a, T> SourceCache<'a, T> {
    pub fn load(
        &self,
        serializer: LogSerializer,
        header: MessageHeader,
        bytes: &[u8],
    ) -> Result<(), BoxedLogError> {
        let value = (self.decode)(serializer, bytes)?;
        let mut data = self.data.lock().unwrap();
        if data.messages.iter().any(|m| m.header == header) {
            return Err("duplicate forwarded-source header".into());
        }
        if data.messages.len() >= data.capacity {
            return Err("forwarded-source cache capacity exceeded".into());
        }
        data.publisher
            .publish_with_header(header, value)
            .map_err(|e| -> BoxedLogError { format!("{e:?}").into() })?;
        data.subscriber.update();
        let message = data
            .subscriber
            .input_forwardable()
            .pop()
            .ok_or("source cache did not receive its message")?;
        data.messages.push(message);
        Ok(())
    }
}

/// Each input has its own hydration publisher, including multiple inputs of one
/// callback on the same logical channel. Declare before storage allocation.
pub struct ReplayInputPlan<T> {
    publisher: PublisherKey<T>,
}
impl<T> ReplayInputPlan<T> {
    pub fn declare(
        plan: &mut ChannelPlan<T>,
        subscriber: &SubscriberKey<T>,
    ) -> Result<Self, StorageError> {
        let publisher = plan.publisher(1);
        plan.restrict_subscriber_sources(subscriber, std::slice::from_ref(&publisher))?;
        Ok(Self { publisher })
    }
    pub fn bind<'a>(
        self,
        bindings: &ChannelBindings<'a, T>,
    ) -> Result<ReplaySource<'a>, callback::EndpointError>
    where
        T: Send + Sync + 'static,
        for<'ctx> T: Loggable<Context<'ctx> = ()>,
    {
        Ok(ReplaySource::native(
            bindings.take_publisher(&self.publisher)?,
        ))
    }
    pub fn bind_with_decoder<'a>(
        self,
        bindings: &ChannelBindings<'a, T>,
        decode: impl FnMut(&[u8]) -> Result<T, BoxedLogError> + Send + 'a,
    ) -> Result<ReplaySource<'a>, callback::EndpointError>
    where
        T: Send + Sync + 'a,
    {
        Ok(ReplaySource::with_decoder(
            bindings.take_publisher(&self.publisher)?,
            decode,
        ))
    }
}
pub(crate) type Endpoint = (callback::CallbackName, usize);
/// Isolated contextual hydration for a heterogeneous source bundle.
pub struct BundleReplayInputPlan<M, S: callback::ForwardedSources> {
    plan: ReplayInputPlan<callback::Forwarded<M, S::Bound<'static>>>,
}
impl<M: Send + Sync + 'static, S: callback::ForwardedSources> BundleReplayInputPlan<M, S> {
    pub fn declare(
        plan: &mut ChannelPlan<callback::Forwarded<M, S::Bound<'static>>>,
        subscriber: &SubscriberKey<callback::Forwarded<M, S::Bound<'static>>>,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            plan: ReplayInputPlan::declare(plan, subscriber)?,
        })
    }
    pub fn bind_with_decoder<'a>(
        self,
        bindings: &ChannelBindings<'a, callback::Forwarded<M, S::Bound<'a>>>,
        decode: impl FnMut(&[u8]) -> Result<callback::Forwarded<M, S::Bound<'a>>, BoxedLogError>
        + Send
        + 'a,
    ) -> Result<ReplaySource<'a>, callback::EndpointError> {
        ReplayInputPlan {
            publisher: callback_graph::bundle::publisher_key::<M, S>(self.plan.publisher),
        }
        .bind_with_decoder(bindings, decode)
    }
}
pub(crate) type CacheLoader<'a> =
    Box<dyn FnMut(LogSerializer, MessageHeader, &[u8]) -> Result<(), BoxedLogError> + Send + 'a>;
/// Bindings use callback names and callback endpoint ordinals, not channel indices.
#[derive(Default)]
pub struct ReplayBindings<'a> {
    pub(crate) inputs: HashMap<Endpoint, ReplaySource<'a>>,
    pub(crate) outputs: HashMap<Endpoint, OutputCapture>,
    pub(crate) caches: HashMap<callback::ChannelName, CacheLoader<'a>>,
}
impl<'a> ReplayBindings<'a> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn add_input(
        &mut self,
        callback: impl Into<callback::CallbackName>,
        ordinal: usize,
        source: ReplaySource<'a>,
    ) -> Result<(), ExactReplayStepError> {
        let key = (callback.into(), ordinal);
        if self.inputs.contains_key(&key) {
            return Err(ExactReplayStepError::Setup(format!(
                "duplicate input binding {key:?}"
            )));
        }
        self.inputs.insert(key, source);
        Ok(())
    }
    pub fn add_output(
        &mut self,
        callback: impl Into<callback::CallbackName>,
        ordinal: usize,
        capture: OutputCapture,
    ) -> Result<(), ExactReplayStepError> {
        let key = (callback.into(), ordinal);
        if self.outputs.contains_key(&key) {
            return Err(ExactReplayStepError::Setup(format!(
                "duplicate output binding {key:?}"
            )));
        }
        self.outputs.insert(key, capture);
        Ok(())
    }
    /// Optional typed source cache for contextual forwarded-message decoders.
    /// Logged values preload at construction; unlogged reproduced outputs load
    /// after their producer executes. Cache storage must be planned by the caller.
    pub fn add_cache(
        &mut self,
        channel: impl Into<callback::ChannelName>,
        load: impl FnMut(LogSerializer, MessageHeader, &[u8]) -> Result<(), BoxedLogError> + Send + 'a,
    ) -> Result<(), ExactReplayStepError> {
        let channel = channel.into();
        if self.caches.contains_key(&channel) {
            return Err(ExactReplayStepError::Setup(format!(
                "duplicate source cache '{channel}'"
            )));
        }
        self.caches.insert(channel, Box::new(load));
        Ok(())
    }
    pub fn add_source_cache<T: Send + Sync + 'a>(
        &mut self,
        channel: impl Into<callback::ChannelName>,
        cache: &SourceCache<'a, T>,
    ) -> Result<(), ExactReplayStepError> {
        let cache = cache.clone();
        self.add_cache(channel, move |serializer, header, bytes| {
            cache.load(serializer, header, bytes)
        })
    }
    pub fn set_serializer(&mut self, serializer: LogSerializer) {
        for source in self.inputs.values_mut() {
            source.set_serializer(serializer);
        }
        for capture in self.outputs.values_mut() {
            capture.set_serializer(serializer);
        }
    }
}
