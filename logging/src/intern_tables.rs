//! Name tables are the first artifact in a logging stream. Array positions are IDs.
use crate::{BoxedLogError, LogFileWriter};
pub use callback::execution_log_schema::{INTERN_TABLES_ARTIFACT, InternTables};
use callback::{execution_log_schema::EXECUTION_LOG_CHANNEL, loggable::LogSerializer};
use std::sync::{Arc, Mutex};

#[cfg(feature = "serde")]
pub fn read_intern_tables(
    reader: &dyn crate::LogFileReader,
) -> Result<InternTables, BoxedLogError> {
    decode_intern_tables(
        &reader.serializer(),
        reader.artifact(INTERN_TABLES_ARTIFACT),
    )
}
#[cfg(feature = "serde")]
pub fn decode_intern_tables(
    serializer: &LogSerializer,
    bytes: Option<&[u8]>,
) -> Result<InternTables, BoxedLogError> {
    serializer.deserialize(bytes.ok_or("missing intern_tables artifact")?)
}

#[cfg(feature = "serde")]
pub fn validate_descriptor_tables(
    tables: &InternTables,
    descriptor: &callback::execution_log_schema::ExecutionDescriptor,
) -> Result<(), BoxedLogError> {
    for (index, callback) in descriptor.callbacks.iter().enumerate() {
        let id = callback::string_interner::CallbackId::from_index(index)
            .ok_or("callback ID out of range")?;
        if tables.callbacks.try_lookup_by_id(id) != Some(callback.name.as_str()) {
            return Err(format!(
                "callback '{}' does not match intern table ID {index}",
                callback.name
            )
            .into());
        }
        for endpoint in &callback.endpoints {
            if tables.channels.lookup_by_value(&endpoint.channel).is_none() {
                return Err(format!(
                    "channel '{}' is absent from intern tables",
                    endpoint.channel
                )
                .into());
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct State {
    tables: InternTables,
    started: bool,
    #[cfg(feature = "serde")]
    descriptor: Option<callback::execution_log_schema::ExecutionDescriptor>,
}
/// Shared across shards, including the startup write barrier.
#[derive(Clone, Default)]
pub(crate) struct Registry(Arc<Mutex<State>>);
impl Registry {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn new<'a>(channels: impl IntoIterator<Item = &'a str>) -> Self {
        let registry = Self::default();
        {
            let mut state = registry.state();
            for channel in channels {
                state.tables.channels.intern(channel);
            }
            state.tables.channels.intern(EXECUTION_LOG_CHANNEL);
        }
        registry
    }
    pub fn tables(&self) -> InternTables {
        self.state().tables.clone()
    }
    pub fn channel(&self, name: &str) -> callback::string_interner::ChannelId {
        self.state()
            .tables
            .channels
            .lookup_by_value(name)
            .expect("diagnostic channel must be registered before startup")
    }
    pub fn configure(&self, mut tables: InternTables) -> Result<(), BoxedLogError> {
        let mut state = self.state();
        if state.started {
            return Err("logging name tables are already frozen".into());
        }
        for name in state.tables.channels.names() {
            tables.channels.intern(name);
        }
        state.tables = tables;
        Ok(())
    }
    #[cfg(feature = "serde")]
    pub fn recording(
        &self,
        descriptor: callback::execution_log_schema::ExecutionDescriptor,
    ) -> Result<(), BoxedLogError> {
        let mut state = self.state();
        if state.started {
            return Err("recording must be attached before logging starts".into());
        }
        state.descriptor = Some(descriptor);
        Ok(())
    }
    pub fn start(
        &self,
        writer: &mut dyn LogFileWriter,
        serializer: &LogSerializer,
    ) -> Result<(), BoxedLogError> {
        let mut state = self.state();
        if state.started {
            return Ok(());
        }
        #[cfg(feature = "serde")]
        {
            if let Some(descriptor) = &state.descriptor {
                validate_descriptor_tables(&state.tables, descriptor)?;
            }
            writer.write_artifact(INTERN_TABLES_ARTIFACT, &serializer.to_vec(&state.tables)?)?;
            if let Some(descriptor) = &state.descriptor {
                writer.write_artifact(
                    callback::execution_log_schema::EXECUTION_LOG_DESCRIPTOR_ARTIFACT,
                    &serializer.to_vec(descriptor)?,
                )?;
            }
        }
        #[cfg(not(feature = "serde"))]
        let _ = (writer, serializer);
        state.started = true;
        Ok(())
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::*;
    #[test]
    fn table_wire_format_preserves_ids_and_rejects_invalid_names() {
        use callback::{execution_log_schema::*, string_interner::ChannelId};
        let mut tables = InternTables::default();
        let z = tables.channels.intern("z");
        let a = tables.channels.intern("a");
        tables.callbacks.intern("work");
        assert_eq!(serde_json::to_string(&z).unwrap(), "0");
        assert_eq!(serde_json::to_string(&a).unwrap(), "1");
        let bytes = serde_json::to_vec(&tables).unwrap();
        let restored = decode_intern_tables(&LogSerializer::Json, Some(&bytes)).unwrap();
        assert_eq!(restored.channels.lookup_by_id(z), "z");
        assert_eq!(restored.channels.lookup_by_id(a), "a");
        assert!(
            restored
                .channels
                .try_lookup_by_id(ChannelId::from_index(99).unwrap())
                .is_none()
        );
        assert!(decode_intern_tables(&LogSerializer::Json, None).is_err());
        assert!(
            decode_intern_tables(
                &LogSerializer::Json,
                Some(br#"{"channels":["z","z"],"callbacks":[]}"#)
            )
            .is_err()
        );
        let mut descriptor = ExecutionDescriptor {
            callbacks: vec![CallbackDescriptor {
                name: "other".into(),
                mode: ExecutionLogMode::Full,
                endpoints: vec![],
                skip_replay: false,
            }],
            logged_channels: vec![],
        };
        assert!(validate_descriptor_tables(&restored, &descriptor).is_err());
        descriptor.callbacks[0].name = "work".into();
        assert!(validate_descriptor_tables(&restored, &descriptor).is_ok());
        descriptor.callbacks[0].endpoints.push(EndpointDescriptor {
            ordinal: 0,
            channel: "missing".into(),
            direction: Direction::Received,
            transport: callback::execution_log_schema::TransportId::NATIVE,
            kind: callback::execution_log_schema::TransportKind::Message,
            payload_type: "u64".into(),
            publisher_index: None,
        });
        assert!(validate_descriptor_tables(&restored, &descriptor).is_err());
    }
}
