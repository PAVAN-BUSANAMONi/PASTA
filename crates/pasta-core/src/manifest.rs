use std::time::Duration;

use crate::{ManifestInspection, ManifestKind, PastaError, ProtectionStatus, Track, TrackKind};

const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Fetch and inspect a manifest. This function is intentionally restricted to
/// manifest metadata; it does not fetch media segments or DRM licenses.
pub async fn inspect_manifest_url(source_url: &str) -> Result<ManifestInspection, PastaError> {
    validate_source_url(source_url)?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|error| PastaError::Network(error.to_string()))?;

    let text = fetch_manifest_text(&client, source_url).await?;
    let mut inspection = analyze_manifest_text(source_url, &text)?;

    // An HLS master playlist does not carry all encryption metadata: each
    // variant's media playlist may declare its own key. Inspect referenced
    // audio/video playlists before calling the master clear.
    if inspection.kind == ManifestKind::Hls && inspection.protection != ProtectionStatus::Protected
    {
        let has_video_variants = text
            .lines()
            .any(|line| line.trim().starts_with("#EXT-X-STREAM-INF:"));
        let video_playlists: Vec<String> = inspection
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .filter_map(|track| track.source_uri.clone())
            .collect();
        let audio_playlists: Vec<String> = inspection
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Audio)
            .filter_map(|track| track.source_uri.clone())
            .filter(|uri| !uri.eq_ignore_ascii_case("none"))
            .collect();

        if has_video_variants && video_playlists.is_empty() {
            inspection.protection = ProtectionStatus::Unknown;
            inspection.warnings.push(
                "Variant playlists could not be resolved, so clear playback could not be confirmed.".into(),
            );
        } else {
            let mut references = video_playlists;
            references.extend(audio_playlists);
            references.sort();
            references.dedup();
            for reference in references {
                let child_url = url::Url::parse(source_url)
                    .map_err(|_| PastaError::InvalidUrl)?
                    .join(&reference)
                    .map_err(|_| PastaError::InvalidUrl)?;
                let child_url = child_url.to_string();
                match fetch_manifest_text(&client, &child_url).await {
                    Ok(child_text) => match analyze_manifest_text(&child_url, &child_text) {
                        Ok(child) => {
                            inspection.protection =
                                combine_protection(inspection.protection, child.protection)
                        }
                        Err(_) => {
                            inspection.protection =
                                combine_protection(inspection.protection, ProtectionStatus::Unknown)
                        }
                    },
                    Err(_) => {
                        inspection.protection =
                            combine_protection(inspection.protection, ProtectionStatus::Unknown)
                    }
                }
                if inspection.protection != ProtectionStatus::Clear {
                    inspection.warnings.push(
                        "A referenced HLS media playlist could not be confirmed clear; download admission is blocked.".into(),
                    );
                    if inspection.protection == ProtectionStatus::Protected {
                        break;
                    }
                }
            }
        }
    }
    Ok(inspection)
}

async fn fetch_manifest_text(
    client: &reqwest::Client,
    source_url: &str,
) -> Result<String, PastaError> {
    let response = client
        .get(source_url)
        .header(
            reqwest::header::ACCEPT,
            "application/vnd.apple.mpegurl, application/dash+xml, text/plain;q=0.8",
        )
        .send()
        .await
        .map_err(|error| PastaError::Network(error.to_string()))?
        .error_for_status()
        .map_err(|error| PastaError::Network(error.to_string()))?;

    if response
        .content_length()
        .is_some_and(|size| size as usize > MAX_MANIFEST_BYTES)
    {
        return Err(PastaError::Parse(
            "manifest exceeds the 2 MiB inspection limit".into(),
        ));
    }

    let bytes = response
        .bytes()
        .await
        .map_err(|error| PastaError::Network(error.to_string()))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(PastaError::Parse(
            "manifest exceeds the 2 MiB inspection limit".into(),
        ));
    }

    let text = std::str::from_utf8(&bytes)
        .map_err(|_| PastaError::Parse("manifest is not valid UTF-8".into()))?;
    Ok(text.to_string())
}

fn combine_protection(current: ProtectionStatus, next: ProtectionStatus) -> ProtectionStatus {
    match (current, next) {
        (ProtectionStatus::Protected, _) | (_, ProtectionStatus::Protected) => {
            ProtectionStatus::Protected
        }
        (ProtectionStatus::Unknown, _) | (_, ProtectionStatus::Unknown) => {
            ProtectionStatus::Unknown
        }
        _ => ProtectionStatus::Clear,
    }
}

pub fn analyze_manifest_text(
    source_url: &str,
    manifest: &str,
) -> Result<ManifestInspection, PastaError> {
    validate_source_url(source_url)?;
    let kind = detect_kind(source_url, manifest)?;
    let protection = if contains_protection_signal(manifest) {
        ProtectionStatus::Protected
    } else {
        ProtectionStatus::Clear
    };

    let tracks = match kind {
        ManifestKind::Hls => parse_hls_tracks(manifest),
        ManifestKind::Dash => parse_dash_tracks(manifest),
    };
    let warnings = match protection {
        ProtectionStatus::Protected => vec![
            "Protected-playback signal detected. Metadata is shown, but job creation is blocked."
                .into(),
        ],
        _ if tracks.is_empty() => vec![
            "No selectable tracks were found. The manifest may be media-only or use an unsupported layout."
                .into(),
        ],
        _ => Vec::new(),
    };

    Ok(ManifestInspection {
        source_url: source_url.into(),
        kind,
        protection,
        tracks,
        warnings,
    })
}

fn validate_source_url(source_url: &str) -> Result<(), PastaError> {
    let parsed = url::Url::parse(source_url).map_err(|_| PastaError::InvalidUrl)?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        _ => Err(PastaError::InvalidUrl),
    }
}

fn detect_kind(source_url: &str, manifest: &str) -> Result<ManifestKind, PastaError> {
    let trimmed = manifest.trim_start();
    if source_url.to_ascii_lowercase().contains(".m3u8") || trimmed.starts_with("#EXTM3U") {
        Ok(ManifestKind::Hls)
    } else if source_url.to_ascii_lowercase().contains(".mpd") || trimmed.starts_with("<MPD") {
        Ok(ManifestKind::Dash)
    } else {
        Err(PastaError::UnsupportedManifest)
    }
}

fn contains_protection_signal(manifest: &str) -> bool {
    let normalized = manifest.to_ascii_lowercase();
    [
        "#ext-x-key",
        "#ext-x-session-key",
        "sample-aes",
        "skd://",
        "<contentprotection",
        "cenc:pssh",
        "widevine",
        "playready",
        "fairplay",
        "clearkey",
    ]
    .iter()
    .any(|signal| normalized.contains(signal))
}

fn parse_hls_tracks(manifest: &str) -> Vec<Track> {
    let lines: Vec<&str> = manifest.lines().map(str::trim).collect();
    let mut tracks = Vec::new();
    let mut video_index = 0;
    let mut audio_index = 0;
    let mut subtitle_index = 0;

    for (index, line) in lines.iter().enumerate() {
        if let Some(attributes) = line.strip_prefix("#EXT-X-MEDIA:") {
            let values = parse_hls_attributes(attributes);
            let media_type = values.get("TYPE").map(String::as_str).unwrap_or_default();
            let (kind, item_index) = match media_type {
                "AUDIO" => {
                    audio_index += 1;
                    (TrackKind::Audio, audio_index)
                }
                "SUBTITLES" | "CLOSED-CAPTIONS" => {
                    subtitle_index += 1;
                    (TrackKind::Subtitle, subtitle_index)
                }
                _ => continue,
            };
            let label = values
                .get("NAME")
                .cloned()
                .unwrap_or_else(|| format!("{} {}", media_type.to_ascii_lowercase(), item_index));
            tracks.push(Track {
                id: format!("{}-{}", media_type.to_ascii_lowercase(), item_index),
                kind,
                label,
                language: values.get("LANGUAGE").cloned(),
                bandwidth: None,
                width: None,
                height: None,
                codecs: None,
                source_uri: values.get("URI").cloned(),
            });
        }

        if let Some(attributes) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            video_index += 1;
            let values = parse_hls_attributes(attributes);
            let source_uri = lines
                .iter()
                .skip(index + 1)
                .find(|candidate| !candidate.starts_with('#') && !candidate.is_empty())
                .map(|uri| (*uri).to_string());
            let (width, height) = values
                .get("RESOLUTION")
                .and_then(|resolution| resolution.split_once('x'))
                .map(|(width, height)| (width.parse().ok(), height.parse().ok()))
                .unwrap_or((None, None));
            let label = match (height, values.get("BANDWIDTH")) {
                (Some(height), _) => format!("{}p", height),
                (None, Some(bandwidth)) => {
                    format!("{} kbps", bandwidth.parse::<u64>().unwrap_or(0) / 1000)
                }
                _ => format!("video {}", video_index),
            };
            tracks.push(Track {
                id: format!("video-{}", video_index),
                kind: TrackKind::Video,
                label,
                language: None,
                bandwidth: values.get("BANDWIDTH").and_then(|value| value.parse().ok()),
                width,
                height,
                codecs: values.get("CODECS").cloned(),
                source_uri,
            });
        }
    }
    tracks
}

fn parse_hls_attributes(input: &str) -> std::collections::BTreeMap<String, String> {
    let mut values = std::collections::BTreeMap::new();
    let mut start = 0;
    let mut in_quotes = false;
    for (index, character) in input.char_indices() {
        match character {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                add_hls_attribute(&input[start..index], &mut values);
                start = index + 1;
            }
            _ => {}
        }
    }
    add_hls_attribute(&input[start..], &mut values);
    values
}

fn add_hls_attribute(value: &str, output: &mut std::collections::BTreeMap<String, String>) {
    if let Some((key, value)) = value.split_once('=') {
        output.insert(
            key.trim().to_string(),
            value.trim().trim_matches('"').to_string(),
        );
    }
}

fn parse_dash_tracks(manifest: &str) -> Vec<Track> {
    // Phase 0 deliberately keeps DASH parsing conservative. It extracts
    // representation-level metadata without interpreting content protections.
    let mut tracks = Vec::new();
    let mut video_index = 0;
    let mut audio_index = 0;
    for tag in manifest.match_indices("<Representation") {
        let remainder = &manifest[tag.0..];
        let Some(end) = remainder.find('>') else {
            continue;
        };
        let attributes = &remainder[..end];
        let mime_type = xml_attribute(attributes, "mimeType").unwrap_or_default();
        let codecs = xml_attribute(attributes, "codecs");
        let kind = if mime_type.starts_with("audio") {
            audio_index += 1;
            TrackKind::Audio
        } else {
            video_index += 1;
            TrackKind::Video
        };
        let ordinal = if kind == TrackKind::Audio {
            audio_index
        } else {
            video_index
        };
        let height = xml_attribute(attributes, "height").and_then(|value| value.parse().ok());
        let label = if kind == TrackKind::Video {
            height
                .map(|value| format!("{}p", value))
                .unwrap_or_else(|| format!("video {}", ordinal))
        } else {
            format!("audio {}", ordinal)
        };
        tracks.push(Track {
            id: xml_attribute(attributes, "id")
                .unwrap_or_else(|| format!("representation-{}", ordinal)),
            kind,
            label,
            language: None,
            bandwidth: xml_attribute(attributes, "bandwidth").and_then(|value| value.parse().ok()),
            width: xml_attribute(attributes, "width").and_then(|value| value.parse().ok()),
            height,
            codecs,
            source_uri: None,
        });
    }
    tracks
}

fn xml_attribute(tag: &str, name: &str) -> Option<String> {
    let quoted = format!("{}=\"", name);
    let start = tag.find(&quoted)? + quoted.len();
    let value = &tag[start..];
    value.find('"').map(|end| value[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::combine_protection;
    use crate::{
        PastaError, ProtectionStatus, TrackSelection, admit_job, allowed_actions,
        analyze_manifest_text,
    };
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    const CLEAR_HLS: &str = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud",NAME="English",LANGUAGE="en",URI="audio.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aud"
video-360.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS="avc1.640028,mp4a.40.2",AUDIO="aud"
video-1080.m3u8
"#;

    #[test]
    fn clear_hls_exposes_video_and_audio_tracks() {
        let inspection = analyze_manifest_text("http://127.0.0.1/master.m3u8", CLEAR_HLS).unwrap();
        assert_eq!(inspection.protection, ProtectionStatus::Clear);
        assert_eq!(inspection.tracks.len(), 3);
        assert_eq!(allowed_actions(&inspection).len(), 3);
    }

    #[test]
    fn clear_hls_master_exposes_webvtt_subtitle_track() {
        let manifest = CLEAR_HLS
            .replace(
                "#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"aud\"",
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",URI=\"subtitles-en.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"aud\",SUBTITLES=\"subs\"",
            )
            .replace(
                "#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aud\"",
                "#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aud\",SUBTITLES=\"subs\"",
            );
        let inspection = analyze_manifest_text("http://127.0.0.1/master.m3u8", &manifest).unwrap();
        let subtitle = inspection
            .tracks
            .iter()
            .find(|track| track.kind == crate::TrackKind::Subtitle)
            .unwrap();
        assert_eq!(subtitle.id, "subtitles-1");
        assert_eq!(subtitle.language.as_deref(), Some("en"));
        assert_eq!(subtitle.source_uri.as_deref(), Some("subtitles-en.m3u8"));
    }

    #[test]
    fn protected_manifest_is_never_admitted() {
        let protected = format!(
            "{}\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"not-used\"",
            CLEAR_HLS
        );
        let inspection = analyze_manifest_text("http://127.0.0.1/master.m3u8", &protected).unwrap();
        assert_eq!(inspection.protection, ProtectionStatus::Protected);
        assert_eq!(allowed_actions(&inspection).len(), 2);
        let admission = admit_job(
            &inspection,
            TrackSelection {
                video_track_ids: vec!["video-1".into()],
                audio_track_ids: vec![],
                subtitle_track_ids: vec![],
            },
        );
        assert!(matches!(
            admission,
            Err(PastaError::ProtectedPlaybackBoundary)
        ));
    }

    #[test]
    fn dash_content_protection_blocks_job_creation() {
        let mpd = r#"<MPD><Period><AdaptationSet mimeType="video/mp4"><ContentProtection schemeIdUri="urn:uuid:example"/><Representation id="v1" bandwidth="1000000" width="1280" height="720" codecs="avc1"/></AdaptationSet></Period></MPD>"#;
        let inspection = analyze_manifest_text("https://example.test/manifest.mpd", mpd).unwrap();
        assert_eq!(inspection.protection, ProtectionStatus::Protected);
        assert_eq!(inspection.tracks.len(), 1);
        assert_eq!(allowed_actions(&inspection).len(), 2);
    }

    #[test]
    fn rejects_non_http_source_urls() {
        assert!(analyze_manifest_text("file:///tmp/master.m3u8", CLEAR_HLS).is_err());
    }

    #[test]
    fn one_unverified_variant_keeps_a_master_unverified() {
        assert_eq!(
            combine_protection(ProtectionStatus::Clear, ProtectionStatus::Unknown),
            ProtectionStatus::Unknown,
        );
        assert_eq!(
            combine_protection(ProtectionStatus::Unknown, ProtectionStatus::Protected),
            ProtectionStatus::Protected,
        );
    }

    fn local_hls_server(protected_child: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let master = CLEAR_HLS.replace("video-360.m3u8", "video-360.m3u8");
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 2048];
                let read = stream.read(&mut request).unwrap();
                let request_line = String::from_utf8_lossy(&request[..read]);
                let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                let body = match path {
                    "/master.m3u8" => master.as_str(),
                    "/video-360.m3u8" if protected_child => {
                        "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:6,\nsegment.ts\n"
                    }
                    "/video-360.m3u8" | "/video-1080.m3u8" | "/audio.m3u8" => {
                        "#EXTM3U\n#EXTINF:6,\nsegment.ts\n#EXT-X-ENDLIST\n"
                    }
                    _ => "not found",
                };
                let status = if body == "not found" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        format!("http://{address}/master.m3u8")
    }

    #[tokio::test]
    async fn hls_master_checks_its_child_playlists_before_admission() {
        let url = local_hls_server(false);
        let inspection = crate::inspect_manifest_url(&url).await.unwrap();
        assert_eq!(inspection.protection, ProtectionStatus::Clear);
        assert_eq!(inspection.tracks.len(), 3);
    }

    #[tokio::test]
    async fn protected_hls_child_blocks_a_clear_looking_master() {
        let url = local_hls_server(true);
        let inspection = crate::inspect_manifest_url(&url).await.unwrap();
        assert_eq!(inspection.protection, ProtectionStatus::Protected);
        assert_eq!(allowed_actions(&inspection).len(), 2);
    }
}
