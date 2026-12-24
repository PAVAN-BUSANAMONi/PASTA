use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pasta_core::{DownloadJob, LogRecord};
use serde::Serialize;

const MAX_DIAGNOSTIC_JOBS: usize = 500;

#[derive(Serialize)]
struct SupportDiagnostics {
    format_version: u8,
    generated_at_unix_ms: u128,
    app_version: &'static str,
    operating_system: &'static str,
    architecture: &'static str,
    jobs: Vec<JobSummary>,
    recent_events: Vec<LogRecord>,
}

#[derive(Serialize)]
struct JobSummary {
    state: String,
    attempt: u8,
    error_code: Option<String>,
    video_track_count: usize,
    audio_track_count: usize,
    subtitle_track_count: usize,
    has_processed_output: bool,
}

impl From<&DownloadJob> for JobSummary {
    fn from(job: &DownloadJob) -> Self {
        Self {
            state: format!("{:?}", job.state).to_ascii_lowercase(),
            attempt: job.attempts,
            error_code: job.error_code.as_deref().and_then(sanitize_error_code),
            video_track_count: job.selection.video_track_ids.len(),
            audio_track_count: job.selection.audio_track_ids.len(),
            subtitle_track_count: job.selection.subtitle_track_ids.len(),
            has_processed_output: job.processed_file.is_some(),
        }
    }
}

/// Writes a JSON support report containing only allowlisted, aggregate job
/// fields and already-sanitized event records. It intentionally excludes URLs,
/// title text, job IDs, local media filenames, and credential/session data.
pub fn export_support_diagnostics(
    directory: &Path,
    jobs: &[DownloadJob],
    events: Vec<LogRecord>,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(directory)?;
    let generated_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let report = SupportDiagnostics {
        format_version: 1,
        generated_at_unix_ms,
        app_version: env!("CARGO_PKG_VERSION"),
        operating_system: std::env::consts::OS,
        architecture: std::env::consts::ARCH,
        jobs: jobs
            .iter()
            .take(MAX_DIAGNOSTIC_JOBS)
            .map(JobSummary::from)
            .collect(),
        recent_events: events,
    };
    let contents = serde_json::to_vec_pretty(&report)?;
    for suffix in 0_u32..100 {
        let filename = if suffix == 0 {
            format!("support-diagnostics-{generated_at_unix_ms}.json")
        } else {
            format!("support-diagnostics-{generated_at_unix_ms}-{suffix}.json")
        };
        let path = directory.join(filename);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(&contents).and_then(|()| file.sync_all()) {
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique diagnostics filename",
    ))
}

fn sanitize_error_code(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'))
    .then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use pasta_core::{DownloadJob, JobState, RetryPolicy, TrackSelection};

    use super::export_support_diagnostics;

    #[test]
    fn export_excludes_source_urls_titles_job_ids_and_local_filenames() {
        let scratch = tempfile::tempdir().unwrap();
        let job = DownloadJob {
            id: "private-job-id".into(),
            source_url: "https://user:pass@example.test/private/title.m3u8?token=secret".into(),
            selection: TrackSelection {
                video_track_ids: vec!["video-1".into()],
                audio_track_ids: vec!["audio-1".into()],
                subtitle_track_ids: vec!["subtitles-1".into()],
            },
            state: JobState::Failed,
            retry_policy: RetryPolicy::default(),
            checkpoint: Some("private checkpoint".into()),
            attempts: 2,
            error_code: Some("probe_failed".into()),
            processed_file: Some("private-job-id/private-film.mkv".into()),
        };
        let path = export_support_diagnostics(scratch.path(), &[job], Vec::new()).unwrap();
        let contents = fs::read_to_string(path).unwrap();
        for secret in [
            "private-job-id",
            "example.test",
            "private",
            "title.m3u8",
            "token",
            "secret",
            "checkpoint",
            "private-film.mkv",
        ] {
            assert!(!contents.contains(secret), "diagnostics leaked {secret}");
        }
        assert!(contents.contains("\"video_track_count\": 1"));
        assert!(contents.contains("\"error_code\": \"probe_failed\""));
    }

    #[test]
    fn error_code_is_allowlisted_before_export() {
        let scratch = tempfile::tempdir().unwrap();
        let job = DownloadJob {
            id: "job".into(),
            source_url: "http://localhost/source".into(),
            selection: TrackSelection {
                video_track_ids: vec![],
                audio_track_ids: vec![],
                subtitle_track_ids: vec![],
            },
            state: JobState::Failed,
            retry_policy: RetryPolicy::default(),
            checkpoint: None,
            attempts: 1,
            error_code: Some("failure token".into()),
            processed_file: None,
        };
        let path = export_support_diagnostics(scratch.path(), &[job], Vec::new()).unwrap();
        assert!(!fs::read_to_string(path).unwrap().contains("failure token"));
    }
}
