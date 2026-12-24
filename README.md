# PASTA — Local Media Workflow Desktop Client

**A Windows-first desktop application for inspecting media manifests, selecting tracks, managing resumable downloads of authorized clear HLS video, and packaging locally verified media into MKV.**

PASTA is a personal software-engineering project that explores secure desktop architecture, asynchronous job management, protocol parsing, persistence, and local media processing. It is not a streaming service, content provider, or DRM bypass tool.

## Live application screenshots

The desktop workspace features a responsive dashboard with a navigable sidebar, live queue/output/storage metrics, manifest and track cards, real engine readiness, and state-aware job controls. Its layout adapts to narrower windows without changing native media or protection behavior.

Captured from the redesigned, running Windows Tauri application on 24 December 2026 using the repository's synthetic HLS fixture. These are real application captures, not mockups.

### 1. Responsive media workstation and live metrics
![PASTA dashboard with local manifest entry](docs/screenshots/01-dashboard.png)

### 2. Live manifest analysis and highlighted track selection
![Clear HLS manifest with 1080p video, English audio and subtitle selected](docs/screenshots/02-manifest-tracks.png)

### 3. Completed download and verified MKV output
![Completed download queue showing MKV output and embedded subtitle](docs/screenshots/03-completed-output.png)

The demo was downloaded and remuxed successfully. FFprobe confirmed a **1920 × 1080 H.264 video stream, AAC audio, one embedded SubRip subtitle, and a 6.037-second MKV** (359,155 bytes). [View a still frame extracted from the generated synthetic MKV](docs/screenshots/04-mkv-output-frame.png). The source fixture is a synthetic test pattern, not a commercial video.


## Problem and motivation

Media manifests can expose multiple video qualities, audio languages, and subtitles. A local workflow needs to inspect those options, preserve user choices, handle interrupted transfers, and validate output without mixing sensitive account material with downloaded data. PASTA separates these concerns into explicit native-domain contracts and a responsive desktop interface.

## Features

| Capability | Implementation |
| --- | --- |
| Manifest inspection | HLS and DASH track discovery; protection classification as clear, protected, or unknown |
| Track selection | Video quality, audio, and subtitle selection with locally persisted preferences |
| Reliable job queue | SQLite-backed state and segment checkpoints, cancellation, bounded retry with backoff, restart recovery |
| Download policy | Clear HLS VOD only; rejects unsupported, encrypted, unknown, live, and unsafe inputs |
| Integrity checks | SHA-256 hashes for downloaded segments; verification before resume and processing |
| Local processing | FFprobe validates streams; FFmpeg stream-copies one video, optional one audio, and up to eight clear WebVTT subtitles into MKV |
| Storage controls | 1 GiB per download job; 10 GiB local application quota |
| Diagnostics | Structured redacted logs and user-exportable support reports |
| Native integration | Tauri command boundary, OS credential-store abstraction, default media player handoff, Windows NSIS packaging |

## Technology stack

- **Frontend:** React 19, TypeScript, Vite, CSS, Vitest
- **Desktop/native:** Tauri 2, Rust stable, Windows WebView2
- **Domain:** Rust workspace with dedicated policy, manifests, adapters, resolver, session, and job modules
- **Persistence:** SQLite, OS credential storage, local preference state
- **Media:** FFmpeg and FFprobe (installed separately)
- **Tooling:** pnpm, Cargo, Git; pinned dependency lockfiles

## Architecture

```mermaid
flowchart TD
    UI["React / TypeScript desktop UI"] --> IPC["Tauri native command boundary"]
    IPC --> RES["Resolver and adapter registry"]
    RES --> MAN["HLS / DASH manifest inspector"]
    MAN --> POLICY{"Clear media and supported download?"}
    POLICY -->|No| META["Metadata only / deny job"]
    POLICY -->|Yes| JOB["Persistent job queue"]
    JOB <--> DB[("SQLite checkpoints")]
    JOB --> SEG["Local verified segments"]
    SEG --> PROC["FFprobe + FFmpeg local processing"]
    PROC --> OUT["MKV + subtitle sidecars"]
    IPC --> VAULT["OS credential store"]
    JOB --> LOG["Redacted diagnostics"]
```

The frontend does not grant download permission. The Rust layer resolves and re-inspects inputs, applies policy, persists job transitions, and limits processing to verified local job files. The adapter architecture isolates potential future integrations from domain rules.

## Project structure

```text
PASTA/
├── apps/desktop/             # React UI and Tauri desktop shell
│   ├── src/                  # Components, types, presentation, selection tests
│   └── src-tauri/            # Native commands, jobs, local processing, packaging
├── crates/pasta-core/        # Rust domain models, parser, resolver, policy, transfer logic
├── docs/                     # Setup, architecture/implementation plan, safety boundaries
├── fixtures/clear-hls/       # Small synthetic local HLS demo (no third-party media)
├── tools/                    # Local fixture server
├── Cargo.toml / Cargo.lock
├── package.json / pnpm-lock.yaml
└── pnpm-workspace.yaml
```

## Running locally

### Prerequisites (Windows)

- Node.js 22+ and pnpm 10+
- Rust stable with the MSVC toolchain and Microsoft C++ build tools
- Microsoft Edge WebView2 Runtime
- FFmpeg and FFprobe available on PATH (or set PASTA_FFMPEG and PASTA_FFPROBE)

```powershell
git clone https://github.com/PAVAN-BUSANAMONi/PASTA.git
cd PASTA
pnpm install --frozen-lockfile
pnpm check
pnpm test
```

Start the synthetic fixture server:

```powershell
pnpm demo:serve
```

In another terminal:

```powershell
pnpm desktop:dev
```

1. Enter `http://127.0.0.1:4174/master.m3u8` or `clear-hls-demo`.
2. Choose **Resolve and inspect**. The demo exposes two video variants, English audio, and a WebVTT subtitle.
3. Select tracks, then choose **Download selected tracks**.
4. Once the job completes, select **Create MKV** (exactly one video, optionally one audio, and up to eight clear subtitles).
5. Open the completed local output with **Play in media player**.

Output: `Downloads/PASTA/<job-id>/clear-media.mkv`. Saved subtitle sidecars are placed alongside it. The included fixture is synthetic and intended for local development and testing.

## Verification and distribution

**Validated on Windows (24 December 2026):** TypeScript and Rust checks passed, and the redesigned frontend production build succeeded; 4 Vitest + 31 Rust core + 8 native tests passed (43 total, 0 failures). One opt-in native fixture smoke test was skipped by the default suite; the actual UI demo above was separately exercised end-to-end, and the generated MKV was verified with FFprobe.

```powershell
pnpm check        # TypeScript and Rust compile checks
pnpm test         # Vitest and Rust test suites
pnpm build        # Frontend production build
pnpm release:windows # Build local Windows NSIS installer
```

The native integration smoke test can be run with the fixture server running:

```powershell
cargo test -p pasta-desktop --lib phase2_fixture_queue_download_smoke -- --ignored --nocapture
```

The Windows installer is generated under `target/release/bundle/nsis/`. Production Authenticode signing requires a publisher certificate; do not treat an unsigned development build as a signed production release.

## Scope and responsible use

- Only use content you own or are otherwise authorized to access and save.
- Protected or unknown manifests are never admitted into the download pipeline.
- DASH inspection is supported; DASH downloading is not.
- Download support is intentionally limited to bounded clear HLS VOD with supported playlist and segment features.
- Amazon and JioHotstar adapters are disabled placeholders, not working integrations.
- No DRM key extraction, license circumvention, decryption, remote input to the local muxer, content hosting, or provider-managed offline media access.
- Credentials, personal data, downloaded media, build artifacts, installers, and machine-specific data are excluded from version control.

## Engineering highlights

The project demonstrates typed frontend/native communication, separation of concerns, state machine design, persistence and recoverability, integrity validation, dependency management, constrained local process execution, and defensive policy enforcement.

## Documentation

- [Developer setup and workflows](docs/setup.md)
- [Implementation plan and architecture](docs/implementation-plan.md)
- [DRM and protected-playback boundary](docs/safety-boundary.md)
- [Service integration requirements](docs/service-integration-requirements.md)
- [Local synthetic fixture](fixtures/clear-hls/README.md)

## Project status

Version **0.1.0**. This is a development-stage portfolio project with a Windows-first workflow; live commercial service integrations, production signing, broader protocol support, and cross-platform release validation are outside the current scope.

**Author:** [Busanamoni Pavan](https://github.com/PAVAN-BUSANAMONi)
