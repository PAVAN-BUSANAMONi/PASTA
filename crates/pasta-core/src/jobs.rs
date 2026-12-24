use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    ManifestInspection, ManifestKind, PastaError, TrackKind, TrackSelection, require_clear_media,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Resolving,
    Downloading,
    Retrying,
    Processing,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn is_resumable(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Resolving | Self::Downloading | Self::Retrying | Self::Processing
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total network attempts, including the first attempt. Kept bounded to
    /// prevent malformed persisted jobs from causing unbounded work.
    pub max_attempts: u8,
    pub base_delay_seconds: u32,
    pub max_delay_seconds: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_seconds: 2,
            max_delay_seconds: 30,
        }
    }
}

impl RetryPolicy {
    pub fn validate(&self) -> Result<(), PastaError> {
        if !(1..=5).contains(&self.max_attempts)
            || self.base_delay_seconds > self.max_delay_seconds
            || self.max_delay_seconds > 120
        {
            return Err(PastaError::UnsupportedDownload);
        }
        Ok(())
    }

    /// `retry_number` is one-based: the first retry receives the base delay.
    pub fn delay_for_retry(&self, retry_number: u8) -> Duration {
        let shift = retry_number.saturating_sub(1).min(31) as u32;
        let multiplier = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        Duration::from_secs(
            self.base_delay_seconds
                .saturating_mul(multiplier)
                .min(self.max_delay_seconds) as u64,
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DownloadJob {
    pub id: String,
    pub source_url: String,
    pub selection: TrackSelection,
    pub state: JobState,
    pub retry_policy: RetryPolicy,
    /// JSON progress checkpoint. It contains track IDs, playlist fingerprints,
    /// and completed segment counts only—never media URLs or credentials.
    pub checkpoint: Option<String>,
    pub attempts: u8,
    /// Stable, allow-listed error code; never a raw network or URL error.
    pub error_code: Option<String>,
    /// App-owned relative path to the validated, remuxed output, if available.
    #[serde(default)]
    pub processed_file: Option<String>,
}

#[async_trait::async_trait]
pub trait DownloadBackend: Send + Sync {
    async fn run(&self, job: &DownloadJob) -> Result<JobState, PastaError>;
    async fn cancel(&self, job_id: &str) -> Result<(), PastaError>;
}

pub trait JobRepository: Send + Sync {
    fn save(&self, job: &DownloadJob) -> Result<(), PastaError>;
    fn get(&self, job_id: &str) -> Result<Option<DownloadJob>, PastaError>;
    fn list(&self) -> Result<Vec<DownloadJob>, PastaError>;
}

pub struct SqliteJobRepository {
    connection: Mutex<Connection>,
}

impl SqliteJobRepository {
    pub fn open(path: &Path) -> Result<Self, PastaError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| PastaError::Database(error.to_string()))?;
        }
        let connection =
            Connection::open(path).map_err(|error| PastaError::Database(error.to_string()))?;
        Self::initialize(connection)
    }

    pub fn in_memory() -> Result<Self, PastaError> {
        let connection = Connection::open_in_memory()
            .map_err(|error| PastaError::Database(error.to_string()))?;
        Self::initialize(connection)
    }

    fn initialize(connection: Connection) -> Result<Self, PastaError> {
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 CREATE TABLE IF NOT EXISTS download_jobs (
                    id TEXT PRIMARY KEY NOT NULL,
                    state TEXT NOT NULL,
                    job_json TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                 );",
            )
            .map_err(|error| PastaError::Database(error.to_string()))?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, PastaError> {
        self.connection
            .lock()
            .map_err(|_| PastaError::Database("job database lock is unavailable".into()))
    }
}

impl JobRepository for SqliteJobRepository {
    fn save(&self, job: &DownloadJob) -> Result<(), PastaError> {
        job.retry_policy.validate()?;
        validate_persistable_source_url(&job.source_url)?;
        let json =
            serde_json::to_string(job).map_err(|error| PastaError::Database(error.to_string()))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let connection = self.lock()?;
        let prior = connection
            .query_row(
                "SELECT job_json FROM download_jobs WHERE id = ?1",
                [&job.id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| PastaError::Database(error.to_string()))?;
        if let Some(prior_json) = prior {
            let prior_job: DownloadJob = serde_json::from_str(&prior_json)
                .map_err(|error| PastaError::Database(error.to_string()))?;
            if prior_job.state != job.state && !is_allowed_transition(prior_job.state, job.state) {
                return Err(PastaError::InvalidJobTransition);
            }
            connection
                .execute(
                    "UPDATE download_jobs SET state = ?2, job_json = ?3, updated_at = ?4 WHERE id = ?1",
                    params![job.id, serde_json::to_string(&job.state).unwrap_or_default(), json, now],
                )
                .map_err(|error| PastaError::Database(error.to_string()))?;
        } else {
            if job.state != JobState::Queued {
                return Err(PastaError::InvalidJobTransition);
            }
            connection
                .execute(
                    "INSERT INTO download_jobs (id, state, job_json, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                    params![job.id, serde_json::to_string(&job.state).unwrap_or_default(), json, now],
                )
                .map_err(|error| PastaError::Database(error.to_string()))?;
        }
        Ok(())
    }

    fn get(&self, job_id: &str) -> Result<Option<DownloadJob>, PastaError> {
        let connection = self.lock()?;
        let value = connection
            .query_row(
                "SELECT job_json FROM download_jobs WHERE id = ?1",
                [job_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| PastaError::Database(error.to_string()))?;
        value
            .map(|json| {
                serde_json::from_str(&json).map_err(|error| PastaError::Database(error.to_string()))
            })
            .transpose()
    }

    fn list(&self) -> Result<Vec<DownloadJob>, PastaError> {
        let connection = self.lock()?;
        let mut statement = connection
            .prepare("SELECT job_json FROM download_jobs ORDER BY created_at DESC, id DESC")
            .map_err(|error| PastaError::Database(error.to_string()))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| PastaError::Database(error.to_string()))?;
        rows.map(|row| {
            let json = row.map_err(|error| PastaError::Database(error.to_string()))?;
            serde_json::from_str(&json).map_err(|error| PastaError::Database(error.to_string()))
        })
        .collect()
    }
}

pub fn admit_job(
    inspection: &ManifestInspection,
    selection: TrackSelection,
) -> Result<DownloadJob, PastaError> {
    require_clear_media(inspection)?;
    if inspection.kind != ManifestKind::Hls {
        return Err(PastaError::UnsupportedDownload);
    }
    validate_persistable_source_url(&inspection.source_url)?;
    validate_track_selection(inspection, &selection)?;

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let id = format!("job-{timestamp:x}-{:x}-{sequence:x}", std::process::id());
    Ok(DownloadJob {
        id,
        source_url: inspection.source_url.clone(),
        selection,
        state: JobState::Queued,
        retry_policy: RetryPolicy::default(),
        checkpoint: None,
        attempts: 0,
        error_code: None,
        processed_file: None,
    })
}

pub fn validate_persistable_source_url(value: &str) -> Result<Url, PastaError> {
    let parsed = Url::parse(value).map_err(|_| PastaError::InvalidUrl)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(PastaError::UnsafeDownloadUrl);
    }
    Ok(parsed)
}

pub fn is_allowed_transition(from: JobState, to: JobState) -> bool {
    if from == to {
        return true;
    }
    match from {
        JobState::Queued => matches!(to, JobState::Resolving | JobState::Cancelled),
        JobState::Resolving => matches!(
            to,
            JobState::Downloading | JobState::Retrying | JobState::Failed | JobState::Cancelled
        ),
        JobState::Downloading => matches!(
            to,
            JobState::Resolving
                | JobState::Retrying
                | JobState::Completed
                | JobState::Failed
                | JobState::Cancelled
        ),
        JobState::Retrying => matches!(
            to,
            JobState::Resolving | JobState::Failed | JobState::Cancelled
        ),
        JobState::Processing => matches!(
            to,
            JobState::Completed | JobState::Failed | JobState::Cancelled
        ),
        JobState::Completed => to == JobState::Processing,
        JobState::Failed => false,
        JobState::Cancelled => false,
    }
}

fn validate_track_selection(
    inspection: &ManifestInspection,
    selection: &TrackSelection,
) -> Result<(), PastaError> {
    if selection.subtitle_track_ids.len() > 8 {
        return Err(PastaError::InvalidTrackSelection);
    }
    let requested = selection
        .video_track_ids
        .iter()
        .map(|id| (id, TrackKind::Video))
        .chain(
            selection
                .audio_track_ids
                .iter()
                .map(|id| (id, TrackKind::Audio)),
        )
        .chain(
            selection
                .subtitle_track_ids
                .iter()
                .map(|id| (id, TrackKind::Subtitle)),
        )
        .collect::<Vec<_>>();
    if requested.is_empty() {
        return Err(PastaError::InvalidTrackSelection);
    }
    let mut unique = std::collections::HashSet::new();
    for (id, kind) in requested {
        if !unique.insert(id.as_str()) {
            return Err(PastaError::InvalidTrackSelection);
        }
        let track = inspection.tracks.iter().find(|track| track.id == *id);
        if !track.is_some_and(|track| track.kind == kind && track.source_uri.is_some()) {
            return Err(PastaError::InvalidTrackSelection);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ManifestKind, ProtectionStatus, Track};

    fn inspection() -> ManifestInspection {
        ManifestInspection {
            source_url: "http://127.0.0.1/master.m3u8".into(),
            kind: ManifestKind::Hls,
            protection: ProtectionStatus::Clear,
            tracks: vec![Track {
                id: "video-1".into(),
                kind: TrackKind::Video,
                label: "360p".into(),
                language: None,
                bandwidth: None,
                width: Some(640),
                height: Some(360),
                codecs: None,
                source_uri: Some("video.m3u8".into()),
            }],
            warnings: vec![],
        }
    }

    fn selection() -> TrackSelection {
        TrackSelection {
            video_track_ids: vec!["video-1".into()],
            audio_track_ids: vec![],
            subtitle_track_ids: vec![],
        }
    }

    #[test]
    fn retry_backoff_is_exponential_and_capped() {
        let policy = RetryPolicy {
            max_attempts: 3,
            base_delay_seconds: 2,
            max_delay_seconds: 5,
        };
        assert_eq!(policy.delay_for_retry(1), Duration::from_secs(2));
        assert_eq!(policy.delay_for_retry(2), Duration::from_secs(4));
        assert_eq!(policy.delay_for_retry(3), Duration::from_secs(5));
        assert!(
            RetryPolicy {
                max_attempts: 6,
                base_delay_seconds: 1,
                max_delay_seconds: 10,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn admission_requires_real_tracks_and_non_secret_source_url() {
        let mut source = inspection();
        source.source_url = "https://media.test/master.m3u8?token=secret".into();
        assert!(matches!(
            admit_job(&source, selection()),
            Err(PastaError::UnsafeDownloadUrl)
        ));
        assert!(matches!(
            admit_job(
                &inspection(),
                TrackSelection {
                    video_track_ids: vec!["not-a-track".into()],
                    audio_track_ids: vec![],
                    subtitle_track_ids: vec![]
                }
            ),
            Err(PastaError::InvalidTrackSelection)
        ));
    }

    #[test]
    fn sqlite_repository_persists_jobs_and_rejects_invalid_transitions() {
        let repository = SqliteJobRepository::in_memory().unwrap();
        let job = admit_job(&inspection(), selection()).unwrap();
        repository.save(&job).unwrap();
        assert_eq!(repository.get(&job.id).unwrap(), Some(job.clone()));
        assert_eq!(repository.list().unwrap().len(), 1);

        let mut invalid = job.clone();
        invalid.state = JobState::Completed;
        assert!(matches!(
            repository.save(&invalid),
            Err(PastaError::InvalidJobTransition)
        ));

        let mut resolving = job.clone();
        resolving.state = JobState::Resolving;
        repository.save(&resolving).unwrap();
        assert_eq!(
            repository.get(&job.id).unwrap().unwrap().state,
            JobState::Resolving
        );
    }

    #[test]
    fn sqlite_jobs_survive_reopening_the_database() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("jobs.sqlite3");
        let job = admit_job(&inspection(), selection()).unwrap();
        {
            let repository = SqliteJobRepository::open(&path).unwrap();
            repository.save(&job).unwrap();
            let mut checkpointed = job.clone();
            checkpointed.state = JobState::Resolving;
            repository.save(&checkpointed).unwrap();
            checkpointed.state = JobState::Downloading;
            checkpointed.attempts = 1;
            checkpointed.checkpoint = Some(r#"{"version":1,"tracks":{"video-1":{"playlist_fingerprint":"abc","completed_segments":2}}}"#.into());
            repository.save(&checkpointed).unwrap();
        }
        let reopened = SqliteJobRepository::open(&path).unwrap();
        let saved = reopened.get(&job.id).unwrap().unwrap();
        assert_eq!(saved.state, JobState::Downloading);
        assert_eq!(saved.attempts, 1);
        assert!(
            saved
                .checkpoint
                .as_deref()
                .unwrap()
                .contains("completed_segments")
        );
    }
}
