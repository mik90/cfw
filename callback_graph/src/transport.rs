//! Channel transport classification shared by planning and binding lookups.
use callback::{ChannelName, execution_log_schema::TransportId};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelKind {
    Data,
    ForeignTrigger,
}

#[derive(Default, Debug)]
struct ChannelTransports {
    data: Option<TransportId>,
    foreign_trigger: Option<TransportId>,
}

impl ChannelTransports {
    fn get(&self, kind: ChannelKind) -> Option<&TransportId> {
        match kind {
            ChannelKind::Data => self.data.as_ref(),
            ChannelKind::ForeignTrigger => self.foreign_trigger.as_ref(),
        }
    }
}

#[derive(Default, Debug)]
pub(crate) struct TransportTable {
    entries: HashMap<ChannelName, ChannelTransports>,
}

impl TransportTable {
    pub(crate) fn insert(
        &mut self,
        channel: ChannelName,
        kind: ChannelKind,
        transport: TransportId,
    ) {
        let transports = self.entries.entry(channel).or_default();
        match kind {
            ChannelKind::Data => transports.data = Some(transport),
            ChannelKind::ForeignTrigger => transports.foreign_trigger = Some(transport),
        }
    }

    pub(crate) fn get(&self, channel: &str, kind: ChannelKind) -> Option<&TransportId> {
        self.entries
            .get(channel)
            .and_then(|transports| transports.get(kind))
    }

    pub(crate) fn is_native(&self, channel: &str) -> bool {
        self.get(channel, ChannelKind::Data) == Some(&TransportId::NATIVE)
    }

    pub(crate) fn has_foreign_trigger(&self, channel: &str) -> bool {
        self.get(channel, ChannelKind::ForeignTrigger).is_some()
    }
}
