//! Typed serialization and arena-backed forwarded-message resolution.
use crate::message::{Message, MessageHeader};
use alloc::boxed::Box;
use alloc::vec::Vec;
use base::arena::ArenaReaderPtr;
use core::mem::MaybeUninit;

pub type SerializeError = Box<dyn core::error::Error + Send + Sync>;
pub type DeserializeError = Box<dyn core::error::Error + Send + Sync>;

/// Wire encoding owned by a logging session or replay source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogSerializer {
    #[default]
    Json,
    Postcard,
}

impl LogSerializer {
    #[cfg(feature = "serde")]
    pub fn serialize<T: serde::Serialize + ?Sized>(
        &self,
        value: &T,
        writer: &mut dyn Write,
    ) -> Result<(), SerializeError> {
        match self {
            Self::Json => serde_json::to_writer(writer, value).map_err(Into::into),
            Self::Postcard => {
                postcard::to_io(value, writer)
                    .map_err(|error| -> SerializeError { Box::new(error) })?;
                Ok(())
            }
        }
    }

    #[cfg(feature = "serde")]
    pub fn deserialize<'a, T: serde::Deserialize<'a>>(
        &self,
        bytes: &'a [u8],
    ) -> Result<T, DeserializeError> {
        match self {
            Self::Json => serde_json::from_slice(bytes).map_err(Into::into),
            Self::Postcard => {
                let (value, remaining) = postcard::take_from_bytes(bytes).map_err(Box::new)?;
                if !remaining.is_empty() {
                    return Err(
                        format!("postcard value has {} trailing bytes", remaining.len()).into(),
                    );
                }
                Ok(value)
            }
        }
    }

    #[cfg(feature = "serde")]
    pub fn to_vec<T: serde::Serialize + ?Sized>(
        &self,
        value: &T,
    ) -> Result<Vec<u8>, SerializeError> {
        match self {
            Self::Json => serde_json::to_vec(value).map_err(Into::into),
            Self::Postcard => postcard::to_stdvec(value).map_err(Into::into),
        }
    }
}

#[cfg(feature = "std")]
pub use std::io::Write;

/// Minimal byte sink for `no_std` builds. The `std` build re-exports
/// [`std::io::Write`] instead.
#[cfg(not(feature = "std"))]
pub trait Write {
    fn write_all(&mut self, buf: &[u8]) -> Result<(), SerializeError>;
}
pub trait Loggable: Sized {
    type Context<'a>
    where
        Self: 'a;
    fn serialize(
        &self,
        serializer: &LogSerializer,
        writer: &mut dyn Write,
    ) -> Result<(), SerializeError>;
    /// Decode a complete value using `serializer`. Types that only support
    /// in-place hydration should return an unsupported-operation error here and
    /// implement [`Self::deserialize_into`] instead.
    fn deserialize_with_ctx<'a>(
        serializer: &LogSerializer,
        bytes: &[u8],
        context: Self::Context<'a>,
    ) -> Result<Self, DeserializeError>
    where
        Self: 'a;
    /// Initialize `slot` in place. Types with large inline payloads can
    /// override this to avoid materializing a stack temporary.
    fn deserialize_into<'a>(
        serializer: &LogSerializer,
        bytes: &[u8],
        slot: &mut MaybeUninit<Self>,
        context: Self::Context<'a>,
    ) -> Result<(), DeserializeError>
    where
        Self: 'a,
    {
        slot.write(Self::deserialize_with_ctx(serializer, bytes, context)?);
        Ok(())
    }
    fn deserialize(serializer: &LogSerializer, bytes: &[u8]) -> Result<Self, DeserializeError>
    where
        Self: 'static,
        for<'a> Self: Loggable<Context<'a> = ()>,
    {
        Self::deserialize_with_ctx(serializer, bytes, ())
    }
}
#[cfg(feature = "serde")]
impl<T: serde::Serialize + serde::de::DeserializeOwned> Loggable for T {
    type Context<'a>
        = ()
    where
        Self: 'a;
    fn serialize(
        &self,
        serializer: &LogSerializer,
        writer: &mut dyn Write,
    ) -> Result<(), SerializeError> {
        serializer.serialize(self, writer)
    }
    fn deserialize_with_ctx<'a>(
        serializer: &LogSerializer,
        bytes: &[u8],
        _: (),
    ) -> Result<Self, DeserializeError>
    where
        Self: 'a,
    {
        serializer.deserialize(bytes)
    }
}
pub trait MessageLog<'graph_storage, T> {
    fn lookup(&self, header: &MessageHeader) -> Option<ArenaReaderPtr<'graph_storage, Message<T>>>;
}
/// Retains source messages without requiring Clone on their payloads.
pub struct ReplayMessageLog<'graph_storage, T> {
    messages: Vec<ArenaReaderPtr<'graph_storage, Message<T>>>,
}
impl<'graph_storage, T> ReplayMessageLog<'graph_storage, T> {
    pub fn new(messages: Vec<ArenaReaderPtr<'graph_storage, Message<T>>>) -> Self {
        Self { messages }
    }
}
impl<'graph_storage, T> MessageLog<'graph_storage, T> for ReplayMessageLog<'graph_storage, T> {
    fn lookup(&self, header: &MessageHeader) -> Option<ArenaReaderPtr<'graph_storage, Message<T>>> {
        let mut matches = self.messages.iter().filter(|m| m.header == *header);
        let found = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(found.clone())
    }
}
