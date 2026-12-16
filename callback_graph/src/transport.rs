//! Channel transport classification shared by planning and binding lookups.
use callback::ChannelName;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ChannelKind {
    Data,
    Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChannelTransport {
    Native,
    Iox2PubSub,
    Iox2Event,
}

#[derive(Default, Debug)]
pub(crate) struct TransportTable {
    entries: BTreeMap<(ChannelName, ChannelKind), ChannelTransport>,
}

impl TransportTable {
    pub(crate) fn insert(
        &mut self,
        channel: ChannelName,
        kind: ChannelKind,
        transport: ChannelTransport,
    ) {
        self.entries.insert((channel, kind), transport);
    }

    pub(crate) fn get(&self, channel: &str, kind: ChannelKind) -> Option<ChannelTransport> {
        self.entries
            .iter()
            .find(|((name, entry_kind), _)| name.as_str() == channel && *entry_kind == kind)
            .map(|(_, transport)| *transport)
    }

    pub(crate) fn is_native(&self, channel: &str) -> bool {
        self.get(channel, ChannelKind::Data) == Some(ChannelTransport::Native)
    }

    pub(crate) fn is_event(&self, channel: &str) -> bool {
        self.get(channel, ChannelKind::Event) == Some(ChannelTransport::Iox2Event)
    }
}
