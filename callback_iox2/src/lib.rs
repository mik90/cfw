//! iceoryx2 callback and channel transport primitives.
mod channel;
mod events;
mod impls;
mod publisher;
mod runtime;
mod subscriber;
mod types;
mod wire;

pub use channel::*;
pub use events::*;
pub use publisher::*;
pub use runtime::*;
pub use subscriber::*;
pub use types::{Iox2ChannelConfig, OutputDelivery};
pub use wire::WireHeader;

use callback::execution_log_schema::TransportId;
pub use iceoryx2::prelude::EventId;

pub const IOX2_DATA: TransportId = TransportId::from_static("Iox2Data");
pub const IOX2_EVENT: TransportId = TransportId::from_static("Iox2Event");
pub static IOX2_TRANSPORTS: [TransportId; 2] = [IOX2_DATA, IOX2_EVENT];
