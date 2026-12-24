# Developer setup

## Required software

On Windows install Node.js 22 or later, pnpm 10, Rust stable with the MSVC target, Microsoft WebView2 Runtime, FFmpeg, and FFprobe. FFmpeg and FFprobe must be available on `PATH`; alternatively, set `PASTA_FFMPEG` and `PASTA_FFPROBE` to their executable paths before launching the desktop app.

## First run

```powershell
pnpm install
pnpm check
pnpm test
```

Run the controlled fixture server in one terminal:

```powershell
pnpm demo:serve
```

Run the desktop client in another:

```powershell
pnpm desktop:dev
```

Enter `http://127.0.0.1:4174/master.m3u8` (or the title `clear-hls-demo`) and choose **Resolve and inspect**. Expected result: `clear`, two video variants, one English audio track, and one English WebVTT subtitle track. Track choices are saved on this device; URL query parameters are not stored.

## Phase 2 clear-HLS downloads

With the fixture server and desktop app running, select one or more tracks and choose **Download selected tracks**. PASTA re-fetches and inspects the manifest in the native layer before queue admission. Jobs are stored in the OS app-data directory in `jobs.sqlite3`; media segments are written beneath the user's `Downloads/PASTA/<job-id>/<track-id>/` directory. Each segment is saved atomically, and a SQLite checkpoint is updated after each completed segment. The job queue resumes queued or interrupted jobs when the app starts again. Retry attempts are bounded (three by default), use capped exponential backoff, and can be cancelled from the queue.

To run the native queue smoke test against the local fixture without clicking the UI, keep `pnpm demo:serve` running and run:

```powershell
cargo test -p pasta-desktop --lib phase2_fixture_queue_download_smoke -- --ignored --nocapture
```

This phase downloads clear HLS VOD only. It refuses protected/unknown playlists, live playlists, byte-range or fragmented-MP4 HLS features, cross-origin redirects/references, query-bearing URLs, unexpected content types, and oversized responses. DASH remains inspect-only. Downloaded audio/video are separate segment files; no decryption, muxing, or transcoding is performed. Test using only the included controlled fixture or other media you are authorized to access.

## Phase 3 local processing

After a download completes, choose **Create MKV** in the queue. The current allowlist supports exactly one selected video track, optional one audio track, and up to eight clear WebVTT subtitle tracks. PASTA verifies stored SHA-256 values, validates the local subtitle playlist and WebVTT cues, probes local media with FFprobe, then asks FFmpeg to stream-copy video/audio and mux subtitles into `Downloads/PASTA/<job-id>/clear-media.mkv`. It also saves each subtitle as `subtitle-<track-id>.vtt` beside the MKV. Subtitle processing currently supports bounded clear HLS VOD WebVTT playlists only; discontinuities, encrypted/protected media, remote playlist references during processing, and unsupported subtitle formats are rejected. No re-encoding, network input, decryption, or protected media is used. Incomplete temporary output is removed before a resumed processing attempt. The queue shows storage usage against a 10 GiB quota; each download job is separately limited to 1 GiB. A job exceeding either limit is stopped with a stable error code.

Once the MKV is created, choose **Play in media player** to open that completed PASTA output with the operating system's default app for MKV files. If no app is associated with MKV, install or choose a local player and set it as the default. PASTA only opens a completed output belonging to its own job directory; it does not open provider-managed offline files.

Choose **Export diagnostics** at the bottom of the app to save a JSON support report under `Downloads/PASTA/`. It contains a bounded recent event log and aggregate job summaries; it deliberately excludes source URLs, titles, job IDs, local media filenames, checkpoints, and credential/session data. Review the exported file before sharing it.

To create a Windows NSIS installer, run `pnpm release:windows`. Output is written under `target/release/bundle/nsis/`. The installer can be built unsigned for local testing; production Authenticode signing requires a valid publisher certificate and timestamp service configured by the release owner. PASTA does not include or invent a signing certificate.

Session material uses the operating-system credential store. PASTA does not expose credential contents to the frontend. Structured events are appended in `events.jsonl` under the app's operating-system log directory.

## Working rules

- Do not put credentials, cookies, access tokens, or real service URLs into fixtures, commits, screenshots, or logs.
- Test only with owned or otherwise authorized clear media.
- Do not turn a protected/unknown inspection result into a download job.
- Keep each external service in its own adapter crate/module and require a capability and compliance review before enabling it.

## Windows release signing

Signing credentials are intentionally not committed. Before distributing a production build, the release owner must provide an organization-issued code-signing certificate and configure the Tauri Windows signing settings (`certificateThumbprint`, `digestAlgorithm`, and `timestampUrl`) or a vetted signing command in their release environment. Until then, the generated installer is for local testing and will be unsigned.

