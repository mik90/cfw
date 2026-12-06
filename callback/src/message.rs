use crate::time::FrameworkTime;
#[cfg(feature = "iceoryx2")]
use iceoryx2::prelude::ZeroCopySend;

/// Metadata attached to every message as it passes through the pub/sub system.
/// Set by the executor at flush time — the executor is the sole source of time.
/// Within a channel, publications are keyed by timestamp, publisher index and
/// batch index. Separate batches from one publisher at an identical timestamp
/// collide and are rejected by exact replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "iceoryx2", repr(C), derive(iceoryx2::prelude::ZeroCopySend))]
pub struct MessageHeader {
    pub published_at: FrameworkTime,
    /// Declaration-order index within the channel's publisher storage.
    pub publisher_index: u32,
    /// Send-order index within this publisher's committed batch.
    /// Only relevant for OutputSpans.
    pub batch_index: u32,
}

impl MessageHeader {
    /// A timestamped header for publisher zero, batch element zero.
    /// Ordinary publishers stamp their planned index and batch position at flush.
    pub fn new(published_at: FrameworkTime) -> Self {
        MessageHeader {
            published_at,
            publisher_index: 0,
            batch_index: 0,
        }
    }
}

impl Default for MessageHeader {
    fn default() -> Self {
        Self::new(FrameworkTime::INVALID)
    }
}

/// Contiguous message struct for payload and header.
/// Meant for allocation in arenas
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "iceoryx2", repr(C))]
pub struct Message<T> {
    pub header: MessageHeader,
    pub message: T,
}

impl<T: Clone> Clone for Message<T> {
    fn clone(&self) -> Self {
        Self {
            header: self.header,
            message: self.message.clone(),
        }
    }
}

/// Default constructible T means Message is default constructible
impl<T: Default> Default for Message<T> {
    fn default() -> Self {
        Self {
            header: MessageHeader::default(),
            message: T::default(),
        }
    }
}
