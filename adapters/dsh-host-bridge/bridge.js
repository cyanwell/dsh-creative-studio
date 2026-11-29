import { createHash, randomUUID } from 'node:crypto'

export const DEFAULT_ORIGIN = 'http://127.0.0.1:47321'
export const PAIRING_TOKEN_REF = 'CREATIVE_STUDIO_PAIRING_TOKEN'

const JSON_RESPONSE_LIMIT = 2 * 1024 * 1024
const IMAGE_TYPES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif'])
const VIDEO_TYPES = new Set(['video/mp4', 'video/webm'])
const ASSET_TYPES = new Set([...IMAGE_TYPES, ...VIDEO_TYPES])
const MAX_ASSETS_PER_CALL = 8
const ERROR_CODES = new Set([
  'service_unavailable', 'unauthorized', 'invalid_request', 'profile_not_found',
  'credential_unconfigured', 'unsupported_capability', 'catalog_unavailable',
  'upstream_error', 'rate_limited', 'job_not_found', 'cancelled', 'internal_error',
  'timeout', 'invalid_origin', 'invalid_response', 'response_too_large',
  'attachment_unavailable', 'attachment_invalid',
])
const RETRYABLE_CODES = new Set(['service_unavailable', 'upstream_error', 'rate_limited', 'timeout'])
const SENSITIVE_KEY = /(?:token|secret|api[_-]?key|authorization|base64|dataurl)/i
const PATH_KEY = /path$/i

class BridgeIssue extends Error {
  constructor(code, message) {
    super(message)
    this.code = code
  }
}

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function validLoopback(hostname) {
  const host = hostname.toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '')
  if (host === 'localhost' || host === '::1') return true
  if (!host.startsWith('127.')) return false
  const octets = host.split('.')
  return octets.length === 4 && octets.every((part) => /^\d{1,3}$/.test(part) && Number(part) <= 255)
}

export function normalizeOrigin(value) {
  let url
  try {
    url = new URL(value)
  } catch {
    throw new BridgeIssue('invalid_origin', 'API origin must be a valid loopback URL.')
  }
  if (url.protocol !== 'http:' || !validLoopback(url.hostname) || url.username || url.password || url.search || url.hash || (url.pathname !== '/' && url.pathname !== '')) {
    throw new BridgeIssue('invalid_origin', 'API origin must be an HTTP loopback origin without path, query, or credentials.')
  }
  return url.origin
}

function sanitizeString(value, secret = '') {
  let text = value.slice(0, 4000)
  if (secret) text = text.split(secret).join('[redacted]')
  text = text.replace(/data:[^,;\s]+;base64,[A-Za-z0-9+/=]+/gi, '[encoded data omitted]')
  text = text.replace(/\bBearer\s+[^\s,;]+/gi, 'Bearer [redacted]')
  text = text.replace(/[A-Za-z0-9+/]{512,}={0,2}/g, '[encoded data omitted]')
  if (/^(?:[A-Za-z]:\\|\\\\|\/(?:Users|home|tmp|var|mnt)\/)/.test(text)) return '[path omitted]'
  return text
}

function sanitizeJson(value, secret = '', depth = 0) {
  if (value === null || typeof value === 'boolean' || typeof value === 'number') return value
  if (typeof value === 'string') return sanitizeString(value, secret)
  if (depth >= 12) return '[depth omitted]'
  if (Array.isArray(value)) return value.slice(0, 500).map((item) => sanitizeJson(item, secret, depth + 1))
  if (!isObject(value)) return undefined
  const output = {}
  for (const [key, item] of Object.entries(value)) {
    if (SENSITIVE_KEY.test(key) || PATH_KEY.test(key) || item === undefined) continue
    output[key] = sanitizeJson(item, secret, depth + 1)
  }
  return output
}

function assertSafeRequest(value, depth = 0) {
  if (depth > 12) throw new BridgeIssue('invalid_request', 'Request nesting exceeded the configured limit.')
  if (value === null || typeof value === 'boolean') return
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) throw new BridgeIssue('invalid_request', 'Request values must be valid JSON.')
    return
  }
  if (typeof value === 'string') {
    if (/data:[^,;\s]+;base64,[A-Za-z0-9+/=]+/i.test(value) || (value.length >= 512 && /^[A-Za-z0-9+/]+={0,2}$/.test(value))) {
      throw new BridgeIssue('invalid_request', 'Encoded image data is not accepted; use DSH image attachments.')
    }
    return
  }
  if (Array.isArray(value)) {
    for (const item of value) assertSafeRequest(item, depth + 1)
    return
  }
  if (!isObject(value) || ![Object.prototype, null].includes(Object.getPrototypeOf(value))) {
    throw new BridgeIssue('invalid_request', 'Request values must be valid JSON.')
  }
  for (const [key, item] of Object.entries(value)) {
    if (SENSITIVE_KEY.test(key) || PATH_KEY.test(key)) throw new BridgeIssue('invalid_request', 'Secrets and local paths are not accepted by the Studio bridge.')
    assertSafeRequest(item, depth + 1)
  }
}

function asDataObject(value, secret = '') {
  const sanitized = sanitizeJson(value, secret)
  if (isObject(sanitized)) return sanitized
  if (sanitized === undefined || sanitized === null) return {}
  if (Array.isArray(sanitized)) return { items: sanitized }
  return { value: sanitized }
}

function failure(code, message, requestId = '', data = {}) {
  const safeCode = ERROR_CODES.has(code) ? code : 'internal_error'
  return {
    ok: false,
    status: safeCode,
    requestId: typeof requestId === 'string' ? requestId : '',
    jobId: '',
    data: asDataObject(data),
    error: { code: safeCode, message: typeof message === 'string' ? message.slice(0, 512) : safeCode, retryable: RETRYABLE_CODES.has(safeCode) },
  }
}

const REQUEST_ID_NAMESPACE = Buffer.from('7b4d8b0f-2c73-4f53-9f56-6b4f6612c8f1'.replaceAll('-', ''), 'hex')
const UUID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

function requestIdentifier(value) {
  if (value === undefined || value === '') return randomUUID()
  if (typeof value !== 'string' || value.length > 128 || !/^[A-Za-z0-9._:-]+$/.test(value)) {
    throw new BridgeIssue('invalid_request', 'requestId must contain 1-128 safe identifier characters.')
  }
  if (UUID_PATTERN.test(value)) return value.toLowerCase()
  const digest = createHash('sha1').update(REQUEST_ID_NAMESPACE).update(value).digest()
  digest[6] = (digest[6] & 0x0f) | 0x50
  digest[8] = (digest[8] & 0x3f) | 0x80
  const hex = digest.subarray(0, 16).toString('hex')
  return hex.slice(0, 8) + '-' + hex.slice(8, 12) + '-' + hex.slice(12, 16) + '-' + hex.slice(16, 20) + '-' + hex.slice(20)
}

function makeJobFailure(data, requestId, secret) {
  const detail = isObject(data.error) ? data.error : {}
  const code = ERROR_CODES.has(detail.code) ? detail.code : (data.state === 'cancelled' ? 'cancelled' : 'upstream_error')
  const message = typeof detail.message === 'string' ? sanitizeString(detail.message, secret) : (data.state === 'cancelled' ? 'The Studio job was cancelled.' : 'The Studio job failed.')
  return failure(code, message, requestId, data)
}

async function readBounded(response, maxBytes) {
  const length = Number(response.headers.get('content-length'))
  if (Number.isFinite(length) && length > maxBytes) throw new BridgeIssue('response_too_large', 'Core response exceeded the configured size limit.')
  const stream = response.body
  if (!stream || typeof stream.getReader !== 'function') return new Uint8Array(0)
  const reader = stream.getReader()
  const chunks = []
  let total = 0
  try {
    while (true) {
      const part = await reader.read()
      if (part.done) break
      total += part.value.byteLength
      if (total > maxBytes) {
        await reader.cancel().catch(() => {})
        throw new BridgeIssue('response_too_large', 'Core response exceeded the configured size limit.')
      }
      chunks.push(part.value)
    }
  } finally {
    reader.releaseLock()
  }
  const joined = new Uint8Array(total)
  let offset = 0
  for (const chunk of chunks) {
    joined.set(chunk, offset)
    offset += chunk.byteLength
  }
  return joined
}

function parseEnvelope(bytes) {
  if (bytes.byteLength === 0) throw new BridgeIssue('invalid_response', 'Core returned an empty response.')
  try {
    return JSON.parse(new TextDecoder().decode(bytes))
  } catch {
    throw new BridgeIssue('invalid_response', 'Core returned a response that was not valid JSON.')
  }
}

function apiFailure(response, envelope, requestId, secret, isJobPath) {
  const apiError = isObject(envelope) && isObject(envelope.error) ? envelope.error : {}
  let code = ERROR_CODES.has(apiError.code) ? apiError.code : 'upstream_error'
  if (response.status === 401 || response.status === 403) code = 'unauthorized'
  else if (response.status === 429) code = 'rate_limited'
  else if (response.status === 503) code = 'service_unavailable'
  else if (response.status === 404 && isJobPath) code = 'job_not_found'
  else if (response.status === 400 || response.status === 422) code = 'invalid_request'
  const message = typeof apiError.message === 'string' ? sanitizeString(apiError.message, secret) : 'Core request failed with HTTP ' + response.status + '.'
  return failure(code, message, requestId)
}

const IMAGE_GEN_PROFILE_ID = 'image-gen-openai-compat'
const IMAGE_GEN_COMPAT_REF = 'DSH_IMAGE_GEN_OPENAI_COMPAT_KEY'
const IMAGE_GEN_EDIT_FORMATS = new Set(['multipart', 'jsonImageUrlArray', 'formReferenceImages'])

function profileBaseUrl(value) {
  if (typeof value !== 'string' || value.length > 2048 || /[?#!\s\\]/.test(value.trim())) return undefined
  try {
    const url = new URL(value.trim())
    if (url.username || url.password || url.search || url.hash) return undefined
    if (url.protocol !== 'https:' && !(url.protocol === 'http:' && validLoopback(url.hostname))) return undefined
    // Encoded path segments and conventional key prefixes are not valid import metadata.
    if (!/^\/[A-Za-z0-9._~/-]*$/.test(url.pathname) || /(?:^|\/)(?:sk-|AIza|ghp_|github_pat_|xai-)/i.test(url.pathname)) return undefined
    return url.toString()
  } catch {
    return undefined
  }
}

function profileSizeTable(value) {
  if (!isObject(value)) return {}
  const rows = []
  for (const ratio of Object.keys(value).slice(0, 64)) {
    if (!/^\d{1,8}:\d{1,8}$/.test(ratio) || !isObject(value[ratio])) continue
    const tiers = []
    for (const tier of Object.keys(value[ratio]).slice(0, 32)) {
      if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(tier) || SENSITIVE_KEY.test(tier) || PATH_KEY.test(tier)) continue
      const size = value[ratio][tier]
      if (typeof size !== 'string') continue
      const match = /^([1-9]\d{0,3})x([1-9]\d{0,3})$/.exec(size)
      if (match && Number(match[1]) <= 8192 && Number(match[2]) <= 8192 && Number(match[1]) * Number(match[2]) <= 33_554_432) {
        tiers.push([tier, size])
      }
    }
    if (tiers.length) rows.push([ratio, Object.fromEntries(tiers)])
  }
  return Object.fromEntries(rows)
}

export function createStudioBridge(options = {}) {
  const credentials = options.credentials
  const attachments = options.attachments
  const fetchImpl = options.fetchImpl || globalThis.fetch
  const timeoutMs = Number.isInteger(options.timeoutMs) ? Math.min(120000, Math.max(1000, options.timeoutMs)) : 45000
  const maxRequestBytes = Number.isInteger(options.maxRequestBytes) ? Math.min(64 * 1024 * 1024, Math.max(1024, options.maxRequestBytes)) : 16 * 1024 * 1024
  const maxResponseBytes = Number.isInteger(options.maxResponseBytes) ? Math.min(64 * 1024 * 1024, Math.max(1024, options.maxResponseBytes)) : 16 * 1024 * 1024
  const maxAssetBytes = Number.isInteger(options.maxAssetBytes) ? Math.min(64 * 1024 * 1024, Math.max(1024, options.maxAssetBytes)) : 16 * 1024 * 1024
  let origin
  let originIssue
  try {
    origin = normalizeOrigin(options.origin || DEFAULT_ORIGIN)
  } catch (error) {
    originIssue = error
  }

  async function resolvePairingToken(signal) {
    if (signal && signal.aborted) throw new BridgeIssue('cancelled', 'Request cancelled.')
    if (!credentials || typeof credentials.resolve !== 'function') throw new BridgeIssue('credential_unconfigured', 'Configure the Studio pairing token in DSH Credentials.')
    let resolved
    try {
      resolved = await credentials.resolve(PAIRING_TOKEN_REF)
    } catch {
      throw new BridgeIssue('credential_unconfigured', 'Studio pairing token could not be resolved from DSH Credentials.')
    }
    if (!resolved || typeof resolved.value !== 'string' || resolved.value.trim() === '') {
      throw new BridgeIssue('credential_unconfigured', 'Configure the Studio pairing token in DSH Credentials.')
    }
    return resolved.value.trim()
  }

  async function perform(request, consume) {
    let requestId = ''
    let secret = ''
    let timedOut = false
    try {
      if (originIssue) throw originIssue
      if (typeof fetchImpl !== 'function') throw new BridgeIssue('service_unavailable', 'Host fetch is unavailable.')
      requestId = requestIdentifier(request.requestId)
      if (request.signal && request.signal.aborted) return failure('cancelled', 'Request cancelled.', requestId)
      const url = new URL(request.path, origin)
      if (url.origin !== origin || !(url.pathname === '/health' || url.pathname.startsWith('/api/v1/'))) {
        throw new BridgeIssue('invalid_request', 'Request route is outside the fixed Studio API surface.')
      }
      let body = request.body
      const headers = new Headers({ Accept: request.accept || 'application/json', 'X-Request-Id': requestId })
      if (body !== undefined && body !== null && !(typeof FormData !== 'undefined' && body instanceof FormData)) {
        assertSafeRequest(body)
        const serialized = JSON.stringify(body)
        const byteLength = new TextEncoder().encode(serialized).byteLength
        if (byteLength > maxRequestBytes) throw new BridgeIssue('invalid_request', 'Request body exceeded the configured size limit.')
        body = serialized
        headers.set('Content-Type', 'application/json; charset=utf-8')
      } else if (request.bodyBytes > maxRequestBytes) {
        throw new BridgeIssue('invalid_request', 'Multipart request exceeded the configured size limit.')
      }
      if (request.auth !== false) secret = await resolvePairingToken(request.signal)
      if (request.signal && request.signal.aborted) return failure('cancelled', 'Request cancelled.', requestId)
      if (secret) headers.set('Authorization', 'Bearer ' + secret)
      const controller = new AbortController()
      const relayAbort = () => controller.abort()
      if (request.signal && request.signal.aborted) return failure('cancelled', 'Request cancelled.', requestId)
      if (request.signal) request.signal.addEventListener('abort', relayAbort, { once: true })
      if (request.signal && request.signal.aborted) relayAbort()
      const timeout = setTimeout(() => { timedOut = true; controller.abort() }, timeoutMs)

      try {
        const response = await fetchImpl(url.toString(), { method: request.method, headers, body, signal: controller.signal, redirect: 'error' })
        if (!response.ok) {
          let errorEnvelope = {}
          try {
            errorEnvelope = parseEnvelope(await readBounded(response, JSON_RESPONSE_LIMIT))
          } catch {}
          return apiFailure(response, errorEnvelope, requestId, secret, url.pathname.includes('/jobs/'))
        }
        return await consume(response, requestId, secret)
      } finally {
        clearTimeout(timeout)
        if (request.signal) request.signal.removeEventListener('abort', relayAbort)
      }
    } catch (error) {
      if (error instanceof BridgeIssue) return failure(error.code, error.message, requestId)
      if (request.signal && request.signal.aborted) return failure('cancelled', 'Request cancelled.', requestId)
      if (timedOut) return failure('timeout', 'Studio Core did not respond before the configured timeout.', requestId)
      return failure('service_unavailable', 'Studio Core is unavailable.', requestId)
    }
  }

  async function requestJson(request) {
    return perform(request, async (response, requestId, secret) => {
      const envelope = parseEnvelope(await readBounded(response, Math.min(maxResponseBytes, JSON_RESPONSE_LIMIT)))
      if (!isObject(envelope)) throw new BridgeIssue('invalid_response', 'Core response envelope must be an object.')
      const rawData = envelope.data
      const data = asDataObject(rawData, secret)
      const rawState = isObject(rawData) && typeof rawData.state === 'string' ? rawData.state : ''
      const jobId = typeof envelope.jobId === 'string' ? envelope.jobId : (isObject(rawData) && typeof rawData.jobId === 'string' ? rawData.jobId : '')
      const envelopeStatus = response.status === 202 || envelope.status === 'accepted' ? 'accepted' : 'succeeded'
      if (rawState === 'failed' || rawState === 'cancelled') return makeJobFailure(data, requestId, secret)
      const jobState = ['queued', 'running', 'succeeded', 'cancelled', 'failed'].includes(rawState) ? rawState : ''
      return { ok: true, status: jobState || envelopeStatus, requestId: typeof envelope.requestId === 'string' ? envelope.requestId.slice(0, 128) : requestId, jobId: jobId.slice(0, 128), data, error: {} }
    })
  }

  async function requestAsset(jobId, assetId, signal, maxBytes, expectedMediaType) {
    const path = '/api/v1/jobs/' + encodeURIComponent(jobId) + '/assets/' + encodeURIComponent(assetId)
    return perform({ method: 'GET', path, signal, accept: 'image/*,video/mp4,video/webm', requestId: randomUUID() }, async (response) => {
      const mediaType = String(response.headers.get('content-type') || '').split(';')[0].trim().toLowerCase()
      if (!ASSET_TYPES.has(mediaType) || (expectedMediaType && mediaType !== expectedMediaType)) throw new BridgeIssue('invalid_response', 'Studio asset did not match a supported declared media type.')
      const bytes = await readBounded(response, Math.min(maxBytes, maxAssetBytes, maxResponseBytes))
      if (bytes.byteLength === 0) throw new BridgeIssue('invalid_response', 'Studio asset was empty.')
      return { internalAsset: true, bytes, mediaType }
    })
  }

  function fixedJson(method, path, body, signal, requestId, extra = {}) {
    return requestJson({ method, path, body, signal, requestId, ...extra })
  }

  async function attachAssetPreviews(result, signal) {
    if (!result.ok || !['succeeded', 'completed'].includes(result.status) || !attachments) return result
    const artifacts = Array.isArray(result.data.artifacts) ? result.data.artifacts : []
    if (artifacts.length === 0 || !result.jobId) return result
    const saved = []
    const warnings = []
    const limits = attachments.imageLimits || {}
    const maxImageCount = Number.isInteger(limits.maxImagesPerMessage) ? Math.min(MAX_ASSETS_PER_CALL, Math.max(0, limits.maxImagesPerMessage)) : MAX_ASSETS_PER_CALL
    const maxImageBytes = Number.isInteger(limits.maxImageBytes) ? Math.min(limits.maxImageBytes, maxAssetBytes) : Math.min(8 * 1024 * 1024, maxAssetBytes)
    const maxMessageImageBytes = Number.isInteger(limits.maxMessageImageBytes) ? Math.min(limits.maxMessageImageBytes, maxAssetBytes) : maxAssetBytes
    const allowedImageTypes = Array.isArray(limits.mediaTypes) ? limits.mediaTypes : Array.from(IMAGE_TYPES)
    let totalAssetBytes = 0
    let totalImageBytes = 0
    let savedImageCount = 0
    for (const artifact of artifacts.slice(0, MAX_ASSETS_PER_CALL)) {
      if (!isObject(artifact) || typeof artifact.assetId !== 'string' || !/^[A-Za-z0-9._~-]{1,128}$/.test(artifact.assetId) || !ASSET_TYPES.has(artifact.mediaType)) continue
      const isGif = artifact.mediaType === 'image/gif'
      const isImage = IMAGE_TYPES.has(artifact.mediaType) && !isGif
      if (isImage && (!attachments.saveImage || !allowedImageTypes.includes(artifact.mediaType))) {
        warnings.push({ artifactId: artifact.assetId, code: 'attachment_invalid', message: '作品附件类型不受支持；原始文件未附加。' })
        continue
      }
      if (!isImage && typeof attachments.saveFile !== 'function') {
        warnings.push({ artifactId: artifact.assetId, code: 'attachment_unavailable', message: isGif ? 'DSH 文件附件服务不可用；GIF 原件未附加。' : 'DSH 文件附件服务不可用；视频原件未附加。' })
        continue
      }
      if (isImage && savedImageCount >= maxImageCount) {
        warnings.push({ artifactId: artifact.assetId, code: 'attachment_limit' })
        continue
      }
      const remaining = Math.min(maxAssetBytes - totalAssetBytes, maxResponseBytes)
      const mediaLimit = isImage ? Math.min(maxImageBytes, maxMessageImageBytes - totalImageBytes) : maxAssetBytes
      const maxBytes = Math.min(remaining, mediaLimit)
      if (maxBytes < 1) {
        warnings.push({ artifactId: artifact.assetId, code: 'attachment_limit', message: '附件大小超出配置上限；作品原件未附加。' })
        continue
      }
      const download = await requestAsset(result.jobId, artifact.assetId, signal, maxBytes, artifact.mediaType)
      if (!download || download.internalAsset !== true) {
        warnings.push({ artifactId: artifact.assetId, code: download && download.error && typeof download.error.code === 'string' ? download.error.code : 'upstream_error', message: isGif ? '无法从 Studio Core 下载 GIF 原件；动画未附加。' : '无法从 Studio Core 下载作品原件；附件未添加。' })
        if (signal && signal.aborted) break
        continue
      }
      totalAssetBytes += download.bytes.byteLength
      try {
        if (isImage) {
          const ref = await attachments.saveImage({ data: download.bytes, mediaType: download.mediaType, name: 'creative-studio-' + artifact.assetId })
          totalImageBytes += download.bytes.byteLength
          savedImageCount += 1
          saved.push({ artifactId: artifact.assetId, mediaType: download.mediaType, type: 'image', attachment: asDataObject(ref) })
        } else if (isGif) {
          const fileRef = await attachments.saveFile({ data: download.bytes, name: 'creative-studio-' + artifact.assetId + '.gif' })
          saved.push({ artifactId: artifact.assetId, mediaType: download.mediaType, type: 'file', attachment: asDataObject(fileRef) })
          const canPreview = typeof attachments.saveImage === 'function'
            && allowedImageTypes.includes('image/gif')
            && savedImageCount < maxImageCount
            && download.bytes.byteLength <= maxImageBytes
            && totalImageBytes + download.bytes.byteLength <= maxMessageImageBytes
          if (canPreview) {
            try {
              const previewRef = await attachments.saveImage({ data: download.bytes, mediaType: download.mediaType, name: 'creative-studio-' + artifact.assetId + '-preview' })
              totalImageBytes += download.bytes.byteLength
              savedImageCount += 1
              saved.push({ artifactId: artifact.assetId, mediaType: download.mediaType, type: 'image', attachment: asDataObject(previewRef) })
            } catch {
              warnings.push({ artifactId: artifact.assetId, code: 'attachment_unavailable', message: 'GIF 动画原件已附加；静态预览不可用。' })
            }
          } else {
            warnings.push({ artifactId: artifact.assetId, code: 'attachment_limit', message: 'GIF 动画原件已附加；图片预览超出 DSH 附件策略限制。' })
          }
        } else {
          const extension = download.mediaType === 'video/mp4' ? 'mp4' : 'webm'
          const ref = await attachments.saveFile({ data: download.bytes, name: 'creative-studio-' + artifact.assetId + '.' + extension })
          saved.push({ artifactId: artifact.assetId, mediaType: download.mediaType, type: 'file', attachment: asDataObject(ref) })
        }
      } catch {
        warnings.push({ artifactId: artifact.assetId, code: 'attachment_unavailable', message: isGif ? '无法保存 GIF 动画原件；文件未附加。' : '无法保存作品原件；附件未添加。' })
      }
      if (signal && signal.aborted) break
    }
    if (signal && signal.aborted) return failure('cancelled', 'Request cancelled.', result.requestId)
    return { ...result, data: { ...result.data, previewAttachments: saved, previewWarnings: warnings } }
  }

  async function galleryRecent(args, signal) {
    const limit = args.limit === undefined ? 8 : args.limit
    if (!Number.isInteger(limit) || limit < 1 || limit > 20) throw new BridgeIssue('invalid_request', 'limit must be an integer from 1 to 20.')
    const result = await fixedJson('GET', '/api/v1/gallery/recent?limit=' + limit, undefined, signal)
    if (!result.ok) return result
    const sourceItems = Array.isArray(result.data.items) ? result.data.items.slice(0, limit) : []
    const items = []
    const saved = []
    const warnings = []
    const limits = attachments && attachments.imageLimits ? attachments.imageLimits : {}
    const allowedImageTypes = Array.isArray(limits.mediaTypes) ? limits.mediaTypes : Array.from(IMAGE_TYPES)
    const maxImageCount = Number.isInteger(limits.maxImagesPerMessage) ? Math.min(MAX_ASSETS_PER_CALL, Math.max(0, limits.maxImagesPerMessage)) : MAX_ASSETS_PER_CALL
    const maxImageBytes = Number.isInteger(limits.maxImageBytes) ? Math.min(limits.maxImageBytes, maxAssetBytes) : Math.min(8 * 1024 * 1024, maxAssetBytes)
    const maxMessageImageBytes = Number.isInteger(limits.maxMessageImageBytes) ? Math.min(limits.maxMessageImageBytes, maxAssetBytes) : maxAssetBytes
    let totalAssetBytes = 0
    let totalImageBytes = 0
    let savedImageCount = 0
    let savedAssetCount = 0
    for (const raw of sourceItems) {
      if (signal && signal.aborted) return failure('cancelled', 'Request cancelled.', result.requestId)
      if (!isObject(raw) || typeof raw.jobId !== 'string' || !/^[A-Za-z0-9._~-]{1,128}$/.test(raw.jobId) || typeof raw.assetId !== 'string' || !/^[A-Za-z0-9._~-]{1,128}$/.test(raw.assetId) || !ASSET_TYPES.has(raw.mediaType) || !Number.isInteger(raw.width) || raw.width < 1 || !Number.isInteger(raw.height) || raw.height < 1 || !(typeof raw.createdAt === 'string' || typeof raw.createdAt === 'number')) {
        warnings.push({ code: 'invalid_gallery_item' })
        continue
      }
      const item = { jobId: raw.jobId, assetId: raw.assetId, mediaType: raw.mediaType, createdAt: raw.createdAt, width: raw.width, height: raw.height }
      items.push(item)
      if (savedAssetCount >= MAX_ASSETS_PER_CALL) {
        warnings.push({ assetId: item.assetId, code: 'attachment_limit', message: '单次调用的作品附件已达上限；当前作品未附加。' })
        continue
      }
      const isGif = item.mediaType === 'image/gif'
      const isImage = IMAGE_TYPES.has(item.mediaType) && !isGif
      if (isImage && (!attachments || typeof attachments.saveImage !== 'function' || !allowedImageTypes.includes(item.mediaType))) {
        warnings.push({ assetId: item.assetId, code: 'attachment_invalid', message: '作品附件类型不受支持；原始文件未附加。' })
        continue
      }
      if (!isImage && (!attachments || typeof attachments.saveFile !== 'function')) {
        warnings.push({ assetId: item.assetId, code: 'attachment_unavailable', message: isGif ? 'DSH 文件附件服务不可用；GIF 原件未附加。' : 'DSH 文件附件服务不可用；视频原件未附加。' })
        continue
      }
      if (isImage && savedImageCount >= maxImageCount) {
        warnings.push({ assetId: item.assetId, code: 'attachment_limit', message: '图片附件已达上限；当前作品未附加。' })
        continue
      }
      const remaining = maxAssetBytes - totalAssetBytes
      const perAssetLimit = isImage ? Math.min(maxImageBytes, maxMessageImageBytes - totalImageBytes) : maxAssetBytes
      const maxBytes = Math.min(remaining, perAssetLimit, maxResponseBytes)
      if (maxBytes < 1) {
        warnings.push({ assetId: item.assetId, code: 'attachment_limit', message: '附件大小超出配置上限；作品原件未附加。' })
        continue
      }
      const download = await requestAsset(item.jobId, item.assetId, signal, maxBytes, item.mediaType)
      if (!download || download.internalAsset !== true) {
        const code = download && download.error && typeof download.error.code === 'string' ? download.error.code : 'upstream_error'
        warnings.push({ assetId: item.assetId, code, message: isGif ? '无法从 Studio Core 下载 GIF 原件；动画未附加。' : '无法从 Studio Core 下载作品原件；附件未添加。' })
        if (signal && signal.aborted) return failure('cancelled', 'Request cancelled.', result.requestId)
        continue
      }
      totalAssetBytes += download.bytes.byteLength
      try {
        if (isImage) {
          const ref = await attachments.saveImage({ data: download.bytes, mediaType: download.mediaType, name: 'creative-studio-' + item.assetId })
          totalImageBytes += download.bytes.byteLength
          savedImageCount += 1
          savedAssetCount += 1
          saved.push({ assetId: item.assetId, mediaType: item.mediaType, type: 'image', attachment: asDataObject(ref) })
        } else if (isGif) {
          const fileRef = await attachments.saveFile({ data: download.bytes, name: 'creative-studio-' + item.assetId + '.gif' })
          savedAssetCount += 1
          saved.push({ assetId: item.assetId, mediaType: item.mediaType, type: 'file', attachment: asDataObject(fileRef) })
          const canPreview = typeof attachments.saveImage === 'function'
            && allowedImageTypes.includes('image/gif')
            && savedImageCount < maxImageCount
            && download.bytes.byteLength <= maxImageBytes
            && totalImageBytes + download.bytes.byteLength <= maxMessageImageBytes
          if (canPreview) {
            try {
              const previewRef = await attachments.saveImage({ data: download.bytes, mediaType: download.mediaType, name: 'creative-studio-' + item.assetId + '-preview' })
              totalImageBytes += download.bytes.byteLength
              savedImageCount += 1
              saved.push({ assetId: item.assetId, mediaType: item.mediaType, type: 'image', attachment: asDataObject(previewRef) })
            } catch {
              warnings.push({ assetId: item.assetId, code: 'attachment_unavailable', message: 'GIF 动画原件已附加；静态预览不可用。' })
            }
          } else {
            warnings.push({ assetId: item.assetId, code: 'attachment_limit', message: 'GIF 动画原件已附加；图片预览超出 DSH 附件策略限制。' })
          }
        } else {
          const extension = item.mediaType === 'video/mp4' ? 'mp4' : 'webm'
          const fileRef = await attachments.saveFile({ data: download.bytes, name: 'creative-studio-' + item.assetId + '.' + extension })
          savedAssetCount += 1
          saved.push({ assetId: item.assetId, mediaType: item.mediaType, type: 'file', attachment: asDataObject(fileRef) })
        }
      } catch {
        warnings.push({ assetId: item.assetId, code: 'attachment_unavailable', message: isGif ? '无法保存 GIF 动画原件；文件未附加。' : '无法保存作品原件；附件未添加。' })
      }
    }
    if (signal && signal.aborted) return failure('cancelled', 'Request cancelled.', result.requestId)
    return { ...result, data: { items, previewAttachments: saved, previewWarnings: warnings } }
  }

  function requireString(args, field, max = 4000) {
    if (!isObject(args) || typeof args[field] !== 'string' || args[field].trim() === '' || args[field].length > max) {
      throw new BridgeIssue('invalid_request', field + ' is required and must be a bounded string.')
    }
    return args[field]
  }

  function requireRecord(value, field) {
    if (!isObject(value)) throw new BridgeIssue('invalid_request', field + ' must be an object.')
    return value
  }

  function optionalFields(args, names) {
    const body = {}
    for (const name of names) if (args[name] !== undefined) body[name] = args[name]
    return body
  }

  async function editImages(args, signal) {
    const profileId = requireString(args, 'profileId', 128)
    const prompt = requireString(args, 'prompt', 16000)
    if (!Array.isArray(args.images) || args.images.length === 0) throw new BridgeIssue('invalid_request', 'At least one DSH image attachment reference is required.')
    if (!attachments || typeof attachments.readImage !== 'function') throw new BridgeIssue('attachment_unavailable', 'Host image attachments are unavailable.')
    const limits = attachments.imageLimits || {}
    const maxCount = Number.isInteger(limits.maxImagesPerMessage) ? limits.maxImagesPerMessage : 8
    const maxEach = Number.isInteger(limits.maxImageBytes) ? limits.maxImageBytes : 8 * 1024 * 1024
    const maxTotal = Number.isInteger(limits.maxMessageImageBytes) ? limits.maxMessageImageBytes : maxRequestBytes
    if (args.images.length > maxCount) throw new BridgeIssue('invalid_request', 'Too many reference images for the Host attachment policy.')
    const form = new FormData()
    const requestId = requestIdentifier(args.requestId)
    const metadata = { profileId, prompt, ...optionalFields(args, ['model', 'size', 'quality']), requestId }
    if (args.output_format !== undefined) metadata.outputFormat = args.output_format
    assertSafeRequest(metadata)
    const metadataText = JSON.stringify(metadata)
    let requestBytes = new TextEncoder().encode(metadataText).byteLength + 2048
    form.append('metadata', metadataText)
    let imageBytes = 0
    for (let index = 0; index < args.images.length; index += 1) {
      if (signal && signal.aborted) throw new BridgeIssue('cancelled', 'Request cancelled.')
      const source = requireRecord(args.images[index], 'images[' + index + ']')
      if (typeof source.attachmentId !== 'string' || !/^[A-Za-z0-9._~-]{1,128}$/.test(source.attachmentId) || !IMAGE_TYPES.has(source.mediaType) || !Number.isInteger(source.bytes) || !Number.isInteger(source.width) || !Number.isInteger(source.height)) {
        throw new BridgeIssue('invalid_request', 'Each image must be a DSH ImageAttachmentRef; paths and encoded image data are not accepted.')
      }
      if (source.bytes > maxEach) throw new BridgeIssue('invalid_request', 'A reference image exceeds the Host attachment policy.')
      const stored = await attachments.readImage(source, signal)
      if (!stored || !(stored.data instanceof Uint8Array) || !stored.ref || !IMAGE_TYPES.has(stored.ref.mediaType)) throw new BridgeIssue('attachment_invalid', 'Host could not resolve a valid image attachment.')
      imageBytes += stored.data.byteLength
      if (imageBytes > maxTotal || stored.data.byteLength > maxEach) throw new BridgeIssue('invalid_request', 'Reference images exceed the Host attachment byte limit.')
      const extension = stored.ref.mediaType === 'image/jpeg' ? 'jpg' : stored.ref.mediaType.split('/')[1]
      form.append('images', new Blob([stored.data], { type: stored.ref.mediaType }), 'reference-' + (index + 1) + '.' + extension)
      requestBytes += stored.data.byteLength + 512
    }
    if (requestBytes > maxRequestBytes) throw new BridgeIssue('invalid_request', 'Multipart request exceeded the configured size limit.')
    const result = await fixedJson('POST', '/api/v1/images/edit', form, signal, requestId, { bodyBytes: requestBytes })
    return attachAssetPreviews(result, signal)
  }

  async function previewImageGenProfile(args, signal) {
    if (args.confirm !== true || Object.keys(args).some((key) => key !== 'confirm')) {
      throw new BridgeIssue('invalid_request', 'Explicit confirmation is required to preview Image Gen metadata.')
    }
    const configuration = options.configEditor?.configuration
    if (typeof configuration !== 'function') throw new BridgeIssue('service_unavailable', 'Host configuration is unavailable.')
    let matches
    try {
      const rows = configuration.call(options.configEditor)
      matches = Array.isArray(rows) ? rows.filter((row) => row?.entry?.name === 'dsh-image-gen') : []
    } catch {
      throw new BridgeIssue('service_unavailable', 'Host configuration is unavailable.')
    }
    if (matches.length !== 1) throw new BridgeIssue('profile_not_found', 'Exactly one Image Gen configuration entry is required.')
    const { inherited, override } = matches[0]
    const field = (key) => Object.hasOwn(override ?? {}, key) ? override[key] : inherited?.[key]
    const baseUrl = profileBaseUrl(field('openaiCompatBaseURL'))
    const rawModel = field('openaiCompatModel')
    const model = typeof rawModel === 'string' ? rawModel.trim() : ''
    if (!baseUrl || !/^[A-Za-z0-9][A-Za-z0-9._:/@-]{0,255}$/.test(model) || /^(?:sk-|AIza|ghp_|github_pat_|xai-)/i.test(model)) {
      throw new BridgeIssue('invalid_request', 'Image Gen requires a safe OpenAI-compatible base URL and model.')
    }
    const sizeTable = profileSizeTable(field('openaiCompatSizes'))
    const rawEditFormat = field('openaiCompatEditFormat')
    const editFormat = IMAGE_GEN_EDIT_FORMATS.has(rawEditFormat) ? rawEditFormat : 'multipart'
    if (typeof credentials?.describe !== 'function') throw new BridgeIssue('service_unavailable', 'Host credential status is unavailable.')
    const describe = await credentials.describe(IMAGE_GEN_COMPAT_REF).catch(() => undefined)
    if (signal?.aborted) throw new BridgeIssue('cancelled', 'Request cancelled.')
    if (typeof describe?.configured !== 'boolean') throw new BridgeIssue('service_unavailable', 'Host credential status is unavailable.')
    return {
      ok: true,
      status: 'succeeded',
      requestId: '',
      jobId: '',
      data: {
        profileId: IMAGE_GEN_PROFILE_ID,
        profileUpdate: {
          label: 'DSH Image Gen · OpenAI-compatible',
          provider: 'openai-compat',
          baseUrl,
          model,
          models: { [model]: { sizeTable, editSupport: true, editFormat } },
        },
        sourceCredentialConfigured: describe.configured,
        imported: false,
      },
      error: {},
    }
  }

  async function invoke(name, args = {}, signal) {
    let requestId = ''
    try {
      if (!isObject(args)) throw new BridgeIssue('invalid_request', 'Tool arguments must be an object.')
      if (signal && signal.aborted) return failure('cancelled', 'Request cancelled.')
      switch (name) {
        case 'studio_preview_image_gen_profile':
          return await previewImageGenProfile(args, signal)
        case 'studio_status': {
          const health = await requestJson({ method: 'GET', path: '/health', auth: false, signal })
          if (!health.ok) return health
          const capabilities = await requestJson({ method: 'GET', path: '/api/v1/capabilities', signal })
          if (!capabilities.ok) return { ...capabilities, data: { health: health.data } }
          return { ok: true, status: 'succeeded', requestId: capabilities.requestId, jobId: '', data: { health: health.data, capabilities: capabilities.data }, error: {} }
        }
        case 'studio_generate_image': {
          const requestId = requestIdentifier(args.requestId)
          const body = { profileId: requireString(args, 'profileId', 128), prompt: requireString(args, 'prompt', 16000), size: requireString(args, 'size', 32), ...optionalFields(args, ['model', 'quality']), requestId }
          if (args.output_format !== undefined) body.outputFormat = args.output_format
          if (args.frame_count !== undefined) body.frameCount = args.frame_count
          if (args.frame_duration_ms !== undefined) body.frameDurationMs = args.frame_duration_ms
          if (args.extraBody !== undefined) {
            body.extraBody = requireRecord(args.extraBody, 'extraBody')
            assertSafeRequest(body.extraBody)
          }
          const result = await fixedJson('POST', '/api/v1/images/generate', body, signal, requestId)
          return attachAssetPreviews(result, signal)
        }
        case 'studio_edit_image':
          return await editImages(args, signal)
        case 'studio_prompt': {
          const operation = requireString(args, 'operation', 16)
          let path
          let body
          if (operation === 'parse') {
            path = '/api/v1/prompts/parse'
            body = { text: requireString(args, 'text', 16000), ...optionalFields(args, ['showNsfw']) }
          } else if (operation === 'compile') {
            path = '/api/v1/prompts/compile'
            body = { draft: requireRecord(args.draft, 'draft'), ...optionalFields(args, ['formats', 'includeNegative']) }
          } else if (operation === 'expand') {
            path = '/api/v1/prompts/expand'
            body = { profileId: requireString(args, 'profileId', 128), prompt: requireString(args, 'prompt', 16000), ...optionalFields(args, ['textModel', 'nsfw']) }
          } else {
            throw new BridgeIssue('invalid_request', 'operation must be parse, compile, or expand.')
          }
          return await fixedJson('POST', path, body, signal, args.requestId)
        }
        case 'studio_comfyui': {
          const operation = requireString(args, 'operation', 16)
          if (operation === 'status') return await fixedJson('GET', '/api/v1/comfyui/status', undefined, signal)
          if (operation === 'action') {
            const action = requireString(args, 'action', 16)
            if (!['start', 'idle', 'stop'].includes(action)) throw new BridgeIssue('invalid_request', 'action must be start, idle, or stop.')
            return await fixedJson('POST', '/api/v1/comfyui/actions', { action }, signal, args.requestId)
          }
          if (operation === 'generate') {
            const generation = requireRecord(args.generation, 'generation')
            const body = { prompt: requireString(generation, 'prompt', 16000), ...optionalFields(generation, ['workflow']) }
            const result = await fixedJson('POST', '/api/v1/comfyui/generate', body, signal, args.requestId)
            return attachAssetPreviews(result, signal)
          }
          if (operation === 'history' || operation === 'import') {
            const promptId = requireString(args, 'promptId', 128)
            if (!/^[A-Za-z0-9_-]+$/.test(promptId)) throw new BridgeIssue('invalid_request', 'promptId contains unsupported characters.')
            if (operation === 'history') return await fixedJson('GET', '/api/v1/comfyui/history/' + promptId, undefined, signal)
            const result = await fixedJson('POST', '/api/v1/comfyui/import/' + promptId, undefined, signal, args.requestId)
            return attachAssetPreviews(result, signal)
          }
          throw new BridgeIssue('invalid_request', 'operation must be status, action, generate, history, or import.')
        }
        case 'studio_video': {
          const operation = requireString(args, 'operation', 16)
          if (operation === 'list') return await fixedJson('GET', '/api/v1/video/projects', undefined, signal)
          if (operation === 'create') {
            const project = requireRecord(args.project, 'project')
            return await fixedJson('POST', '/api/v1/video/projects', { name: requireString(project, 'name', 256) }, signal, args.requestId)
          }
          const projectId = requireString(args, 'projectId', 128)
          if (!/^[A-Za-z0-9._~-]{1,128}$/.test(projectId)) throw new BridgeIssue('invalid_request', 'projectId contains unsupported characters.')
          const projectPath = '/api/v1/video/projects/' + encodeURIComponent(projectId)
          if (operation === 'get') return await fixedJson('GET', projectPath, undefined, signal)
          if (operation === 'attach') {
            const mediaId = requireString(args, 'mediaId', 36)
            if (!UUID_PATTERN.test(mediaId)) throw new BridgeIssue('invalid_request', 'mediaId must be a Studio media UUID.')
            return await fixedJson('POST', projectPath + '/clips', { mediaId }, signal, args.requestId)
          }
          if (operation === 'edit') {
            if (!Array.isArray(args.edits) || args.edits.length === 0 || args.edits.length > 100 || !args.edits.every(isObject)) throw new BridgeIssue('invalid_request', 'edits must contain 1-100 typed clip edit objects.')
            return await fixedJson('PATCH', '/api/v1/video/projects/' + encodeURIComponent(projectId), { edits: args.edits }, signal, args.requestId)
          }
          if (operation === 'export') {
            const format = requireString(args, 'format', 8)
            if (!['webm', 'mp4'].includes(format)) throw new BridgeIssue('invalid_request', 'format must be webm or mp4.')
            return await fixedJson('POST', '/api/v1/video/projects/' + encodeURIComponent(projectId) + '/export', { format }, signal, args.requestId)
          }
          throw new BridgeIssue('invalid_request', 'operation must be list, create, get, attach, edit, or export.')
        }
        case 'studio_gallery_recent':
          return await galleryRecent(args, signal)
        case 'studio_job_status': {
          const jobId = requireString(args, 'jobId', 128)
          if (!/^[A-Za-z0-9._~-]{1,128}$/.test(jobId)) throw new BridgeIssue('invalid_request', 'jobId contains unsupported characters.')
          const result = await requestJson({ method: 'GET', path: '/api/v1/jobs/' + encodeURIComponent(jobId), signal })
          const withJobId = result.ok && !result.jobId ? { ...result, jobId } : result
          return attachAssetPreviews(withJobId, signal)
        }
        default:
          throw new BridgeIssue('invalid_request', 'Unknown Studio tool.')
      }
    } catch (error) {
      if (error instanceof BridgeIssue) return failure(error.code, error.message, requestId)
      if (signal && signal.aborted) return failure('cancelled', 'Request cancelled.', requestId)
      return failure('internal_error', 'Studio bridge could not prepare the request.', requestId)
    }
  }

  return { invoke }
}
