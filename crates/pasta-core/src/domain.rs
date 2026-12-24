use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthenticationMode {
    None,
    BrowserSession,
    DeviceCode,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ServiceDescriptor {
    pub id: String,
    pub display_name: String,
    pub authentication_mode: AuthenticationMode,
    pub enabled: bool,
    pub note: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TitleReference {
    pub service_id: String,
    pub input: String,
    pub title_hint: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ResolvedTitle {
    pub service_id: String,
    pub canonical_url: String,
    pub display_title: String,
    pub manifest_url: Option<String>,
    pub protection: ProtectionStatus,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ManifestKind {
    Hls,
    Dash,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProtectionStatus {
    /// The inspected manifest has no known encryption or DRM signal.
    Clear,
    /// The manifest contains encryption or content-protection signals.
    Protected,
    /// A trusted adapter has not established that the media is clear.
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Track {
    pub id: String,
    pub kind: TrackKind,
    pub label: String,
    pub language: Option<String>,
    pub bandwidth: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    pub source_uri: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ManifestInspection {
    pub source_url: String,
    pub kind: ManifestKind,
    pub protection: ProtectionStatus,
    pub tracks: Vec<Track>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AllowedAction {
    InspectMetadata,
    SelectTracks,
    CreateClearMediaJob,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TrackSelection {
    pub video_track_ids: Vec<String>,
    pub audio_track_ids: Vec<String>,
    pub subtitle_track_ids: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum PastaError {
    #[error("the source must be an http or https URL")]
    InvalidUrl,
    #[error("only HLS (.m3u8) and DASH (MPD) manifests are supported")]
    UnsupportedManifest,
    #[error(
        "the manifest is protected or its protection state is unknown; PASTA will not create a download job"
    )]
    ProtectedPlaybackBoundary,
    #[error("network request failed: {0}")]
    Network(String),
    #[error("manifest parse failed: {0}")]
    Parse(String),
    #[error("adapter is not enabled: {0}")]
    AdapterUnavailable(String),
    #[error("session operation failed: {0}")]
    Session(String),
    #[error("job database operation failed: {0}")]
    Database(String),
    #[error("the requested job state transition is not allowed")]
    InvalidJobTransition,
    #[error("the selected tracks are invalid or unavailable")]
    InvalidTrackSelection,
    #[error("this URL cannot be persisted safely in a local download job")]
    UnsafeDownloadUrl,
    #[error("the requested HLS media is not supported for clear-media download")]
    UnsupportedDownload,
}
