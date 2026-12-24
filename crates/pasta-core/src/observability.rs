use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LogEvent {
    ResolverStarted,
    ResolverSucceeded,
    ResolverFailed,
    ManifestInspected,
    ManifestInspectionFailed,
    IneligibleMediaBlocked,
    TrackSelectionChanged,
    SessionStored,
    SessionRemoved,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LogOutcome {
    Started,
    Succeeded,
    Failed,
    Blocked,
}

/// Structured, allowlisted event fields. This intentionally has no free-form
/// message or credential field. URLs are reduced to an origin before logging.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct LogRecord {
    pub timestamp_unix_ms: u128,
    pub event: LogEvent,
    pub outcome: LogOutcome,
    pub service_id: Option<String>,
    pub source_origin: Option<String>,
}

impl LogRecord {
    pub fn new(
        event: LogEvent,
        outcome: LogOutcome,
        service_id: Option<&str>,
        source_url: Option<&str>,
    ) -> Self {
        let timestamp_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            timestamp_unix_ms,
            event,
            outcome,
            service_id: service_id.and_then(sanitize_identifier),
            source_origin: source_url.and_then(redacted_origin),
        }
    }
}

fn sanitize_identifier(value: &str) -> Option<String> {
    if !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
    {
        Some(value.to_string())
    } else {
        None
    }
}

fn redacted_origin(value: &str) -> Option<String> {
    let parsed = Url::parse(value).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Some(format!("{}://{}{}", parsed.scheme(), host, port))
}

#[cfg(test)]
mod tests {
    use super::{LogEvent, LogOutcome, LogRecord};

    #[test]
    fn structured_log_drops_url_credentials_query_fragment_and_path() {
        let record = LogRecord::new(
            LogEvent::ManifestInspected,
            LogOutcome::Succeeded,
            Some("demo"),
            Some(
                "https://user:password@example.test/private/token/master.m3u8?access_token=topsecret#frag",
            ),
        );
        let serialized = serde_json::to_string(&record).unwrap();
        assert_eq!(
            record.source_origin.as_deref(),
            Some("https://example.test")
        );
        for sensitive in ["password", "private", "topsecret", "access_token", "frag"] {
            assert!(!serialized.contains(sensitive));
        }
    }

    #[test]
    fn invalid_service_identifiers_are_omitted() {
        let record = LogRecord::new(
            LogEvent::ResolverStarted,
            LogOutcome::Started,
            Some("demo?token=secret"),
            None,
        );
        assert_eq!(record.service_id, None);
        assert!(!serde_json::to_string(&record).unwrap().contains("secret"));
    }
}
