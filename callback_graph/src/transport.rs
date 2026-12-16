//! Channel transport classification shared by planning and binding lookups.
use callback::{ChannelName, execution_log_schema::TransportId};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelKind {
    Data,
    ForeignTrigger,
}

#[derive(Default, Debug)]
pub(crate) struct TransportTable {
    entries: BTreeMap<(ChannelName, ChannelKind), TransportId>,
}

impl TransportTable {
    pub(crate) fn insert(
        &mut self,
        channel: ChannelName,
        kind: ChannelKind,
        transport: TransportId,
    ) {
        self.entries.insert((channel, kind), transport);
    }

    pub(crate) fn get(&self, channel: &str, kind: ChannelKind) -> Option<&TransportId> {
        self.entries
            .iter()
            .find(|((name, entry_kind), _)| name.as_str() == channel && *entry_kind == kind)
            .map(|(_, transport)| transport)
    }

    pub(crate) fn is_native(&self, channel: &str) -> bool {
        self.get(channel, ChannelKind::Data) == Some(&TransportId::NATIVE)
    }

    pub(crate) fn has_foreign_trigger(&self, channel: &str) -> bool {
        self.get(channel, ChannelKind::ForeignTrigger).is_some()
    }
}
