use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use pasta_core::{
    CLEAR_MEDIA_STORAGE_QUOTA_BYTES, DownloadJob, JobState, TrackSelection, checksum_file_sha256,
    checksum_sha256,
};
use serde::Deserialize;

const MAX_JOB_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_SEGMENTS: usize = 10_000;
const MAX_SUBTITLE_TRACKS: usize = 8;
const MAX_SUBTITLE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PLAYLIST_BYTES: u64 = 2 * 1024 * 1024;
const OUTPUT_FILE: &str = "clear-media.mkv";
const PARTIAL_FILE: &str = "clear-media.partial.mkv";
const LOCAL_SUBTITLE_PLAYLIST: &str = "index.m3u8";
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone)]
pub struct FfmpegMediaProcessor {
    output_root: PathBuf,
    ffmpeg: OsString,
    ffprobe: OsString,
}

#[derive(Debug)]
pub struct ProcessingFailure {
    pub code: &'static str,
    pub cancelled: bool,
}

impl ProcessingFailure {
    fn failed(code: &'static str) -> Self {
        Self {
            code,
            cancelled: false,
        }
    }

    fn cancelled() -> Self {
        Self {
            code: "processing_cancelled",
            cancelled: true,
        }
    }
}

impl FfmpegMediaProcessor {
    pub fn new(output_root: &Path) -> Self {
        Self {
            output_root: output_root.to_path_buf(),
            ffmpeg: std::env::var_os("PASTA_FFMPEG").unwrap_or_else(|| "ffmpeg".into()),
            ffprobe: std::env::var_os("PASTA_FFPROBE").unwrap_or_else(|| "ffprobe".into()),
        }
    }

    pub fn available(&self) -> bool {
        Command::new(&self.ffmpeg)
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
            && Command::new(&self.ffprobe)
                .arg("-version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
    }

    pub fn process(
        &self,
        job: &DownloadJob,
        cancelled: &AtomicBool,
    ) -> Result<String, ProcessingFailure> {
        if job.state != JobState::Processing || job.processed_file.is_some() {
            return Err(ProcessingFailure::failed("invalid_processing_state"));
        }
        let audio_track = validate_selection(&job.selection)?;
        if !self.available() {
            return Err(ProcessingFailure::failed("ffmpeg_unavailable"));
        }

        let output_root = fs::canonicalize(&self.output_root)
            .map_err(|_| ProcessingFailure::failed("destination_error"))?;
        let job_dir = checked_child_dir(&output_root, &job.id)?;
        let checkpoint = parse_checkpoint(job.checkpoint.as_deref())?;
        let video_input =
            checked_track_input(&job_dir, &job.selection.video_track_ids[0], &checkpoint)?;
        let audio_input = audio_track
            .map(|track_id| checked_track_input(&job_dir, track_id, &checkpoint))
            .transpose()?;
        let subtitle_inputs = job
            .selection
            .subtitle_track_ids
            .iter()
            .map(|track_id| checked_subtitle_input(&job_dir, track_id, &checkpoint))
            .collect::<Result<Vec<_>, _>>()?;
        let selected_input_bytes = video_input
            .total_bytes
            .saturating_add(audio_input.as_ref().map_or(0, |input| input.total_bytes))
            .saturating_add(
                subtitle_inputs
                    .iter()
                    .map(|input| input.total_bytes)
                    .sum::<u64>(),
            );
        if selected_input_bytes > MAX_JOB_BYTES {
            return Err(ProcessingFailure::failed("download_size_limit"));
        }

        let output = job_dir.join(OUTPUT_FILE);
        let partial = job_dir.join(PARTIAL_FILE);
        ensure_no_existing_output(&output)?;
        remove_stale_partial(&partial)?;

        let usage = directory_size(&output_root)
            .map_err(|_| ProcessingFailure::failed("destination_error"))?;
        if CLEAR_MEDIA_STORAGE_QUOTA_BYTES.saturating_sub(usage) < 1024 * 1024 {
            return Err(ProcessingFailure::failed("storage_quota_exceeded"));
        }

        self.probe_input(&video_input, StreamKind::Video)?;
        if let Some(input) = &audio_input {
            self.probe_input(input, StreamKind::Audio)?;
        }

        let mut subtitle_outputs = Vec::with_capacity(subtitle_inputs.len());
        for input in &subtitle_inputs {
            let partial_path = job_dir.join(format!("subtitle-{}.partial.vtt", input.track_id));
            let final_path = job_dir.join(format!("subtitle-{}.vtt", input.track_id));
            ensure_no_existing_output(&final_path)?;
            remove_stale_partial(&partial_path)?;
            if let Err(failure) = self.export_subtitle_sidecar(input, &partial_path, cancelled) {
                cleanup_subtitle_partials(&subtitle_outputs);
                let _ = fs::remove_file(&partial_path);
                return Err(failure);
            }
            let metadata = match fs::metadata(&partial_path) {
                Ok(metadata) => metadata,
                Err(_) => {
                    cleanup_subtitle_partials(&subtitle_outputs);
                    let _ = fs::remove_file(&partial_path);
                    return Err(ProcessingFailure::failed("subtitle_output_invalid"));
                }
            };
            if metadata.len() == 0 || metadata.len() > MAX_SUBTITLE_BYTES {
                cleanup_subtitle_partials(&subtitle_outputs);
                let _ = fs::remove_file(&partial_path);
                return Err(ProcessingFailure::failed("subtitle_output_invalid"));
            }
            let bytes = match fs::read(&partial_path) {
                Ok(bytes) => bytes,
                Err(_) => {
                    cleanup_subtitle_partials(&subtitle_outputs);
                    let _ = fs::remove_file(&partial_path);
                    return Err(ProcessingFailure::failed("subtitle_output_invalid"));
                }
            };
            if validate_webvtt_bytes(&bytes).is_err() {
                cleanup_subtitle_partials(&subtitle_outputs);
                let _ = fs::remove_file(&partial_path);
                return Err(ProcessingFailure::failed("subtitle_output_invalid"));
            }
            match self.probe_file(&partial_path, "webvtt") {
                Ok(streams) if streams == [StreamKind::Subtitle] => {}
                _ => {
                    cleanup_subtitle_partials(&subtitle_outputs);
                    let _ = fs::remove_file(&partial_path);
                    return Err(ProcessingFailure::failed("subtitle_output_invalid"));
                }
            }
            subtitle_outputs.push(SubtitleOutput {
                partial_path,
                final_path,
            });
        }

        let current_usage = directory_size(&output_root)
            .map_err(|_| ProcessingFailure::failed("destination_error"))?;
        let remaining = CLEAR_MEDIA_STORAGE_QUOTA_BYTES.saturating_sub(current_usage);
        if remaining < 1024 * 1024 {
            cleanup_subtitle_partials(&subtitle_outputs);
            return Err(ProcessingFailure::failed("storage_quota_exceeded"));
        }

        let mut command = Command::new(&self.ffmpeg);
        command
            .current_dir(&job_dir)
            .arg("-nostdin")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-y");
        add_input(&mut command, &video_input);
        if let Some(input) = &audio_input {
            add_input(&mut command, input);
        }
        let subtitle_input_start = if audio_input.is_some() { 2 } else { 1 };
        for subtitle in &subtitle_outputs {
            command
                .arg("-protocol_whitelist")
                .arg("file")
                .arg("-i")
                .arg(&subtitle.partial_path);
        }
        command
            .arg("-map")
            .arg("0:v:0")
            .arg("-map_metadata")
            .arg("-1")
            .arg("-map_chapters")
            .arg("-1");
        if audio_input.is_some() {
            command.arg("-map").arg("1:a:0");
        }
        for subtitle_index in 0..subtitle_outputs.len() {
            command
                .arg("-map")
                .arg(format!("{}:s:0", subtitle_input_start + subtitle_index));
        }
        command
            .arg("-c")
            .arg("copy")
            .arg("-c:s")
            .arg("srt")
            .arg("-fs")
            .arg(remaining.to_string())
            .arg("-f")
            .arg("matroska")
            .arg(&partial)
            .stdout(Stdio::null())
            .stderr(if cfg!(test) {
                Stdio::inherit()
            } else {
                Stdio::null()
            });

        let status = match wait_cancellable(
            command
                .spawn()
                .map_err(|_| ProcessingFailure::failed("ffmpeg_unavailable"))?,
            cancelled,
        ) {
            Ok(status) => status,
            Err(failure) => {
                let _ = fs::remove_file(&partial);
                cleanup_subtitle_partials(&subtitle_outputs);
                return Err(failure);
            }
        };
        if !status.success() {
            let _ = fs::remove_file(&partial);
            cleanup_subtitle_partials(&subtitle_outputs);
            return Err(ProcessingFailure::failed("remux_failed"));
        }
        if cancelled.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&partial);
            cleanup_subtitle_partials(&subtitle_outputs);
            return Err(ProcessingFailure::cancelled());
        }

        let output_streams = match self.probe_file(&partial, "matroska") {
            Ok(streams) => streams,
            Err(failure) => {
                let _ = fs::remove_file(&partial);
                cleanup_subtitle_partials(&subtitle_outputs);
                return Err(failure);
            }
        };
        if let Err(failure) = validate_streams(
            &output_streams,
            audio_input.is_some(),
            subtitle_outputs.len(),
            StreamKind::Video,
        ) {
            let _ = fs::remove_file(&partial);
            cleanup_subtitle_partials(&subtitle_outputs);
            return Err(failure);
        }
        let output_size = match fs::metadata(&partial) {
            Ok(metadata) => metadata.len(),
            Err(_) => {
                let _ = fs::remove_file(&partial);
                cleanup_subtitle_partials(&subtitle_outputs);
                return Err(ProcessingFailure::failed("processing_output_invalid"));
            }
        };
        if output_size == 0 || output_size > remaining {
            let _ = fs::remove_file(&partial);
            cleanup_subtitle_partials(&subtitle_outputs);
            return Err(ProcessingFailure::failed("storage_quota_exceeded"));
        }
        let mut committed_subtitles = Vec::new();
        for subtitle in &subtitle_outputs {
            if fs::rename(&subtitle.partial_path, &subtitle.final_path).is_err() {
                for path in committed_subtitles {
                    let _ = fs::remove_file(path);
                }
                let _ = fs::remove_file(&partial);
                cleanup_subtitle_partials(&subtitle_outputs);
                return Err(ProcessingFailure::failed("destination_error"));
            }
            committed_subtitles.push(subtitle.final_path.clone());
        }
        if fs::rename(&partial, &output).is_err() {
            for path in committed_subtitles {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_file(&partial);
            return Err(ProcessingFailure::failed("destination_error"));
        }
        Ok(format!("{}/{}", job.id, OUTPUT_FILE))
    }

    fn export_subtitle_sidecar(
        &self,
        input: &SubtitleInput,
        output: &Path,
        cancelled: &AtomicBool,
    ) -> Result<(), ProcessingFailure> {
        let mut command = Command::new(&self.ffmpeg);
        command
            .current_dir(&input.track_directory)
            .arg("-nostdin")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-protocol_whitelist")
            .arg("file")
            .arg("-i")
            .arg(&input.playlist_path)
            .arg("-map")
            .arg("0:s:0")
            .arg("-c:s")
            .arg("webvtt")
            .arg("-f")
            .arg("webvtt")
            .arg(output)
            .stdout(Stdio::null())
            .stderr(if cfg!(test) {
                Stdio::inherit()
            } else {
                Stdio::null()
            });
        let status = wait_cancellable(
            command
                .spawn()
                .map_err(|_| ProcessingFailure::failed("ffmpeg_unavailable"))?,
            cancelled,
        )?;
        if !status.success() {
            return Err(ProcessingFailure::failed("subtitle_export_failed"));
        }
        Ok(())
    }

    fn probe_input(
        &self,
        input: &TrackInput,
        expected: StreamKind,
    ) -> Result<(), ProcessingFailure> {
        let streams = self.probe_concat(input, "mpegts")?;
        validate_streams(&streams, expected == StreamKind::Audio, 0, expected)
    }

    fn probe_file(&self, path: &Path, format: &str) -> Result<Vec<StreamKind>, ProcessingFailure> {
        let result = Command::new(&self.ffprobe)
            .arg("-v")
            .arg("error")
            .arg("-protocol_whitelist")
            .arg("file")
            .arg("-max_streams")
            .arg("16")
            .arg("-f")
            .arg(format)
            .arg("-i")
            .arg(path)
            .arg("-show_entries")
            .arg("stream=codec_type")
            .arg("-of")
            .arg("json")
            .stdout(Stdio::piped())
            .stderr(if cfg!(test) {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .output()
            .map_err(|_| ProcessingFailure::failed("ffprobe_unavailable"))?;
        if !result.status.success() {
            return Err(ProcessingFailure::failed("probe_failed"));
        }
        parse_probe_streams(&result.stdout)
    }

    fn probe_concat(
        &self,
        input: &TrackInput,
        format: &str,
    ) -> Result<Vec<StreamKind>, ProcessingFailure> {
        let mut command = Command::new(&self.ffprobe);
        command
            .current_dir(&input.job_directory)
            .arg("-v")
            .arg("error")
            .arg("-protocol_whitelist")
            .arg("file,concat")
            .arg("-max_streams")
            .arg("16")
            .arg("-f")
            .arg(format)
            .arg("-i")
            .arg(&input.concat_url)
            .arg("-show_entries")
            .arg("stream=codec_type")
            .arg("-of")
            .arg("json")
            .stdout(Stdio::piped())
            .stderr(if cfg!(test) {
                Stdio::inherit()
            } else {
                Stdio::null()
            });
        let result = command
            .output()
            .map_err(|_| ProcessingFailure::failed("ffprobe_unavailable"))?;
        if !result.status.success() {
            return Err(ProcessingFailure::failed("probe_failed"));
        }
        parse_probe_streams(&result.stdout)
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Deserialize)]
struct ProbeDocument {
    streams: Vec<ProbeStream>,
}

#[derive(Deserialize)]
struct ProbeStream {
    codec_type: String,
}

#[derive(Deserialize)]
struct JobCheckpoint {
    version: u8,
    tracks: BTreeMap<String, TrackCheckpoint>,
}

#[derive(Deserialize)]
struct TrackCheckpoint {
    completed_segments: usize,
    #[serde(default)]
    segment_sha256: Vec<String>,
    #[serde(default)]
    subtitle_playlist_sha256: Option<String>,
}

struct TrackInput {
    job_directory: PathBuf,
    concat_url: String,
    total_bytes: u64,
}

struct SubtitleInput {
    track_id: String,
    track_directory: PathBuf,
    playlist_path: PathBuf,
    total_bytes: u64,
}

struct SubtitleOutput {
    partial_path: PathBuf,
    final_path: PathBuf,
}

fn validate_selection(selection: &TrackSelection) -> Result<Option<&str>, ProcessingFailure> {
    if selection.video_track_ids.len() != 1
        || selection.audio_track_ids.len() > 1
        || selection.subtitle_track_ids.len() > MAX_SUBTITLE_TRACKS
    {
        return Err(ProcessingFailure::failed("unsupported_track_selection"));
    }
    if !safe_component(&selection.video_track_ids[0])
        || selection
            .audio_track_ids
            .iter()
            .any(|id| !safe_component(id))
        || selection
            .subtitle_track_ids
            .iter()
            .any(|id| !safe_component(id))
    {
        return Err(ProcessingFailure::failed("invalid_track_selection"));
    }
    Ok(selection.audio_track_ids.first().map(String::as_str))
}

fn parse_checkpoint(value: Option<&str>) -> Result<JobCheckpoint, ProcessingFailure> {
    let checkpoint: JobCheckpoint =
        serde_json::from_str(value.ok_or_else(|| ProcessingFailure::failed("invalid_checkpoint"))?)
            .map_err(|_| ProcessingFailure::failed("invalid_checkpoint"))?;
    if checkpoint.version != 1 {
        return Err(ProcessingFailure::failed("invalid_checkpoint"));
    }
    Ok(checkpoint)
}

fn checked_child_dir(parent: &Path, component: &str) -> Result<PathBuf, ProcessingFailure> {
    if !safe_component(component) {
        return Err(ProcessingFailure::failed("invalid_job_id"));
    }
    let child = parent.join(component);
    let metadata =
        fs::symlink_metadata(&child).map_err(|_| ProcessingFailure::failed("destination_error"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ProcessingFailure::failed("destination_error"));
    }
    let canonical =
        fs::canonicalize(&child).map_err(|_| ProcessingFailure::failed("destination_error"))?;
    if canonical.parent() != Some(parent) {
        return Err(ProcessingFailure::failed("destination_error"));
    }
    Ok(canonical)
}

fn checked_track_input(
    job_dir: &Path,
    track_id: &str,
    checkpoint: &JobCheckpoint,
) -> Result<TrackInput, ProcessingFailure> {
    let progress = checkpoint
        .tracks
        .get(track_id)
        .ok_or_else(|| ProcessingFailure::failed("invalid_checkpoint"))?;
    if progress.completed_segments == 0
        || progress.completed_segments > MAX_SEGMENTS
        || progress.segment_sha256.len() != progress.completed_segments
    {
        return Err(ProcessingFailure::failed("checksum_missing"));
    }
    let directory = job_dir.join(track_id);
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|_| ProcessingFailure::failed("destination_error"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ProcessingFailure::failed("destination_error"));
    }
    let canonical =
        fs::canonicalize(&directory).map_err(|_| ProcessingFailure::failed("destination_error"))?;
    if canonical.parent() != Some(job_dir) {
        return Err(ProcessingFailure::failed("destination_error"));
    }

    let mut total = 0_u64;
    let mut filenames = Vec::with_capacity(progress.completed_segments);
    for index in 0..progress.completed_segments {
        let filename = segment_name(index);
        let path = canonical.join(&filename);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| ProcessingFailure::failed("segment_missing"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
            return Err(ProcessingFailure::failed("segment_invalid"));
        }
        total = total.saturating_add(metadata.len());
        if total > MAX_JOB_BYTES {
            return Err(ProcessingFailure::failed("download_size_limit"));
        }
        let expected = &progress.segment_sha256[index];
        if !is_sha256(expected)
            || checksum_file_sha256(&path)
                .map_err(|_| ProcessingFailure::failed("segment_invalid"))?
                != *expected
        {
            return Err(ProcessingFailure::failed("checksum_mismatch"));
        }
        filenames.push(filename);
    }
    let concat_url = format!(
        "concat:{}",
        filenames
            .iter()
            .map(|filename| format!("{track_id}/{filename}"))
            .collect::<Vec<_>>()
            .join("|")
    );
    Ok(TrackInput {
        job_directory: job_dir.to_path_buf(),
        concat_url,
        total_bytes: total,
    })
}

fn checked_subtitle_input(
    job_dir: &Path,
    track_id: &str,
    checkpoint: &JobCheckpoint,
) -> Result<SubtitleInput, ProcessingFailure> {
    if !safe_component(track_id) {
        return Err(ProcessingFailure::failed("invalid_track_selection"));
    }
    let progress = checkpoint
        .tracks
        .get(track_id)
        .ok_or_else(|| ProcessingFailure::failed("invalid_checkpoint"))?;
    if progress.completed_segments == 0
        || progress.completed_segments > MAX_SEGMENTS
        || progress.segment_sha256.len() != progress.completed_segments
    {
        return Err(ProcessingFailure::failed("checksum_missing"));
    }
    let directory = job_dir.join(track_id);
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|_| ProcessingFailure::failed("destination_error"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ProcessingFailure::failed("destination_error"));
    }
    let directory =
        fs::canonicalize(directory).map_err(|_| ProcessingFailure::failed("destination_error"))?;
    if directory.parent() != Some(job_dir) {
        return Err(ProcessingFailure::failed("destination_error"));
    }

    let mut total_bytes = 0_u64;
    for index in 0..progress.completed_segments {
        let path = directory.join(subtitle_segment_name(index));
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| ProcessingFailure::failed("segment_missing"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() == 0 {
            return Err(ProcessingFailure::failed("segment_invalid"));
        }
        total_bytes = total_bytes.saturating_add(metadata.len());
        if total_bytes > MAX_JOB_BYTES {
            return Err(ProcessingFailure::failed("download_size_limit"));
        }
        let bytes = fs::read(&path).map_err(|_| ProcessingFailure::failed("segment_invalid"))?;
        validate_webvtt_bytes(&bytes)
            .map_err(|_| ProcessingFailure::failed("invalid_subtitle_segment"))?;
        if !is_sha256(&progress.segment_sha256[index])
            || checksum_file_sha256(&path)
                .map_err(|_| ProcessingFailure::failed("segment_invalid"))?
                != progress.segment_sha256[index]
        {
            return Err(ProcessingFailure::failed("checksum_mismatch"));
        }
    }

    let playlist_path = directory.join(LOCAL_SUBTITLE_PLAYLIST);
    let playlist_metadata = fs::symlink_metadata(&playlist_path)
        .map_err(|_| ProcessingFailure::failed("subtitle_playlist_missing"))?;
    if playlist_metadata.file_type().is_symlink()
        || !playlist_metadata.is_file()
        || playlist_metadata.len() == 0
        || playlist_metadata.len() > MAX_PLAYLIST_BYTES
    {
        return Err(ProcessingFailure::failed("subtitle_playlist_invalid"));
    }
    let playlist = fs::read(&playlist_path)
        .map_err(|_| ProcessingFailure::failed("subtitle_playlist_invalid"))?;
    let expected_hash = progress
        .subtitle_playlist_sha256
        .as_deref()
        .ok_or_else(|| ProcessingFailure::failed("subtitle_playlist_missing"))?;
    if !is_sha256(expected_hash) || checksum_sha256(&playlist) != expected_hash {
        return Err(ProcessingFailure::failed("checksum_mismatch"));
    }
    validate_local_subtitle_playlist(&playlist, progress.completed_segments)?;
    total_bytes = total_bytes.saturating_add(playlist_metadata.len());

    Ok(SubtitleInput {
        track_id: track_id.to_string(),
        track_directory: directory,
        playlist_path: fs::canonicalize(playlist_path)
            .map_err(|_| ProcessingFailure::failed("subtitle_playlist_invalid"))?,
        total_bytes,
    })
}

fn validate_local_subtitle_playlist(
    bytes: &[u8],
    segment_count: usize,
) -> Result<(), ProcessingFailure> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ProcessingFailure::failed("subtitle_playlist_invalid"))?;
    let lines = text.lines().map(str::trim).collect::<Vec<_>>();
    if lines.len() != segment_count * 2 + 5
        || lines.first() != Some(&"#EXTM3U")
        || lines.get(1) != Some(&"#EXT-X-VERSION:3")
        || !lines
            .get(2)
            .is_some_and(|line| line.starts_with("#EXT-X-TARGETDURATION:"))
        || lines.get(3) != Some(&"#EXT-X-PLAYLIST-TYPE:VOD")
        || lines.last() != Some(&"#EXT-X-ENDLIST")
    {
        return Err(ProcessingFailure::failed("subtitle_playlist_invalid"));
    }
    for index in 0..segment_count {
        let duration = lines[4 + index * 2]
            .strip_prefix("#EXTINF:")
            .and_then(|value| value.split(',').next())
            .and_then(|value| value.parse::<f64>().ok());
        if !duration.is_some_and(|seconds| seconds.is_finite() && seconds > 0.0)
            || lines[5 + index * 2] != subtitle_segment_name(index)
        {
            return Err(ProcessingFailure::failed("subtitle_playlist_invalid"));
        }
    }
    Ok(())
}

fn validate_webvtt_bytes(bytes: &[u8]) -> Result<(), ProcessingFailure> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ProcessingFailure::failed("subtitle_output_invalid"))?;
    if !text.trim_start_matches('\u{feff}').starts_with("WEBVTT") || bytes.contains(&0) {
        return Err(ProcessingFailure::failed("subtitle_output_invalid"));
    }
    Ok(())
}

fn subtitle_segment_name(index: usize) -> String {
    format!("segment-{index:06}.vtt")
}

fn cleanup_subtitle_partials(outputs: &[SubtitleOutput]) {
    for output in outputs {
        let _ = fs::remove_file(&output.partial_path);
    }
}

fn parse_probe_streams(bytes: &[u8]) -> Result<Vec<StreamKind>, ProcessingFailure> {
    let document: ProbeDocument =
        serde_json::from_slice(bytes).map_err(|_| ProcessingFailure::failed("probe_failed"))?;
    document
        .streams
        .into_iter()
        .map(|stream| match stream.codec_type.as_str() {
            "video" => Ok(StreamKind::Video),
            "audio" => Ok(StreamKind::Audio),
            "subtitle" => Ok(StreamKind::Subtitle),
            _ => Err(ProcessingFailure::failed("unexpected_stream_type")),
        })
        .collect()
}

fn validate_streams(
    streams: &[StreamKind],
    include_audio: bool,
    include_subtitles: usize,
    primary: StreamKind,
) -> Result<(), ProcessingFailure> {
    let primary_count = streams.iter().filter(|stream| **stream == primary).count();
    let audio_count = streams
        .iter()
        .filter(|stream| **stream == StreamKind::Audio)
        .count();
    let subtitle_count = streams
        .iter()
        .filter(|stream| **stream == StreamKind::Subtitle)
        .count();
    let has_unexpected = streams.iter().any(|stream| {
        *stream != StreamKind::Video
            && *stream != StreamKind::Audio
            && *stream != StreamKind::Subtitle
    });
    if primary_count != 1
        || has_unexpected
        || (include_audio && audio_count != 1)
        || (!include_audio && primary == StreamKind::Video && audio_count != 0)
        || subtitle_count != include_subtitles
        || (primary == StreamKind::Audio
            && streams.iter().any(|stream| *stream != StreamKind::Audio))
    {
        return Err(ProcessingFailure::failed("unexpected_stream_type"));
    }
    Ok(())
}

fn add_input(command: &mut Command, input: &TrackInput) {
    command
        .arg("-protocol_whitelist")
        .arg("file,concat")
        .arg("-f")
        .arg("mpegts")
        .arg("-i")
        .arg(&input.concat_url);
}

fn wait_cancellable(
    mut child: Child,
    cancelled: &AtomicBool,
) -> Result<std::process::ExitStatus, ProcessingFailure> {
    let started = Instant::now();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProcessingFailure::cancelled());
        }
        if started.elapsed() > PROCESS_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProcessingFailure::failed("processing_timeout"));
        }
        match child
            .try_wait()
            .map_err(|_| ProcessingFailure::failed("remux_failed"))?
        {
            Some(status) => return Ok(status),
            None => thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn ensure_no_existing_output(path: &Path) -> Result<(), ProcessingFailure> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(ProcessingFailure::failed("output_already_exists")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ProcessingFailure::failed("destination_error")),
    }
}

fn remove_stale_partial(path: &Path) -> Result<(), ProcessingFailure> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(ProcessingFailure::failed("destination_error"))
        }
        Ok(_) => fs::remove_file(path).map_err(|_| ProcessingFailure::failed("destination_error")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ProcessingFailure::failed("destination_error")),
    }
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

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn segment_name(index: usize) -> String {
    format!("segment-{index:06}.bin")
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::atomic::AtomicBool};

    use pasta_core::{JobState, RetryPolicy, TrackSelection, checksum_sha256};

    use super::FfmpegMediaProcessor;

    #[test]
    fn controlled_clear_fixture_is_probed_and_remuxed_to_mkv() {
        let scratch = tempfile::tempdir().unwrap();
        let job_id = "job-phase3-test";
        let job_dir = scratch.path().join(job_id);
        let video_dir = job_dir.join("video-1");
        let audio_dir = job_dir.join("audio-1");
        fs::create_dir_all(&video_dir).unwrap();
        fs::create_dir_all(&audio_dir).unwrap();
        let video_segments = [
            include_bytes!("../../../../fixtures/clear-hls/segment-360-000.ts").as_slice(),
            include_bytes!("../../../../fixtures/clear-hls/segment-360-001.ts").as_slice(),
            include_bytes!("../../../../fixtures/clear-hls/segment-360-002.ts").as_slice(),
        ];
        let audio_segments = [
            include_bytes!("../../../../fixtures/clear-hls/segment-audio-en-000.ts").as_slice(),
            include_bytes!("../../../../fixtures/clear-hls/segment-audio-en-001.ts").as_slice(),
            include_bytes!("../../../../fixtures/clear-hls/segment-audio-en-002.ts").as_slice(),
            include_bytes!("../../../../fixtures/clear-hls/segment-audio-en-003.ts").as_slice(),
        ];
        let mut checksums = Vec::new();
        let mut tracks = serde_json::Map::new();
        for (track_id, directory, segments) in [
            ("video-1", &video_dir, video_segments.as_slice()),
            ("audio-1", &audio_dir, audio_segments.as_slice()),
        ] {
            let hashes = segments
                .iter()
                .enumerate()
                .map(|(index, bytes)| {
                    fs::write(directory.join(format!("segment-{index:06}.bin")), bytes).unwrap();
                    checksum_sha256(bytes)
                })
                .collect::<Vec<_>>();
            tracks.insert(
                track_id.to_string(),
                serde_json::json!({
                    "playlist_fingerprint": "controlled-fixture",
                    "completed_segments": hashes.len(),
                    "segment_sha256": hashes
                }),
            );
            checksums.push(track_id);
        }
        assert_eq!(checksums, vec!["video-1", "audio-1"]);
        let job = pasta_core::DownloadJob {
            id: job_id.into(),
            source_url: "http://127.0.0.1:4174/master.m3u8".into(),
            selection: TrackSelection {
                video_track_ids: vec!["video-1".into()],
                audio_track_ids: vec!["audio-1".into()],
                subtitle_track_ids: vec![],
            },
            state: JobState::Processing,
            retry_policy: RetryPolicy::default(),
            checkpoint: Some(serde_json::json!({ "version": 1, "tracks": tracks }).to_string()),
            attempts: 1,
            error_code: None,
            processed_file: None,
        };
        let processor = FfmpegMediaProcessor::new(scratch.path());
        if !processor.available() {
            return;
        }
        let result = processor.process(&job, &AtomicBool::new(false)).unwrap();
        assert_eq!(result, format!("{job_id}/clear-media.mkv"));
        let output = job_dir.join("clear-media.mkv");
        assert!(fs::metadata(&output).unwrap().len() > 0);

        let modified_segment = video_dir.join("segment-000000.bin");
        fs::write(&modified_segment, b"modified after download").unwrap();
        let failure = processor
            .process(&job, &AtomicBool::new(false))
            .unwrap_err();
        assert_eq!(failure.code, "checksum_mismatch");
    }

    #[test]
    fn processing_selection_is_limited_to_one_video_and_optional_one_audio() {
        let multiple_video = TrackSelection {
            video_track_ids: vec!["video-1".into(), "video-2".into()],
            audio_track_ids: vec![],
            subtitle_track_ids: vec![],
        };
        assert_eq!(
            super::validate_selection(&multiple_video).unwrap_err().code,
            "unsupported_track_selection"
        );
        let subtitles = TrackSelection {
            video_track_ids: vec!["video-1".into()],
            audio_track_ids: vec![],
            subtitle_track_ids: vec!["subtitle-1".into()],
        };
        assert!(super::validate_selection(&subtitles).is_ok());
        let too_many_subtitles = TrackSelection {
            video_track_ids: vec!["video-1".into()],
            audio_track_ids: vec![],
            subtitle_track_ids: (1..=9).map(|index| format!("subtitle-{index}")).collect(),
        };
        assert_eq!(
            super::validate_selection(&too_many_subtitles)
                .unwrap_err()
                .code,
            "unsupported_track_selection"
        );
    }
}
