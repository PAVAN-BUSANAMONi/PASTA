import { FormEvent, useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { formatTrackDetails } from "./presentation";
import { loadTrackSelection, saveTrackSelection } from "./selection-store";
import type { DownloadJob, ManifestInspection, ResolvedTitle, ServiceDescriptor, StorageUsage, Track, TrackSelection } from "./types";

type IconName = "grid" | "scan" | "queue" | "shield" | "film" | "audio" | "subtitle" | "drive" | "activity" | "check" | "arrow" | "link" | "help";
const iconPaths: Record<IconName, ReactNode> = {
  grid: <><rect x="3" y="3" width="7" height="7" rx="2"/><rect x="14" y="3" width="7" height="7" rx="2"/><rect x="3" y="14" width="7" height="7" rx="2"/><rect x="14" y="14" width="7" height="7" rx="2"/></>,
  scan: <><path d="M8 3H5a2 2 0 0 0-2 2v3m13-5h3a2 2 0 0 1 2 2v3M3 16v3a2 2 0 0 0 2 2h3m13-5v3a2 2 0 0 1-2 2h-3"/><circle cx="12" cy="12" r="4"/></>,
  queue: <><path d="M4 6h16M4 10h12M4 14h8M17 13v7m-3-3 3 3 3-3"/><path d="M4 18h7"/></>,
  shield: <><path d="m12 2 8 3v6c0 5-3 8-8 11-5-3-8-6-8-11V5z"/><path d="m9 12 2 2 4-4"/></>,
  film: <><rect x="3" y="4" width="18" height="16" rx="3"/><path d="M7 4v16m10-16v16M3 9h4m10 0h4M3 15h4m10 0h4"/></>,
  audio: <><path d="M3 12v2m4-6v10m5-15v20m5-15v10m4-6v2"/></>,
  subtitle: <><rect x="3" y="5" width="18" height="14" rx="3"/><path d="M7 12h4m2 0h4M7 15h7"/></>,
  drive: <><rect x="3" y="5" width="18" height="14" rx="3"/><path d="M3 14h18m-4 3h1m-4 0h1"/></>,
  activity: <path d="M3 12h4l3-7 4 14 3-7h4"/>,
  check: <><circle cx="12" cy="12" r="9"/><path d="m8 12 3 3 5-6"/></>,
  arrow: <path d="M5 12h14m-6-6 6 6-6 6"/>,
  link: <><path d="M10 13a4 4 0 0 0 6 0l3-3a4 4 0 0 0-6-6l-2 2M14 11a4 4 0 0 0-6 0l-3 3a4 4 0 0 0 6 6l2-2"/></>,
  help: <><circle cx="12" cy="12" r="9"/><path d="M9 9a3 3 0 1 1 4 3c-1 .5-1 1-1 2m0 3h.01"/></>,
};
function Icon({ name, size = 19 }: { name: IconName; size?: number }) {
  return <svg aria-hidden="true" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">{iconPaths[name]}</svg>;
}


const demoManifest = "http://127.0.0.1:4174/master.m3u8";

function defaultTrackSelection(tracks: Track[]): string[] {
  const video = tracks.find((track) => track.kind === "video");
  const audio = tracks.find((track) => track.kind === "audio");
  return [video?.id, audio?.id].filter((id): id is string => Boolean(id));
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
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

  const activeJobCount = downloadJobs.filter((job) => !["completed","failed","cancelled"].includes(job.state)).length;
  const outputCount = downloadJobs.filter((job) => job.state === "completed" && job.processed_file).length;
  const trackCounts = (["video", "audio", "subtitle"] as const).map((kind) => ({kind, count: inspection?.tracks.filter((track) => track.kind === kind).length ?? 0}));
  const [section, setSection] = useState("overview");
  function navigate(id: string) {
    setSection(id);
    document.getElementById(id)?.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  return (
    <div className="app-frame">
      <aside className="sidebar" aria-label="Workspace navigation">
        <a className="brand" href="#overview" onClick={(event) => { event.preventDefault(); navigate("overview"); }}>
          <span className="brand-mark"><Icon name="film" size={23}/></span>
          <span><strong>PASTA<span className="brand-period">.</span></strong><small>MEDIA WORKSTATION</small></span>
        </a>
        <p className="nav-caption">WORKSPACE</p>
        <nav>
          {([{ id: "overview", label: "Overview", icon: "grid" }, { id: "inspector", label: "Manifest inspector", icon: "scan" }, { id: "queue", label: "Download queue", icon: "queue" }, { id: "diagnostics", label: "Diagnostics", icon: "help" }] as const).map((item) => (
            <button key={item.id} type="button" className={section === item.id ? "nav-link selected" : "nav-link"} aria-current={section === item.id ? "page" : undefined} onClick={() => navigate(item.id)}>
              <Icon name={item.icon}/><span>{item.label}</span>{item.id === "queue" && activeJobCount > 0 && <b className="nav-count">{activeJobCount}</b>}
            </button>
          ))}
        </nav>
        <div className="sidebar-status">
          <p className="nav-caption">ENGINE STATUS</p>
          <div className="engine-row"><span className={enabledServices.length ? "dot ready" : "dot pending"}/><span>Demo adapter</span><b>{enabledServices.length ? "Ready" : "Loading"}</b></div>
          <div className="engine-row"><span className={processorAvailable ? "dot ready" : "dot pending"}/><span>Media tools</span><b>{processorAvailable === undefined ? "Checking" : processorAvailable ? "Ready" : "Missing"}</b></div>
          <div className="engine-row"><span className={credentialStoreAvailable ? "dot ready" : "dot pending"}/><span>Credential vault</span><b>{credentialStoreAvailable === undefined ? "Checking" : credentialStoreAvailable ? "Ready" : "Unavailable"}</b></div>
        </div>
        <div className="sidebar-footer"><Icon name="shield" size={21}/><div><strong>Clear-media only</strong><p>Protected media is never downloaded.</p></div></div>
        <div className="version"><span>LOCAL DESKTOP CLIENT</span><span>V0.1.0</span></div>
      </aside>
      <main className="shell" id="overview">
        <div className="topbar"><span>Workspace <span className="breadcrumb-separator">/</span> <strong>Media operations</strong></span><span className="online-badge"><span className="dot ready"/> Local workspace</span></div>
        <header className="dashboard-header">
          <div><p className="eyebrow"><span className="accent-line"/> MEDIA OPERATIONS / OVERVIEW</p><h1>Media workspace<span className="brand-period">.</span></h1><p className="subtitle">Inspect manifests, select tracks and package verified media into local files.</p></div>
          <button className="secondary quick-link" type="button" onClick={() => navigate("inspector")}><Icon name="scan"/> New inspection <Icon name="arrow" size={16}/></button>
        </header>
        <section className="metrics" aria-label="Workspace metrics">
          <article className="metric"><span className="metric-icon indigo"><Icon name="activity" size={21}/></span><div><span>Active jobs</span><strong>{activeJobCount}</strong><small>{downloadJobs.length} total jobs in workspace</small></div></article>
          <article className="metric"><span className="metric-icon mint"><Icon name="check" size={21}/></span><div><span>MKV outputs</span><strong>{outputCount}</strong><small>Completed local media files</small></div></article>
          <article className="metric"><span className="metric-icon gold"><Icon name="drive" size={21}/></span><div><span>Local storage</span><strong>{storageUsage ? formatBytes(storageUsage.used_bytes) : "—"}</strong><small>{storageUsage ? `of ${formatBytes(storageUsage.quota_bytes)} capacity` : "Checking storage..."}</small></div></article>
        </section>
        <div className="workspace-grid">
          <div className="primary-column">
            <section className="card inspector" id="inspector">
              <div className="panel-heading"><span className="panel-icon"><Icon name="scan" size={22}/></span><div><p className="eyebrow">01 / DISCOVER</p><h2>Manifest inspector</h2></div><span className="protocol-chip">HLS / DASH</span></div>
              <p className="muted">Resolve a title or manifest URL to discover video, audio and subtitle tracks. Use the bundled local demo to explore the workflow.</p>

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
        <div className="service-status"><span><Icon name="link" size={12}/> {enabledServices.length ? enabledServices[0].display_name + " ready" : "Loading demo adapter"}</span><span className={credentialStoreAvailable ? "vault-ready" : "vault-unavailable"}>{credentialStoreAvailable === undefined ? "Checking credential vault" : credentialStoreAvailable ? "Credential vault ready" : "Credential vault unavailable"}</span></div>
        <div className="boundary" aria-label="Protected playback policy"><Icon name="shield"/><p>Use authorized clear media only. Protected or unknown media cannot enter the download pipeline.</p></div>
        {error && <p className="error" role="alert">{error}</p>}
      </section>

      {inspection ? (
        <section className="card result" aria-live="polite">
          <div className="result-heading">
            <div>
              <p className="eyebrow">{inspection.kind.toUpperCase()} MANIFEST</p>
              <h2>{resolvedTitle?.display_title ?? "Inspection result"}</h2>
            </div>
            <span className={`status ${inspection.protection}`}>{inspection.protection}</span>
          </div>

          <div className="track-counts">{trackCounts.map(({kind,count}) => <div className="track-count" key={kind}><Icon name={kind === "video" ? "film" : kind} size={15}/>{kind}<b>{count}</b></div>)}</div>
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
                <span className={`kind ${track.kind}`}><Icon name={track.kind === "video" ? "film" : track.kind} size={13}/>{track.kind}</span>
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
      ) : <section className="card empty-result"><Icon name="scan" size={32}/><strong>Ready to inspect</strong><p>Resolve a manifest to see protection status, video, audio and subtitle tracks.</p></section>}
      </div>
      <div className="secondary-column">

        <section className="card queue" id="queue" aria-live="polite">
          <div className="panel-heading"><span className="panel-icon"><Icon name="queue" size={22}/></span><div><p className="eyebrow">02 / EXECUTE</p><h2>Download queue</h2></div><span className="protocol-chip">{downloadJobs.length} JOBS</span></div>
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
          {downloadJobs.length === 0 && <p className="empty-queue">No download jobs yet. Select tracks to create one.</p>}
          {downloadJobs.map((job) => (
            <div className="queue-item" key={job.id}>
              <div>
                <strong>{job.id.slice(0, 18)}</strong>
                <span className={`queue-status ${job.state}`}><span className={job.state === "completed" ? "dot ready" : "dot pending"}/>{job.state}</span><span>Attempt {job.attempts}/{job.retry_policy.max_attempts}</span>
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
      <section className="card support" id="diagnostics" aria-label="Support diagnostics">
        <div className="panel-heading"><span className="panel-icon"><Icon name="help" size={22}/></span><div><p className="eyebrow">03 / SUPPORT</p><h2>Support diagnostics</h2></div></div>
        <p className="muted">Export a small troubleshooting file with redacted events and job summaries. It excludes source URLs, titles, media filenames, and session data.</p>
        <button type="button" onClick={() => void exportDiagnostics()} disabled={diagnosticsBusy}>
          {diagnosticsBusy ? "Preparing…" : "Export diagnostics"}
        </button>
        {diagnosticsPath && <p className="muted" role="status">Saved to {diagnosticsPath}</p>}
      </section>
      </div>
      </div>
      <p className="footer-note"><Icon name="shield" size={14}/> Local-first workflow · No protected media decryption · No cloud upload</p>
    </main>
    </div>
  );
}
