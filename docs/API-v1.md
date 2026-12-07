# Core HTTP API v1

This document describes the implemented loopback HTTP routes. Rust Core owns validation, credentials, jobs, and persistence. The native GUI and optional DSH Host adapter call this same API; it is not a general-purpose proxy.

## Transport and Security

- Default origin: http://127.0.0.1:47321; Core binds only to loopback. The server port is selected with CREATIVE_STUDIO_PORT; the DSH adapter origin is separate configuration.
- The plain-text GET / route and GET /health are unauthenticated. Protected `/api/v1/*` routes require `Authorization: Bearer <token>` (Core API bearer token; profile/credential administration routes require the distinct Core admin bearer token provisioned in Windows Credential Manager).
- The local Agent channel (`/api/v1/agent/*` and `/mcp`) enforces tiered loopback protection: all requests (including read-only `GET`/`HEAD`) must arrive over a verified loopback `ConnectInfo<SocketAddr>` (fail-closed 403 when missing or non-loopback), must not carry browser `Origin` or `Sec-Fetch-Site: cross-site` headers, and must use a loopback `Host` (`127.0.0.1`, `localhost`, or `[::1]`). Mutating/billable/plugin-executing routes (`POST`/`PUT`/`DELETE`/`PATCH`, including `POST /mcp`) additionally require a constant-time verified token via `Authorization: Bearer <token>` or `X-Studio-Agent-Token` whenever `STUDIO_AGENT_TOKEN` or `<dataDir>/agent-token` is configured; each response declares the active mode in `X-Studio-Agent-Auth`. Agent routes intentionally exclude `/profiles/{id}/credential`.
- The desktop Profiles page provides **Copy for DSH**. An explicit click copies the locally provisioned Core API pairing token to the clipboard. Save it under `CREATIVE_STUDIO_PAIRING_TOKEN` in DSH Host Credentials and clear the clipboard afterward. Profile administration uses the separate admin bearer.
- Provider API keys are managed by Studio Profiles and resolved by Core just in time through Windows Credential Manager. The DSH bridge cannot create or overwrite provider credentials.
- Image edit uses bounded multipart/form-data (one JSON metadata field and ordered images parts). It does not use base64-in-JSON. Request bodies have fixed limits in the server; the bridge also applies configured request/response bounds.
- JSON responses include a requestId. A valid X-Request-Id UUID is used when present; otherwise Core generates one. Job-creating image requests may also carry a requestId in the JSON body. Reusing it with the same operation is idempotent; reusing it for different input is rejected.
- Responses and DSH tool output omit provider secret bytes and local absolute paths. Never pass local paths, secret-shaped fields, or inline encoded image data through DSH tools.

## Envelope, Jobs, and Errors

Successful response:

~~~json
{ "requestId": "uuid", "status": "succeeded", "data": {} }
~~~

A newly created image or video export job returns HTTP 202 Accepted with the same success envelope containing a JobReceipt. A repeated idempotent request may return HTTP 200. The receipt state is one of queued, running, succeeded, failed, or cancelled. HTTP 202 is not job completion. Poll GET /api/v1/jobs/{jobId}.

Failure response:

~~~json
{ "requestId": "uuid", "error": { "code": "invalid_request", "message": "...", "retryable": false } }
~~~

Stable API error codes are service_unavailable, unauthorized, invalid_request, profile_not_found, credential_unconfigured, unsupported_capability, catalog_unavailable, upstream_error, rate_limited, job_not_found, cancelled, and internal_error. The bridge may additionally report local transport/attachment errors such as timeout, invalid_origin, attachment_unavailable, and invalid_response.

## Health, Capabilities, and Profiles

- GET /health is unauthenticated and reports Core version, ready state, storage state, and observation time.
- GET /api/v1/capabilities returns provider profiles, Prompt Workbench import counts, ComfyUI, video, and WD14 capability states. ComfyUI configured reflects its loaded local config; `available` remains null because this endpoint does not probe ComfyUI. Video configured reflects route/service initialization, while `available` reports the existing `allowExport` setting. Unknown measurements remain absent/null with a reason, not fabricated zeroes.
- GET /api/v1/profiles returns profile IDs/labels, provider, endpoint, image/text model, per-model capability tables, and a boolean credentialConfigured. It never returns secret values.
- PUT /api/v1/profiles/{id} updates profile metadata and per-model capabilities. It requires the Core admin bearer token.
- PUT /api/v1/profiles/{id}/credential accepts { credential } and stores the value in the OS credential store. DELETE /api/v1/profiles/{id}/credential clears it. Both require the Core admin bearer token; responses report only credentialConfigured.

A ModelCapability contains:

- sizes: provider size values accepted as listed (for example an aspect ratio or an exact dimension).
- sizeTable: aspect ratio -> tier -> exact WIDTHxHEIGHT pixel string. These exact values are forwarded unchanged.
- supportsCustomSize, qualities, outputFormats, gifSupport, editSupport, and optional provider extraBody.

Custom dimensions must be positive integer WIDTHxHEIGHT values, no edge above 8192 pixels, and at most 32 megapixels. Dimensions are accepted only where the selected model allows custom size. GPT Image 2.x additionally requires each edge to be a multiple of 16, total area 655,360–8,294,400 pixels, a longest edge no greater than 3840, and a longest/shortest edge ratio no greater than 3. Core validates an input size against the selected model before forwarding it.

## Image API

POST /api/v1/images/generate accepts JSON:

~~~json
{
  "profileId": "provider-profile",
  "model": "image-model",
  "prompt": "a landscape",
  "size": "1536x1024",
  "quality": "high",
  "outputFormat": "png",
  "requestId": "optional-uuid"
}
~~~

size is required and is a model-supported size value or an allowed exact dimension. Supported output formats are profile-specific png, jpeg, webp, and optionally gif. GIF is generation-only and requires the model GIF capability. It accepts 2–16 frames with duration 20–2000 ms in 10 ms increments; defaults are 9 frames and 200 ms when GIF is selected without explicit values. The Core checks returned GIF bytes and frame count. The desktop thumbnail preview displays the first frame; the saved GIF retains its animation.

POST /api/v1/images/edit is multipart: exactly one JSON metadata part and one or more ordered images parts. There is no global image-count cap: each provider limits itself (dashscope edits accept 3, the logged-in subscription channels 5, ComfyUI edits 1; every other provider is uncapped). Exceeding a provider's limit returns unsupported_capability with the provider name, its limit, and the number supplied. Per-image (16 MiB) and total (48 MiB) byte limits remain, as memory guards rather than channel semantics. Metadata is:

~~~json
{ "profileId": "provider-profile", "model": "image-model", "prompt": "edit request", "size": "1536x1024", "requestId": "optional-uuid" }
~~~

Reference images must be PNG, JPEG, or WebP. Core checks the selected model edit capability. GIF output is rejected for edits. Model capabilities may declare `editFormat` as `multipart` (default), `jsonImageUrlArray` (JSON image_url data URLs), or `formReferenceImages` (multipart JSON base64 array). Core validates the selected format and emits the corresponding request body.

Completed job receipts contain artifact IDs, media types, byte lengths, and optional dimensions. Authorized clients download bytes from GET /api/v1/jobs/{jobId}/assets/{assetId}. The route streams the artifact and does not expose its absolute storage path.

When workspace saving is configured, each artifact also carries optional `savedTo` (the absolute path of the copy written into the workspace) and `saveError` (why no copy was written: workspace not configured, saving disabled, or a write failure). A workspace write never fails the job; the artifact stays valid and the reason is reported instead. Sessions time out per channel: cloud image calls use imageTimeoutMs (default 150000, matching the DSH workbench watchdog), subscription calls use subscriptionTimeoutMs (default 300000), and ComfyUI uses comfyuiTimeoutMs (default 300000).
## Image Generation Settings

- GET /api/v1/image-gen/settings returns the stored image-generation configuration, or the defaults when nothing has been saved.
- PUT /api/v1/image-gen/settings replaces it. It requires the Core admin bearer token, because the record contains a filesystem path (workspaceRoot) that decides where generated files land. The response is { config, notes }; notes lists every automatic normalization (clamped or cleared values) so a changed value is never silent.

The record mirrors the dsh-image-gen plugin Config field-for-field: the same camelCase names (including openaiBaseURL, seedreamBaseURL, xaiBaseURL, zhipuBaseURL, comfyuiBaseURL) and the same defaults, so an exported Config can be imported directly. It holds no credential fields; provider keys stay in Windows Credential Manager and are resolved per call.

PUT replaces the whole record: omitted fields fall back to their documented defaults rather than keeping their previous values. The record's own `provider`/`*Model`/`*BaseURL` fields are defaults for import and for prefilling a new profile; image requests still resolve channel, endpoint, and model from the selected profile.

Three fields are this project's own: workspaceRoot (there is no agent session cwd to inherit, so the workspace root is explicit; unset means generated files stay in the Studio data directory), imageTimeoutMs and subscriptionTimeoutMs (the DSH plugin hard-codes 150000 and 300000; here they are configurable with the same defaults).

Workspace saving is saveToWorkspace (default true) into `<workspaceRoot>/<workspaceFolder>` (workspaceFolder defaults to dsh-image-gen; an empty string means the workspace root). workspaceFolder must stay inside the workspace: absolute paths, drive prefixes, and `..` segments are rejected. CREATIVE_STUDIO_WORKSPACE is used as the workspaceRoot fallback when the setting is absent.

comfyuiTimeoutMs is stored and normalized to the DSH range (1000–3600000) but is not yet wired to the ComfyUI service, which still validates comfyui.json timeoutMs in its own 100–120000 range. Legacy values below 1000 are preserved rather than raised.

## Recent Works Gallery

- GET /api/v1/gallery/recent?limit=N returns successful, readable image/GIF assets and exported MP4/WebM assets, sorted newest-first by completion time. limit defaults to 12 and is capped at 32; negative or non-integer values are rejected.
- GET /api/v1/jobs/{jobId}/assets/{assetId}/thumbnail returns bounded image bytes without a JSON envelope. Image and GIF assets return image/png (GIF frame 0); exported videos return image/jpeg posters from local FFmpeg. If video poster extraction is unavailable, times out, or fails, Core returns a structured error pointing to the original asset route for playback; it does not fabricate a poster.

## Prompt Workbench API

- GET /api/v1/prompts/catalog returns import state and counts. Catalog data is user-imported, lives in Studio data storage, and is not bundled in the public repository.
- POST /api/v1/prompts/import is native-admin-only. The desktop file picker selects a Prompt Workbench folder; Core validates its recognized JSON inventory. It does not accept an arbitrary path from DSH tools.
- POST /api/v1/prompts/parse accepts { text, showNsfw? }. NSFW matches are hidden unless explicitly opted in.
- POST /api/v1/prompts/compile accepts { draft, formats?, includeNegative? }. Supported format identifiers are moss, wai, pony, animagine, and krea.
- POST /api/v1/prompts/expand accepts { profileId, textModel?, prompt, nsfw? }. textModel is independent from the image model. If remote expansion is unavailable, an explicit fallback result does not claim a remote model ran.

The repository does not include the Prompt Workbench character/tag/style corpus. See crates/prompt-workbench/IMPORT_SCHEMA.md.

## ComfyUI API

Authenticated routes are GET /api/v1/comfyui/status, POST /api/v1/comfyui/actions, POST /api/v1/comfyui/generate, and GET /api/v1/comfyui/history/{promptId}. Actions are status, start, idle, and stop. Generate accepts { prompt, workflow? }; it queues the selected ComfyUI API-format graph after replacing its configured positive-prompt node/input. Its receipt indicates queue acceptance; query history for task state.

Set `workflow` to `danfang` to select the built-in text-to-image graph when there is no custom workflow with that name. `POST /api/v1/comfyui/import/{promptId}` retrieves the first output image of a completed task and returns a Studio `JobReceipt`. The imported asset is available through the standard jobs/assets and recent gallery routes.

Configuration is read from the user's Studio data directory's comfyui.json, not from an HTTP write endpoint. It contains a loopback baseUrl, timeoutMs (100–120000), an optional launch spec, an optional inputDir, selectedWorkflow, and named workflows with an API graph and positivePrompt: { nodeId, inputName } binding. img2img (params.initImage) and IPAdapter (params.ipaRef) references are local absolute paths that Studio stages into ComfyUI's input directory: files are named by their SHA-256 prefix (studio- plus 16 hex digits plus the sniffed extension), so identical content is stored once and differently-looking files with the same name cannot overwrite each other. Limits are 32 MiB per file and 8192 px per side, and only PNG / JPEG / WebP are accepted (judged by magic bytes, not by extension). inputDir defaults to launch.workingDirectory/input, then COMFYUI_HOME/input, then a built-in local default; when set explicitly it is never silently replaced. Studio only prunes its own studio-* files: beyond 64 of them, and only once they are an hour old. Missing or invalid local config is reported as unconfigured/unavailable. Studio does not invoke DSH model-statusbar routes.

## Local Video Projects

Video routes require bearer auth and are available only when the video service initializes:

- GET /api/v1/video/projects and POST /api/v1/video/projects list/create projects; create body is { name }.
- GET /api/v1/video/projects/{id} reads a project.
- PATCH /api/v1/video/projects/{id} applies a batch { edits: [...] }; POST /api/v1/video/projects/{id}/edits applies one typed edit. Operations are trim, split, reorder, delete, and timeline zoom.
- POST /api/v1/video/media imports one multipart video into Studio-managed media storage. POST /api/v1/video/projects/{id}/clips attaches an existing Studio media ID.
- POST /api/v1/video/projects/{id}/export accepts { format: "mp4" | "webm" } and queues a job. Poll its receipt and download the result using the jobs/assets routes.

Project and clip state are stored in Studio SQLite; source media are stored in the Studio media directory, not the repository. Export requires configured FFmpeg and ffprobe and is disabled by default. The local video.json supports ffmpegProgram, ffprobeProgram, maxMediaBytes, commandTimeoutMs, and allowExport. maxMediaBytes defaults to 50 MiB and is clamped to the 512 MiB HTTP body limit. Export remains disabled unless allowExport is true. Environment overrides are STUDIO_FFMPEG/FFMPEG_PATH and STUDIO_FFPROBE/FFPROBE_PATH.

This is a local editing/export workflow with typed clip operations, not a claim of a full-featured nonlinear editor. Actual codec availability and exports depend on the user's FFmpeg build.

## DSH Tool Mapping

The Host-only adapter exposes:

- studio_status -> GET /health and GET /api/v1/capabilities.
- studio_generate_image -> POST /api/v1/images/generate.
- studio_edit_image -> multipart POST /api/v1/images/edit; the Host resolves DSH image attachment refs and stores result previews through its attachment service.
- studio_prompt -> Prompt Workbench parse/compile/expand.
- studio_preview_image_gen_profile -> reads only safe OpenAI-compatible settings from DSH Image Gen; returns a ProfileUpsert-shaped preview and credential-presence boolean, never a secret or write.
- studio_comfyui -> status/actions/generate/history/import. Import uses `promptId` and returns the Studio receipt with attachment previews when available.
- studio_video -> fixed video project/media routes.
- studio_gallery_recent -> GET /api/v1/gallery/recent and authorized asset downloads; GIF/video originals use DSH file attachment refs, with optional image previews.
- studio_job_status -> GET /api/v1/jobs/{jobId}; completed GIF/video artifacts use file attachment refs.

The adapter resolves CREATIVE_STUDIO_PAIRING_TOKEN via the DSH Host Credentials service; it is not a tool parameter. It rejects local file paths, secret-shaped arguments, and encoded inline image data. It forwards cancellation and reports structured errors. The adapter never starts or stops Core. Image/text provider calls and video export may incur costs or local resource use and require explicit user request.

## Verification Scope

Source tests cover request validation, service logic, mocked provider/ComfyUI HTTP responses, routes, and adapter contract cases. Those checks do not establish a successful live provider account, a real ComfyUI workflow, a particular FFmpeg codec/export, or post-install DSH Host credential resolution. Verify those integrations in their target environments before describing them as validated.
