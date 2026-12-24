export type ProtectionStatus = "clear" | "protected" | "unknown";
export type TrackKind = "video" | "audio" | "subtitle";

export interface Track {
  id: string;
  kind: TrackKind;
  label: string;
  language?: string;
  bandwidth?: number;
  width?: number;
  height?: number;
  codecs?: string;
  source_uri?: string;
}

export interface ManifestInspection {
  source_url: string;
  kind: "hls" | "dash";
  protection: ProtectionStatus;
  tracks: Track[];
  warnings: string[];
}

export interface ServiceDescriptor {
  id: string;
  display_name: string;
  authentication_mode: "none" | "browser_session" | "device_code";
  enabled: boolean;
  note: string;
}

export interface ResolvedTitle {
  service_id: string;
  canonical_url: string;
  display_title: string;
  manifest_url?: string;
  protection: ProtectionStatus;
}

export interface TrackSelection {
  video_track_ids: string[];
  audio_track_ids: string[];
  subtitle_track_ids: string[];
}

export type DownloadJobState = "queued" | "resolving" | "downloading" | "retrying" | "processing" | "completed" | "failed" | "cancelled";

export interface DownloadJob {
  id: string;
  source_url: string;
  selection: TrackSelection;
  state: DownloadJobState;
  retry_policy: { max_attempts: number; base_delay_seconds: number; max_delay_seconds: number };
  checkpoint?: string;
  attempts: number;
  error_code?: string;
  processed_file?: string;
}

export interface StorageUsage {
  used_bytes: number;
  quota_bytes: number;
}

