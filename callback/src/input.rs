pub use crate::subscriber::Input;
use crate::{Subscriber, message::MessageHeader};
use core::ops::Deref;

/// Default callback input capability. Readers can only read the input and can't extend its lifetime.
/// ```compile_fail
/// use callback::{Input, ArenaReaderPtr, message::Message};
/// fn extend<'input, 'graph_storage>(mut input: Input<'input,'graph_storage,u64>) -> ArenaReaderPtr<'graph_storage,Message<u64>> {
///     input.pop().unwrap()
/// }
/// ```
pub struct ReadOnly;
/// Allows source handles to be transferred into storage-lived output loans.
pub struct Forwardable;
pub type OptionalInput<'input, 'graph_storage, MessageType, Modifiers = ReadOnly> =
    Input<'input, 'graph_storage, MessageType, Modifiers>;
pub type InputSpan<'input, 'graph_storage, MessageType, Modifiers = ReadOnly> =
    Input<'input, 'graph_storage, MessageType, Modifiers>;

/// A read view constructed after the executor checks required-input readiness.
pub struct RequiredInput<'input, 'graph_storage, MessageType, Modifiers = ReadOnly>(
    Input<'input, 'graph_storage, MessageType, Modifiers>,
);

/// A span view constructed only after at least `min_count` messages are prepared.
pub struct RequiredSpan<'input, 'graph_storage, MessageType, Modifiers = ReadOnly> {
    input: Input<'input, 'graph_storage, MessageType, Modifiers>,
    min_count: usize,
}

impl<'input, 'graph_storage, MessageType> RequiredSpan<'input, 'graph_storage, MessageType> {
    pub fn new(
        subscriber: &'input Subscriber<'graph_storage, MessageType>,
        min_count: usize,
    ) -> Self {
        // Readiness handling should've prevented this
        assert!(
            subscriber.reader_len() >= min_count,
            "required span has fewer than min_count prepared messages"
        );
        Self {
            input: subscriber.input_readonly(),
            min_count,
        }
    }
}

impl<'input, 'graph_storage, MessageType>
    RequiredSpan<'input, 'graph_storage, MessageType, Forwardable>
{
    pub fn new_forwardable(
        subscriber: &'input Subscriber<'graph_storage, MessageType>,
        min_count: usize,
    ) -> Self {
        // Readiness handling should've prevented this
        assert!(
            subscriber.reader_len() >= min_count,
            "required span has fewer than min_count prepared messages"
        );
        Self {
            input: subscriber.input_forwardable(),
            min_count,
        }
    }

    pub fn pop(
        &mut self,
    ) -> Option<base::arena::ArenaReaderPtr<'graph_storage, crate::message::Message<MessageType>>>
    {
        self.input.pop()
    }

    pub fn drain(
        &mut self,
    ) -> impl Iterator<
        Item = base::arena::ArenaReaderPtr<'graph_storage, crate::message::Message<MessageType>>,
    > + '_ {
        self.input.drain()
    }

    pub fn forward(
        &mut self,
    ) -> Option<base::arena::ArenaReaderPtr<'graph_storage, crate::message::Message<MessageType>>>
    {
        self.input.forward()
    }

    pub fn forward_all(
        &mut self,
    ) -> impl Iterator<
        Item = base::arena::ArenaReaderPtr<'graph_storage, crate::message::Message<MessageType>>,
    > + '_ {
        self.input.forward_all()
    }
}

impl<'input, 'graph_storage, MessageType, Modifiers>
    RequiredSpan<'input, 'graph_storage, MessageType, Modifiers>
{
    pub fn min_count(&self) -> usize {
        self.min_count
    }

    pub fn full_message(&self) -> Option<&crate::message::Message<MessageType>> {
        self.input.full_message()
    }

    pub fn value(&self) -> Option<&MessageType> {
        self.input.value()
    }

    pub fn header(&self) -> Option<&MessageHeader> {
        self.input.header()
    }

    /// Inspect all prepared messages, including headers, without consuming them.
    /// References cannot outlive this view or overlap a consuming operation.
    pub fn inputs(
        &self,
    ) -> impl ExactSizeIterator<Item = &crate::message::Message<MessageType>> + DoubleEndedIterator
    {
        self.input.inputs()
    }

    pub fn len(&self) -> usize {
        self.input.len()
    }

    pub fn is_empty(&self) -> bool {
        self.input.is_empty()
    }

    pub fn clear(&mut self) {
        self.input.clear();
    }
}

impl<'input, MessageType> RequiredSpan<'input, '_, MessageType, ReadOnly> {
    pub fn pop(
        &mut self,
    ) -> Option<base::arena::ArenaReaderPtr<'input, crate::message::Message<MessageType>>> {
        self.input.pop()
    }

    pub fn drain(
        &mut self,
    ) -> impl Iterator<
        Item = base::arena::ArenaReaderPtr<'input, crate::message::Message<MessageType>>,
    > + '_ {
        self.input.drain()
    }
}

impl<'input, 'graph_storage, MessageType> RequiredInput<'input, 'graph_storage, MessageType> {
    pub fn new(subscriber: &'input Subscriber<'graph_storage, MessageType>) -> Self {
        // Readiness handling should've prevented this
        assert!(!subscriber.is_empty(), "required input is empty");
        Self(subscriber.input_readonly())
    }
}

impl<'input, 'graph_storage, MessageType>
    RequiredInput<'input, 'graph_storage, MessageType, Forwardable>
{
    pub fn new_forwardable(subscriber: &'input Subscriber<'graph_storage, MessageType>) -> Self {
        // Readiness handling should've prevented this
        assert!(!subscriber.is_empty(), "required input is empty");
        Self(subscriber.input_forwardable())
    }
    pub fn forward(
        &mut self,
    ) -> Option<base::arena::ArenaReaderPtr<'graph_storage, crate::message::Message<MessageType>>>
    {
        self.0.forward()
    }
}
impl<MessageType, Modifiers> RequiredInput<'_, '_, MessageType, Modifiers> {
    pub fn value(&self) -> &MessageType {
        self.0.value().expect("required input is empty")
    }

    pub fn header(&self) -> &MessageHeader {
        self.0.header().expect("required input is empty")
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl<MessageType, Modifiers> Deref for RequiredInput<'_, '_, MessageType, Modifiers> {
    type Target = MessageType;
    fn deref(&self) -> &MessageType {
        self.value()
    }
}

/// Borrowed view over a variable-count optional input configured at graph build time.
pub struct RepeatedInput<'input, 'graph_storage, MessageType> {
    subscribers: &'input [Subscriber<'graph_storage, MessageType>],
}

impl<'input, 'graph_storage, MessageType> RepeatedInput<'input, 'graph_storage, MessageType> {
    pub fn new(subscribers: &'input [Subscriber<'graph_storage, MessageType>]) -> Self {
        Self { subscribers }
    }

    pub fn len(&self) -> usize {
        self.subscribers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subscribers.is_empty()
    }

    pub fn channel_name(&self, index: usize) -> Option<&crate::ChannelName> {
        self.subscribers.get(index).map(Subscriber::channel_name)
    }

    pub fn get(&self, index: usize) -> Option<Input<'input, 'graph_storage, MessageType>> {
        self.subscribers.get(index).map(Subscriber::input_readonly)
    }

    pub fn iter(
        &self,
    ) -> impl Iterator<Item = Input<'input, 'graph_storage, MessageType>> + 'input {
        self.subscribers.iter().map(Subscriber::input_readonly)
    }
}

/// Borrowed view over a variable-count required input group. A required group is
/// only presented to the callback once every configured slot has a prepared message.
pub struct RepeatedRequiredInput<'input, 'graph_storage, MessageType> {
    subscribers: &'input [crate::Required<Subscriber<'graph_storage, MessageType>>],
}

impl<'input, 'graph_storage, MessageType>
    RepeatedRequiredInput<'input, 'graph_storage, MessageType>
{
    pub fn new(
        subscribers: &'input [crate::Required<Subscriber<'graph_storage, MessageType>>],
    ) -> Self {
        Self { subscribers }
    }

    pub fn len(&self) -> usize {
        self.subscribers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.subscribers.is_empty()
    }

    pub fn channel_name(&self, index: usize) -> Option<&crate::ChannelName> {
        self.subscribers
            .get(index)
            .map(|subscriber| subscriber.0.channel_name())
    }

    pub fn get(&self, index: usize) -> Option<RequiredInput<'input, 'graph_storage, MessageType>> {
        self.subscribers
            .get(index)
            .map(|subscriber| RequiredInput::new(&subscriber.0))
    }

    pub fn iter(
        &self,
    ) -> impl Iterator<Item = RequiredInput<'input, 'graph_storage, MessageType>> + 'input {
        self.subscribers
            .iter()
            .map(|subscriber| RequiredInput::new(&subscriber.0))
    }
}
