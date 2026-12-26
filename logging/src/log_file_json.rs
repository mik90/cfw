use std::collections::HashMap;
use std::io::{BufRead, Write};

use callback::loggable::LogSerializer;
use callback::message::MessageHeader;
use serde_json::value::RawValue;

use crate::log_file::{LogEntry, LogFileReader, LogFileWriter};

#[derive(serde::Serialize)]
struct JsonLogEntry<'a> {
    header: MessageHeader,
    channel_name: &'a str,
    body: &'a RawValue,
}

#[derive(serde::Serialize)]
struct JsonLogArtifact<'a> {
    artifact: &'a str,
    body: &'a RawValue,
}

#[derive(serde::Deserialize)]
struct OwnedJsonLogEntry {
    header: MessageHeader,
    channel_name: callback::ChannelName,
    body: Box<RawValue>,
}

fn parse_line(line: &str) -> Result<JsonLogFileLine, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_str(line)?;
    if value.get("artifact").is_some() {
        let artifact: JsonLogArtifactLine = serde_json::from_str(line)?;
        Ok(JsonLogFileLine::Artifact {
            artifact: artifact.artifact,
            body: artifact.body,
        })
    } else {
        Ok(JsonLogFileLine::Message(serde_json::from_str(line)?))
    }
}

#[derive(serde::Deserialize)]
struct JsonLogArtifactLine {
    artifact: String,
    body: Box<RawValue>,
}

enum JsonLogFileLine {
    Artifact {
        artifact: String,
        body: Box<RawValue>,
    },
    Message(OwnedJsonLogEntry),
}

pub struct JsonLogFileWriter<W> {
    writer: W,
}

impl<W: Write> JsonLogFileWriter<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

impl<W: Write + Send> LogFileWriter for JsonLogFileWriter<W> {
    fn store_message(
        &mut self,
        channel_name: &str,
        header: &MessageHeader,
        body: &[u8],
    ) -> Result<(), crate::log_file::BoxedLogError> {
        let raw: Box<RawValue> = serde_json::from_slice(body)
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })?;
        let entry = JsonLogEntry {
            header: *header,
            channel_name,
            body: &raw,
        };
        serde_json::to_writer(&mut self.writer, &entry)
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })?;
        self.writer
            .write_all(b"\n")
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })?;
        Ok(())
    }

    fn write_artifact(
        &mut self,
        name: &str,
        body: &[u8],
    ) -> Result<(), crate::log_file::BoxedLogError> {
        let raw: Box<RawValue> = serde_json::from_slice(body)
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })?;
        let artifact = JsonLogArtifact {
            artifact: name,
            body: &raw,
        };
        serde_json::to_writer(&mut self.writer, &artifact)
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })?;
        self.writer
            .write_all(b"\n")
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })?;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), crate::log_file::BoxedLogError> {
        self.writer
            .flush()
            .map_err(|e| -> crate::log_file::BoxedLogError { Box::new(e) })
    }
}

struct StoredEntry {
    header: MessageHeader,
    channel_name: callback::ChannelName,
    body: Vec<u8>,
}

pub struct JsonLogFileReader {
    entries: Vec<StoredEntry>,
    artifacts: HashMap<String, Vec<u8>>,
}

impl JsonLogFileReader {
    pub fn from_reader<R: BufRead>(reader: R) -> Result<Self, serde_json::Error> {
        let mut entries = Vec::new();
        let mut artifacts = HashMap::new();
        for line in reader.lines() {
            let line = line.map_err(serde_json::Error::io)?;
            if line.is_empty() {
                continue;
            }
            match parse_line(&line)? {
                JsonLogFileLine::Artifact { artifact, body } => {
                    artifacts.insert(artifact, body.get().as_bytes().to_vec());
                }
                JsonLogFileLine::Message(entry) => {
                    entries.push(StoredEntry {
                        header: entry.header,
                        channel_name: entry.channel_name,
                        body: entry.body.get().as_bytes().to_vec(),
                    });
                }
            }
        }
        Ok(Self { entries, artifacts })
    }
}

impl LogFileReader for JsonLogFileReader {
    fn serializer(&self) -> LogSerializer {
        LogSerializer::Json
    }

    fn sort_by_time(&mut self) {
        self.entries.sort_by_key(|e| e.header.published_at);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, index: usize) -> Option<LogEntry<'_>> {
        let e = self.entries.get(index)?;
        Some(LogEntry {
            header: e.header,
            channel_name: &e.channel_name,
            serialized_body: &e.body,
        })
    }

    fn artifact(&self, name: &str) -> Option<&[u8]> {
        self.artifacts.get(name).map(|v| v.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use callback::time::FrameworkTime;

    fn make_header(ns: i64) -> MessageHeader {
        MessageHeader::new(FrameworkTime::from_nanos(ns))
    }

    #[test]
    fn round_trip() {
        let mut buf = Vec::new();
        {
            let mut writer = JsonLogFileWriter::new(&mut buf);
            writer
                .store_message("prices", &make_header(100), b"\"hello\"")
                .unwrap();
            writer
                .store_message("orders", &make_header(50), b"\"world\"")
                .unwrap();
            writer
                .store_message("prices", &make_header(200), b"\"!\"")
                .unwrap();
        }

        let reader = JsonLogFileReader::from_reader(buf.as_slice()).unwrap();
        assert_eq!(reader.len(), 3);

        let entries: Vec<_> = reader.iter().collect();
        assert_eq!(entries[0].channel_name, "prices");
        assert_eq!(entries[0].serialized_body, b"\"hello\"");
        assert_eq!(
            entries[0].header.published_at,
            FrameworkTime::from_nanos(100)
        );

        assert_eq!(entries[1].channel_name, "orders");
        assert_eq!(entries[1].serialized_body, b"\"world\"");

        assert_eq!(entries[2].channel_name, "prices");
        assert_eq!(entries[2].serialized_body, b"\"!\"");
    }

    #[test]
    fn sort_by_time() {
        let mut buf = Vec::new();
        {
            let mut writer = JsonLogFileWriter::new(&mut buf);
            writer.store_message("b", &make_header(300), b"3").unwrap();
            writer.store_message("a", &make_header(100), b"1").unwrap();
            writer.store_message("c", &make_header(200), b"2").unwrap();
        }

        let mut reader = JsonLogFileReader::from_reader(buf.as_slice()).unwrap();
        reader.sort_by_time();

        let entries: Vec<_> = reader.iter().collect();
        assert_eq!(
            entries[0].header.published_at,
            FrameworkTime::from_nanos(100)
        );
        assert_eq!(
            entries[1].header.published_at,
            FrameworkTime::from_nanos(200)
        );
        assert_eq!(
            entries[2].header.published_at,
            FrameworkTime::from_nanos(300)
        );
    }

    #[test]
    fn message_body_is_embedded_as_json_and_rejects_invalid_json() {
        let mut buf = Vec::new();
        {
            let mut writer = JsonLogFileWriter::new(&mut buf);
            writer
                .store_message("data", &make_header(1), br#"{"a":1}"#)
                .unwrap();
        }
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            format!(
                "{{\"header\":{},\"channel_name\":\"data\",\"body\":{{\"a\":1}}}}\n",
                serde_json::to_string(&make_header(1)).unwrap()
            )
        );
        let mut buf = Vec::new();
        let mut writer = JsonLogFileWriter::new(&mut buf);
        assert!(
            writer
                .store_message("data", &make_header(2), b"not json")
                .is_err()
        );
    }

    #[test]
    fn empty_log() {
        let reader = JsonLogFileReader::from_reader(std::io::empty()).unwrap();
        assert!(reader.is_empty());
        assert_eq!(reader.iter().count(), 0);
    }
}
