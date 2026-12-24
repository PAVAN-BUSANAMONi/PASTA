# PASTA service-integration requirements

**Status:** Requirements and release gate only. Amazon Prime Video and JioHotstar integrations remain disabled; this document does not authorize or implement access to either service.

**Scope:** Define what evidence, interfaces, safeguards, and tests would be required before PASTA could offer provider-backed downloads. PASTA is a desktop client, not a streaming platform or a way to turn an in-app offline entitlement into a permanent media file.

## 1. Current provider boundary

- Amazon's published help describes offline downloads through the Prime Video app on supported devices. It does not document a PASTA-facing export API. A download being available in an official app (including a user-selectable save location on some Windows/Android app versions) is not, by itself, permission or a supported interface for PASTA to read, convert, or export that content. See [Amazon's Prime Video download instructions](https://digprjsurvey.amazon.com/csad/help/node/GTDVUQFMY3GTZVX7).
- JioHotstar's India terms say downloadable content is temporary for offline viewing, prohibit attempts to make a permanent copy, and say availability varies by content and location. They also prohibit automated collection/scraping and bypassing content-protection or access-control measures. See [JioHotstar's India Terms of Use](https://secure-media.hotstar.com/web-assets/prod/terms-production_IN.html) (last updated December 24, 2025).
- Therefore, PASTA must not access provider app caches, private endpoints, browser/app traffic, cookies, tokens, DRM licenses or keys, or protected playback buffers. It must not screen-record, capture, decrypt, remux, or convert protected streams or app-managed offline downloads.
- These requirements describe the product boundary, not legal advice. Provider terms and written agreements must be reviewed for the relevant territory and release before an integration is enabled.

## 2. Go/no-go requirement for real provider downloads

An Amazon or JioHotstar download adapter may be enabled only when **all** of the following are documented and approved:

1. The provider offers a documented API, SDK, or partner interface for this exact use, or gives PASTA written authorization for an equivalent interface.
2. The authorization explicitly permits a third-party desktop client to save the selected content as a standalone local media file. Permission for streaming or temporary offline playback inside the provider's app is insufficient.
3. The permitted territories, content categories, account/entitlement rules, device limits, retention period, output formats, subtitle/audio handling, and any required watermarks are known and enforceable.
4. The provider's authentication method, API terms, security requirements, and rate limits are documented. A consumer account or subscription alone does not satisfy this gate.
5. The integration has a provider-approved sandbox or test procedure and has passed a separate security, privacy, and compliance review.

If any item is absent, ambiguous, expires, or is withdrawn, the adapter remains disabled. PASTA must not fill the gap with scraping, reverse engineering, private API calls, browser automation, credential/session-cookie extraction, or access to files created by the official app.

## 3. Product behavior while adapters are disabled

- Amazon and JioHotstar entries are visibly marked **Unavailable in PASTA** and may offer only an **Open official service** action. Open title-specific links only where the provider's documented interface and terms permit it; otherwise open the provider homepage.
- PASTA must not claim it can download, resolve, inspect, or export a provider title until that capability has passed the go/no-go gate.
- User-pasted provider URLs may be kept as inert references for opening the official service. PASTA must not scrape the page or use it to discover hidden media endpoints.
- The existing clear-media workflow remains available for controlled fixtures and media whose source and download rights are independently authorized. Such a workflow must not be presented as an Amazon/JioHotstar download feature.

## 4. Adapter requirements after authorization

### Authentication and session handling

- Use only the provider-approved sign-in flow and documented authorization scopes. Prefer provider-owned OAuth/SDK/browser flows where offered.
- Never ask the user to paste a provider password, OTP, cookie, bearer token, or license data into PASTA. Never read session data from another app or browser profile.
- Store only provider-approved credentials in the operating-system vault. Keep secrets out of UI state where possible, logs, telemetry, crash reports, job records, and support bundles.
- Support sign-out, revocation, expiration, and account switching. Failed or expired authorization must fail closed.

### Resolution and eligibility

- Resolve titles only through documented provider interfaces. Treat provider title IDs as opaque identifiers; do not infer private URL patterns.
- Before showing an enabled download action, obtain an authoritative provider response for the account, title, territory, device, and current entitlement.
- Require a distinct provider-confirmed capability for **standalone export**; an `offline_viewing` or playback capability must never imply export permission.
- Unknown, protected, unsupported, or non-exportable content is denied before a download job is created. Do not fall back to manifest guessing or generic stream discovery.
- Inspect HLS/DASH manifests only when the approved provider interface explicitly supplies them for an authorized standalone export. Never inspect playback manifests, extract segment URLs, or probe undocumented endpoints. Treat encryption, DRM signaling, or ambiguous protection as a hard deny.
- Expose only the tracks, languages, quality levels, and formats that the authorized interface explicitly offers.

### Transfer, files, and processing

- Transfer only an export artifact or clear media explicitly supplied by the authorized interface for standalone local use.
- Enforce provider limits for concurrency, retries, resume, expiry, retention, location, and storage. Resume only through documented provider mechanisms; do not retain a temporary offline asset beyond its authorized period.
- Do not decrypt or remove protection. If the provider's approved SDK manages protected playback or temporary offline viewing, that experience stays within the SDK/provider application; PASTA cannot extract its internal files or hand them to FFmpeg.
- Run local probing or remuxing only when the authorization explicitly permits processing and the input is a clear, standalone file. Preserve required notices and watermarks; do not defeat technical controls.
- Associate each job with a non-secret record of the adapter version, capability decision, authorization-policy version, and any provider-provided expiry. Do not log media URLs, query strings, credentials, or license data.

## 5. Architecture and UI contract

Each adapter should declare capabilities independently rather than advertise a generic `download` boolean. At minimum, the policy model must distinguish:

| Capability | Meaning |
| --- | --- |
| `openOfficialService` | Open a normal provider URL in the official app/site. |
| `resolveMetadata` | Resolve permitted title metadata through an approved interface. |
| `playback` | Provider-authorized playback only; never implies file access. |
| `offlineInProviderApp` | Temporary offline viewing managed by the provider; never implies PASTA access. |
| `standaloneExport` | Provider-authorized delivery of a standalone file to PASTA, including scope and expiry. |

The policy gate must require `standaloneExport`, a valid authorization decision, and a clear/allowed media classification before it admits a file job. UI buttons and job APIs must use this same policy result; the UI cannot override it. Amazon and JioHotstar must default to `openOfficialService` only until the go/no-go evidence is approved.

## 6. Verification and release acceptance

Before enabling a provider adapter, all of these checks must pass:

- Written authorization and the exact API/SDK/terms are recorded in the project compliance record, with a review date and territory.
- Unit tests prove playback-only, in-app-offline-only, expired, unknown, protected, and out-of-scope decisions cannot create file jobs.
- Adapter conformance tests use provider-approved sandbox data or synthetic fixtures, never production media or real user credentials in CI.
- Security tests verify no secrets or signed URLs enter logs, SQLite jobs, diagnostics, or crash output; session revocation and expiry fail closed.
- Manual acceptance confirms an authorized export is a real playable file, respects permitted track/quality/retention rules, and cannot access official-app caches or protected playback paths.
- The feature is disabled by default and can be remotely or locally disabled if authorization is withdrawn or the provider interface changes.

Until that acceptance is satisfied, the release notes and UI must say that PASTA does **not** download Amazon Prime Video or JioHotstar titles. Tests should continue using the controlled synthetic fixture or other explicitly authorized clear-media sources.

## 7. Immediate next actions

1. Keep both commercial adapters disabled; make no provider-network or account-session implementation changes.
2. If pursuing a real integration, obtain the provider's partner/developer contact and request written confirmation specifically covering third-party standalone file export to PASTA (not just playback or in-app offline viewing).
3. Record the permitted interface, territories, content, entitlements, retention, and processing rights; complete the security/compliance review.
4. Only after approval, implement a capability-limited adapter and its sandbox conformance tests. If the providers do not grant this capability, keep the official-app link behavior and continue PASTA's authorized clear-media use cases.
