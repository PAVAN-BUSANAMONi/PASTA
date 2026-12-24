use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool, atomic::Ordering},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    DownloadJob, JobState, ManifestKind, PastaError, ProtectionStatus, Track, TrackKind,
    analyze_manifest_text, validate_persistable_source_url,
};

const MAX_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_SEGMENT_BYTES: usize = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
pub const CLEAR_MEDIA_STORAGE_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const MAX_SEGMENTS_PER_TRACK: usize = 10_000;

#[derive(Debug)]
pub struct DownloadFailure {
    pub code: &'static str,
    pub retryable: bool,
    pub cancelled: bool,
}

impl DownloadFailure {
    fn fatal(code: &'static str) -> Self {
        Self {
            code,
            retryable: false,
            cancelled: false,
        }
    }

    fn retryable(code: &'static str) -> Self {
        Self {
            code,
            retryable: true,
            cancelled: false,
        }
    }

    fn cancelled() -> Self {
        Self {
            code: "cancelled",
            retryable: false,
            cancelled: true,
        }
    }
}

#[derive(Clone)]
pub struct ClearHlsDownloader {
    client: reqwest::Client,
    storage_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ClearHlsDownloader {
    pub fn new() -> Result<Self, PastaError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            // Do not follow redirects: each request must remain on the
            // inspection-admitted origin.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| PastaError::UnsupportedDownload)?;
        Ok(Self {
            client,
            storage_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub async fn download_job<F>(
        &self,
        job: &mut DownloadJob,
        output_root: &Path,
        cancelled: Arc<AtomicBool>,
        mut checkpoint_saved: F,
    ) -> Result<(), DownloadFailure>
    where
        F: FnMut(&DownloadJob) -> Result<(), PastaError>,
    {
        if job.state != JobState::Downloading {
            return Err(DownloadFailure::fatal("invalid_job_state"));
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(DownloadFailure::cancelled());
        }
        let source = validate_persistable_source_url(&job.source_url)
            .map_err(|_| DownloadFailure::fatal("unsafe_source_url"))?;
        let master_body = self
            .fetch_text(&job.source_url, &source, &cancelled)
            .await?;
        let master = analyze_manifest_text(&job.source_url, &master_body)
            .map_err(|_| DownloadFailure::fatal("invalid_manifest"))?;
        if master.kind != ManifestKind::Hls || master.protection != ProtectionStatus::Clear {
            return Err(DownloadFailure::fatal("protected_or_unsupported_media"));
        }
        if master.tracks.is_empty() {
            return Err(DownloadFailure::fatal("unsupported_media_playlist"));
        }

        let selected = selected_tracks(&master.tracks, &job.selection)
            .map_err(|_| DownloadFailure::fatal("invalid_track_selection"))?;
        let output_root = prepare_output_root(output_root)
            .map_err(|_| DownloadFailure::fatal("destination_error"))?;
        let job_dir = prepare_child_directory(&output_root, &job.id)
            .map_err(|_| DownloadFailure::fatal("destination_error"))?;
        let job_bytes =
            directory_size(&job_dir).map_err(|_| DownloadFailure::fatal("destination_error"))?;
        let storage_bytes = directory_size(&output_root)
            .map_err(|_| DownloadFailure::fatal("destination_error"))?;
        if job_bytes > MAX_TOTAL_BYTES {
            return Err(DownloadFailure::fatal("download_size_limit"));
        }
        if storage_bytes > CLEAR_MEDIA_STORAGE_QUOTA_BYTES {
            return Err(DownloadFailure::fatal("storage_quota_exceeded"));
        }
        let mut checkpoint = parse_checkpoint(job.checkpoint.as_deref())
            .map_err(|_| DownloadFailure::fatal("invalid_checkpoint"))?;

        for track in selected {
            if cancelled.load(Ordering::Relaxed) {
                return Err(DownloadFailure::cancelled());
            }
            self.download_track(
                job,
                track,
                &source,
                &job_dir,
                &cancelled,
                &mut checkpoint,
                &mut checkpoint_saved,
            )
            .await?;
        }
        Ok(())
    }

    async fn download_track<F>(
        &self,
        job: &mut DownloadJob,
        track: &Track,
        source: &Url,
        job_dir: &Path,
        cancelled: &Arc<AtomicBool>,
        checkpoint: &mut JobCheckpoint,
        checkpoint_saved: &mut F,
    ) -> Result<(), DownloadFailure>
    where
        F: FnMut(&DownloadJob) -> Result<(), PastaError>,
    {
        if !safe_component(&track.id) {
            return Err(DownloadFailure::fatal("invalid_track_selection"));
        }
        let playlist_url =
            resolve_same_origin(source, track.source_uri.as_deref().unwrap_or_default())?;
        let playlist_body = self
            .fetch_text(playlist_url.as_str(), source, cancelled)
            .await?;
        let inspection = analyze_manifest_text(playlist_url.as_str(), &playlist_body)
            .map_err(|_| DownloadFailure::fatal("invalid_media_playlist"))?;
        if inspection.protection != ProtectionStatus::Clear {
            return Err(DownloadFailure::fatal("protected_media"));
        }

        let segments = parse_media_playlist(&playlist_body, &playlist_url, source)?;
        let subtitle_durations = if track.kind == TrackKind::Subtitle {
            Some(parse_subtitle_playlist_durations(
                &playlist_body,
                segments.len(),
            )?)
        } else {
            None
        };
        let fingerprint = playlist_fingerprint(&playlist_body);
        let progress = checkpoint
            .tracks
            .entry(track.id.clone())
            .or_insert(TrackCheckpoint {
                playlist_fingerprint: fingerprint.clone(),
                completed_segments: 0,
                segment_sha256: Vec::new(),
                subtitle_playlist_sha256: None,
            });
        if progress.playlist_fingerprint != fingerprint
            || progress.completed_segments > segments.len()
        {
            return Err(DownloadFailure::fatal("playlist_changed"));
        }

        let track_dir = prepare_child_directory(job_dir, &track.id)
            .map_err(|_| DownloadFailure::fatal("destination_error"))?;
        // If a crash occurred after an atomic file move but before checkpoint
        // persistence, only the contiguous, persisted prefix is trusted.
        let mut confirmed = progress.completed_segments;
        let mut hashes = progress.segment_sha256.clone();
        for index in 0..confirmed {
            let existing = track_dir.join(segment_name_for_kind(index, track.kind));
            if !existing.is_file()
                || fs::symlink_metadata(&existing)
                    .map(|meta| meta.file_type().is_symlink())
                    .unwrap_or(true)
            {
                confirmed = index;
                break;
            }
            let existing_bytes = fs::metadata(&existing)
                .map_err(|_| DownloadFailure::fatal("destination_error"))?
                .len();
            if existing_bytes > MAX_SEGMENT_BYTES as u64 {
                return Err(DownloadFailure::fatal("segment_too_large"));
            }
            let checksum = checksum_file_sha256(&existing)
                .map_err(|_| DownloadFailure::fatal("destination_error"))?;
            if hashes
                .get(index)
                .is_some_and(|expected| expected != &checksum)
            {
                return Err(DownloadFailure::fatal("checksum_mismatch"));
            }
            if hashes.len() == index {
                hashes.push(checksum);
            }
        }
        hashes.truncate(confirmed);
        progress.completed_segments = confirmed;
        progress.segment_sha256 = hashes;
        checkpoint
            .tracks
            .get_mut(&track.id)
            .expect("inserted above")
            .completed_segments = confirmed;
        save_checkpoint(job, checkpoint, checkpoint_saved)?;

        for (index, segment_url) in segments.iter().enumerate().skip(confirmed) {
            if cancelled.load(Ordering::Relaxed) {
                return Err(DownloadFailure::cancelled());
            }
            let response = tokio::select! {
                response = self.client.get(segment_url.clone()).send() => response.map_err(|_| DownloadFailure::retryable("network_error"))?,
                _ = wait_for_cancel(cancelled.clone()) => return Err(DownloadFailure::cancelled()),
            };
            if !response.status().is_success() {
                let retryable =
                    response.status().is_server_error() || response.status().as_u16() == 429;
                return Err(if retryable {
                    DownloadFailure::retryable("http_error")
                } else {
                    DownloadFailure::fatal("http_error")
                });
            }
            if !response.url().origin().eq(&source.origin()) {
                return Err(DownloadFailure::fatal("origin_mismatch"));
            }
            if !is_media_content_type(
                response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok()),
                track.kind,
            ) {
                return Err(DownloadFailure::fatal("invalid_content_type"));
            }
            if response
                .content_length()
                .is_some_and(|length| length > MAX_SEGMENT_BYTES as u64)
            {
                return Err(DownloadFailure::fatal("segment_too_large"));
            }
            let body = read_bounded_body(response, MAX_SEGMENT_BYTES, cancelled).await?;
            if body.is_empty() {
                return Err(DownloadFailure::fatal("invalid_segment_size"));
            }
            if track.kind == TrackKind::Subtitle {
                validate_webvtt_segment(&body)?;
            }
            let _storage_guard = self.storage_lock.lock().await;
            let current_job_bytes =
                directory_size(job_dir).map_err(|_| DownloadFailure::fatal("destination_error"))?;
            if current_job_bytes.saturating_add(body.len() as u64) > MAX_TOTAL_BYTES {
                return Err(DownloadFailure::fatal("download_size_limit"));
            }
            let output_root = job_dir
                .parent()
                .ok_or_else(|| DownloadFailure::fatal("destination_error"))?;
            let current_storage_bytes = directory_size(output_root)
                .map_err(|_| DownloadFailure::fatal("destination_error"))?;
            if current_storage_bytes.saturating_add(body.len() as u64)
                > CLEAR_MEDIA_STORAGE_QUOTA_BYTES
            {
                return Err(DownloadFailure::fatal("storage_quota_exceeded"));
            }
            let filename = segment_name_for_kind(index, track.kind);
            let destination = track_dir.join(&filename);
            let partial = track_dir.join(format!("{filename}.part"));
            write_segment_atomically(&partial, &destination, &body)
                .map_err(|_| DownloadFailure::fatal("destination_error"))?;
            let track_progress = checkpoint
                .tracks
                .get_mut(&track.id)
                .expect("inserted above");
            track_progress.completed_segments = index + 1;
            track_progress.segment_sha256.push(checksum_sha256(&body));
            save_checkpoint(job, checkpoint, checkpoint_saved)?;
        }
        if let Some(durations) = subtitle_durations {
            let playlist = build_local_subtitle_playlist(&durations);
            let playlist_path = track_dir.join("index.m3u8");
            let partial_path = track_dir.join("index.m3u8.part");
            write_segment_atomically(&partial_path, &playlist_path, playlist.as_bytes())
                .map_err(|_| DownloadFailure::fatal("destination_error"))?;
            checkpoint
                .tracks
                .get_mut(&track.id)
                .expect("inserted above")
                .subtitle_playlist_sha256 = Some(checksum_sha256(playlist.as_bytes()));
            save_checkpoint(job, checkpoint, checkpoint_saved)?;
        }
        Ok(())
    }

    async fn fetch_text(
        &self,
        url: &str,
        origin: &Url,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<String, DownloadFailure> {
        let requested = validate_persistable_source_url(url)
            .map_err(|_| DownloadFailure::fatal("unsafe_source_url"))?;
        if !requested.origin().eq(&origin.origin()) {
            return Err(DownloadFailure::fatal("origin_mismatch"));
        }
        let response = tokio::select! {
            response = self.client.get(requested).send() => response.map_err(|_| DownloadFailure::retryable("network_error"))?,
            _ = wait_for_cancel(cancelled.clone()) => return Err(DownloadFailure::cancelled()),
        };
        if !response.status().is_success() {
            let retryable =
                response.status().is_server_error() || response.status().as_u16() == 429;
            return Err(if retryable {
                DownloadFailure::retryable("http_error")
            } else {
                DownloadFailure::fatal("http_error")
            });
        }
        if !response.url().origin().eq(&origin.origin()) {
            return Err(DownloadFailure::fatal("origin_mismatch"));
        }
        if !is_playlist_content_type(
            response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        ) {
            return Err(DownloadFailure::fatal("invalid_content_type"));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_PLAYLIST_BYTES as u64)
        {
            return Err(DownloadFailure::fatal("playlist_too_large"));
        }
        let bytes = read_bounded_body(response, MAX_PLAYLIST_BYTES, cancelled).await?;
        String::from_utf8(bytes).map_err(|_| DownloadFailure::fatal("invalid_manifest"))
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct JobCheckpoint {
    version: u8,
    tracks: BTreeMap<String, TrackCheckpoint>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct TrackCheckpoint {
    playlist_fingerprint: String,
    completed_segments: usize,
    #[serde(default)]
    segment_sha256: Vec<String>,
    #[serde(default)]
    subtitle_playlist_sha256: Option<String>,
}

fn parse_checkpoint(value: Option<&str>) -> Result<JobCheckpoint, ()> {
    match value {
        None => Ok(JobCheckpoint {
            version: 1,
            tracks: BTreeMap::new(),
        }),
        Some(value) => {
            let checkpoint: JobCheckpoint = serde_json::from_str(value).map_err(|_| ())?;
            if checkpoint.version != 1 {
                return Err(());
            }
            Ok(checkpoint)
        }
    }
}

fn save_checkpoint<F>(
    job: &mut DownloadJob,
    checkpoint: &JobCheckpoint,
    callback: &mut F,
) -> Result<(), DownloadFailure>
where
    F: FnMut(&DownloadJob) -> Result<(), PastaError>,
{
    job.checkpoint = Some(
        serde_json::to_string(checkpoint)
            .map_err(|_| DownloadFailure::fatal("invalid_checkpoint"))?,
    );
    callback(job).map_err(|_| DownloadFailure::fatal("job_database_error"))
}

fn selected_tracks<'a>(
    tracks: &'a [Track],
    selection: &crate::TrackSelection,
) -> Result<Vec<&'a Track>, ()> {
    let ids = selection
        .video_track_ids
        .iter()
        .chain(&selection.audio_track_ids)
        .chain(&selection.subtitle_track_ids)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Err(());
    }
    ids.into_iter()
        .map(|id| {
            tracks
                .iter()
                .find(|track| track.id == *id && track.source_uri.is_some())
                .ok_or(())
        })
        .collect()
}

fn parse_media_playlist(
    body: &str,
    playlist_url: &Url,
    origin: &Url,
) -> Result<Vec<Url>, DownloadFailure> {
    if body.lines().next().map(str::trim) != Some("#EXTM3U") {
        return Err(DownloadFailure::fatal("invalid_media_playlist"));
    }
    if body.contains("#EXT-X-BYTERANGE")
        || body.contains("#EXT-X-MAP")
        || body.contains("#EXT-X-PART")
        || body.contains("#EXT-X-PRELOAD-HINT")
    {
        return Err(DownloadFailure::fatal("unsupported_hls_feature"));
    }
    let mut segments = Vec::new();
    let mut end_list = false;
    for line in body.lines().map(str::trim) {
        if line.eq_ignore_ascii_case("#EXT-X-ENDLIST") {
            end_list = true;
        } else if line.starts_with('#') || line.is_empty() {
            continue;
        } else {
            segments.push(resolve_same_origin(playlist_url, line)?);
            if segments.len() > MAX_SEGMENTS_PER_TRACK {
                return Err(DownloadFailure::fatal("segment_count_limit"));
            }
        }
    }
    if !end_list || segments.is_empty() {
        return Err(DownloadFailure::fatal("live_or_empty_playlist"));
    }
    if !playlist_url.origin().eq(&origin.origin()) {
        return Err(DownloadFailure::fatal("origin_mismatch"));
    }
    Ok(segments)
}

fn parse_subtitle_playlist_durations(
    body: &str,
    segment_count: usize,
) -> Result<Vec<String>, DownloadFailure> {
    let mut durations = Vec::new();
    let mut pending_duration = false;
    let mut end_list = false;
    if body.lines().next().map(str::trim) != Some("#EXTM3U") {
        return Err(DownloadFailure::fatal("invalid_subtitle_playlist"));
    }
    for line in body.lines().map(str::trim).skip(1) {
        if line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("#EXTINF:") {
            if pending_duration {
                return Err(DownloadFailure::fatal("invalid_subtitle_playlist"));
            }
            let duration = value.split(',').next().unwrap_or_default().trim();
            let seconds = duration
                .parse::<f64>()
                .map_err(|_| DownloadFailure::fatal("invalid_subtitle_playlist"))?;
            if !seconds.is_finite() || seconds <= 0.0 || seconds > 3600.0 {
                return Err(DownloadFailure::fatal("invalid_subtitle_playlist"));
            }
            durations.push(duration.to_string());
            pending_duration = true;
        } else if line == "#EXT-X-ENDLIST" {
            end_list = true;
        } else if line.starts_with('#') {
            let supported = line.starts_with("#EXT-X-VERSION:")
                || line.starts_with("#EXT-X-TARGETDURATION:")
                || line.starts_with("#EXT-X-MEDIA-SEQUENCE:")
                || line == "#EXT-X-PLAYLIST-TYPE:VOD"
                || line == "#EXT-X-INDEPENDENT-SEGMENTS";
            if !supported {
                return Err(DownloadFailure::fatal("unsupported_subtitle_playlist"));
            }
        } else {
            if !pending_duration {
                return Err(DownloadFailure::fatal("invalid_subtitle_playlist"));
            }
            pending_duration = false;
        }
    }
    if pending_duration || !end_list || durations.len() != segment_count || durations.is_empty() {
        return Err(DownloadFailure::fatal("invalid_subtitle_playlist"));
    }
    Ok(durations)
}

fn build_local_subtitle_playlist(durations: &[String]) -> String {
    let target_duration = durations
        .iter()
        .filter_map(|duration| duration.parse::<f64>().ok())
        .fold(1.0_f64, f64::max)
        .ceil() as u64;
    let mut output = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{target_duration}\n#EXT-X-PLAYLIST-TYPE:VOD\n"
    );
    for (index, duration) in durations.iter().enumerate() {
        output.push_str(&format!(
            "#EXTINF:{duration},\n{}\n",
            subtitle_segment_name(index)
        ));
    }
    output.push_str("#EXT-X-ENDLIST\n");
    output
}

fn validate_webvtt_segment(bytes: &[u8]) -> Result<(), DownloadFailure> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DownloadFailure::fatal("invalid_subtitle_segment"))?;
    let text = text.trim_start_matches('\u{feff}');
    if !text.starts_with("WEBVTT") || bytes.contains(&0) {
        return Err(DownloadFailure::fatal("invalid_subtitle_segment"));
    }
    Ok(())
}

fn resolve_same_origin(base: &Url, reference: &str) -> Result<Url, DownloadFailure> {
    let joined = base
        .join(reference)
        .map_err(|_| DownloadFailure::fatal("invalid_media_playlist"))?;
    let checked = validate_persistable_source_url(joined.as_str())
        .map_err(|_| DownloadFailure::fatal("unsafe_source_url"))?;
    if !checked.origin().eq(&base.origin()) {
        return Err(DownloadFailure::fatal("origin_mismatch"));
    }
    Ok(checked)
}

fn is_playlist_content_type(value: Option<&str>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let media_type = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        media_type.as_str(),
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
            | "text/plain"
    )
}

fn is_media_content_type(value: Option<&str>, kind: TrackKind) -> bool {
    let Some(value) = value else {
        return false;
    };
    let media_type = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        media_type.as_str(),
        "video/mp2t"
            | "audio/mp2t"
            | "application/mp2t"
            | "application/octet-stream"
            | "binary/octet-stream"
    ) || (kind == TrackKind::Subtitle
        && matches!(
            media_type.as_str(),
            "text/vtt" | "application/vtt" | "text/plain"
        ))
}

fn playlist_fingerprint(playlist: &str) -> String {
    // Stable non-cryptographic fingerprint for detecting changed playlist
    // layouts during resume; it is not used to authenticate media.
    let hash = playlist.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn prepare_output_root(root: &Path) -> Result<PathBuf, std::io::Error> {
    fs::create_dir_all(root)?;
    let canonical = fs::canonicalize(root)?;
    if !fs::metadata(&canonical)?.is_dir() {
        return Err(std::io::Error::other("output root is not a directory"));
    }
    Ok(canonical)
}

fn prepare_child_directory(parent: &Path, component: &str) -> Result<PathBuf, std::io::Error> {
    if !safe_component(component) {
        return Err(std::io::Error::other("unsafe output path component"));
    }
    let path = parent.join(component);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(std::io::Error::other(
                "output directory is not a real directory",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&path)?,
        Err(error) => return Err(error),
    }
    Ok(path)
}

fn directory_size(path: &Path) -> Result<u64, std::io::Error> {
    let mut total = 0_u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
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

pub fn checksum_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn checksum_file_sha256(path: &Path) -> Result<String, std::io::Error> {
    let bytes = fs::read(path)?;
    Ok(checksum_sha256(&bytes))
}

fn segment_name(index: usize) -> String {
    format!("segment-{index:06}.bin")
}

fn subtitle_segment_name(index: usize) -> String {
    format!("segment-{index:06}.vtt")
}

fn segment_name_for_kind(index: usize, kind: TrackKind) -> String {
    if kind == TrackKind::Subtitle {
        subtitle_segment_name(index)
    } else {
        segment_name(index)
    }
}

fn write_segment_atomically(
    partial: &Path,
    destination: &Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    if let Ok(metadata) = fs::symlink_metadata(partial) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::other("unsafe partial output"));
        }
        fs::remove_file(partial)?;
    }
    if let Ok(metadata) = fs::symlink_metadata(destination) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::other("unsafe segment output"));
        }
        fs::remove_file(destination)?;
    }
    fs::write(partial, bytes)?;
    fs::rename(partial, destination)
}

async fn wait_for_cancel(cancelled: Arc<AtomicBool>) {
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    max_bytes: usize,
    cancelled: &Arc<AtomicBool>,
) -> Result<Vec<u8>, DownloadFailure> {
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk.map_err(|_| DownloadFailure::retryable("network_error"))?,
            _ = wait_for_cancel(cancelled.clone()) => return Err(DownloadFailure::cancelled()),
        };
        let Some(chunk) = chunk else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(DownloadFailure::fatal("response_size_limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::{Arc, Mutex, atomic::AtomicBool},
        thread::{self, JoinHandle},
    };

    use crate::{JobRepository, SqliteJobRepository, TrackKind, TrackSelection, admit_job};

    struct FixtureServer {
        url: String,
        stopped: Arc<AtomicBool>,
        requests: Arc<Mutex<HashMap<String, usize>>>,
        thread: Option<JoinHandle<()>>,
    }

    impl FixtureServer {
        fn start(protected_video: bool, bad_segment_type: bool) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let stopped = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(HashMap::new()));
            let worker_stopped = stopped.clone();
            let worker_requests = requests.clone();
            let thread = thread::spawn(move || {
                while !worker_stopped.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => handle_fixture_request(
                            stream,
                            protected_video,
                            bad_segment_type,
                            &worker_requests,
                        ),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(4))
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                url: format!("http://{address}/master.m3u8"),
                stopped,
                requests,
                thread: Some(thread),
            }
        }

        fn count(&self, path: &str) -> usize {
            *self.requests.lock().unwrap().get(path).unwrap_or(&0)
        }
    }

    impl Drop for FixtureServer {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn handle_fixture_request(
        mut stream: TcpStream,
        protected_video: bool,
        bad_segment_type: bool,
        requests: &Mutex<HashMap<String, usize>>,
    ) {
        let _ = stream.set_nonblocking(false);
        let mut request = [0_u8; 4096];
        let read = stream.read(&mut request).unwrap_or(0);
        let request_text = String::from_utf8_lossy(&request[..read]);
        let path = request_text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_string();
        *requests.lock().unwrap().entry(path.clone()).or_default() += 1;
        let (content_type, body) = match path.as_str() {
            "/master.m3u8" => (
                "application/vnd.apple.mpegurl",
                include_bytes!("../../../fixtures/clear-hls/master.m3u8").to_vec(),
            ),
            "/video-360.m3u8" if protected_video => {
                let text = include_str!("../../../fixtures/clear-hls/video-360.m3u8").replace(
                    "#EXTINF:2.000000,",
                    "#EXT-X-KEY:METHOD=AES-128,URI=\"local-key.bin\"\n#EXTINF:2.000000,",
                );
                ("application/vnd.apple.mpegurl", text.into_bytes())
            }
            "/video-360.m3u8" => (
                "application/vnd.apple.mpegurl",
                include_bytes!("../../../fixtures/clear-hls/video-360.m3u8").to_vec(),
            ),
            "/video-1080.m3u8" => (
                "application/vnd.apple.mpegurl",
                include_bytes!("../../../fixtures/clear-hls/video-1080.m3u8").to_vec(),
            ),
            "/audio-en.m3u8" => (
                "application/vnd.apple.mpegurl",
                include_bytes!("../../../fixtures/clear-hls/audio-en.m3u8").to_vec(),
            ),
            "/segment-360-000.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-360-000.ts").to_vec(),
            ),
            "/segment-360-001.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-360-001.ts").to_vec(),
            ),
            "/segment-360-002.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-360-002.ts").to_vec(),
            ),
            "/segment-1080-000.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-1080-000.ts").to_vec(),
            ),
            "/segment-1080-001.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-1080-001.ts").to_vec(),
            ),
            "/segment-1080-002.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-1080-002.ts").to_vec(),
            ),
            "/segment-audio-en-000.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-audio-en-000.ts").to_vec(),
            ),
            "/segment-audio-en-001.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-audio-en-001.ts").to_vec(),
            ),
            "/segment-audio-en-002.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-audio-en-002.ts").to_vec(),
            ),
            "/segment-audio-en-003.ts" => (
                segment_type(bad_segment_type),
                include_bytes!("../../../fixtures/clear-hls/segment-audio-en-003.ts").to_vec(),
            ),
            _ => ("text/plain", b"not found".to_vec()),
        };
        let status = if body == b"not found" {
            "404 Not Found"
        } else {
            "200 OK"
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(&body);
    }

    fn segment_type(bad: bool) -> &'static str {
        if bad { "text/plain" } else { "video/mp2t" }
    }

    fn selected_video_and_audio() -> TrackSelection {
        TrackSelection {
            video_track_ids: vec!["video-1".into()],
            audio_track_ids: vec!["audio-1".into()],
            subtitle_track_ids: vec![],
        }
    }

    #[test]
    fn selected_track_paths_reject_traversal_ids() {
        assert!(!safe_component("../outside"));
        assert!(!safe_component(""));
        assert!(safe_component("video-1"));
    }

    #[test]
    fn only_mpeg_ts_or_generic_binary_segments_are_accepted() {
        assert!(is_media_content_type(
            Some("video/mp2t; charset=binary"),
            TrackKind::Video
        ));
        assert!(is_media_content_type(
            Some("application/octet-stream"),
            TrackKind::Audio
        ));
        assert!(!is_media_content_type(Some("video/mp4"), TrackKind::Video));
        assert!(!is_media_content_type(Some("audio/aac"), TrackKind::Audio));
        assert!(is_media_content_type(
            Some("text/vtt; charset=utf-8"),
            TrackKind::Subtitle
        ));
        assert!(!is_media_content_type(Some("text/vtt"), TrackKind::Video));
    }

    #[test]
    fn subtitle_playlist_is_rebuilt_with_only_local_vtt_segments() {
        let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:2.5,\nhttps://example.test/caption-0.vtt?token=hidden\n#EXTINF:1.0,\ncaption-1.vtt\n#EXT-X-ENDLIST\n";
        let durations = parse_subtitle_playlist_durations(playlist, 2).unwrap();
        assert_eq!(
            build_local_subtitle_playlist(&durations),
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:2.5,\nsegment-000000.vtt\n#EXTINF:1.0,\nsegment-000001.vtt\n#EXT-X-ENDLIST\n"
        );
        assert!(!build_local_subtitle_playlist(&durations).contains("example.test"));
    }

    #[test]
    fn subtitle_playlist_rejects_discontinuities_and_mismatched_durations() {
        let discontinuity =
            "#EXTM3U\n#EXT-X-DISCONTINUITY\n#EXTINF:2,\ncaption.vtt\n#EXT-X-ENDLIST\n";
        assert_eq!(
            parse_subtitle_playlist_durations(discontinuity, 1)
                .unwrap_err()
                .code,
            "unsupported_subtitle_playlist"
        );
        let mismatch = "#EXTM3U\n#EXTINF:2,\ncaption.vtt\n#EXT-X-ENDLIST\n";
        assert!(parse_subtitle_playlist_durations(mismatch, 2).is_err());
    }

    #[test]
    fn webvtt_subtitle_segments_must_be_utf8_and_have_a_header() {
        assert!(validate_webvtt_segment(b"WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n").is_ok());
        assert!(validate_webvtt_segment(b"not subtitles").is_err());
        assert!(validate_webvtt_segment(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn playlist_parser_rejects_live_and_cross_origin_media() {
        let playlist_url = Url::parse("http://127.0.0.1/video.m3u8").unwrap();
        let origin = playlist_url.clone();
        assert!(matches!(
            parse_media_playlist("#EXTM3U\n#EXTINF:1,\nsegment.ts\n", &playlist_url, &origin),
            Err(DownloadFailure {
                code: "live_or_empty_playlist",
                ..
            })
        ));
        assert!(matches!(
            parse_media_playlist(
                "#EXTM3U\n#EXTINF:1,\nhttps://other.test/segment.ts\n#EXT-X-ENDLIST\n",
                &playlist_url,
                &origin
            ),
            Err(DownloadFailure {
                code: "origin_mismatch",
                ..
            })
        ));
    }

    #[test]
    fn query_bearing_segment_urls_are_not_persistable() {
        let playlist_url = Url::parse("http://127.0.0.1/video.m3u8").unwrap();
        assert!(matches!(
            parse_media_playlist(
                "#EXTM3U\n#EXTINF:1,\nsegment.ts?token=private\n#EXT-X-ENDLIST\n",
                &playlist_url,
                &playlist_url
            ),
            Err(DownloadFailure {
                code: "unsafe_source_url",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn local_clear_hls_fixture_downloads_selected_tracks_and_saves_secret_free_checkpoint() {
        let server = FixtureServer::start(false, false);
        let inspection = crate::inspect_manifest_url(&server.url).await.unwrap();
        assert_eq!(inspection.protection, ProtectionStatus::Clear);
        let mut job = admit_job(&inspection, selected_video_and_audio()).unwrap();
        let repository = SqliteJobRepository::in_memory().unwrap();
        repository.save(&job).unwrap();
        job.state = JobState::Resolving;
        repository.save(&job).unwrap();
        job.state = JobState::Downloading;
        job.attempts = 1;
        repository.save(&job).unwrap();

        let output = tempfile::tempdir().unwrap();
        let downloader = ClearHlsDownloader::new().unwrap();
        let result = downloader
            .download_job(
                &mut job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |progress| repository.save(progress),
            )
            .await;
        assert!(
            result.is_ok(),
            "download failed: {:?}; requests: {:?}",
            result.err(),
            server.requests.lock().unwrap()
        );

        let video_files = fs::read_dir(output.path().join(&job.id).join("video-1"))
            .unwrap()
            .count();
        let audio_files = fs::read_dir(output.path().join(&job.id).join("audio-1"))
            .unwrap()
            .count();
        assert_eq!(video_files, 3);
        assert_eq!(audio_files, 4);
        let checkpoint = job.checkpoint.as_deref().unwrap();
        assert!(!checkpoint.contains("127.0.0.1"));
        assert!(!checkpoint.contains("segment-"));
        assert!(checkpoint.contains("segment_sha256"));
        job.state = JobState::Completed;
        repository.save(&job).unwrap();
        assert_eq!(
            repository.get(&job.id).unwrap().unwrap().state,
            JobState::Completed
        );
    }

    #[tokio::test]
    async fn resume_uses_checkpoint_instead_of_redownloading_completed_segments() {
        let server = FixtureServer::start(false, false);
        let inspection = crate::inspect_manifest_url(&server.url).await.unwrap();
        let mut job = admit_job(&inspection, selected_video_and_audio()).unwrap();
        job.state = JobState::Resolving;
        let repository = SqliteJobRepository::in_memory().unwrap();
        job.state = JobState::Queued;
        repository.save(&job).unwrap();
        job.state = JobState::Resolving;
        repository.save(&job).unwrap();
        job.state = JobState::Downloading;
        job.attempts = 1;
        repository.save(&job).unwrap();
        let output = tempfile::tempdir().unwrap();
        let downloader = ClearHlsDownloader::new().unwrap();
        let mut callback_count = 0;
        let interrupted = downloader
            .download_job(
                &mut job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |progress| {
                    callback_count += 1;
                    if callback_count == 2 {
                        repository.save(progress)?;
                        Err(PastaError::Database("simulated interruption".into()))
                    } else {
                        repository.save(progress)
                    }
                },
            )
            .await;
        assert!(interrupted.is_err());
        assert_eq!(server.count("/segment-360-000.ts"), 1);

        let mut resumed_job = repository.get(&job.id).unwrap().unwrap();
        assert_eq!(resumed_job.checkpoint, job.checkpoint);

        downloader
            .download_job(
                &mut resumed_job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |progress| repository.save(progress),
            )
            .await
            .unwrap();
        assert_eq!(server.count("/segment-360-000.ts"), 1);
        assert_eq!(
            fs::read_dir(output.path().join(&resumed_job.id).join("video-1"))
                .unwrap()
                .count(),
            3
        );
    }

    #[tokio::test]
    async fn modified_checkpointed_segment_fails_sha256_validation() {
        let server = FixtureServer::start(false, false);
        let inspection = crate::inspect_manifest_url(&server.url).await.unwrap();
        let mut job = admit_job(&inspection, selected_video_and_audio()).unwrap();
        job.state = JobState::Downloading;
        let output = tempfile::tempdir().unwrap();
        let downloader = ClearHlsDownloader::new().unwrap();
        downloader
            .download_job(
                &mut job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |_| Ok(()),
            )
            .await
            .unwrap();

        let first_segment = output
            .path()
            .join(&job.id)
            .join("video-1")
            .join(segment_name(0));
        let mut modified = fs::read(&first_segment).unwrap();
        modified[0] ^= 0x01;
        fs::write(&first_segment, modified).unwrap();

        let failure = downloader
            .download_job(
                &mut job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |_| Ok(()),
            )
            .await
            .unwrap_err();
        assert_eq!(failure.code, "checksum_mismatch");
    }

    #[tokio::test]
    async fn protected_child_playlist_and_wrong_segment_mime_are_blocked() {
        let protected_server = FixtureServer::start(true, false);
        let inspection = crate::analyze_manifest_text(
            &protected_server.url,
            include_str!("../../../fixtures/clear-hls/master.m3u8"),
        )
        .unwrap();
        let mut job = admit_job(&inspection, selected_video_and_audio()).unwrap();
        job.state = JobState::Downloading;
        let output = tempfile::tempdir().unwrap();
        let downloader = ClearHlsDownloader::new().unwrap();
        let protected = downloader
            .download_job(
                &mut job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |_| Ok(()),
            )
            .await
            .unwrap_err();
        assert_eq!(protected.code, "protected_media");
        assert_eq!(protected_server.count("/segment-360-000.ts"), 0);

        let wrong_type_server = FixtureServer::start(false, true);
        let inspection = crate::inspect_manifest_url(&wrong_type_server.url)
            .await
            .unwrap();
        let mut job = admit_job(&inspection, selected_video_and_audio()).unwrap();
        job.state = JobState::Downloading;
        let wrong_type = downloader
            .download_job(
                &mut job,
                output.path(),
                Arc::new(AtomicBool::new(false)),
                |_| Ok(()),
            )
            .await
            .unwrap_err();
        assert_eq!(wrong_type.code, "invalid_content_type");
    }

    #[tokio::test]
    async fn cancellation_stops_a_job_before_its_first_network_request() {
        let server = FixtureServer::start(false, false);
        let inspection = crate::analyze_manifest_text(
            &server.url,
            include_str!("../../../fixtures/clear-hls/master.m3u8"),
        )
        .unwrap();
        let mut job = admit_job(&inspection, selected_video_and_audio()).unwrap();
        job.state = JobState::Downloading;
        let cancelled = Arc::new(AtomicBool::new(true));
        let downloader = ClearHlsDownloader::new().unwrap();
        let failure = downloader
            .download_job(&mut job, Path::new("unused"), cancelled, |_| Ok(()))
            .await
            .unwrap_err();
        assert!(failure.cancelled);
        assert_eq!(server.count("/master.m3u8"), 0);
    }
}
