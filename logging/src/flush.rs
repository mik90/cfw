//! Explicit flush-event triggers for scheduled logging.
use callback::{
    ChannelBindings, ChannelName, ChannelPlan, Subscriber, SubscriberKey, SubscriberPolicy,
};

/// Declare one native flush-event subscriber per logger shard before allocation.
/// Pulses may coalesce; one invocation drains every pending captured message.
pub struct FlushEventPlan {
    keys: Vec<SubscriberKey<()>>,
}
impl FlushEventPlan {
    pub fn declare(plan: &mut ChannelPlan<()>, shards: usize) -> Self {
        Self {
            keys: (0..shards)
                .map(|_| {
                    plan.subscriber_with_policy(
                        1,
                        SubscriberPolicy {
                            trigger: true,
                            keep_across_runs: false,
                        },
                    )
                })
                .collect(),
        }
    }
    pub fn bind<'a>(
        self,
        bindings: &ChannelBindings<'a, ()>,
    ) -> Result<Vec<FlushTrigger<'a>>, callback::EndpointError> {
        self.keys
            .into_iter()
            .map(|key| Ok(FlushTrigger::native(bindings.take_subscriber(&key)?)))
            .collect()
    }
}

pub struct FlushTrigger<'a>(pub(crate) Box<dyn FlushBackend + 'a>);

pub trait FlushBackend: Send {
    fn channel(&self) -> &ChannelName;
    fn capacity(&self) -> usize;
    fn pending(&self) -> bool;
    fn ready(&self) -> bool;
    fn update(&self);
    fn clear(&self);
    fn set_waker(&mut self, wake: callback::wake::WakeHandle);
}

impl FlushBackend for Subscriber<'_, ()> {
    fn channel(&self) -> &ChannelName {
        self.channel_name()
    }
    fn capacity(&self) -> usize {
        self.capacity()
    }
    fn pending(&self) -> bool {
        self.has_pending()
    }
    fn ready(&self) -> bool {
        !self.is_empty()
    }
    fn update(&self) {
        Subscriber::update(self);
    }
    fn clear(&self) {
        Subscriber::clear(self);
    }
    fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        Subscriber::set_waker(self, wake);
    }
}

impl<'a> FlushTrigger<'a> {
    pub fn native(subscriber: Subscriber<'a, ()>) -> Self {
        Self(Box::new(subscriber))
    }
    pub fn from_backend(backend: Box<dyn FlushBackend + 'a>) -> Self {
        Self(backend)
    }
    pub(crate) fn channel(&self) -> &ChannelName {
        self.0.channel()
    }
    pub(crate) fn capacity(&self) -> usize {
        self.0.capacity()
    }
    pub(crate) fn pending(&self) -> bool {
        self.0.pending()
    }
    pub(crate) fn ready(&self) -> bool {
        self.0.ready()
    }
    pub(crate) fn update(&self) {
        self.0.update();
    }
    pub(crate) fn clear(&self) {
        self.0.clear();
    }
    pub(crate) fn set_waker(&mut self, wake: callback::wake::WakeHandle) {
        self.0.set_waker(wake);
    }
}
