//! Length-framed postcard log files.
use std::collections::HashMap;
use std::io::{Read, Write};

use callback::loggable::LogSerializer;
use callback::message::MessageHeader;

use crate::log_file::{BoxedLogError, LogEntry, LogFileReader, LogFileWriter};

pub(crate) const MAGIC: &[u8] = b"CFWPOST\x01";
const MAX_RECORD_BYTES: u32 = 512 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct MessageRecord {
    pub(crate) header: MessageHeader,
    pub(crate) channel_name: callback::ChannelName,
    pub(crate) body: Vec<u8>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ArtifactRecord {
    pub(crate) name: String,
    pub(crate) body: Vec<u8>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) enum Record {
    Message(MessageRecord),
    Artifact(ArtifactRecord),
}

pub(crate) fn write_header(writer: &mut impl Write) -> Result<(), BoxedLogError> {
    writer.write_all(MAGIC)?;
    Ok(())
}

pub(crate) fn write_record(writer: &mut impl Write, record: &Record) -> Result<(), BoxedLogError> {
    let bytes = LogSerializer::Postcard.to_vec(record)?;
    let len = u32::try_from(bytes.len()).map_err(|_| "postcard log record is too large")?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&bytes)?;
    Ok(())
}

pub(crate) fn read_header(reader: &mut impl Read) -> Result<(), BoxedLogError> {
    let mut magic = [0_u8; MAGIC.len()];
    reader
        .read_exact(&mut magic)
        .map_err(|error| format!("invalid or truncated postcard log header: {error}"))?;
    if magic != MAGIC {
        return Err("invalid postcard log header".into());
    }
    Ok(())
}

fn read_optional_exact(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

pub(crate) fn read_record(reader: &mut impl Read) -> Result<Option<Record>, BoxedLogError> {
    let mut len = [0_u8; 4];
    if !read_optional_exact(reader, &mut len)? {
        return Ok(None);
    }
    let len = u32::from_le_bytes(len);
    if len > MAX_RECORD_BYTES {
        return Err(format!("postcard log record length {len} exceeds limit").into());
    }
    let mut bytes = vec![0_u8; len as usize];
    reader.read_exact(&mut bytes)?;
    let record = LogSerializer::Postcard.deserialize(&bytes)?;
    Ok(Some(record))
}

pub struct PostcardLogFileWriter<W> {
    writer: W,
    header_written: bool,
}

impl<W: Write> PostcardLogFileWriter<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            header_written: false,
        }
    }

    fn ensure_header(&mut self) -> Result<(), BoxedLogError> {
        if !self.header_written {
            write_header(&mut self.writer)?;
            self.header_written = true;
        }
        Ok(())
    }
}

impl<W: Write + Send> LogFileWriter for PostcardLogFileWriter<W> {
    fn store_message(
        &mut self,
        channel_name: &str,
        header: &MessageHeader,
        body: &[u8],
    ) -> Result<(), BoxedLogError> {
        self.ensure_header()?;
        write_record(
            &mut self.writer,
            &Record::Message(MessageRecord {
                header: *header,
                channel_name: channel_name.into(),
                body: body.to_vec(),
            }),
        )
    }

    fn write_artifact(&mut self, name: &str, body: &[u8]) -> Result<(), BoxedLogError> {
        self.ensure_header()?;
        write_record(
            &mut self.writer,
            &Record::Artifact(ArtifactRecord {
                name: name.to_owned(),
                body: body.to_vec(),
            }),
        )
    }

    fn flush(&mut self) -> Result<(), BoxedLogError> {
        self.ensure_header()?;
        self.writer.flush()?;
        Ok(())
    }
}

struct StoredEntry {
    header: MessageHeader,
    channel_name: callback::ChannelName,
    body: Vec<u8>,
}

pub struct PostcardLogFileReader {
    entries: Vec<StoredEntry>,
    artifacts: HashMap<String, Vec<u8>>,
}

impl PostcardLogFileReader {
    pub fn from_reader<R: Read>(mut reader: R) -> Result<Self, BoxedLogError> {
        read_header(&mut reader)?;
        let mut entries = Vec::new();
        let mut artifacts = HashMap::new();
        while let Some(record) = read_record(&mut reader)? {
            match record {
                Record::Message(entry) => entries.push(StoredEntry {
                    header: entry.header,
                    channel_name: entry.channel_name,
                    body: entry.body,
                }),
                Record::Artifact(artifact) => {
                    artifacts.insert(artifact.name, artifact.body);
                }
            }
        }
        Ok(Self { entries, artifacts })
    }
}

impl LogFileReader for PostcardLogFileReader {
    fn serializer(&self) -> LogSerializer {
        LogSerializer::Postcard
    }

    fn sort_by_time(&mut self) {
        self.entries.sort_by_key(|entry| entry.header.published_at);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, index: usize) -> Option<LogEntry<'_>> {
        let entry = self.entries.get(index)?;
        Some(LogEntry {
            header: entry.header,
            channel_name: &entry.channel_name,
            serialized_body: &entry.body,
        })
    }

    fn artifact(&self, name: &str) -> Option<&[u8]> {
        self.artifacts.get(name).map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use callback::time::FrameworkTime;

    fn header(ns: i64) -> MessageHeader {
        MessageHeader::new(FrameworkTime::from_nanos(ns))
    }

    #[test]
    fn round_trip_preserves_binary_bodies_and_artifacts() {
        let mut bytes = Vec::new();
        {
            let mut writer = PostcardLogFileWriter::new(&mut bytes);
            writer
                .store_message("a", &header(2), b"line\nwith\0bytes")
                .unwrap();
            writer.write_artifact("metadata", b"\x00\xff").unwrap();
            writer.flush().unwrap();
        }
        let mut reader = PostcardLogFileReader::from_reader(bytes.as_slice()).unwrap();
        assert_eq!(reader.serializer(), LogSerializer::Postcard);
        assert_eq!(reader.len(), 1);
        let entry = reader.entry(0).unwrap();
        assert_eq!(entry.channel_name, "a");
        assert_eq!(entry.serialized_body, b"line\nwith\0bytes");
        assert_eq!(reader.artifact("metadata"), Some(b"\x00\xff".as_slice()));
        reader.sort_by_time();
        assert_eq!(reader.len(), 1);
    }

    #[test]
    fn rejects_corrupt_and_truncated_input() {
        assert!(PostcardLogFileReader::from_reader(std::io::empty()).is_err());
        let mut bytes = Vec::new();
        let mut writer = PostcardLogFileWriter::new(&mut bytes);
        writer.store_message("a", &header(1), b"data").unwrap();
        writer.flush().unwrap();
        assert!(PostcardLogFileReader::from_reader(bytes.as_slice()).is_ok());
        let mut bad = b"not a log".to_vec();
        bad.extend_from_slice(&bytes);
        assert!(PostcardLogFileReader::from_reader(bad.as_slice()).is_err());
        bytes.truncate(bytes.len() - 1);
        assert!(PostcardLogFileReader::from_reader(bytes.as_slice()).is_err());
    }
}
