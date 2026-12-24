import { FormEvent, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { formatTrackDetails } from "./presentation";
import { loadTrackSelection, saveTrackSelection } from "./selection-store";
import type { DownloadJob, ManifestInspection, ResolvedTitle, ServiceDescriptor, StorageUsage, Track, TrackSelection } from "./types";

const demoManifest = "http://127.0.0.1:4174/master.m3u8";

function defaultTrackSelection(tracks: Track[]): string[] {
  const video = tracks.find((track) => track.kind === "video");
  const audio = tracks.find((track) => track.kind === "audio");
  return [video?.id, audio?.id].filter((id): id is string => Boolean(id));
}

function formatBytes(bytes: number): string {
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function supportsMkvProcessing(job: DownloadJob): boolean {
  return job.selection.video_track_ids.length === 1
    && job.selection.audio_track_ids.length <= 1
    && job.selection.subtitle_track_ids.length <= 8;
}

export default function App() {
  const [sourceUrl, setSourceUrl] = useState(demoManifest);
  const [resolvedTitle, setResolvedTitle] = useState<ResolvedTitle>();
  const [inspection, setInspection] = useState<ManifestInspection>();
  const [error, setError] = useState<string>();
  const [isResolving, setIsResolving] = useState(false);
  const [selectedTrackIds, setSelectedTrackIds] = useState<Set<string>>(new Set());
  const [trackFilter, setTrackFilter] = useState<"all" | Track["kind"]>("all");
  const [selectionReady, setSelectionReady] = useState(false);
  const [credentialStoreAvailable, setCredentialStoreAvailable] = useState<boolean>();
  const [services, setServices] = useState<ServiceDescriptor[]>([]);
  const [downloadJobs, setDownloadJobs] = useState<DownloadJob[]>([]);
  const [queueBusy, setQueueBusy] = useState(false);
  const [storageUsage, setStorageUsage] = useState<StorageUsage>();
  const [processorAvailable, setProcessorAvailable] = useState<boolean>();
  const [processingJobId, setProcessingJobId] = useState<string>();
  const [openingJobId, setOpeningJobId] = useState<string>();
  const [diagnosticsPath, setDiagnosticsPath] = useState<string>();
  const [diagnosticsBusy, setDiagnosticsBusy] = useState(false);

  async function refreshDownloadJobs() {
    try {
      setDownloadJobs(await invoke<DownloadJob[]>("list_download_jobs"));
    } catch {
      // Queue polling is best-effort while the desktop shell starts up.
    }
  }

  async function refreshStorageUsage() {
    try {
      setStorageUsage(await invoke<StorageUsage>("storage_usage"));
    } catch {
      // A local storage summary is informational; queue actions remain available.
    }
  }

  useEffect(() => {
    void invoke<boolean>("credential_store_available").then(setCredentialStoreAvailable).catch(() => undefined);
    void invoke<boolean>("media_processor_available").then(setProcessorAvailable).catch(() => undefined);
    void invoke<ServiceDescriptor[]>("service_catalog").then(setServices).catch(() => undefined);
    void refreshDownloadJobs();
    void refreshStorageUsage();
    const timer = window.setInterval(() => void refreshDownloadJobs(), 1200);
    const storageTimer = window.setInterval(() => void refreshStorageUsage(), 15000);
    return () => {
      window.clearInterval(timer);
      window.clearInterval(storageTimer);
    };
  }, []);

  useEffect(() => {
    if (!inspection) return;
    let active = true;
    setSelectionReady(false);
    void loadTrackSelection(inspection.source_url).then((savedIds) => {
      if (!active) return;
      const available = new Set(inspection.tracks.map((track) => track.id));
      const chosen = savedIds
        ? savedIds.filter((id) => available.has(id))
        : defaultTrackSelection(inspection.tracks);
      setSelectedTrackIds(new Set(chosen));
      setSelectionReady(true);
    });
    return () => { active = false; };
  }, [inspection]);

  useEffect(() => {
    if (!inspection || !selectionReady) return;
    const selected = inspection.tracks.filter((track) => selectedTrackIds.has(track.id));
    const selection: TrackSelection = {
      video_track_ids: selected.filter((track) => track.kind === "video").map((track) => track.id),
      audio_track_ids: selected.filter((track) => track.kind === "audio").map((track) => track.id),
      subtitle_track_ids: selected.filter((track) => track.kind === "subtitle").map((track) => track.id),
    };
    void saveTrackSelection(inspection.source_url, [...selectedTrackIds]);
    void invoke("track_selection_changed", { selection }).catch(() => undefined);
  }, [inspection, selectedTrackIds, selectionReady]);

  async function inspect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(undefined);
    setInspection(undefined);
    setResolvedTitle(undefined);
    setSelectionReady(false);
    setIsResolving(true);
    try {
      const resolved = await invoke<ResolvedTitle>("resolve_demo_title", { input: sourceUrl });
      setResolvedTitle(resolved);
      const result = await invoke<ManifestInspection>("inspect_manifest", { sourceUrl: resolved.manifest_url });
      setInspection(result);
    } catch (reason) {
      setError(String(reason).replace(/https?:\/\/[^\s"']+/gi, "[source URL]"));
    } finally {
      setIsResolving(false);
    }
  }

  function toggleTrack(track: Track) {
    setSelectedTrackIds((current) => {
      const next = new Set(current);
      if (next.has(track.id)) next.delete(track.id);
      else next.add(track.id);
      return next;
    });
  }

  async function queueDownload() {
    if (!inspection || inspection.protection !== "clear" || !selectionReady || selectedTrackIds.size === 0) return;
    const selected = inspection.tracks.filter((track) => selectedTrackIds.has(track.id));
    const selection: TrackSelection = {
      video_track_ids: selected.filter((track) => track.kind === "video").map((track) => track.id),
      audio_track_ids: selected.filter((track) => track.kind === "audio").map((track) => track.id),
      subtitle_track_ids: selected.filter((track) => track.kind === "subtitle").map((track) => track.id),
    };
    setQueueBusy(true);
    setError(undefined);
    try {
      await invoke<DownloadJob>("create_download_job", { inspection, selection });
      await refreshDownloadJobs();
    } catch (reason) {
      setError(String(reason).replace(/https?:\/\/[^\s"']+/gi, "[source URL]"));
    } finally {
      setQueueBusy(false);
    }
  }

  async function cancelDownload(jobId: string) {
    try {
      await invoke("cancel_download_job", { jobId });
      await refreshDownloadJobs();
    } catch (reason) {
      setError(String(reason));
    }
  }

  async function processDownload(jobId: string) {
    if (!processorAvailable || processingJobId) return;
    setProcessingJobId(jobId);
    setError(undefined);
    try {
      await invoke<DownloadJob>("process_download_job", { jobId });
      await refreshDownloadJobs();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setProcessingJobId(undefined);
      await refreshStorageUsage();
    }
  }

  async function openProcessedMedia(job: DownloadJob) {
    if (job.state !== "completed" || !job.processed_file || openingJobId) return;
    setOpeningJobId(job.id);
    setError(undefined);
    try {
      await invoke("open_processed_media", { jobId: job.id });
    } catch (reason) {
      setError(String(reason));
    } finally {
      setOpeningJobId(undefined);
    }
  }

  async function exportDiagnostics() {
    if (diagnosticsBusy) return;
    setDiagnosticsBusy(true);
    setError(undefined);
    setDiagnosticsPath(undefined);
    try {
      setDiagnosticsPath(await invoke<string>("export_support_diagnostics"));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setDiagnosticsBusy(false);
    }
  }

  const selectedCount = useMemo(() => selectedTrackIds.size, [selectedTrackIds]);
  const enabledServices = services.filter((service) => service.enabled);
  const visibleTracks = inspection?.tracks.filter((track) => trackFilter === "all" || track.kind === trackFilter) ?? [];

  return (
    <main className="shell">
      <header>
          <p className="eyebrow">LOCAL MEDIA CLIENT · PHASE 3</p>
        <h1>PASTA</h1>
        <p className="subtitle">Resolve a title, inspect its manifest, and save your track choices.</p>
      </header>

      <section className="boundary" aria-label="Protected playback policy">
        <span aria-hidden="true">◈</span>
        <p>
          Protected playback stays protected. PASTA can inspect protection metadata but never extracts
          keys, bypasses licenses, or decrypts protected streams.
        </p>
      </section>

      <section className="card">
        <div className="service-status">
          <span>{enabledServices.length ? `${enabledServices[0].display_name} ready` : "Loading demo adapter…"}</span>
          <span className={credentialStoreAvailable ? "vault-ready" : "vault-unavailable"}>
            {credentialStoreAvailable === undefined ? "Checking secure session storage…" : credentialStoreAvailable ? "OS credential store ready" : "OS credential store unavailable"}
          </span>
        </div>
        <h2>Resolve a title or manifest</h2>
        <p className="muted">Enter an HLS/DASH URL or use the demo title <code>clear-hls-demo</code>. Only authorized clear media can later enter a download job.</p>
        <form onSubmit={inspect}>
          <label htmlFor="source-url">Manifest URL or demo title</label>
          <div className="form-row">
            <input
              id="source-url"
              type="text"
              value={sourceUrl}
              onChange={(event) => setSourceUrl(event.target.value)}
              autoComplete="off"
              required
            />
            <button type="submit" disabled={isResolving}>
              {isResolving ? "Resolving…" : "Resolve and inspect"}
            </button>
          </div>
        </form>
        {error && <p className="error" role="alert">{error}</p>}
      </section>

      {inspection && (
        <section className="card result" aria-live="polite">
          <div className="result-heading">
            <div>
              <p className="eyebrow">{inspection.kind.toUpperCase()} MANIFEST</p>
              <h2>{resolvedTitle?.display_title ?? "Inspection result"}</h2>
            </div>
            <span className={`status ${inspection.protection}`}>{inspection.protection}</span>
          </div>

          <div className="track-list">
            <div className="track-list-heading">
              <strong>Track selection</strong>
              <span>{selectedCount} selected · saved on this device</span>
            </div>
            <div className="track-filters" role="group" aria-label="Filter tracks">
              {(["all", "video", "audio", "subtitle"] as const).map((filter) => (
                <button
                  className={trackFilter === filter ? "filter active" : "filter"}
                  type="button"
                  aria-pressed={trackFilter === filter}
                  key={filter}
                  onClick={() => setTrackFilter(filter)}
                >
                  {filter === "all" ? "All tracks" : `${filter[0].toUpperCase()}${filter.slice(1)}`}
                </button>
              ))}
            </div>
            {visibleTracks.map((track) => (
              <label className="track" key={track.id}>
                <input
                  className="track-checkbox"
                  type="checkbox"
                  checked={selectedTrackIds.has(track.id)}
                  disabled={!selectionReady}
                  onChange={() => toggleTrack(track)}
                />
                <span className="kind">{track.kind}</span>
                <span className="track-copy">
                  <strong>{track.label}</strong>
                  <span>{formatTrackDetails(track) || "No additional track metadata"}</span>
                </span>
              </label>
            ))}
          </div>

          {inspection.warnings.map((warning) => <p className="warning" key={warning}>{warning}</p>)}

          <p className={`job-note ${inspection.protection}`}>
            {inspection.protection === "clear" && inspection.kind === "hls"
            ? "Selected clear HLS tracks can be downloaded locally. WebVTT subtitles are saved beside the MKV and included in it."
              : inspection.protection === "clear"
                ? "DASH inspection is available; downloads are limited to clear HLS in this phase."
                : "Protected or unconfirmed media cannot enter the download pipeline."}
          </p>
          {inspection.protection === "clear" && inspection.kind === "hls" && (
            <div className="download-action">
              <button type="button" onClick={() => void queueDownload()} disabled={!selectionReady || selectedCount === 0 || queueBusy}>
                {queueBusy ? "Adding to queue…" : "Download selected tracks"}
              </button>
              <span>Saved as separate media segments under your Downloads\PASTA folder.</span>
            </div>
          )}
        </section>
      )}

      {downloadJobs.length > 0 && (
        <section className="card queue" aria-live="polite">
          <h2>Download queue</h2>
          <p className="muted">Downloads resume from verified checkpoints. Clear HLS video, optional audio, and up to 8 WebVTT subtitle tracks can be processed locally.</p>
          {storageUsage && (
            <div className="storage-status" aria-label="PASTA local storage">
              <div className="storage-label">
                <strong>PASTA storage</strong>
                <span>{formatBytes(storageUsage.used_bytes)} of {formatBytes(storageUsage.quota_bytes)} used</span>
              </div>
              <progress
                max={storageUsage.quota_bytes || 1}
                value={Math.min(storageUsage.used_bytes, storageUsage.quota_bytes)}
                aria-label={`PASTA storage: ${formatBytes(storageUsage.used_bytes)} of ${formatBytes(storageUsage.quota_bytes)} used`}
              />
            </div>
          )}
          {processorAvailable === undefined && <p className="muted">Checking local FFmpeg tools…</p>}
          {processorAvailable === false && <p className="warning">FFmpeg and FFprobe were not found. Install them and add them to PATH to create MKV files.</p>}
          {downloadJobs.map((job) => (
            <div className="queue-item" key={job.id}>
              <div>
                <strong>{job.id.slice(0, 18)}</strong>
                <span>{job.state} · attempt {job.attempts}/{job.retry_policy.max_attempts}</span>
                {job.error_code && <span className="queue-error">{job.error_code.replaceAll("_", " ")}</span>}
                {job.processed_file && <span>Created: {job.processed_file.split(/[\\/]/).at(-1)}</span>}
                {job.processed_file && job.selection.subtitle_track_ids.length > 0 && (
                  <span>Subtitles: {job.selection.subtitle_track_ids.length} embedded; VTT sidecars saved beside the MKV.</span>
                )}
                {job.state === "completed" && !job.processed_file && !supportsMkvProcessing(job) && (
                  <span className="queue-hint">MKV creation needs one video, up to one audio track, and up to 8 clear WebVTT subtitle tracks.</span>
                )}
              </div>
              <div className="queue-controls">
                {job.state === "completed" && !job.processed_file && (
                  <button
                    type="button"
                    onClick={() => void processDownload(job.id)}
                    disabled={!processorAvailable || !supportsMkvProcessing(job) || Boolean(processingJobId)}
                    title={!supportsMkvProcessing(job) ? "MKV processing supports one video, optional one audio, and up to 8 clear WebVTT subtitle tracks." : undefined}
                    aria-label={`Create an MKV file for job ${job.id.slice(0, 12)}`}
                  >
                    {processingJobId === job.id ? "Processing…" : "Create MKV"}
                  </button>
                )}
                {job.state === "completed" && job.processed_file && (
                  <button
                    type="button"
                    onClick={() => void openProcessedMedia(job)}
                    disabled={Boolean(openingJobId)}
                    aria-label={`Open completed media for job ${job.id.slice(0, 12)} in the default media player`}
                  >
                    {openingJobId === job.id ? "Opening…" : "Play in media player"}
                  </button>
                )}
                {(job.state === "queued" || job.state === "resolving" || job.state === "downloading" || job.state === "retrying" || job.state === "processing") && (
                  <button className="cancel-button" type="button" onClick={() => void cancelDownload(job.id)} aria-label={`Cancel job ${job.id.slice(0, 12)}`}>Cancel</button>
                )}
              </div>
            </div>
          ))}
        </section>
      )}

      <section className="card support" aria-label="Support diagnostics">
        <h2>Support diagnostics</h2>
        <p className="muted">Export a small troubleshooting file with redacted events and job summaries. It excludes source URLs, titles, media filenames, and session data.</p>
        <button type="button" onClick={() => void exportDiagnostics()} disabled={diagnosticsBusy}>
          {diagnosticsBusy ? "Preparing…" : "Export diagnostics"}
        </button>
        {diagnosticsPath && <p className="muted" role="status">Saved to {diagnosticsPath}</p>}
      </section>
    </main>
  );
}
