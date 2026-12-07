# dsh-creative-studio Native Architecture

Status: source-level implementation and tests exist. This document describes current ownership and API boundaries; a route or test does not prove that a real provider, ComfyUI install, FFmpeg build, or DSH installation has passed end-to-end validation.

## Product Boundary

The product is an independent Windows-native workbench. DSH is an optional API client. The application does not embed a WebView, React UI, or browser runtime. DSH does not own, start, stop, or supervise Core.

Three ownership layers:

1. **Rust Core** owns business rules, profiles, provider credentials, jobs, Prompt Workbench catalog state, ComfyUI configuration, video projects, and media/artifacts.
2. **Native Rust GUI** is the manual client. It calls Core over loopback HTTP and contains no second implementation of provider or project business rules.
3. **Optional DSH Host-only adapter** registers a bounded set of Agent tools and maps each to a fixed API route. It cannot call arbitrary Core methods, accept local paths, or manage Core lifecycle.

Core is a separate headless process; the eframe/egui desktop app is its HTTP client. The app does not start or supervise Core automatically. The separate Windows release launcher start-studio.cmd checks the configured port, starts Core when needed, waits for its API identity response, then opens the GUI. Closing the GUI leaves Core running. Studio remains usable without DSH.

## Request Topology

Manual lane: Native GUI -> versioned loopback HTTP API -> Core service -> provider/local subsystem -> explicit result/job receipt.

Agent lane: DSH Agent -> Host-only adapter -> same loopback HTTP API -> same Core service -> explicit result/job receipt.

Core binds only to 127.0.0.1. Default port is 47321; CREATIVE_STUDIO_PORT selects another port. The adapter apiOrigin is configured separately and must be a loopback HTTP origin. The DSH adapter returns an error when Core is unavailable and does not spawn it.

## Credentials and Data Ownership

- Default Studio data root: %LOCALAPPDATA%/dsh-creative-studio; CREATIVE_STUDIO_HOME overrides it.
- Studio persists settings, SQLite job/project/catalog state, imported source media, and generated artifacts under its own data root.
- Provider API keys and Core bearer tokens are stored/resolved through Windows Credential Manager. Keys are resolved by Core just in time and are not stored in profile JSON/SQLite, returned by profile/API responses, or copied into DSH config.
- The desktop profile form accepts provider keys in a masked input and sends them to Core's admin-only credential route. The top-bar Core token input is masked and held as an in-process override; Windows credential lookup is the fallback. Do not use shell commands that print or read real machine credentials.
- DSH Host Credentials contains the pairing credential resolved by the adapter using CREATIVE_STUDIO_PAIRING_TOKEN. Provider keys are not DSH pairing credentials.
- The adapter receives profile IDs and sanitized service results, not provider secrets. Attachment references, not paths or inline base64, carry image inputs across the DSH boundary.
- Prompt Workbench user catalogs and characters are not repository data. They are imported into Studio-owned storage from a native file picker. Local video source media and generated files are likewise outside the repository.

## Capabilities and Job Semantics

Profiles contain endpoint/model metadata and a separate capability record for each image model. Capabilities govern supported size values, optional exact pixel-size tables, custom dimensions, quality, formats, GIF generation, editing, and optional provider request fields. Core validates before forwarding; a selected model's capability record is authoritative.

The image and video paths use job receipts with explicit queued, running, succeeded, failed, and cancelled states. A 202 Accepted means the request was queued, not completed. Clients poll the job route for its terminal receipt and authorized asset references. Reusing the same request ID for the same job-creating request is idempotent.

GIF output is generation-only. Core validates frame options and returned animation bytes; GUI saves the original GIF intact, but the current GUI thumbnail preview displays only the first frame. It does not provide animated playback in the workbench preview.

## API Route Ownership

All protected `/api/v1/*` routes require a bearer token. Profile and credential administration plus Prompt Workbench import require the admin bearer token. `GET /health` is the public local health probe. The local Agent channel (`/api/v1/agent/*` and `/mcp`) enforces verified loopback `ConnectInfo<SocketAddr>` (fail-closed 403 when absent or non-loopback), blocks browser `Origin` / `Sec-Fetch-Site: cross-site` and non-loopback `Host` headers, keeps read-only `GET`/`HEAD` open on loopback, and requires a constant-time matched `Authorization: Bearer <token>` or `X-Studio-Agent-Token` on `POST`/`PUT`/`DELETE`/`PATCH` whenever `STUDIO_AGENT_TOKEN` or `<dataDir>/agent-token` is configured (reported via `X-Studio-Agent-Auth`). Credential write/delete routes are never exposed under `/api/v1/agent/*`.

| Area | Routes | Owner |
|---|---|---|
| Status and capabilities | GET /health, GET /api/v1/capabilities | Core |
| Profiles | GET /api/v1/profiles, PUT /api/v1/profiles/{id} | Core; update is admin-only |
| Provider credentials | PUT/DELETE /api/v1/profiles/{id}/credential | Core Credential Manager; admin-only |
| Images and jobs | POST /api/v1/images/generate, POST /api/v1/images/edit, GET /api/v1/jobs/{id}, GET /api/v1/jobs/{id}/assets/{asset_id} | Core |
| Recent Gallery | GET /api/v1/gallery/recent, GET /api/v1/jobs/{job_id}/assets/{asset_id}/thumbnail | Core Gallery service; authenticated, bounded thumbnails |
| Prompt Workbench | catalog, native-only import, parse, compile, expand routes under /api/v1/prompts/* | Prompt Workbench crate via Core |
| ComfyUI | status, actions, generate, history under /api/v1/comfyui/* | Core service using local comfyui.json |
| Video | project/media/clip/export routes under /api/v1/video/* | Core video service using SQLite and local media storage |

API bodies are bounded and typed. Errors have a stable error code, message, retryable flag, and request ID. Image edit uploads use multipart rather than JSON-embedded image bytes. See [docs/API-v1.md](docs/API-v1.md) for exact payloads and limits.

## Local Subsystems

**ComfyUI** is user-configured in Studio data directory comfyui.json. The config selects an HTTP loopback endpoint, optional owned-process launch spec, API-format workflow graph, and positive prompt node/input binding. Studio has explicit status/start/idle/stop/generate/history routes. Missing or invalid local config is reported as unavailable; the service does not query DSH model-statusbar.

**Video** project and clip state is saved in Studio SQLite. Imported video bytes are stored in Studio-owned media storage and referenced by ID. Timeline edits are typed trim/split/reorder/delete/zoom operations. The current UI supports these operations and queues MP4/WebM export; it is a basic timeline workflow, not a complete nonlinear editor. The local video.json only configures FFmpeg/ffprobe, media/timeout limits, and the export opt-in. Export is disabled by default. Export success depends on executable paths, codecs, source media, and free disk space; no specific machine setup is implied by the repository.

## DSH Host Adapter

The adapter has no client bundle and no browser UI. It uses the Host Credentials and Attachments APIs. Its fixed tool set is studio_status, studio_generate_image, studio_edit_image, studio_prompt, studio_comfyui, studio_video, studio_gallery_recent, and studio_job_status. GIF originals use DSH file attachments so the Host image normalizer cannot silently remove animation; an optional image attachment is a still preview.

It restricts origins to HTTP loopback, bounds requests and responses, rejects secret-shaped keys, filesystem paths, and inline encoded images, strips paths/secrets from returned JSON, forwards cancellation, and preserves explicit failure/job states. It does not reinterpret accepted work as completion. Billable generation/expansion and local video export require an explicit user request.

## Licensing and Repository Data

The repository's project-owned code is licensed under MIT in the top-level LICENSE. The Prompt Workbench crate adapts upstream prompt parsing/compilation algorithms and retains its original upstream MIT notice in crates/prompt-workbench/THIRD_PARTY_NOTICES.md; that attribution applies to the identified adaptation, not as a claim that external data or every dependency is relicensed. User-provided character/tag/style corpora are not bundled. THIRD_PARTY_NOTICES.md records the scope of notices and the limited Apache-2.0 protocol-reference note.

## Build and Verification Boundary

The intended Windows target is x86_64-pc-windows-gnu. cargo test --workspace --locked and the adapter's Node tests exercise local logic, route contracts, and mock transports. Tests are not proof of live service integration.

Before a public release, separately verify clean public repository contents and secrets/data exclusion; Windows build and native GUI startup; Core/GUI API smoke; a real profile only in a controlled environment; ComfyUI queue and result using a user's valid API workflow; FFmpeg export using the target codecs; and DSH installation plus Host Credentials resolution. This documentation-only change has not performed those live acceptance checks and makes no release claim.
