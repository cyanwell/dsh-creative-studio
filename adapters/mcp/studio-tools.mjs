// Creative Studio · 宿主无关的全链路工具面（MCP 用，16 工具）
//
// ★ 为什么另起一套而不是复用 dsh-host-bridge/bridge.js：
//   bridge.js 绑死了 DSH 的三样东西 —— credentials（配对令牌）、attachments（附件仓）、
//   configEditor（读 Image Gen 配置）。别的宿主（Antigravity / Codex / Claude Code / ZCode …）
//   一样都没有。这里只走 Core 的 `/api/v1/agent/*` 本机通道：免令牌、拒浏览器、只认回环。
//   判据和 agent-soul v4 一样：「换一个宿主，改动量应该是填一个地址」。
//
// ★ 边界（与 Core 的 agent 组一致，不在这里放宽）：
//   - 不能写渠道 / 密钥（agent 组根本没有那几条路由）
//   - 覆盖图像生成/编辑、图库/工作区/灵感库、云端视频生成、HTML 代码动画渲染、
//     多轨视频工程剪辑/画中画/SRT/TTS 配音导出、MIDI 多轨编曲合成与视频配乐联动、
//     剧本分镜流水线与一键装配成片、SoulRig 2D 角色绑定与热加载插件工坊、
//     无限画布设计板协作、提示词工坊编译
//   - 出图 / 编辑 / 云端视频生成可能花钱：工具描述里写明，由宿主那一侧的模型决定何时调用

import { readFile, stat } from 'node:fs/promises'
import { readFileSync } from 'node:fs'
import { isAbsolute } from 'node:path'
import { randomUUID } from 'node:crypto'

export const DEFAULT_ORIGIN = 'http://127.0.0.1:47321'
export const SERVER_NAME = 'creative-studio'
export const SERVER_VERSION = '4.3.1'

const JSON_LIMIT = 4 * 1024 * 1024
const MIDI_RENDER_JSON_LIMIT = 32 * 1024 * 1024
const MIDI_SMF_MAX_BYTES = 4 * 1024 * 1024
const RIG_PSD_MAX_BYTES = 32 * 1024 * 1024
const RIG_DECOMPOSE_IMAGE_MAX_BYTES = 24 * 1024 * 1024
const RIG_PREVIEW_MAX_BYTES = 2 * 1024 * 1024
const ASSET_LIMIT = 16 * 1024 * 1024
const TOTAL_REFERENCE_LIMIT = 48 * 1024 * 1024
const PREVIEW_LIMIT = 4 * 1024 * 1024
const MAX_PREVIEWS = 4
const MAX_TOOL_TEXT_CHARS = 60000
const TRUNCATION_HINT = '内容较长已精简大字段，请按 id 单独查询'
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
const CANVAS_SESSION_RE = /^[A-Za-z0-9._-]{1,128}$/

const WINDOWS_RESERVED_NAME_RE = /^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])$/i

function isWindowsReservedName(raw) {
  const stem = String(raw).split('.')[0].trimEnd()
  return WINDOWS_RESERVED_NAME_RE.test(stem)
}

export class StudioIssue extends Error {
  constructor(code, message, extra = {}) {
    super(message)
    this.code = code
    this.extra = extra
  }
}

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function validLoopback(hostname) {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, '')
  if (host === 'localhost' || host === '::1') return true
  const parts = host.split('.')
  return parts.length === 4 && parts[0] === '127' && parts.every((p) => /^\d{1,3}$/.test(p) && Number(p) <= 255)
}

/** 只接受 http 回环源；带路径 / 账号 / 查询串一律拒 —— 防止被配置成把请求发到外网。 */
export function resolveOrigin(env = process.env) {
  let raw = env.CREATIVE_STUDIO_ORIGIN
  if (!raw && env.CREATIVE_STUDIO_PORT) raw = 'http://127.0.0.1:' + env.CREATIVE_STUDIO_PORT
  if (!raw) return DEFAULT_ORIGIN
  let url
  try {
    url = new URL(raw)
  } catch {
    throw new StudioIssue('invalid_origin', 'CREATIVE_STUDIO_ORIGIN 不是合法 URL：' + raw)
  }
  if (url.protocol !== 'http:' || !validLoopback(url.hostname) || url.username || url.password || url.search || url.hash || (url.pathname !== '/' && url.pathname !== '')) {
    throw new StudioIssue('invalid_origin', 'Creative Studio 地址只能是本机回环 http 源（如 http://127.0.0.1:47321），不能带路径或账号。')
  }
  return url.origin
}

/** 按文件头判断图片类型，不看扩展名。 */
export function sniffImage(bytes) {
  if (bytes.length >= 8 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) return 'image/png'
  if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) return 'image/jpeg'
  if (bytes.length >= 12 && bytes.toString('ascii', 0, 4) === 'RIFF' && bytes.toString('ascii', 8, 12) === 'WEBP') return 'image/webp'
  if (bytes.length >= 6 && bytes.toString('ascii', 0, 3) === 'GIF') return 'image/gif'
  return null
}

// ★ 工具面只有一份：tools.json。Rust 的 HTTP 腿（Core /mcp）用 include_str! 读同一个文件，
//   两条腿的工具名、参数、描述不可能漂移。
export const TOOLS = JSON.parse(readFileSync(new URL('./tools.json', import.meta.url), 'utf8'))

export function createStudioClient(options = {}) {
  const env = options.env || process.env
  const origin = options.origin || resolveOrigin(env)
  const agentToken = typeof options.agentToken === 'string'
    ? options.agentToken.trim()
    : (typeof env?.STUDIO_AGENT_TOKEN === 'string' ? env.STUDIO_AGENT_TOKEN.trim() : '')
  const fetchImpl = options.fetchImpl || globalThis.fetch
  const timeoutMs = options.timeoutMs || 45000
  const sleep = options.sleep || ((ms) => new Promise((resolve) => setTimeout(resolve, ms)))
  const readLocal = options.readFile || readFile
  const statLocal = options.stat || stat

  async function call(method, path, { body, form, accept = 'application/json', raw = false, limit = JSON_LIMIT, timeoutMs: reqTimeoutMs } = {}) {
    const url = new URL(path, origin)
    if (url.origin !== origin || !(url.pathname === '/health' || url.pathname.startsWith('/api/v1/agent/'))) {
      throw new StudioIssue('invalid_request', '路由不在 agent 通道内：' + url.pathname)
    }
    // ★ 不设 Origin 头：Core 的 agent 通道见到 Origin 就当浏览器拒掉。
    // 若用户通过 STUDIO_AGENT_TOKEN 启用了写操作分级鉴权，自动附带 X-Studio-Agent-Token。
    const headers = { Accept: accept, 'X-Request-Id': randomUUID() }
    if (agentToken) headers['X-Studio-Agent-Token'] = agentToken
    let payload
    if (form) payload = form
    else if (body !== undefined) {
      headers['Content-Type'] = 'application/json; charset=utf-8'
      payload = JSON.stringify(body)
    }
    const effectiveTimeoutMs = reqTimeoutMs ?? timeoutMs
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), effectiveTimeoutMs)
    let response
    try {
      response = await fetchImpl(url, { method, headers, body: payload, signal: controller.signal, redirect: 'error' })
    } catch (error) {
      clearTimeout(timer)
      if (controller.signal.aborted) throw new StudioIssue('timeout', `Creative Studio Core ${effectiveTimeoutMs}ms 内没有响应（${path}）。`)
      throw new StudioIssue('service_unavailable', `连不上 Creative Studio Core（${origin}）。先启动 Core：解压包里双击 start-studio.cmd，或运行 studio-server.exe；端口不是 47321 时设 CREATIVE_STUDIO_PORT。`)
    }
    try {
      const declared = Number(response.headers.get('content-length'))
      if (Number.isFinite(declared) && declared > limit) throw new StudioIssue('response_too_large', '响应超过上限')
      const buffer = Buffer.from(await response.arrayBuffer())
      if (buffer.length > limit) throw new StudioIssue('response_too_large', '响应超过上限')
      if (!response.ok) {
        let envelope = {}
        try { envelope = JSON.parse(buffer.toString('utf8')) } catch {}
        const err = isObject(envelope.error) ? envelope.error : {}
        throw new StudioIssue(typeof err.code === 'string' ? err.code : 'http_' + response.status, typeof err.message === 'string' ? err.message : `Core 返回 HTTP ${response.status}`, { httpStatus: response.status, retryable: err.retryable === true })
      }
      if (raw) return { bytes: buffer, mediaType: String(response.headers.get('content-type') || '').split(';')[0].trim().toLowerCase() }
      if (response.status === 204) return { deleted: true }
      if (url.pathname === '/health') {
        try { return JSON.parse(buffer.toString('utf8')) } catch { return { text: buffer.toString('utf8').slice(0, 2000) } }
      }
      let envelope
      try { envelope = JSON.parse(buffer.toString('utf8')) } catch { throw new StudioIssue('invalid_response', 'Core 返回的不是 JSON') }
      return isObject(envelope) && 'data' in envelope ? envelope.data : envelope
    } finally {
      clearTimeout(timer)
    }
  }

  function safeSegment(value, label) {
    const text = typeof value === 'string' ? value.trim() : ''
    if (!text || text.length > 128 || /[\\/?#\x00-\x1f\x7f]/.test(text) || text === '.' || text === '..' || text.includes('..') || isWindowsReservedName(text)) {
      throw new StudioIssue('invalid_request', `${label} 不合法：必须为 1-128 字符的安全标识符，且不能包含路径分隔符或 Windows 保留设备名`)
    }
    return encodeURIComponent(text)
  }

  function safeCanvasSession(value) {
    if (value === undefined || value === null) return 'default'
    if (typeof value !== 'string') {
      throw new StudioIssue('invalid_request', 'session 必须是字符串')
    }
    const text = value.trim()
    if (!CANVAS_SESSION_RE.test(text) || text === '.' || text === '..' || text.includes('..')) {
      throw new StudioIssue('invalid_request', 'session 不合法：必须为 1-128 字符，仅允许字母、数字、-、_、. 且不能包含 ..')
    }
    return encodeURIComponent(text)
  }

  function jobPath(jobId, suffix = '') {
    if (!UUID.test(String(jobId))) throw new StudioIssue('invalid_request', 'jobId 必须是 UUID')
    return '/api/v1/agent/jobs/' + jobId + suffix
  }

  function assetPath(jobId, assetId, suffix = '') {
    if (!UUID.test(String(assetId))) throw new StudioIssue('invalid_request', 'assetId 必须是 UUID')
    return jobPath(jobId, '/assets/' + assetId + suffix)
  }

  function projectPath(projectId, suffix = '') {
    return '/api/v1/agent/video/projects/' + safeSegment(projectId, 'projectId') + suffix
  }

  function midiProjectPath(projectId, suffix = '') {
    return '/api/v1/agent/midi/projects/' + safeSegment(projectId, 'projectId') + suffix
  }

  function storyboardPath(projectId, suffix = '') {
    return '/api/v1/agent/storyboards/' + safeSegment(projectId, 'projectId') + suffix
  }

  function rigPath(projectId, suffix = '') {
    return '/api/v1/agent/rigs/' + safeSegment(projectId, 'projectId') + suffix
  }

  async function waitJob(receipt, args, defaultWaitSeconds = 170) {
    const wait = args.wait !== false
    if (!wait || !isObject(receipt) || !receipt.jobId) return receipt
    const rawSec = typeof args.waitSeconds === 'number' && Number.isFinite(args.waitSeconds) ? args.waitSeconds : defaultWaitSeconds
    const waitSec = Math.min(600, Math.max(1, Math.floor(rawSec)))
    const deadline = Date.now() + waitSec * 1000
    let current = receipt
    let transientErrors = 0
    while (['queued', 'running'].includes(current.state) && Date.now() < deadline) {
      await sleep(options.pollMs ?? 1500)
      try {
        current = await call('GET', jobPath(current.jobId))
        transientErrors = 0
      } catch (error) {
        const isTransient = error instanceof StudioIssue && (
          error.code === 'timeout' ||
          error.code === 'service_unavailable' ||
          error.extra?.retryable === true ||
          (typeof error.extra?.httpStatus === 'number' && error.extra.httpStatus >= 500)
        )
        if (isTransient && transientErrors < 2 && Date.now() < deadline) {
          transientErrors += 1
          continue
        }
        throw error
      }
    }
    return current
  }

  async function resolveVideoProfileId(profileId) {
    if (typeof profileId === 'string' && profileId.trim()) return profileId.trim()
    const result = await call('GET', '/api/v1/agent/profiles')
    const list = Array.isArray(result?.profiles) ? result.profiles : Array.isArray(result) ? result : []
    const chosen = list.find((p) => p?.credentialConfigured && typeof p?.id === 'string' && p.id.trim())
      || list.find((p) => typeof p?.id === 'string' && p.id.trim())
    if (!chosen) {
      throw new StudioIssue('profile_not_found', 'Core 里还没有配置渠道，无法自动选择 profileId。请先在桌面端「渠道设置」新建渠道并保存密钥，或显式传入 profileId。')
    }
    return chosen.id.trim()
  }

  async function previews(items, max) {
    const blocks = []
    const warnings = []
    for (const item of items) {
      if (blocks.length >= max) break
      if (!item?.jobId || !item?.assetId) continue
      try {
        const thumb = await call('GET', assetPath(item.jobId, item.assetId, '/thumbnail?edge=768'), { accept: 'image/*', raw: true, limit: PREVIEW_LIMIT })
        if (!thumb.mediaType.startsWith('image/')) continue
        blocks.push({ type: 'image', data: thumb.bytes.toString('base64'), mimeType: thumb.mediaType })
      } catch (error) {
        warnings.push({ assetId: item.assetId, code: error.code || 'preview_failed', message: error.message })
      }
    }
    return { blocks, warnings }
  }

  async function receiptResult(receipt, wantPreview = true) {
    const artifacts = Array.isArray(receipt?.artifacts) ? receipt.artifacts : []
    const items = artifacts.map((artifact) => ({ jobId: receipt.jobId, assetId: artifact.assetId }))
    const done = receipt?.state === 'succeeded'
    const { blocks, warnings } = done && wantPreview ? await previews(items, MAX_PREVIEWS) : { blocks: [], warnings: [] }
    const data = { ...receipt }
    if (warnings.length) data.previewWarnings = warnings
    if (receipt?.state === 'failed' || receipt?.state === 'cancelled') {
      return { data, images: blocks, isError: true }
    }
    if (['queued', 'running'].includes(receipt?.state)) data.hint = '任务还在进行，稍后用 studio_job_status 查询 jobId。'
    return { data, images: blocks }
  }

  async function collectReferences(args) {
    const form = new FormData()
    let total = 0
    let count = 0
    for (const ref of Array.isArray(args.assets) ? args.assets : []) {
      const file = await call('GET', assetPath(ref.jobId, ref.assetId), { accept: 'image/*', raw: true, limit: ASSET_LIMIT })
      const type = sniffImage(file.bytes)
      if (!type || type === 'image/gif') throw new StudioIssue('invalid_request', `图库作品 ${ref.assetId} 不是可用作参考的 PNG / JPEG / WebP`)
      total += file.bytes.length
      count += 1
      form.append('images', new Blob([file.bytes], { type }), `reference-${count}.${type.split('/')[1].replace('jpeg', 'jpg')}`)
    }
    for (const path of Array.isArray(args.paths) ? args.paths : []) {
      if (typeof path !== 'string' || !isAbsolute(path)) throw new StudioIssue('invalid_request', '参考图路径必须是绝对路径：' + path)
      const info = await statLocal(path).catch(() => null)
      if (!info || !info.isFile()) throw new StudioIssue('invalid_request', '找不到参考图文件：' + path)
      if (info.size > ASSET_LIMIT) throw new StudioIssue('invalid_request', `参考图超过 16 MiB：${path}`)
      const bytes = Buffer.from(await readLocal(path))
      const type = sniffImage(bytes)
      if (!type || type === 'image/gif') throw new StudioIssue('invalid_request', '参考图只接受 PNG / JPEG / WebP（按文件头判断）：' + path)
      total += bytes.length
      count += 1
      form.append('images', new Blob([bytes], { type }), `reference-${count}.${type.split('/')[1].replace('jpeg', 'jpg')}`)
    }
    if (count === 0) throw new StudioIssue('invalid_request', '至少给一张参考图：assets（图库作品）或 paths（本机绝对路径）。')
    if (total > TOTAL_REFERENCE_LIMIT) throw new StudioIssue('invalid_request', '参考图合计超过 48 MiB')
    return form
  }

  function pick(args, names) {
    const out = {}
    for (const name of names) if (args[name] !== undefined && args[name] !== '') out[name] = args[name]
    return out
  }

  const handlers = {
    async studio_status() {
      const health = await call('GET', '/health')
      const [capabilities, comfyui] = await Promise.all([
        call('GET', '/api/v1/agent/capabilities').catch((error) => ({ error: { code: error.code, message: error.message } })),
        call('GET', '/api/v1/agent/comfyui/status').catch((error) => ({ error: { code: error.code, message: error.message } })),
      ])
      return { data: { origin, health, capabilities, comfyui } }
    },
    async studio_describe() {
      const [studio, profiles] = await Promise.all([call('GET', '/api/v1/agent/studio'), call('GET', '/api/v1/agent/profiles')])
      const list = Array.isArray(profiles?.profiles) ? profiles.profiles : []
      const data = { profiles: list, studio }
      if (list.length === 0) data.hint = 'Core 里还没有渠道。请在桌面端「渠道设置」新建渠道并保存密钥（Agent 通道刻意不能写渠道和密钥）。'
      return { data }
    },
    async studio_generate_image(args) {
      const body = { profileId: args.profileId, prompt: args.prompt, size: args.size, ...pick(args, ['model', 'quality', 'count', 'extraBody']) }
      if (args.output_format) body.outputFormat = args.output_format
      if (args.frame_count) body.frameCount = args.frame_count
      if (args.frame_duration_ms) body.frameDurationMs = args.frame_duration_ms
      const receipt = await call('POST', '/api/v1/agent/images/generate', { body })
      return receiptResult(await waitJob(receipt, args))
    },
    async studio_edit_image(args) {
      const form = await collectReferences(args)
      const metadata = { profileId: args.profileId, prompt: args.prompt, ...pick(args, ['model', 'size', 'quality']) }
      if (args.output_format) metadata.outputFormat = args.output_format
      form.append('metadata', JSON.stringify(metadata))
      const receipt = await call('POST', '/api/v1/agent/images/edit', { form })
      return receiptResult(await waitJob(receipt, args))
    },
    async studio_job_status(args) {
      const receipt = await call('GET', jobPath(args.jobId))
      return receiptResult(await waitJob(receipt, { wait: args.wait === true, waitSeconds: args.waitSeconds }), args.preview !== false)
    },
    async studio_gallery(args) {
      const params = new URLSearchParams()
      params.set('limit', String(args.limit ?? 8))
      if (args.query) params.set('query', args.query)
      if (args.media) params.set('media', args.media)
      if (args.favorite !== undefined) params.set('favorite', args.favorite ? 'yes' : 'no')
      if (args.model) params.set('model', args.model)
      if (args.cursor) params.set('cursor', args.cursor)
      const page = await call('GET', '/api/v1/agent/gallery/page?' + params)
      const items = Array.isArray(page?.items) ? page.items : []
      const { blocks, warnings } = await previews(items.filter((item) => String(item.mediaType || '').startsWith('image/')), args.preview ?? MAX_PREVIEWS)
      const data = { ...page }
      if (warnings.length) data.previewWarnings = warnings
      return { data, images: blocks }
    },
    async studio_save_to_workspace(args) {
      return { data: await call('POST', assetPath(args.jobId, args.assetId, '/save-workspace')) }
    },
    async studio_inspiration(args) {
      const params = new URLSearchParams()
      if (args.q) params.set('q', args.q)
      if (args.category) params.set('category', args.category)
      params.set('limit', String(args.limit ?? 10))
      return { data: await call('GET', '/api/v1/agent/inspiration/search?' + params) }
    },
    async studio_generate_video(args) {
      if (typeof args.prompt !== 'string' || !args.prompt.trim()) {
        throw new StudioIssue('invalid_request', 'prompt 为必填非空字符串')
      }
      const hasFirstJob = Boolean(args.firstFrameJobId)
      const hasFirstAsset = Boolean(args.firstFrameAssetId)
      if (hasFirstJob !== hasFirstAsset) {
        throw new StudioIssue('invalid_request', 'firstFrameJobId 与 firstFrameAssetId 必须成对提供')
      }
      if (hasFirstJob) {
        if (!UUID.test(String(args.firstFrameJobId))) throw new StudioIssue('invalid_request', 'firstFrameJobId 必须是 UUID')
        if (!UUID.test(String(args.firstFrameAssetId))) throw new StudioIssue('invalid_request', 'firstFrameAssetId 必须是 UUID')
      }
      const hasLastJob = Boolean(args.lastFrameJobId)
      const hasLastAsset = Boolean(args.lastFrameAssetId)
      if (hasLastJob !== hasLastAsset) {
        throw new StudioIssue('invalid_request', 'lastFrameJobId 与 lastFrameAssetId 必须成对提供')
      }
      if (hasLastJob) {
        if (!UUID.test(String(args.lastFrameJobId))) throw new StudioIssue('invalid_request', 'lastFrameJobId 必须是 UUID')
        if (!UUID.test(String(args.lastFrameAssetId))) throw new StudioIssue('invalid_request', 'lastFrameAssetId 必须是 UUID')
      }
      if (args.durationSeconds !== undefined && (!Number.isInteger(args.durationSeconds) || args.durationSeconds < 1 || args.durationSeconds > 30)) {
        throw new StudioIssue('invalid_request', 'durationSeconds 必须是 1-30 的整数')
      }
      if (args.fps !== undefined && (!Number.isInteger(args.fps) || args.fps < 8 || args.fps > 60)) {
        throw new StudioIssue('invalid_request', 'fps 必须是 8-60 的整数')
      }
      if (args.extraBody !== undefined && !isObject(args.extraBody)) {
        throw new StudioIssue('invalid_request', 'extraBody 必须是 JSON 对象')
      }
      const profileId = await resolveVideoProfileId(args.profileId)
      const body = {
        profileId,
        prompt: args.prompt,
        ...pick(args, [
          'model', 'negativePrompt', 'durationSeconds', 'aspectRatio', 'resolution', 'fps',
          'firstFrameJobId', 'firstFrameAssetId', 'lastFrameJobId', 'lastFrameAssetId',
          'generateAudio', 'seed', 'protocol', 'extraBody', 'attachToProjectId',
        ]),
      }
      const receipt = await call('POST', '/api/v1/agent/video/generate', { body })
      return receiptResult(await waitJob(receipt, args, 300), false)
    },
    async studio_render_html_animation(args) {
      const action = args.action ?? 'render'
      if (action === 'list_templates') {
        return { data: await call('GET', '/api/v1/agent/video/html-animation/templates') }
      }
      if (action !== 'render') {
        throw new StudioIssue('invalid_request', 'action 只能是 render 或 list_templates')
      }
      let tpl = null
      if (typeof args.templateId === 'string' && args.templateId.trim()) {
        const tid = args.templateId.trim()
        const resp = await call('GET', '/api/v1/agent/video/html-animation/templates')
        const templates = Array.isArray(resp) ? resp : Array.isArray(resp?.templates) ? resp.templates : []
        tpl = templates.find((item) => item?.id === tid)
        if (!tpl || typeof tpl.html !== 'string' || !tpl.html.trim()) {
          throw new StudioIssue('invalid_request', `找不到内置 HTML 动画模板：${tid}（可先用 action="list_templates" 查询）`)
        }
      }
      const customHtml = typeof args.html === 'string' && args.html.trim() ? args.html : ''
      const html = customHtml || (tpl ? tpl.html : '')
      if (!html.trim()) {
        throw new StudioIssue('invalid_request', 'action=render 必须提供 html，或指定内置模板 templateId')
      }
      const width = args.width ?? tpl?.width
      const height = args.height ?? tpl?.height
      const fps = args.fps ?? tpl?.fps
      const durationMs = args.durationMs ?? tpl?.durationMs
      if (width !== undefined && (!Number.isInteger(width) || width < 64 || width > 1920 || width % 2 !== 0)) {
        throw new StudioIssue('invalid_request', 'width 必须是 64-1920 之间的偶数')
      }
      if (height !== undefined && (!Number.isInteger(height) || height < 64 || height > 1920 || height % 2 !== 0)) {
        throw new StudioIssue('invalid_request', 'height 必须是 64-1920 之间的偶数')
      }
      if (fps !== undefined && (!Number.isInteger(fps) || fps < 10 || fps > 60)) {
        throw new StudioIssue('invalid_request', 'fps 必须是 10-60 之间的整数')
      }
      if (durationMs !== undefined && (!Number.isInteger(durationMs) || durationMs < 500 || durationMs > 30000)) {
        throw new StudioIssue('invalid_request', 'durationMs 必须是 500-30000 之间的整数')
      }
      if (args.format !== undefined && !['mp4', 'webm'].includes(args.format)) {
        throw new StudioIssue('invalid_request', 'format 只能是 mp4 或 webm')
      }
      const body = { html }
      const title = (typeof args.title === 'string' && args.title.trim()) ? args.title : tpl?.name
      if (typeof title === 'string' && title.trim()) body.title = title
      if (width !== undefined) body.width = width
      if (height !== undefined) body.height = height
      if (fps !== undefined) body.fps = fps
      if (durationMs !== undefined) body.durationMs = durationMs
      if (args.format) body.format = args.format
      if (args.transparent !== undefined) body.transparent = Boolean(args.transparent)
      if (args.attachToProjectId) body.attachToProjectId = args.attachToProjectId
      const receipt = await call('POST', '/api/v1/agent/video/html-animation/render', { body })
      return receiptResult(await waitJob(receipt, args, 180), false)
    },
    async studio_video_project(args) {
      switch (args.action) {
        case 'list':
          return { data: await call('GET', '/api/v1/agent/video/projects') }
        case 'create': {
          if (args.name !== undefined && args.name !== null && typeof args.name !== 'string') {
            throw new StudioIssue('invalid_request', 'name 必须是字符串')
          }
          const name = typeof args.name === 'string' && args.name.trim() ? args.name.trim() : '未命名视频工程'
          if (Array.from(name).length > 200) {
            throw new StudioIssue('invalid_request', '工程名称不能超过 200 字')
          }
          if (args.width !== undefined && (!Number.isInteger(args.width) || args.width < 64 || args.width > 3840 || args.width % 2 !== 0)) {
            throw new StudioIssue('invalid_request', 'width 必须是 64-3840 之间的偶数')
          }
          if (args.height !== undefined && (!Number.isInteger(args.height) || args.height < 64 || args.height > 3840 || args.height % 2 !== 0)) {
            throw new StudioIssue('invalid_request', 'height 必须是 64-3840 之间的偶数')
          }
          if (args.fps !== undefined && (!Number.isInteger(args.fps) || args.fps < 10 || args.fps > 60)) {
            throw new StudioIssue('invalid_request', 'fps 必须是 10-60 之间的整数')
          }
          const body = { name, ...pick(args, ['width', 'height', 'fps']) }
          return { data: await call('POST', '/api/v1/agent/video/projects', { body }) }
        }
        case 'get':
          return { data: await call('GET', projectPath(args.projectId)) }
        case 'delete':
          return { data: await call('DELETE', projectPath(args.projectId)) }
        case 'attach_gallery': {
          const path = projectPath(args.projectId, '/clips/from-gallery')
          if (!UUID.test(String(args.jobId))) throw new StudioIssue('invalid_request', 'jobId 必须是 UUID')
          if (!UUID.test(String(args.assetId))) throw new StudioIssue('invalid_request', 'assetId 必须是 UUID')
          const body = { jobId: args.jobId, assetId: args.assetId, ...pick(args, ['durationMs', 'kenBurns']) }
          return { data: await call('POST', path, { body }) }
        }
        case 'attach_pip': {
          const path = projectPath(args.projectId, '/pip/from-gallery')
          if (!UUID.test(String(args.jobId))) throw new StudioIssue('invalid_request', 'jobId 必须是 UUID')
          if (!UUID.test(String(args.assetId))) throw new StudioIssue('invalid_request', 'assetId 必须是 UUID')
          if (args.startMs !== undefined && (!Number.isInteger(args.startMs) || args.startMs < 0 || args.startMs > 604800000)) {
            throw new StudioIssue('invalid_request', 'startMs 必须是 0-604800000 之间的整数')
          }
          if (args.endMs !== undefined && (!Number.isInteger(args.endMs) || args.endMs <= (args.startMs ?? 0) || args.endMs > 604800000)) {
            throw new StudioIssue('invalid_request', 'endMs 必须是大于 startMs 且不超过 604800000 的整数')
          }
          for (const [k, min, max] of [['x', 0, 1], ['y', 0, 1], ['scale', 0.05, 2], ['opacity', 0, 1]]) {
            if (args[k] !== undefined && (typeof args[k] !== 'number' || !Number.isFinite(args[k]) || args[k] < min || args[k] > max)) {
              throw new StudioIssue('invalid_request', `${k} 必须是 ${min}-${max} 之间的有限数字`)
            }
          }
          const body = {
            jobId: args.jobId,
            assetId: args.assetId,
            ...pick(args, ['startMs', 'endMs', 'durationMs', 'x', 'y', 'scale', 'opacity', 'label']),
          }
          return { data: await call('POST', path, { body }) }
        }
        case 'edit': {
          if (!isObject(args.edit) || typeof args.edit.operation !== 'string' || !args.edit.operation.trim()) {
            throw new StudioIssue('invalid_request', 'action=edit 必须提供含 operation 字段的 edit 对象')
          }
          return { data: await call('POST', projectPath(args.projectId, '/edits'), { body: args.edit }) }
        }
        case 'undo':
          return { data: await call('POST', projectPath(args.projectId, '/undo')) }
        case 'redo':
          return { data: await call('POST', projectPath(args.projectId, '/redo')) }
        case 'export_srt': {
          const path = projectPath(args.projectId, '/srt?format=json')
          const rawRes = await call('GET', path, { accept: 'application/json, text/plain', raw: true })
          if (rawRes.mediaType.includes('application/json')) {
            let envelope
            try {
              envelope = JSON.parse(rawRes.bytes.toString('utf8'))
            } catch {
              throw new StudioIssue('invalid_response', 'Core 返回的不是有效 JSON')
            }
            const inner = isObject(envelope) && 'data' in envelope ? envelope.data : envelope
            return { data: { projectId: String(args.projectId).trim(), ...(isObject(inner) ? inner : { srt: String(inner ?? '') }) } }
          }
          return { data: { projectId: String(args.projectId).trim(), srt: rawRes.bytes.toString('utf8') } }
        }
        case 'tts_voiceover': {
          const path = projectPath(args.projectId, '/tts-voiceover')
          if (!['eleven_labs_compat', 'open_ai_speech', 'windows_sapi'].includes(args.provider)) {
            throw new StudioIssue('invalid_request', 'provider 必须是 eleven_labs_compat | open_ai_speech | windows_sapi')
          }
          if (typeof args.text !== 'string' || !args.text.trim()) {
            throw new StudioIssue('invalid_request', 'action=tts_voiceover 必须提供非空 text')
          }
          if (args.startMs !== undefined && (!Number.isInteger(args.startMs) || args.startMs < 0 || args.startMs > 604800000)) {
            throw new StudioIssue('invalid_request', 'startMs 必须是 0-604800000 之间的整数')
          }
          if (args.volume !== undefined && (typeof args.volume !== 'number' || !Number.isFinite(args.volume) || args.volume < 0 || args.volume > 2)) {
            throw new StudioIssue('invalid_request', 'volume 必须是 0.0-2.0 之间的有限数字')
          }
          const body = {
            provider: args.provider,
            text: args.text,
            ...pick(args, [
              'baseUrl', 'apiKey', 'voiceId', 'voiceName', 'modelId', 'speed',
              'stability', 'similarityBoost', 'startMs', 'volume',
              'attachSubtitles', 'replaceSubtitles', 'clipName',
            ]),
          }
          return { data: await call('POST', path, { body }) }
        }
        case 'export': {
          const format = args.format || 'mp4'
          if (!['mp4', 'webm'].includes(format)) {
            throw new StudioIssue('invalid_request', 'format 只能是 mp4 或 webm')
          }
          const receipt = await call('POST', projectPath(args.projectId, '/export'), { body: { format } })
          return receiptResult(await waitJob(receipt, args, 300), false)
        }
        default:
          throw new StudioIssue('invalid_request', 'action 必须是 list | create | get | delete | attach_gallery | attach_pip | edit | undo | redo | export_srt | tts_voiceover | export')
      }
    },
    async studio_canvas_design(args) {
      const session = safeCanvasSession(args.session)
      switch (args.action) {
        case 'digest':
          return { data: await call('GET', `/api/v1/agent/canvas/${session}/digest`) }
        case 'get':
          return { data: await call('GET', `/api/v1/agent/canvas/${session}/state`) }
        case 'push': {
          if (!isObject(args.state)) {
            throw new StudioIssue('invalid_request', 'action=push 必须提供 state 对象（CanvasStatePush）')
          }
          const body = { ...args.state }
          if (body.updatedAt === undefined) body.updatedAt = Date.now()
          return { data: await call('POST', `/api/v1/agent/canvas/${session}/state`, { body }) }
        }
        default:
          throw new StudioIssue('invalid_request', 'action 必须是 digest | get | push')
      }
    },
    async studio_prompt_compile(args) {
      const hasText = typeof args.text === 'string' && args.text.trim().length > 0
      const hasDraft = args.draft !== undefined && args.draft !== null
      if (!hasText && !hasDraft) {
        throw new StudioIssue('invalid_request', '请提供 text（自然语言/标签串）或 draft（结构化草稿对象）')
      }
      if (hasDraft && !isObject(args.draft)) {
        throw new StudioIssue('invalid_request', 'draft 必须是 JSON 对象')
      }
      if (args.formats !== undefined && (!Array.isArray(args.formats) || args.formats.some((f) => typeof f !== 'string' || !f.trim()))) {
        throw new StudioIssue('invalid_request', 'formats 必须是非空字符串数组')
      }
      const body = {
        formats: Array.isArray(args.formats) && args.formats.length > 0 ? args.formats : ['moss'],
        includeNegative: args.includeNegative !== false,
      }
      if (hasText) body.text = args.text
      if (hasDraft) body.draft = args.draft
      return { data: await call('POST', '/api/v1/agent/prompt/compile', { body }) }
    },
    async studio_midi_project(args) {
      switch (args.action) {
        case 'templates':
          return { data: await call('GET', '/api/v1/agent/midi/templates') }
        case 'list':
          return { data: await call('GET', '/api/v1/agent/midi/projects') }
        case 'create': {
          const body = {}
          if (args.name !== undefined && args.name !== null) {
            if (typeof args.name !== 'string') {
              throw new StudioIssue('invalid_request', 'name 必须是字符串')
            }
            const trimmed = args.name.trim()
            if (Array.from(trimmed).length > 120) {
              throw new StudioIssue('invalid_request', '工程名称不能超过 120 字')
            }
            if (trimmed) body.name = trimmed
          }
          if (args.bpm !== undefined && args.bpm !== null) {
            if (typeof args.bpm !== 'number' || !Number.isFinite(args.bpm) || args.bpm < 30 || args.bpm > 300) {
              throw new StudioIssue('invalid_request', 'bpm 必须是 30-300 之间的有限数字')
            }
            body.bpm = args.bpm
          }
          if (args.templateId !== undefined && args.templateId !== null) {
            if (typeof args.templateId !== 'string' || !args.templateId.trim() || args.templateId.trim().length > 128) {
              throw new StudioIssue('invalid_request', 'templateId 必须是 1-128 字符的非空字符串')
            }
            body.templateId = args.templateId.trim()
          }
          return { data: await call('POST', '/api/v1/agent/midi/projects', { body }) }
        }
        case 'get':
          return { data: await call('GET', midiProjectPath(args.projectId)) }
        case 'edit': {
          const path = midiProjectPath(args.projectId, '/edits')
          if (!isObject(args.edit) || typeof args.edit.operation !== 'string' || !args.edit.operation.trim()) {
            throw new StudioIssue('invalid_request', 'action=edit 必须提供含 operation 字段的 edit 对象')
          }
          return { data: await call('POST', path, { body: args.edit }) }
        }
        case 'undo':
          return { data: await call('POST', midiProjectPath(args.projectId, '/undo')) }
        case 'redo':
          return { data: await call('POST', midiProjectPath(args.projectId, '/redo')) }
        case 'render_wav': {
          const path = midiProjectPath(args.projectId, '/render-wav?format=json')
          const data = await call('POST', path, { limit: MIDI_RENDER_JSON_LIMIT })
          return { data }
        }
        case 'send_to_video': {
          const path = midiProjectPath(args.projectId, '/send-to-video')
          safeSegment(args.videoProjectId, 'videoProjectId')
          const body = { videoProjectId: args.videoProjectId.trim() }
          if (args.startMs !== undefined && args.startMs !== null) {
            if (!Number.isInteger(args.startMs) || args.startMs < 0 || args.startMs > 604800000) {
              throw new StudioIssue('invalid_request', 'startMs 必须是 0-604800000 之间的整数')
            }
            body.startMs = args.startMs
          }
          if (args.volume !== undefined && args.volume !== null) {
            if (typeof args.volume !== 'number' || !Number.isFinite(args.volume) || args.volume < 0 || args.volume > 2) {
              throw new StudioIssue('invalid_request', 'volume 必须是 0.0-2.0 之间的有限数字')
            }
            body.volume = args.volume
          }
          return { data: await call('POST', path, { body }) }
        }
        case 'export_mid': {
          const path = midiProjectPath(args.projectId, '/export-mid?format=json')
          const rawRes = await call('GET', path, {
            accept: 'application/json, audio/midi',
            raw: true,
            limit: 8 * 1024 * 1024,
          })
          if (rawRes.mediaType.includes('application/json')) {
            let envelope
            try {
              envelope = JSON.parse(rawRes.bytes.toString('utf8'))
            } catch {
              throw new StudioIssue('invalid_response', 'Core 返回的不是有效 JSON')
            }
            return { data: isObject(envelope) && 'data' in envelope ? envelope.data : envelope }
          }
          return {
            data: {
              midBase64: rawRes.bytes.toString('base64'),
              bytes: rawRes.bytes.length,
              mediaType: rawRes.mediaType || 'audio/midi',
            },
          }
        }
        case 'import_mid': {
          if (typeof args.midBase64 !== 'string' || !args.midBase64.trim()) {
            throw new StudioIssue('invalid_request', 'action=import_mid 必须提供非空 midBase64 字符串')
          }
          const compact = args.midBase64.replace(/\s+/g, '')
          const estimatedBytes = Math.floor((compact.length * 3) / 4)
          if (estimatedBytes > MIDI_SMF_MAX_BYTES) {
            throw new StudioIssue('invalid_request', 'midBase64 解码后超过 4 MiB 上限')
          }
          const body = { midBase64: compact }
          if (args.name !== undefined && args.name !== null) {
            if (typeof args.name !== 'string') {
              throw new StudioIssue('invalid_request', 'name 必须是字符串')
            }
            const trimmed = args.name.trim()
            if (Array.from(trimmed).length > 120) {
              throw new StudioIssue('invalid_request', '工程名称不能超过 120 字')
            }
            if (trimmed) body.name = trimmed
          }
          return { data: await call('POST', '/api/v1/agent/midi/projects/import-mid', { body, limit: 8 * 1024 * 1024 }) }
        }
        case 'delete':
          return { data: await call('DELETE', midiProjectPath(args.projectId)) }
        default:
          throw new StudioIssue('invalid_request', 'action 必须是 templates | list | create | get | edit | undo | redo | render_wav | send_to_video | export_mid | import_mid | delete')
      }
    },
    async studio_storyboard(args) {
      switch (args.action) {
        case 'list':
          return { data: await call('GET', '/api/v1/agent/storyboards') }
        case 'create': {
          if (typeof args.title !== 'string' || !args.title.trim()) {
            throw new StudioIssue('invalid_request', 'action=create 必须提供非空 title')
          }
          if (Array.from(args.title.trim()).length > 120) {
            throw new StudioIssue('invalid_request', 'title 不能超过 120 字')
          }
          if (typeof args.script !== 'string' || !args.script.trim()) {
            throw new StudioIssue('invalid_request', 'action=create 必须提供非空 script')
          }
          if (args.width !== undefined && (!Number.isInteger(args.width) || args.width < 64 || args.width > 3840 || args.width % 2 !== 0)) {
            throw new StudioIssue('invalid_request', 'width 必须是 64-3840 之间的偶数')
          }
          if (args.height !== undefined && (!Number.isInteger(args.height) || args.height < 64 || args.height > 3840 || args.height % 2 !== 0)) {
            throw new StudioIssue('invalid_request', 'height 必须是 64-3840 之间的偶数')
          }
          if (args.fps !== undefined && (!Number.isInteger(args.fps) || args.fps < 10 || args.fps > 60)) {
            throw new StudioIssue('invalid_request', 'fps 必须是 10-60 之间的整数')
          }
          if (args.targetShots !== undefined && (!Number.isInteger(args.targetShots) || args.targetShots < 1 || args.targetShots > 24)) {
            throw new StudioIssue('invalid_request', 'targetShots 必须是 1-24 之间的整数')
          }
          const body = {
            title: args.title.trim(),
            script: args.script,
            ...pick(args, ['stylePreset', 'width', 'height', 'fps', 'bgmTemplateId', 'targetShots']),
          }
          return { data: await call('POST', '/api/v1/agent/storyboards', { body }) }
        }
        case 'get':
          return { data: await call('GET', storyboardPath(args.projectId)) }
        case 'update': {
          const path = storyboardPath(args.projectId)
          if (args.shots !== undefined && !Array.isArray(args.shots)) {
            throw new StudioIssue('invalid_request', 'shots 必须是数组')
          }
          const body = { ...pick(args, ['title', 'script', 'stylePreset', 'shots']) }
          if (args.bgmTemplateId !== undefined) body.bgmTemplateId = args.bgmTemplateId
          return { data: await call('PUT', path, { body }) }
        }
        case 'bind_shot': {
          const pid = safeSegment(args.projectId, 'projectId')
          const sid = safeSegment(args.shotId, 'shotId')
          if (!UUID.test(String(args.jobId))) throw new StudioIssue('invalid_request', 'jobId 必须是 UUID')
          if (!UUID.test(String(args.assetId))) throw new StudioIssue('invalid_request', 'assetId 必须是 UUID')
          return {
            data: await call('POST', `/api/v1/agent/storyboards/${pid}/shots/${sid}/bind`, {
              body: { jobId: args.jobId, assetId: args.assetId },
            }),
          }
        }
        case 'assemble':
          return { data: await call('POST', storyboardPath(args.projectId, '/assemble')) }
        case 'delete':
          return { data: await call('DELETE', storyboardPath(args.projectId)) }
        default:
          throw new StudioIssue('invalid_request', 'action 必须是 list | create | get | update | bind_shot | assemble | delete')
      }
    },
    async studio_rig_project(args) {
      switch (args.action) {
        case 'list':
          return { data: await call('GET', '/api/v1/agent/rigs') }
        case 'get':
          return { data: await call('GET', rigPath(args.projectId)) }
        case 'create_demo': {
          const body = {}
          if (args.name !== undefined && args.name !== null) {
            if (typeof args.name !== 'string') throw new StudioIssue('invalid_request', 'name 必须是字符串')
            const trimmed = args.name.trim()
            if (Array.from(trimmed).length > 120) throw new StudioIssue('invalid_request', '工程名称不能超过 120 字')
            if (trimmed) body.name = trimmed
          }
          if (args.presetId !== undefined && args.presetId !== null && String(args.presetId).trim()) {
            safeSegment(args.presetId, 'presetId')
            body.presetId = String(args.presetId).trim()
          }
          return { data: await call('POST', '/api/v1/agent/rigs/demo', { body }) }
        }
        case 'import_psd': {
          let psdBase64 = ''
          if (typeof args.psdPath === 'string' && args.psdPath.trim()) {
            const localPath = args.psdPath.trim()
            if (!isAbsolute(localPath)) {
              throw new StudioIssue('invalid_request', 'psdPath 必须是本机绝对路径：' + localPath)
            }
            const info = await statLocal(localPath).catch(() => null)
            if (!info || !info.isFile()) {
              throw new StudioIssue('invalid_request', '找不到 PSD 文件：' + localPath)
            }
            if (info.size === 0) {
              throw new StudioIssue('invalid_request', 'PSD 文件为空：' + localPath)
            }
            if (info.size > RIG_PSD_MAX_BYTES) {
              throw new StudioIssue('invalid_request', `PSD 文件超过 32 MiB 上限：${localPath}`)
            }
            const bytes = Buffer.from(await readLocal(localPath))
            // 堵住 stat -> readFile TOCTOU 竞态：读取真实字节后再次强校验非空与 32 MiB 上限
            if (bytes.length === 0) {
              throw new StudioIssue('invalid_request', 'PSD 文件为空：' + localPath)
            }
            if (bytes.length > RIG_PSD_MAX_BYTES) {
              throw new StudioIssue('invalid_request', `PSD 文件读取后超过 32 MiB 上限：${localPath}`)
            }
            if (bytes.length < 4 || bytes.toString('ascii', 0, 4) !== '8BPS') {
              throw new StudioIssue('invalid_request', '仅接受标准 Adobe PSD 文件（缺少 8BPS 文件头）：' + localPath)
            }
            psdBase64 = bytes.toString('base64')
          } else if (typeof args.psdBase64 === 'string' && args.psdBase64.trim()) {
            const compact = args.psdBase64.replace(/\s+/g, '')
            const estimatedBytes = Math.floor((compact.length * 3) / 4)
            if (estimatedBytes > RIG_PSD_MAX_BYTES) {
              throw new StudioIssue('invalid_request', 'psdBase64 解码后超过 32 MiB 上限')
            }
            psdBase64 = compact
          } else {
            throw new StudioIssue('invalid_request', 'action=import_psd 必须提供 psdPath（本机绝对路径）或 psdBase64')
          }
          const body = { psdBase64 }
          if (args.name !== undefined && args.name !== null) {
            if (typeof args.name !== 'string') throw new StudioIssue('invalid_request', 'name 必须是字符串')
            const trimmed = args.name.trim()
            if (Array.from(trimmed).length > 120) throw new StudioIssue('invalid_request', '工程名称不能超过 120 字')
            if (trimmed) body.name = trimmed
          }
          if (args.presetId !== undefined && args.presetId !== null && String(args.presetId).trim()) {
            safeSegment(args.presetId, 'presetId')
            body.presetId = String(args.presetId).trim()
          }
          return { data: await call('POST', '/api/v1/agent/rigs/import-psd', { body, limit: 8 * 1024 * 1024 }) }
        }
        case 'decompose_image': {
          const hasImagePath = args.imagePath !== undefined && args.imagePath !== null && String(args.imagePath).trim() !== ''
          const hasImageBase64 = args.imageBase64 !== undefined && args.imageBase64 !== null && String(args.imageBase64).trim() !== ''
          const hasJobId = args.jobId !== undefined && args.jobId !== null && String(args.jobId).trim() !== ''
          const hasAssetId = args.assetId !== undefined && args.assetId !== null && String(args.assetId).trim() !== ''

          if (hasJobId !== hasAssetId) {
            throw new StudioIssue('invalid_request', 'jobId 与 assetId 必须成对提供')
          }
          const sourceCount = Number(hasImagePath) + Number(hasImageBase64) + Number(hasJobId)
          if (sourceCount === 0) {
            throw new StudioIssue('invalid_request', 'action=decompose_image 必须提供 imagePath（本机绝对路径）、imageBase64 或图库 { jobId, assetId }')
          }
          if (sourceCount > 1) {
            throw new StudioIssue('invalid_request', 'imagePath、imageBase64 与图库 { jobId, assetId } 请三选一，不要同时传入')
          }

          const body = {}
          if (hasImagePath) {
            if (typeof args.imagePath !== 'string') {
              throw new StudioIssue('invalid_request', 'imagePath 必须是本机绝对路径字符串')
            }
            const localPath = args.imagePath.trim()
            if (!isAbsolute(localPath)) {
              throw new StudioIssue('invalid_request', 'imagePath 必须是本机绝对路径：' + localPath)
            }
            const info = await statLocal(localPath).catch(() => null)
            if (!info || !info.isFile()) {
              throw new StudioIssue('invalid_request', '找不到原图文件：' + localPath)
            }
            if (info.size === 0) {
              throw new StudioIssue('invalid_request', '原图文件为空：' + localPath)
            }
            if (info.size > RIG_DECOMPOSE_IMAGE_MAX_BYTES) {
              throw new StudioIssue('invalid_request', `原图文件超过 24 MiB 上限：${localPath}`)
            }
            const bytes = Buffer.from(await readLocal(localPath))
            // 堵住 stat -> readFile TOCTOU 竞态：读取真实字节后再次强校验非空与 24 MiB 上限
            if (bytes.length === 0) {
              throw new StudioIssue('invalid_request', '原图文件为空：' + localPath)
            }
            if (bytes.length > RIG_DECOMPOSE_IMAGE_MAX_BYTES) {
              throw new StudioIssue('invalid_request', `原图文件读取后超过 24 MiB 上限：${localPath}`)
            }
            const mime = sniffImage(bytes)
            if (!mime || mime === 'image/gif') {
              throw new StudioIssue('invalid_request', '单图拆层原图只接受 PNG / JPEG / WebP（按文件头判断）：' + localPath)
            }
            body.imageBase64 = bytes.toString('base64')
          } else if (hasImageBase64) {
            if (typeof args.imageBase64 !== 'string') {
              throw new StudioIssue('invalid_request', 'imageBase64 必须是字符串')
            }
            const compact = args.imageBase64.replace(/\s+/g, '')
            const estimatedBytes = Math.floor((compact.length * 3) / 4)
            if (estimatedBytes > RIG_DECOMPOSE_IMAGE_MAX_BYTES) {
              throw new StudioIssue('invalid_request', 'imageBase64 解码后超过 24 MiB 上限')
            }
            body.imageBase64 = compact
          } else {
            const jobId = String(args.jobId).trim()
            const assetId = String(args.assetId).trim()
            if (!UUID.test(jobId)) throw new StudioIssue('invalid_request', 'jobId 必须是 UUID')
            if (!UUID.test(assetId)) throw new StudioIssue('invalid_request', 'assetId 必须是 UUID')
            body.jobId = jobId
            body.assetId = assetId
          }

          if (args.name !== undefined && args.name !== null) {
            if (typeof args.name !== 'string') throw new StudioIssue('invalid_request', 'name 必须是字符串')
            const trimmed = args.name.trim()
            if (Array.from(trimmed).length > 120) throw new StudioIssue('invalid_request', '工程名称不能超过 120 字')
            if (trimmed) body.name = trimmed
          }
          if (args.mode !== undefined && args.mode !== null && String(args.mode).trim() !== '') {
            if (typeof args.mode !== 'string' || !['industrial_v4', 'industrial_v3', 'hybrid_cloud', 'local_fast'].includes(args.mode.trim())) {
              throw new StudioIssue('invalid_request', 'mode 只能是 industrial_v4、industrial_v3、hybrid_cloud 或 local_fast')
            }
            body.mode = args.mode.trim()
          }
          if (args.profileId !== undefined && args.profileId !== null && String(args.profileId).trim() !== '') {
            if (typeof args.profileId !== 'string' || args.profileId.trim().length > 128) {
              throw new StudioIssue('invalid_request', 'profileId 必须是 1-128 字符的字符串')
            }
            body.profileId = args.profileId.trim()
          }
          if (args.model !== undefined && args.model !== null && String(args.model).trim() !== '') {
            if (typeof args.model !== 'string' || args.model.trim().length > 256) {
              throw new StudioIssue('invalid_request', 'model 必须是 1-256 字符的字符串')
            }
            body.model = args.model.trim()
          }
          if (args.targetMaxDim !== undefined && args.targetMaxDim !== null) {
            if (!Number.isInteger(args.targetMaxDim) || args.targetMaxDim < 256 || args.targetMaxDim > 2048) {
              throw new StudioIssue('invalid_request', 'targetMaxDim 必须是 256-2048 之间的整数')
            }
            body.targetMaxDim = args.targetMaxDim
          }
          if (args.presetId !== undefined && args.presetId !== null && String(args.presetId).trim()) {
            safeSegment(args.presetId, 'presetId')
            body.presetId = String(args.presetId).trim()
          }
          if (args.decomposerPluginId !== undefined && args.decomposerPluginId !== null && String(args.decomposerPluginId).trim()) {
            safeSegment(args.decomposerPluginId, 'decomposerPluginId')
            body.decomposerPluginId = String(args.decomposerPluginId).trim()
          }
          const decomposeTimeoutMs = body.mode === 'local_fast'
            ? timeoutMs
            : (body.mode === 'hybrid_cloud' ? Math.max(timeoutMs, 180000) : Math.max(timeoutMs, 480000))
          return {
            data: await call('POST', '/api/v1/agent/rigs/decompose-image', {
              body,
              limit: 8 * 1024 * 1024,
              timeoutMs: decomposeTimeoutMs,
            }),
          }
        }
        case 'auto_rig': {
          const path = rigPath(args.projectId, '/auto-rig')
          const body = {}
          if (args.presetId !== undefined && args.presetId !== null && String(args.presetId).trim()) {
            safeSegment(args.presetId, 'presetId')
            body.presetId = String(args.presetId).trim()
          }
          if (args.overrides !== undefined && args.overrides !== null) {
            if (!isObject(args.overrides)) throw new StudioIssue('invalid_request', 'overrides 必须是 JSON 对象')
            body.overrides = args.overrides
          }
          return { data: await call('POST', path, { body }) }
        }
        case 'update_layer': {
          const pid = safeSegment(args.projectId, 'projectId')
          const lid = safeSegment(args.layerId, 'layerId')
          if (args.opacity !== undefined && (typeof args.opacity !== 'number' || !Number.isFinite(args.opacity))) {
            throw new StudioIssue('invalid_request', 'opacity 必须是 0.0-1.0 的有限数字')
          }
          if (args.maskMeshes !== undefined && (!Array.isArray(args.maskMeshes) || args.maskMeshes.some((m) => typeof m !== 'string'))) {
            throw new StudioIssue('invalid_request', 'maskMeshes 必须是字符串数组')
          }
          const body = pick(args, ['semantic', 'side', 'visible', 'opacity', 'drawOrder', 'maskMeshes', 'invertMask'])
          return { data: await call('PUT', `/api/v1/agent/rigs/${pid}/layers/${lid}`, { body }) }
        }
        case 'update_params': {
          const path = rigPath(args.projectId, '/parameters')
          if (!isObject(args.values)) {
            throw new StudioIssue('invalid_request', 'action=update_params 必须提供 values 对象')
          }
          for (const [k, v] of Object.entries(args.values)) {
            if (typeof v !== 'number' || !Number.isFinite(v)) {
              throw new StudioIssue('invalid_request', `参数 ${k} 的值必须是有限数字`)
            }
          }
          return { data: await call('PUT', path, { body: { values: args.values } }) }
        }
        case 'update_physics': {
          const path = rigPath(args.projectId, '/physics')
          const body = {}
          if (args.groupId !== undefined && args.groupId !== null && String(args.groupId).trim()) {
            safeSegment(args.groupId, 'groupId')
            body.groupId = String(args.groupId).trim()
          }
          for (const k of ['stiffness', 'damping', 'wind', 'gravity']) {
            if (args[k] !== undefined && args[k] !== null) {
              if (typeof args[k] !== 'number' || !Number.isFinite(args[k])) {
                throw new StudioIssue('invalid_request', `${k} 必须是有限数字`)
              }
              body[k] = args[k]
            }
          }
          return { data: await call('PUT', path, { body }) }
        }
        case 'export_soulrig':
          return { data: await call('POST', rigPath(args.projectId, '/export/soulrig'), { body: {} }) }
        case 'export_psd':
          return { data: await call('POST', rigPath(args.projectId, '/export/psd'), { body: {} }) }
        case 'export_gif': {
          const path = rigPath(args.projectId, '/export/gif')
          const body = pick(args, ['motion', 'width', 'height', 'fps', 'frames', 'saveToGallery'])
          const data = await call('POST', path, { body })
          let images = []
          if (isObject(data) && data.jobId && data.assetId) {
            const { blocks, warnings } = await previews([{ jobId: data.jobId, assetId: data.assetId }], 1)
            const underLimit = blocks.every((b) => typeof b.data === 'string' && Math.floor((b.data.length * 3) / 4) <= RIG_PREVIEW_MAX_BYTES)
            if (underLimit) {
              images = blocks
            } else {
              data.previewOmitted = true
            }
            if (warnings.length) data.previewWarnings = warnings
          } else if (isObject(data) && args.saveToGallery === false) {
            data.previewNote = 'saveToGallery=false，未收录作品图库，预览动画已保存至 savedPath；如需内联预览图请设 saveToGallery=true'
          }
          return { data, images }
        }
        case 'list_motions':
          return { data: await call('GET', '/api/v1/agent/rigs/motions') }
        case 'render_motion_gif': {
          const path = rigPath(args.projectId, '/render-motion-gif')
          const body = pick(args, ['width', 'height', 'fps'])
          body.saveToGallery = args.saveToGallery !== undefined ? Boolean(args.saveToGallery) : true
          body.includeBase64 = false
          if (args.motionId !== undefined && args.motionId !== null && String(args.motionId).trim()) {
            safeSegment(args.motionId, 'motionId')
            body.motionId = String(args.motionId).trim()
          }
          if (args.motionIds !== undefined && args.motionIds !== null) {
            if (!Array.isArray(args.motionIds) || args.motionIds.length === 0 || args.motionIds.length > 6) {
              throw new StudioIssue('invalid_request', 'motionIds 必须是包含 1-6 条动作 ID 的数组')
            }
            body.motionIds = args.motionIds.map((id) => {
              safeSegment(id, 'motionId')
              return String(id).trim()
            })
          }
          if (args.ambientPreset !== undefined && args.ambientPreset !== null && String(args.ambientPreset).trim() !== '') {
            const preset = String(args.ambientPreset).trim()
            if (!['natural', 'moonlight', 'cyan_morning', 'obsidian_cool'].includes(preset)) {
              throw new StudioIssue('invalid_request', 'ambientPreset 只能是 natural、moonlight、cyan_morning 或 obsidian_cool')
            }
            body.ambientPreset = preset
          }
          const data = await call('POST', path, { body, timeoutMs: Math.max(timeoutMs, 120000) })
          let images = []
          if (isObject(data) && data.jobId && data.assetId) {
            const { blocks, warnings } = await previews([{ jobId: data.jobId, assetId: data.assetId }], 1)
            const underLimit = blocks.every((b) => typeof b.data === 'string' && Math.floor((b.data.length * 3) / 4) <= RIG_PREVIEW_MAX_BYTES)
            if (underLimit) {
              images = blocks
            } else {
              data.previewOmitted = true
            }
            if (warnings.length) data.previewWarnings = warnings
          } else if (isObject(data) && args.saveToGallery === false) {
            data.previewNote = 'saveToGallery=false，未收录作品图库，3D 动作动画已保存至 savedPath；如需内联预览图请设 saveToGallery=true'
          }
          return { data, images }
        }
        case 'push_to_video': {
          const path = rigPath(args.projectId, '/push-to-video')
          const body = pick(args, ['motion', 'width', 'height', 'fps', 'frames'])
          if (args.videoProjectId !== undefined && args.videoProjectId !== null && String(args.videoProjectId).trim()) {
            safeSegment(args.videoProjectId, 'videoProjectId')
            body.videoProjectId = String(args.videoProjectId).trim()
          }
          return { data: await call('POST', path, { body }) }
        }
        case 'list_plugins':
          return { data: await call('GET', '/api/v1/agent/rig-plugins') }
        case 'reload_plugins':
          return { data: await call('POST', '/api/v1/agent/rig-plugins/reload', { body: {} }) }
        case 'toggle_plugin': {
          const pluginId = safeSegment(args.pluginId, 'pluginId')
          if (typeof args.enabled !== 'boolean') {
            throw new StudioIssue('invalid_request', 'action=toggle_plugin 必须提供布尔值 enabled')
          }
          return { data: await call('POST', `/api/v1/agent/rig-plugins/${pluginId}/toggle`, { body: { enabled: args.enabled } }) }
        }
        case 'run_exporter_plugin': {
          const pid = safeSegment(args.projectId, 'projectId')
          const pluginId = safeSegment(args.pluginId, 'pluginId')
          const body = {}
          if (args.fileName !== undefined && args.fileName !== null && String(args.fileName).trim()) {
            body.fileName = String(args.fileName).trim()
          }
          return { data: await call('POST', `/api/v1/agent/rigs/${pid}/export/plugin/${pluginId}`, { body }) }
        }
        case 'delete':
          return { data: await call('DELETE', rigPath(args.projectId)) }
        default:
          throw new StudioIssue(
            'invalid_request',
            'action 必须是 list | get | create_demo | import_psd | decompose_image | auto_rig | update_layer | update_params | update_physics | export_soulrig | export_psd | export_gif | list_motions | render_motion_gif | push_to_video | list_plugins | reload_plugins | toggle_plugin | run_exporter_plugin | delete',
          )
      }
    },
  }

  /** 统一出口：永远返回 MCP CallToolResult 形状，失败也不抛。 */
  async function invoke(name, args = {}) {
    const handler = handlers[name]
    if (!handler) return toolResult({ ok: false, error: { code: 'unknown_tool', message: '没有这个工具：' + name } }, [], true)
    if (!isObject(args)) return toolResult({ ok: false, error: { code: 'invalid_request', message: '参数必须是对象' } }, [], true)
    try {
      const { data, images = [], isError = false } = await handler(args)
      return toolResult({ ok: !isError, data }, images, isError)
    } catch (error) {
      const code = error instanceof StudioIssue ? error.code : 'internal_error'
      const message = error instanceof Error ? error.message : String(error)
      return toolResult({ ok: false, error: { code, message, ...(error?.extra || {}) } }, [], true)
    }
  }

  return { origin, invoke, call }
}

function truncateText(text, maxChars) {
  const chars = Array.from(String(text))
  if (chars.length <= maxChars) return String(text)
  return chars.slice(0, maxChars).join('') + '…'
}

function stripTemplateHtml(root) {
  const templates = root?.data?.templates
  if (!Array.isArray(templates)) return false
  let stripped = false
  for (const item of templates) {
    if (isObject(item) && 'html' in item) {
      delete item.html
      stripped = true
    }
  }
  return stripped
}

function stripOversizedAudioBase64(root) {
  const data = root?.data
  if (!isObject(data)) return false
  let stripped = false
  for (const field of ['wavBase64', 'midBase64', 'audioBase64', 'psdBase64', 'gifBase64', 'imageBase64']) {
    if (typeof data[field] === 'string' && data[field].length > 200) {
      const len = data[field].length
      delete data[field]
      data[`${field}Omitted`] = true
      data[`${field}Chars`] = len
      stripped = true
    }
  }
  return stripped
}

function pruneValue(value, maxStrChars, maxArrayLen) {
  if (typeof value === 'string') {
    return truncateText(value, maxStrChars)
  }
  if (Array.isArray(value)) {
    return value.slice(0, maxArrayLen).map((item) => pruneValue(item, maxStrChars, maxArrayLen))
  }
  if (isObject(value)) {
    const out = {}
    for (const [k, v] of Object.entries(value)) {
      if ((k === 'html' || k === 'rawHtml' || k === 'jpegBase64' || k === 'base64' || k === 'wavBase64' || k === 'midBase64' || k === 'audioBase64' || k === 'psdBase64' || k === 'gifBase64' || k === 'imageBase64') && typeof v === 'string' && v.length > 200) {
        continue
      }
      out[k] = pruneValue(v, maxStrChars, maxArrayLen)
    }
    return out
  }
  return value
}

function tryEncodeUnderLimit(value) {
  const pretty = JSON.stringify(value, null, 2)
  if (pretty.length <= MAX_TOOL_TEXT_CHARS) return pretty
  const compact = JSON.stringify(value)
  if (compact.length <= MAX_TOOL_TEXT_CHARS) return compact
  return null
}

/**
 * 将工具返回序列化为 ≤ 60,000 字符的 100% 合法 JSON：
 * 优先精简 data.templates[*].html，其次渐进裁剪大数组与大字符串，
 * 极端超长时退回结构化摘要包，绝不暴力 slice 破坏 JSON 语法。
 */
export function serializeToolPayload(payload) {
  let rawPretty
  try {
    rawPretty = JSON.stringify(payload, null, 2)
  } catch {
    return '{"ok":false}'
  }
  if (rawPretty.length <= MAX_TOOL_TEXT_CHARS) return rawPretty

  const originalChars = rawPretty.length
  let working
  try {
    working = JSON.parse(rawPretty)
  } catch {
    return JSON.stringify({ ok: Boolean(payload?.ok), truncated: true, hint: TRUNCATION_HINT, originalChars }, null, 2)
  }

  if (stripTemplateHtml(working)) {
    working.truncated = true
    working.hint = TRUNCATION_HINT
    const encoded = tryEncodeUnderLimit(working)
    if (encoded) return encoded
  }

  if (stripOversizedAudioBase64(working)) {
    working.truncated = true
    working.hint = TRUNCATION_HINT
    const encoded = tryEncodeUnderLimit(working)
    if (encoded) return encoded
  }

  for (const [maxStrChars, maxArrayLen] of [[2000, 32], [500, 12], [120, 4]]) {
    const candidate = pruneValue(working, maxStrChars, maxArrayLen)
    if (isObject(candidate)) {
      candidate.truncated = true
      candidate.hint = TRUNCATION_HINT
    }
    const encoded = tryEncodeUnderLimit(candidate)
    if (encoded) return encoded
  }

  if (isObject(working?.error)) {
    return JSON.stringify({
      ok: false,
      truncated: true,
      hint: TRUNCATION_HINT,
      error: {
        code: truncateText(working.error.code || 'internal_error', 64),
        message: truncateText(working.error.message || '响应过长已精简', 500),
      },
      originalChars,
    }, null, 2)
  }

  const data = working?.data
  let summary
  if (Array.isArray(data)) {
    summary = { dataType: 'array', itemCount: data.length, originalChars }
  } else if (isObject(data)) {
    const keys = Object.keys(data)
    summary = { dataType: 'object', keyCount: keys.length, keys: keys.slice(0, 20), originalChars }
  } else if (typeof data === 'string') {
    summary = { dataType: 'string', preview: truncateText(data, 500), originalChars }
  } else {
    summary = { dataType: typeof data, originalChars }
  }
  return JSON.stringify({
    ok: Boolean(working?.ok),
    truncated: true,
    hint: TRUNCATION_HINT,
    summary,
  }, null, 2)
}

function toolResult(payload, images, isError) {
  return { content: [{ type: 'text', text: serializeToolPayload(payload) }, ...images], isError: Boolean(isError) }
}
