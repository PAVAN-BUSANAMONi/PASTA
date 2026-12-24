use std::{
    fs::{File, OpenOptions, create_dir_all},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Mutex,
};

use pasta_core::LogRecord;

const MAX_DIAGNOSTIC_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DIAGNOSTIC_RECORDS: usize = 200;

pub struct JsonlEventLog {
    file: Mutex<std::fs::File>,
    path: std::path::PathBuf,
}

impl JsonlEventLog {
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            file: Mutex::new(file),
            path: path.to_path_buf(),
        })
    }

    pub fn record(&self, record: &LogRecord) -> io::Result<()> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| io::Error::other("event log lock is unavailable"))?;
        serde_json::to_writer(&mut *file, record)?;
        file.write_all(b"\n")?;
        file.flush()
    }

    /// Returns a bounded tail of allowlisted events, re-sanitized on read so
    /// malformed or manually edited log lines cannot leak into an export.
    pub fn recent_records(&self) -> io::Result<Vec<LogRecord>> {
        self.file
            .lock()
            .map_err(|_| io::Error::other("event log lock is unavailable"))?
            .flush()?;
        let mut file = File::open(&self.path)?;
        let length = file.metadata()?.len();
        let start = length.saturating_sub(MAX_DIAGNOSTIC_LOG_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::with_capacity((length - start) as usize);
        file.read_to_end(&mut bytes)?;
        if start > 0 {
            if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
                bytes.drain(..=newline);
            } else {
                return Ok(Vec::new());
            }
        }
        let mut records = Vec::new();
        for line in bytes.split(|byte| *byte == b'\n') {
            let Ok(record) = serde_json::from_slice::<LogRecord>(line) else {
                continue;
            };
            let mut sanitized = LogRecord::new(
                record.event,
                record.outcome,
                record.service_id.as_deref(),
                record.source_origin.as_deref(),
            );
            sanitized.timestamp_unix_ms = record.timestamp_unix_ms;
            records.push(sanitized);
        }
        if records.len() > MAX_DIAGNOSTIC_RECORDS {
            records.drain(..records.len() - MAX_DIAGNOSTIC_RECORDS);
        }
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::SystemTime};

    use pasta_core::{LogEvent, LogOutcome, LogRecord};

    use super::JsonlEventLog;

    #[test]
    fn writes_structured_events_without_sensitive_url_parts() {
        let unique = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("pasta-event-log-{unique}.jsonl"));
        let logger = JsonlEventLog::open(&path).unwrap();
        logger
            .record(&LogRecord::new(
                LogEvent::ManifestInspected,
                LogOutcome::Succeeded,
                Some("demo"),
                Some("https://alice:secret@example.test/private/master.m3u8?cookie=session-token"),
            ))
            .unwrap();
        drop(logger);
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("manifest_inspected"));
        assert!(content.contains("https://example.test"));
        for secret in ["alice", "secret", "private", "session-token"] {
            assert!(!content.contains(secret));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn diagnostic_tail_is_bounded_and_resanitizes_tampered_log_data() {
        let unique = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("pasta-event-log-{unique}.jsonl"));
        let logger = JsonlEventLog::open(&path).unwrap();
        let mut tampered = LogRecord::new(
            LogEvent::ManifestInspected,
            LogOutcome::Succeeded,
            Some("demo"),
            None,
        );
        tampered.source_origin = Some("https://example.test/private?token=do-not-export".into());
        logger.record(&tampered).unwrap();
        let records = logger.recent_records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].source_origin.as_deref(),
            Some("https://example.test")
        );
        let serialized = serde_json::to_string(&records).unwrap();
        assert!(!serialized.contains("private"));
        assert!(!serialized.contains("do-not-export"));
        drop(logger);
        fs::remove_file(path).unwrap();
    }
}
