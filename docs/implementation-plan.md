# PASTA implementation plan

## Product boundary

PASTA is a single-user desktop client. The user supplies a supported URL or title reference, authenticates with a service through a service-owned flow when applicable, examines the resolved title and clear-media tracks, and creates a local job. PASTA does not provide a catalog, account sharing, hosting, or protected-content decryption.

## Architecture

```text
React desktop UI
  -> Tauri command boundary
    -> pasta-core
       ├─ Adapter registry: demo / future authorized services
       ├─ Session vault contract: opaque handles only
       ├─ Resolver: URL or title -> canonical media reference
       ├─ Manifest inspector: HLS/DASH -> protection state + tracks
       ├─ Policy gate: clear-only job admission
       ├─ Job engine: persisted state, retry and resume contracts
       └─ Media processor: allowlisted FFmpeg operations (future phase)
```

`pasta-core` owns the rules and data types. The UI never decides whether a download is permitted. Adapter code cannot queue a job directly; it returns a resolution result which must pass the policy gate. The media processor only receives local, clear-media files from an admitted job.

## Core interfaces

| Interface | Responsibility | Phase |
| --- | --- | --- |
| `ServiceAdapter` | Service descriptor, authorized session flow, URL/title resolution | 1 contract, later integrations |
| `SessionVault` | Store opaque authenticated-session references in OS-backed storage | 1 |
| `ManifestInspector` | Classify HLS/DASH as clear/protected/unknown and enumerate tracks | 1 |
| `DownloadBackend` | Execute clear-media transfers with checkpoints and retry policy | 2 |
| `MediaProcessor` | Probe, remux, and validate completed local files through allowlisted operations | 3 |
| `JobRepository` | Persist job transitions and resume metadata without secrets | 2 |

## Milestones

### Phase 0 — foundation (this change)

- Create the Tauri/React/Rust workspace.
- Define the domain, adapter, session, job, and policy contracts.
- Add clear-HLS/DASH analysis and protection detection unit tests.
- Provide a local clear-HLS fixture and a minimal inspection UI.
- Verify type checking, Rust compilation, and unit tests.

### Phase 1 — clear-media discovery

- [x] Add a Windows Credential Manager / macOS Keychain / Linux Secret Service vault for opaque session bytes.
- [x] Implement the demo adapter for `clear-hls-demo` and direct HLS/DASH manifest URLs.
- [x] Persist track choices on this device using a hash of the source URL without query parameters.
- [x] Write typed JSONL events which omit secrets and reduce source URLs to origin only.
- [x] Inspect child playlists before classifying an HLS master as clear.
- [x] Add track filters and demo adapter conformance checks.
- [x] Make the local fixture analysis path a desktop smoke test.
- Keep Amazon and JioHotstar as disabled, capability-declared adapter modules.

### Phase 2 — authorized clear-media jobs

- [x] Persist local download jobs and progress checkpoints in SQLite.
- [x] Enforce job-state transitions, bounded retry counts, capped exponential backoff, and cancellation.
- [x] Download selected clear HLS VOD tracks with same-origin, MIME-type, path, size, and protection checks.
- [x] Resume completed segment prefixes after restart without storing media URLs in checkpoints.
- [x] Add integration tests using the repository's controlled synthetic HLS fixture only.

Phase 2 supports clear HLS VOD only. DASH remains inspect-only. Persistent jobs reject URLs with user-info, query parameters, or fragments because service-owned authenticated session flows are not enabled yet. Only same-origin playlists and segments are admitted. Downloaded tracks remain separate segment files; muxing and media processing are Phase 3.

### Phase 3 — local processing and UX

- [x] Add allowlisted FFprobe validation and FFmpeg stream-copy remux for completed clear HLS tracks.
- [x] Store SHA-256 checksums in secret-free download checkpoints and verify them before resume and processing.
- [x] Enforce a 1 GiB per-job download limit and 10 GiB local PASTA storage quota.
- [x] Resume interrupted processing jobs and clean incomplete MKV output before retrying.
- [x] Add keyboard-visible focus, labeled processing/cancel controls, and local storage usage to the queue.
- [x] Open a completed PASTA MKV in the operating system's default media player after validating that it is the completed job's own output file.
- [x] Add clear WebVTT HLS VOD subtitle download, checksum validation, sidecar export, and MKV muxing (up to eight tracks).
- [x] Add a user-exportable JSON support diagnostic report with bounded, re-sanitized event records and aggregate job summaries.
- [x] Configure Windows NSIS installer packaging and include the app icon; production Authenticode signing remains gated on a publisher certificate supplied by the release owner.

The current processor reads only checksum-verified segment files beneath the completed job directory, restricts FFmpeg/FFprobe inputs to local `file`/`concat` protocols, probes expected stream types, and remuxes with stream copy. It does not decrypt, transcode, or fetch media. Its output is `Downloads/PASTA/<job-id>/clear-media.mkv`, with selected WebVTT sidecars beside it. Processing requires FFmpeg and FFprobe on `PATH` (or executable paths in `PASTA_FFMPEG` and `PASTA_FFPROBE`). Windows installer packaging is configured; Authenticode signing cannot be completed until the owner provides a valid signing certificate and timestamp configuration.

## Phase 0 / Phase 1 definition of done

Phase 0 is complete when the workspace installs, `pnpm check` and `pnpm test` pass, and the desktop UI can inspect the local clear-HLS fixture. Phase 1 begins only after that baseline is verified. Its completion requires an OS-backed session vault, a demo resolver, structured logs with redaction tests, and an adapter conformance test suite.

The vault, demo resolver, local track selection, and redacted event journal are implemented. Service authentication and adapter conformance are still pending; commercial service adapters remain disabled.

## Commercial service integration gate

Amazon Prime Video and JioHotstar remain disabled placeholders. Their adapter requirements, current provider boundaries, and the evidence required before any third-party file-export support can be enabled are defined in [service integration requirements](service-integration-requirements.md). Do not implement account access, stream resolution, or provider downloads until that go/no-go gate is satisfied.
