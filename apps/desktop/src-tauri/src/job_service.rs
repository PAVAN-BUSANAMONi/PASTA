use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::media_processor::FfmpegMediaProcessor;
use pasta_core::{
    CLEAR_MEDIA_STORAGE_QUOTA_BYTES, ClearHlsDownloader, DownloadJob, JobRepository, JobState,
    ManifestInspection, PastaError, SqliteJobRepository, TrackSelection, admit_job,
    inspect_manifest_url,
};

#[derive(Clone, Copy, serde::Serialize)]
pub struct StorageUsage {
    used_bytes: u64,
    quota_bytes: u64,
}

#[derive(Clone)]
pub struct JobManager {
    repository: Arc<SqliteJobRepository>,
    downloader: ClearHlsDownloader,
    output_root: Arc<PathBuf>,
    active: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    active_processing: Arc<Mutex<Option<String>>>,
    media_processor: FfmpegMediaProcessor,
}

impl JobManager {
    pub fn open(database_path: &Path, output_root: &Path) -> Result<Self, PastaError> {
        std::fs::create_dir_all(output_root)
            .map_err(|error| PastaError::Database(error.to_string()))?;
        Ok(Self {
            repository: Arc::new(SqliteJobRepository::open(database_path)?),
            downloader: ClearHlsDownloader::new()?,
            output_root: Arc::new(output_root.to_path_buf()),
            active: Arc::new(Mutex::new(HashMap::new())),
            active_processing: Arc::new(Mutex::new(None)),
            media_processor: FfmpegMediaProcessor::new(output_root),
        })
    }

    pub async fn enqueue(
        &self,
        displayed_inspection: &ManifestInspection,
        selection: TrackSelection,
    ) -> Result<DownloadJob, PastaError> {
        if self
            .repository
            .list()?
            .iter()
            .filter(|job| !job.state.is_terminal())
            .count()
            >= 100
        {
            return Err(PastaError::UnsupportedDownload);
        }
        // The renderer is not trusted to assert a clear protection state. Fetch
        // and inspect again at the native boundary before admitting the job.
        let fresh_inspection = inspect_manifest_url(&displayed_inspection.source_url).await?;
        let job = admit_job(&fresh_inspection, selection)?;
        self.repository.save(&job)?;
        self.start(&job.id)?;
        Ok(job)
    }

    pub fn list(&self) -> Result<Vec<DownloadJob>, PastaError> {
        self.repository.list()
    }

    pub fn processed_file_path(&self, job_id: &str) -> Result<PathBuf, PastaError> {
        let job = self
            .repository
            .get(job_id)?
            .ok_or(PastaError::UnsupportedDownload)?;
        validated_processed_file_path(&self.output_root, &job)
    }

    pub fn storage_usage(&self) -> Result<StorageUsage, PastaError> {
        let used_bytes = directory_size(&self.output_root)
            .map_err(|_| PastaError::Database("storage usage is unavailable".into()))?;
        Ok(StorageUsage {
            used_bytes,
            quota_bytes: CLEAR_MEDIA_STORAGE_QUOTA_BYTES,
        })
    }

    pub fn processing_available(&self) -> bool {
        self.media_processor.available()
    }

    pub fn process_download(&self, job_id: &str) -> Result<DownloadJob, PastaError> {
        if !self.media_processor.available() {
            return Err(PastaError::UnsupportedDownload);
        }
        let mut job = self
            .repository
            .get(job_id)?
            .ok_or(PastaError::UnsupportedDownload)?;
        if job.state != JobState::Completed || job.processed_file.is_some() {
            return Err(PastaError::UnsupportedDownload);
        }

        let mut active = self
            .active
            .lock()
            .map_err(|_| PastaError::Database("job lock is unavailable".into()))?;
        let mut processing = self
            .active_processing
            .lock()
            .map_err(|_| PastaError::Database("job lock is unavailable".into()))?;
        if !active.is_empty() || processing.is_some() {
            return Err(PastaError::UnsupportedDownload);
        }

        job.state = JobState::Processing;
        job.error_code = None;
        self.repository.save(&job)?;
        let token = Arc::new(AtomicBool::new(false));
        active.insert(job_id.to_string(), token.clone());
        *processing = Some(job_id.to_string());
        drop(processing);
        drop(active);

        let manager = self.clone();
        let id = job_id.to_string();
        tauri::async_runtime::spawn(async move {
            manager.run_job(&id, token).await;
            if let Ok(mut active) = manager.active.lock() {
                active.remove(&id);
            }
            if let Ok(mut processing) = manager.active_processing.lock() {
                if processing.as_deref() == Some(&id) {
                    *processing = None;
                }
            }
            manager.start_next_pending();
        });
        self.repository
            .get(job_id)?
            .ok_or(PastaError::UnsupportedDownload)
    }

    pub fn cancel(&self, job_id: &str) -> Result<(), PastaError> {
        if let Some(token) = self
            .active
            .lock()
            .map_err(|_| PastaError::Database("job lock is unavailable".into()))?
            .get(job_id)
            .cloned()
        {
            token.store(true, Ordering::Relaxed);
            return Ok(());
        }
        let Some(mut job) = self.repository.get(job_id)? else {
            return Err(PastaError::UnsupportedDownload);
        };
        if !job.state.is_terminal() {
            job.state = JobState::Cancelled;
            job.error_code = Some("cancelled".into());
            self.repository.save(&job)?;
        }
        Ok(())
    }

    pub fn resume_pending(&self) -> Result<(), PastaError> {
        for job in self
            .repository
            .list()?
            .into_iter()
            .filter(|job| job.state.is_resumable())
        {
            self.start(&job.id)?;
        }
        Ok(())
    }

    fn start(&self, job_id: &str) -> Result<(), PastaError> {
        let Some(job) = self.repository.get(job_id)? else {
            return Err(PastaError::UnsupportedDownload);
        };
        let token = Arc::new(AtomicBool::new(false));
        {
            let mut active = self
                .active
                .lock()
                .map_err(|_| PastaError::Database("job lock is unavailable".into()))?;
            let mut processing = self
                .active_processing
                .lock()
                .map_err(|_| PastaError::Database("job lock is unavailable".into()))?;
            if processing.is_some() {
                return Ok(());
            }
            if active.contains_key(job_id) {
                return Ok(());
            }
            if job.state == JobState::Processing && !active.is_empty() {
                return Ok(());
            }
            if active.len() >= 2 {
                return Ok(());
            }
            if job.state == JobState::Processing {
                *processing = Some(job_id.to_string());
            }
            active.insert(job_id.to_string(), token.clone());
        }
        let manager = self.clone();
        let id = job_id.to_string();
        tauri::async_runtime::spawn(async move {
            manager.run_job(&id, token).await;
            if let Ok(mut active) = manager.active.lock() {
                active.remove(&id);
            }
            if let Ok(mut processing) = manager.active_processing.lock() {
                if processing.as_deref() == Some(&id) {
                    *processing = None;
                }
            }
            manager.start_next_pending();
        });
        Ok(())
    }

    fn start_next_pending(&self) {
        if self
            .active
            .lock()
            .map(|active| active.len() >= 2)
            .unwrap_or(true)
        {
            return;
        }
        let Ok(jobs) = self.repository.list() else {
            return;
        };
        for job in jobs.into_iter().filter(|job| job.state.is_resumable()) {
            if self.start(&job.id).is_err() {
                continue;
            }
            if self
                .active
                .lock()
                .map(|active| active.len() >= 2)
                .unwrap_or(true)
            {
                break;
            }
        }
    }

    async fn run_job(&self, job_id: &str, cancelled: Arc<AtomicBool>) {
        let Ok(Some(mut job)) = self.repository.get(job_id) else {
            return;
        };
        if job.state.is_terminal() {
            return;
        }
        if job.state == JobState::Processing {
            self.run_processing(&mut job, cancelled).await;
            return;
        }

        // A process may have exited while a job was active. Re-enter through
        // Resolving so persisted checkpoints are validated before resuming.
        job.state = JobState::Resolving;
        job.error_code = None;
        if self.repository.save(&job).is_err() {
            return;
        }

        loop {
            if cancelled.load(Ordering::Relaxed) {
                job.state = JobState::Cancelled;
                job.error_code = Some("cancelled".into());
                let _ = self.repository.save(&job);
                return;
            }
            if job.attempts >= job.retry_policy.max_attempts {
                job.state = JobState::Failed;
                job.error_code.get_or_insert_with(|| "attempt_limit".into());
                let _ = self.repository.save(&job);
                return;
            }

            job.attempts += 1;
            job.state = JobState::Downloading;
            job.error_code = None;
            if self.repository.save(&job).is_err() {
                return;
            }

            let repository = self.repository.clone();
            let result = self
                .downloader
                .download_job(
                    &mut job,
                    &self.output_root,
                    cancelled.clone(),
                    move |progress| repository.save(progress),
                )
                .await;

            match result {
                Ok(()) => {
                    job.state = JobState::Completed;
                    job.error_code = None;
                    let _ = self.repository.save(&job);
                    return;
                }
                Err(failure) if failure.cancelled => {
                    job.state = JobState::Cancelled;
                    job.error_code = Some("cancelled".into());
                    let _ = self.repository.save(&job);
                    return;
                }
                Err(failure) => {
                    job.error_code = Some(failure.code.into());
                    if !failure.retryable || job.attempts >= job.retry_policy.max_attempts {
                        job.state = JobState::Failed;
                        let _ = self.repository.save(&job);
                        return;
                    }
                    job.state = JobState::Retrying;
                    if self.repository.save(&job).is_err() {
                        return;
                    }
                    let delay = job.retry_policy.delay_for_retry(job.attempts);
                    if wait_or_cancel(delay, &cancelled).await {
                        job.state = JobState::Cancelled;
                        job.error_code = Some("cancelled".into());
                        let _ = self.repository.save(&job);
                        return;
                    }
                    job.state = JobState::Resolving;
                    if self.repository.save(&job).is_err() {
                        return;
                    }
                }
            }
        }
    }

    async fn run_processing(&self, job: &mut DownloadJob, cancelled: Arc<AtomicBool>) {
        let processor = self.media_processor.clone();
        let processing_job = job.clone();
        let processing_token = cancelled.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            processor.process(&processing_job, &processing_token)
        })
        .await;
        match outcome {
            Ok(Ok(relative_file)) => {
                job.processed_file = Some(relative_file);
                job.state = JobState::Completed;
                job.error_code = None;
                let _ = self.repository.save(job);
            }
            Ok(Err(failure)) if failure.cancelled => {
                job.state = JobState::Cancelled;
                job.error_code = Some(failure.code.into());
                let _ = self.repository.save(job);
            }
            Ok(Err(failure)) => {
                job.state = JobState::Failed;
                job.error_code = Some(failure.code.into());
                let _ = self.repository.save(job);
            }
            Err(_) => {
                job.state = JobState::Failed;
                job.error_code = Some("processing_failed".into());
                let _ = self.repository.save(job);
            }
        }
    }
}

fn validated_processed_file_path(
    output_root: &Path,
    job: &DownloadJob,
) -> Result<PathBuf, PastaError> {
    if job.state != JobState::Completed
        || job.id.is_empty()
        || !job
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || job.processed_file.as_deref() != Some(format!("{}/clear-media.mkv", job.id).as_str())
    {
        return Err(PastaError::UnsupportedDownload);
    }

    let root = std::fs::canonicalize(output_root).map_err(|_| PastaError::UnsupportedDownload)?;
    let job_dir = root.join(&job.id);
    let job_metadata =
        std::fs::symlink_metadata(&job_dir).map_err(|_| PastaError::UnsupportedDownload)?;
    if job_metadata.file_type().is_symlink() || !job_metadata.is_dir() {
        return Err(PastaError::UnsupportedDownload);
    }
    let job_dir = std::fs::canonicalize(job_dir).map_err(|_| PastaError::UnsupportedDownload)?;
    if job_dir.parent() != Some(root.as_path()) {
        return Err(PastaError::UnsupportedDownload);
    }

    let output = job_dir.join("clear-media.mkv");
    let output_metadata =
        std::fs::symlink_metadata(&output).map_err(|_| PastaError::UnsupportedDownload)?;
    if output_metadata.file_type().is_symlink()
        || !output_metadata.is_file()
        || output_metadata.len() == 0
    {
        return Err(PastaError::UnsupportedDownload);
    }
    let output = std::fs::canonicalize(output).map_err(|_| PastaError::UnsupportedDownload)?;
    if output.parent() != Some(job_dir.as_path()) || !output.starts_with(&root) {
        return Err(PastaError::UnsupportedDownload);
    }
    Ok(output)
}

fn directory_size(path: &Path) -> Result<u64, std::io::Error> {
    let mut total = 0_u64;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let metadata = std::fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::other(
                "storage tree contains a symbolic link",
            ));
        }
        if metadata.is_dir() {
            total = total.saturating_add(directory_size(&entry.path())?);
        } else if metadata.is_file() {
            total = total.saturating_add(metadata.len());
        } else {
            return Err(std::io::Error::other(
                "storage tree contains an unsupported file",
            ));
        }
    }
    Ok(total)
}

async fn wait_or_cancel(delay: Duration, token: &AtomicBool) -> bool {
    let deadline = tokio::time::Instant::now() + delay;
    loop {
        if token.load(Ordering::Relaxed) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(
            Duration::from_millis(40)
                .min(deadline.saturating_duration_since(tokio::time::Instant::now())),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use pasta_core::{DownloadJob, JobState, RetryPolicy, TrackSelection, inspect_manifest_url};

    use super::{JobManager, validated_processed_file_path};

    fn completed_job(id: &str) -> DownloadJob {
        DownloadJob {
            id: id.into(),
            source_url: "http://127.0.0.1:4174/master.m3u8".into(),
            selection: TrackSelection {
                video_track_ids: vec!["video-1".into()],
                audio_track_ids: vec!["audio-1".into()],
                subtitle_track_ids: vec![],
            },
            state: JobState::Completed,
            retry_policy: RetryPolicy::default(),
            checkpoint: None,
            attempts: 1,
            error_code: None,
            processed_file: Some(format!("{id}/clear-media.mkv")),
        }
    }

    #[test]
    fn processed_file_path_only_allows_completed_app_output() {
        let scratch = tempfile::tempdir().unwrap();
        let id = "job-1";
        let job_dir = scratch.path().join(id);
        std::fs::create_dir_all(&job_dir).unwrap();
        let file = job_dir.join("clear-media.mkv");
        std::fs::write(&file, b"test media").unwrap();

        let job = completed_job(id);
        assert_eq!(
            validated_processed_file_path(scratch.path(), &job).unwrap(),
            std::fs::canonicalize(file).unwrap()
        );

        let mut incomplete = job.clone();
        incomplete.state = JobState::Processing;
        assert!(validated_processed_file_path(scratch.path(), &incomplete).is_err());

        let mut forged = job;
        forged.processed_file = Some("../../outside.mkv".into());
        assert!(validated_processed_file_path(scratch.path(), &forged).is_err());
    }

    #[test]
    fn processed_file_path_rejects_missing_output_and_symlinks_where_available() {
        let scratch = tempfile::tempdir().unwrap();
        let id = "job-2";
        let job_dir = scratch.path().join(id);
        std::fs::create_dir_all(&job_dir).unwrap();
        let job = completed_job(id);
        assert!(validated_processed_file_path(scratch.path(), &job).is_err());

        let outside = scratch.path().join("outside.mkv");
        std::fs::write(&outside, b"not app output").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, job_dir.join("clear-media.mkv")).unwrap();
        assert!(validated_processed_file_path(scratch.path(), &job).is_err());
    }

    /// Manual end-to-end smoke test against the controlled Node fixture server:
    /// `pnpm demo:serve`, then `cargo test -p pasta-desktop --lib phase2_fixture_queue_download_smoke -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "requires the local clear-HLS fixture server on 127.0.0.1:4174"]
    async fn phase2_fixture_queue_download_smoke() {
        let scratch = tempfile::tempdir().unwrap();
        let manager = JobManager::open(
            &scratch.path().join("jobs.sqlite3"),
            &scratch.path().join("downloads"),
        )
        .unwrap();
        let inspection = inspect_manifest_url("http://127.0.0.1:4174/master.m3u8")
            .await
            .unwrap();
        let job = manager
            .enqueue(
                &inspection,
                TrackSelection {
                    video_track_ids: vec!["video-1".into()],
                    audio_track_ids: vec!["audio-1".into()],
                    subtitle_track_ids: vec!["subtitles-1".into()],
                },
            )
            .await
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let current = manager
                .list()
                .unwrap()
                .into_iter()
                .find(|saved| saved.id == job.id)
                .unwrap();
            if current.state.is_terminal() {
                assert_eq!(
                    current.state,
                    JobState::Completed,
                    "job ended with {:?}",
                    current.error_code
                );
                assert_eq!(current.attempts, 1);
                assert_eq!(
                    std::fs::read_dir(
                        scratch
                            .path()
                            .join("downloads")
                            .join(&job.id)
                            .join("video-1")
                    )
                    .unwrap()
                    .count(),
                    3
                );
                assert_eq!(
                    std::fs::read_dir(
                        scratch
                            .path()
                            .join("downloads")
                            .join(&job.id)
                            .join("audio-1")
                    )
                    .unwrap()
                    .count(),
                    4
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "job did not finish: {:?}",
                current.state
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let process_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if manager.process_download(&job.id).is_ok() {
                break;
            }
            assert!(
                Instant::now() < process_deadline,
                "completed job could not enter local processing"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let process_deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let current = manager
                .list()
                .unwrap()
                .into_iter()
                .find(|saved| saved.id == job.id)
                .unwrap();
            if current.state.is_terminal() && current.state != JobState::Processing {
                assert_eq!(
                    current.state,
                    JobState::Completed,
                    "processing ended with {:?}",
                    current.error_code
                );
                let expected_file = format!("{}/clear-media.mkv", job.id);
                assert_eq!(
                    current.processed_file.as_deref(),
                    Some(expected_file.as_str())
                );
                assert!(
                    std::fs::metadata(
                        scratch
                            .path()
                            .join("downloads")
                            .join(&job.id)
                            .join("clear-media.mkv")
                    )
                    .unwrap()
                    .len()
                        > 0
                );
                assert!(
                    std::fs::metadata(
                        scratch
                            .path()
                            .join("downloads")
                            .join(&job.id)
                            .join("subtitle-subtitles-1.vtt")
                    )
                    .unwrap()
                    .len()
                        > 0
                );
                break;
            }
            assert!(
                Instant::now() < process_deadline,
                "job did not finish processing: {:?}",
                current.state
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
