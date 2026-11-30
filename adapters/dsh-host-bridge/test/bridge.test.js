import test from 'node:test'
import assert from 'node:assert/strict'
import { createStudioBridge, DEFAULT_ORIGIN, PAIRING_TOKEN_REF } from '../bridge.js'

const EXPLICIT_REQUEST_ID = '8c68337d-03ba-42fc-ae4b-0b348d819321'
const JOB_ID = 'b02f2440-8876-4d92-b90f-918b87494df7'
const ASSET_ID = 'd87c1195-e8ca-4d42-9b84-f6a7eea52e6b'
const ANIMATED_GIF = new Uint8Array([
  71, 73, 70, 56, 57, 97,
  1, 0, 1, 0, 240, 0, 0,
  0, 0, 0, 255, 255, 255,
  33, 255, 11, 78, 69, 84, 83, 67, 65, 80, 69, 50, 46, 48, 3, 1, 0, 0, 0,
  33, 249, 4, 0, 2, 0, 0, 0,
  44, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 68, 1, 0,
  33, 249, 4, 0, 2, 0, 0, 0,
  44, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 76, 1, 0,
  59,
])

function jsonResponse(value, status = 200) {
  return new Response(JSON.stringify(value), { status, headers: { 'content-type': 'application/json' } })
}

function credentialsFor(refs, secret) {
  return {
    async resolve(ref) {
      refs.push(ref)
      return { value: secret, source: 'mock' }
    },
  }
}

test('Image Gen preview projects the ProfileUpsert payload and credential presence only', async () => {
  const calls = []
  const tool = 'studio_preview_image_gen_profile'
  const bridge = createStudioBridge({
    configEditor: {
      configuration() {
        calls.push('configuration')
        return [
          { entry: { name: 'other' }, override: { openaiCompatBaseURL: 'https://wrong.example' } },
          { entry: { name: 'dsh-image-gen' }, inherited: {
            openaiCompatBaseURL: 'https://relay.example/v1',
            openaiCompatModel: 'inherited-model',
            openaiCompatEditFormat: 'jsonImageUrlArray',
          }, override: {
            openaiCompatModel: 'gpt-image-2',
            // apiKey 在这里只是个**键名**（值还是尺寸），用来验证「尺寸表里混入的配置字段
            // 不会被读取」。写成 EXAMPLE 前缀是为了让打包脚本的凭据扫描不误报。
            openaiCompatSizes: { '1:1': { '1K': '1024x1024', apiKey: 'EXAMPLE-not-a-key', '2K': 'private-marker', huge: '8192x8192' } },
            openaiCompatEditExtra: { headers: { Authorization: 'EXAMPLE-private-marker' } },
            get apiKey() { assert.fail('private config must never be read') },
          } },
        ]
      },
    },
    credentials: {
      async describe(ref) { calls.push(ref); return { configured: false, source: 'private-marker', writable: true } },
      async resolve() { assert.fail('preview must never resolve a credential') },
      async readRecord() { assert.fail('preview must never read a credential record') },
    },
    fetchImpl: async () => { assert.fail('preview must not make an HTTP request') },
  })
  assert.equal((await bridge.invoke(tool, {})).status, 'invalid_request')
  assert.deepEqual(calls, [])
  const result = await bridge.invoke(tool, { confirm: true })
  assert.equal(result.ok, true)
  assert.deepEqual(calls, ['configuration', 'DSH_IMAGE_GEN_OPENAI_COMPAT_KEY'])
  assert.deepEqual(result.data, {
    profileId: 'image-gen-openai-compat',
    profileUpdate: {
      label: 'DSH Image Gen · OpenAI-compatible', provider: 'openai-compat',
      baseUrl: 'https://relay.example/v1', model: 'gpt-image-2',
      models: { 'gpt-image-2': { sizeTable: { '1:1': { '1K': '1024x1024' } }, editSupport: true, editFormat: 'jsonImageUrlArray' } },
    },
    sourceCredentialConfigured: false, imported: false,
  })
  assert.equal(JSON.stringify(result).includes('private-marker'), false)
})

test('Image Gen preview rejects missing configuration and unsafe URLs', async () => {
  let rows = []
  const bridge = createStudioBridge({
    configEditor: { configuration: () => rows },
    credentials: { async describe() { assert.fail('invalid metadata must not trigger credential inspection') } },
    fetchImpl: async () => { assert.fail('preview must not make an HTTP request') },
  })
  const preview = () => bridge.invoke('studio_preview_image_gen_profile', { confirm: true })
  assert.equal((await preview()).status, 'profile_not_found')
  for (const url of ['https://relay.example/v1?key=private-marker', 'https://user:private-marker@relay.example/v1', 'http://relay.example/v1', 'https://relay.example/sk-private-marker/v1']) {
    rows = [{ entry: { name: 'dsh-image-gen' }, override: { openaiCompatBaseURL: url, openaiCompatModel: 'gpt-image-2' } }]
    const result = await preview()
    assert.equal(result.status, 'invalid_request')
    assert.equal(JSON.stringify(result).includes('private-marker'), false)
  }
})

test('offline Core returns a structured service_unavailable result', async () => {
  const refs = []
  const bridge = createStudioBridge({
    origin: DEFAULT_ORIGIN,
    credentials: credentialsFor(refs, 'test-pairing-secret'),
    fetchImpl: async () => { throw new TypeError('connect ECONNREFUSED') },
  })
  const result = await bridge.invoke('studio_status', {}, new AbortController().signal)
  assert.equal(result.ok, false)
  assert.equal(result.status, 'service_unavailable')
  assert.equal(result.error.code, 'service_unavailable')
  assert.equal(typeof result.data, 'object')
  assert.notEqual(result.data, null)
  assert.equal(refs.length, 0)
  assert.equal(JSON.stringify(result).includes('test-pairing-secret'), false)
})

test('status uses the fixed health and capabilities routes and resolves only the pairing ref', async () => {
  const refs = []
  const seen = []
  const secret = 'test-pairing-secret'
  const bridge = createStudioBridge({
    origin: DEFAULT_ORIGIN,
    credentials: credentialsFor(refs, secret),
    fetchImpl: async (url, init) => {
      const parsed = new URL(url)
      seen.push({ path: parsed.pathname, authorization: init.headers.get('authorization') })
      if (parsed.pathname === '/health') return jsonResponse({ requestId: 'health-1', status: 'succeeded', data: { ready: true, version: 'test' } })
      if (parsed.pathname === '/api/v1/capabilities') return jsonResponse({ requestId: 'caps-1', status: 'succeeded', data: { providers: ['mock'], comfyui: { available: false } } })
      throw new Error('unexpected route')
    },
  })
  const result = await bridge.invoke('studio_status', {}, new AbortController().signal)
  assert.equal(result.ok, true)
  assert.deepEqual(seen.map((entry) => entry.path), ['/health', '/api/v1/capabilities'])
  assert.equal(seen[0].authorization, null)
  assert.equal(seen[1].authorization, 'Bearer ' + secret)
  assert.deepEqual(refs, [PAIRING_TOKEN_REF])
  assert.equal(result.data.health.ready, true)
  assert.equal(result.data.capabilities.providers[0], 'mock')
  assert.equal(result.error instanceof Object, true)
  assert.equal(JSON.stringify(result).includes(secret), false)
})

test('pre-aborted tool execution does not resolve credentials or call Core', async () => {
  const refs = []
  let calls = 0
  const controller = new AbortController()
  controller.abort()
  const bridge = createStudioBridge({
    credentials: credentialsFor(refs, 'test-pairing-secret'),
    fetchImpl: async () => { calls += 1; return jsonResponse({}) },
  })
  const result = await bridge.invoke('studio_job_status', { jobId: 'job-1' }, controller.signal)
  assert.equal(result.status, 'cancelled')
  assert.equal(result.error.code, 'cancelled')
  assert.equal(calls, 0)
  assert.equal(refs.length, 0)
})

test('non-loopback origins fail closed', async () => {
  const bridge = createStudioBridge({ origin: 'http://example.com:47321', fetchImpl: async () => jsonResponse({}) })
  const result = await bridge.invoke('studio_status', {}, new AbortController().signal)
  assert.equal(result.ok, false)
  assert.equal(result.error.code, 'invalid_origin')
})

test('generation matches Core camelCase wire, preserves exact size, and reuses UUIDs', async () => {
  const requests = []
  const bridge = createStudioBridge({
    credentials: credentialsFor([], 'test-pairing-secret'),
    fetchImpl: async (url, init) => {
      assert.equal(new URL(url).pathname, '/api/v1/images/generate')
      const request = new Request(url, init)
      const body = await request.json()
      const requestId = request.headers.get('x-request-id')
      requests.push({ body, headerId: requestId })
      return jsonResponse({
        requestId,
        status: 'succeeded',
        data: {
          requestId,
          jobId: JOB_ID,
          state: 'queued',
          createdAt: '2026-11-29T00:00:00Z',
          updatedAt: '2026-11-29T00:00:00Z',
          progressPercent: 0,
          error: null,
          artifacts: [],
        },
      })
    },
  })
  const args = {
    profileId: 'profile-1',
    prompt: 'a scene',
    size: '1536x1024',
    output_format: 'gif',
    frame_count: 2,
    frame_duration_ms: 80,
    extraBody: { seed: 17, options: { quality: 'draft' } },
    requestId: 'stable-generation-id',
  }
  const first = await bridge.invoke('studio_generate_image', args, new AbortController().signal)
  const second = await bridge.invoke('studio_generate_image', args, new AbortController().signal)
  assert.equal(first.status, 'queued')
  assert.equal(second.status, 'queued')
  assert.match(requests[0].headerId, /^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
  assert.equal(requests[0].body.requestId, requests[0].headerId)
  assert.equal(requests[1].headerId, requests[0].headerId)
  assert.equal(requests[1].body.requestId, requests[0].body.requestId)
  assert.deepEqual(requests[0].body, {
    profileId: 'profile-1',
    prompt: 'a scene',
    size: '1536x1024',
    requestId: requests[0].headerId,
    outputFormat: 'gif',
    frameCount: 2,
    frameDurationMs: 80,
    extraBody: { seed: 17, options: { quality: 'draft' } },
  })
  const explicit = await bridge.invoke('studio_generate_image', { ...args, requestId: EXPLICIT_REQUEST_ID }, new AbortController().signal)
  assert.equal(explicit.requestId, EXPLICIT_REQUEST_ID)
  assert.equal(requests[2].headerId, EXPLICIT_REQUEST_ID)
  assert.equal(requests[2].body.requestId, EXPLICIT_REQUEST_ID)
})

test('image edit resolves DSH refs and posts bounded multipart bytes', async () => {
  const refs = []
  const imageRef = { attachmentId: 'attachment-1', mediaType: 'image/png', bytes: 3, width: 1, height: 1 }
  let savedForm
  let savedRequestId
  const bridge = createStudioBridge({
    origin: DEFAULT_ORIGIN,
    credentials: credentialsFor(refs, 'test-pairing-secret'),
    attachments: {
      imageLimits: { maxImageBytes: 1024, maxImagesPerMessage: 2, maxMessageImageBytes: 2048, mediaTypes: ['image/png'] },
      async readImage(ref, signal) {
        assert.deepEqual(ref, imageRef)
        assert.equal(signal.aborted, false)
        return { ref, data: new Uint8Array([1, 2, 3]) }
      },
    },
    fetchImpl: async (url, init) => {
      assert.equal(new URL(url).pathname, '/api/v1/images/edit')
      const request = new Request(url, init)
      assert.match(request.headers.get('content-type'), /^multipart\/form-data; boundary=/)
      savedRequestId = request.headers.get('x-request-id')
      savedForm = await request.formData()
      return jsonResponse({ requestId: EXPLICIT_REQUEST_ID, status: 'accepted', jobId: JOB_ID }, 202)
    },
  })
  const result = await bridge.invoke('studio_edit_image', { profileId: 'profile-1', prompt: 'edit', images: [imageRef], requestId: EXPLICIT_REQUEST_ID }, new AbortController().signal)
  assert.equal(result.ok, true)
  assert.equal(result.status, 'accepted')
  assert.equal(result.jobId, JOB_ID)
  assert.equal(savedRequestId, EXPLICIT_REQUEST_ID)
  assert.deepEqual(JSON.parse(savedForm.get('metadata')), { profileId: 'profile-1', prompt: 'edit', requestId: EXPLICIT_REQUEST_ID })
  assert.equal(savedForm.getAll('images').length, 1)
  assert.deepEqual(refs, [PAIRING_TOKEN_REF])
  assert.equal(JSON.stringify(result).includes('test-pairing-secret'), false)
})

test('job polling preserves animated GIF bytes as a DSH file attachment', async () => {
  const refs = []
  const calls = []
  const savedImages = []
  const savedFiles = []
  const bridge = createStudioBridge({
    origin: DEFAULT_ORIGIN,
    credentials: credentialsFor(refs, 'test-pairing-secret'),
    attachments: {
      imageLimits: { maxImageBytes: 1024, maxImagesPerMessage: 2, maxMessageImageBytes: 2048, mediaTypes: ['image/gif'] },
      async saveFile(input) {
        savedFiles.push({ bytes: new Uint8Array(input.data), name: input.name })
        return { attachmentId: 'host-gif-file-1', name: input.name, bytes: input.data.byteLength }
      },
      async saveImage(input) {
        savedImages.push({ bytes: input.data.byteLength, mediaType: input.mediaType })
        return { attachmentId: 'host-gif-preview-1', mediaType: input.mediaType, bytes: input.data.byteLength, width: 1, height: 1 }
      },
    },
    fetchImpl: async (url) => {
      const path = new URL(url).pathname
      calls.push(path)
      if (path === '/api/v1/jobs/' + JOB_ID) {
        return jsonResponse({
          requestId: EXPLICIT_REQUEST_ID,
          status: 'succeeded',
          data: {
            requestId: EXPLICIT_REQUEST_ID,
            jobId: JOB_ID,
            state: 'succeeded',
            createdAt: '2026-11-29T00:00:00Z',
            updatedAt: '2026-11-29T00:00:10Z',
            progressPercent: 100,
            error: null,
            artifacts: [{ assetId: ASSET_ID, mediaType: 'image/gif', bytes: ANIMATED_GIF.byteLength, width: 1, height: 1 }],
          },
        })
      }
      if (path === '/api/v1/jobs/' + JOB_ID + '/assets/' + ASSET_ID) {
        return new Response(ANIMATED_GIF, { status: 200, headers: { 'content-type': 'image/gif', 'content-length': String(ANIMATED_GIF.byteLength) } })
      }
      throw new Error('unexpected route')
    },
  })
  const result = await bridge.invoke('studio_job_status', { jobId: JOB_ID }, new AbortController().signal)
  assert.equal(result.ok, true)
  assert.equal(result.status, 'succeeded')
  assert.equal(result.requestId, EXPLICIT_REQUEST_ID)
  assert.equal(result.jobId, JOB_ID)
  assert.equal(Buffer.from(ANIMATED_GIF).toString('hex').match(/21f904/g)?.length, 2)
  assert.deepEqual(calls, ['/api/v1/jobs/' + JOB_ID, '/api/v1/jobs/' + JOB_ID + '/assets/' + ASSET_ID])
  assert.deepEqual(savedFiles, [{ bytes: ANIMATED_GIF, name: 'creative-studio-' + ASSET_ID + '.gif' }])
  assert.deepEqual(savedImages, [{ bytes: ANIMATED_GIF.byteLength, mediaType: 'image/gif' }])
  assert.deepEqual(result.data.previewAttachments.map((item) => item.type), ['file', 'image'])
  assert.equal(result.data.previewAttachments[0].attachment.attachmentId, 'host-gif-file-1')
  assert.equal(result.data.previewAttachments[0].attachment.name, 'creative-studio-' + ASSET_ID + '.gif')
  assert.equal(result.data.previewAttachments[1].attachment.attachmentId, 'host-gif-preview-1')
  const serialized = JSON.stringify(result)
  assert.equal(serialized.includes(Buffer.from(ANIMATED_GIF).toString('base64')), false)
  assert.equal(serialized.includes('D:\\AI\\'), false)
  assert.deepEqual(refs, [PAIRING_TOKEN_REF, PAIRING_TOKEN_REF])
})

test('generic JSON routes and extraBody reject unsafe or non-JSON values', async () => {
  let calls = 0
  const bridge = createStudioBridge({ fetchImpl: async () => { calls += 1; return jsonResponse({}) } })
  const secretField = await bridge.invoke('studio_video', { operation: 'create', project: { apiKey: 'EXAMPLE_PROVIDER_KEY' } }, new AbortController().signal)
  const encoded = await bridge.invoke('studio_comfyui', { operation: 'generate', generation: { image: 'data:image/png;base64,QUJD' } }, new AbortController().signal)
  const base = { profileId: 'profile-1', prompt: 'a scene', size: 'auto' }
  const unsafeExtra = await bridge.invoke('studio_generate_image', { ...base, extraBody: { apiKey: 'EXAMPLE_PROVIDER_KEY' } }, new AbortController().signal)
  const pathExtra = await bridge.invoke('studio_generate_image', { ...base, extraBody: { outputPath: 'local/output' } }, new AbortController().signal)
  const encodedExtra = await bridge.invoke('studio_generate_image', { ...base, extraBody: { image: 'data:image/gif;base64,R0lGODlh' } }, new AbortController().signal)
  const nonJsonExtra = await bridge.invoke('studio_generate_image', { ...base, extraBody: { value: Number.NaN } }, new AbortController().signal)
  const arrayExtra = await bridge.invoke('studio_generate_image', { ...base, extraBody: [] }, new AbortController().signal)
  assert.equal(secretField.error.code, 'invalid_request')
  assert.equal(encoded.error.code, 'invalid_request')
  assert.equal(unsafeExtra.error.code, 'invalid_request')
  assert.equal(pathExtra.error.code, 'invalid_request')
  assert.equal(encodedExtra.error.code, 'invalid_request')
  assert.equal(nonJsonExtra.error.code, 'invalid_request')
  assert.equal(arrayExtra.error.code, 'invalid_request')
  assert.equal(calls, 0)
})

test('local model history, import, and video media use fixed API paths', async () => {
  const observed = []
  const importedBytes = new Uint8Array([137, 80, 78, 71])
  const savedImages = []
  const bridge = createStudioBridge({
    credentials: credentialsFor([], 'test-pairing-secret'),
    attachments: {
      imageLimits: { maxImageBytes: 1024, maxImagesPerMessage: 2, maxMessageImageBytes: 2048, mediaTypes: ['image/png'] },
      async saveImage(input) { savedImages.push(input); return { attachmentId: 'import-preview', mediaType: input.mediaType, bytes: input.data.byteLength } },
    },
    fetchImpl: async (url, init) => {
      const request = new Request(url, init)
      const path = new URL(url).pathname
      if (path === '/api/v1/jobs/' + JOB_ID + '/assets/' + ASSET_ID) return new Response(importedBytes, { status: 200, headers: { 'content-type': 'image/png' } })
      observed.push([request.method, path, request.method === 'POST' ? await request.json().catch(() => null) : null])
      if (path === '/api/v1/comfyui/import/comfy-1') return jsonResponse({ status: 'succeeded', jobId: JOB_ID, data: { state: 'succeeded', artifacts: [{ assetId: ASSET_ID, mediaType: 'image/png', bytes: importedBytes.byteLength, width: 1, height: 1 }] } })
      return jsonResponse({ status: 'succeeded', data: {} })
    },
  })
  const promptId = 'comfy-1'
  const mediaId = ASSET_ID
  assert.equal((await bridge.invoke('studio_comfyui', { operation: 'history', promptId })).ok, true)
  const imported = await bridge.invoke('studio_comfyui', { operation: 'import', promptId })
  assert.equal(imported.ok, true)
  assert.equal(imported.jobId, JOB_ID)
  assert.equal(imported.data.previewAttachments[0].attachment.attachmentId, 'import-preview')
  assert.deepEqual(savedImages.map((image) => image.data), [importedBytes])
  assert.equal((await bridge.invoke('studio_video', { operation: 'get', projectId: JOB_ID })).ok, true)
  assert.equal((await bridge.invoke('studio_video', { operation: 'attach', projectId: JOB_ID, mediaId })).ok, true)
  assert.equal((await bridge.invoke('studio_comfyui', { operation: 'history', promptId: '../outside' })).status, 'invalid_request')
  assert.equal((await bridge.invoke('studio_comfyui', { operation: 'import', promptId: '../outside' })).status, 'invalid_request')
  assert.deepEqual(observed, [
    ['GET', '/api/v1/comfyui/history/' + promptId, null],
    ['POST', '/api/v1/comfyui/import/' + promptId, null],
    ['GET', '/api/v1/video/projects/' + JOB_ID, null],
    ['POST', '/api/v1/video/projects/' + JOB_ID + '/clips', { mediaId }],
  ])
})

test('fetch timeout is distinct from an offline refusal', async () => {
  const bridge = createStudioBridge({
    timeoutMs: 1000,
    fetchImpl: async (_url, init) => new Promise((_resolve, reject) => {
      init.signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true })
    }),
  })
  const result = await bridge.invoke('studio_status', {}, new AbortController().signal)
  assert.equal(result.status, 'timeout')
  assert.equal(result.error.code, 'timeout')
})

test('redirects fail closed and configured request/response/media byte limits are enforced', async () => {
  let redirectMode
  const redirectBridge = createStudioBridge({
    fetchImpl: async (_url, init) => {
      redirectMode = init.redirect
      throw new TypeError('redirect rejected by fetch')
    },
  })
  const redirected = await redirectBridge.invoke('studio_status', {}, new AbortController().signal)
  assert.equal(redirectMode, 'error')
  assert.equal(redirected.status, 'service_unavailable')

  const responseLimitBridge = createStudioBridge({
    maxResponseBytes: 1024,
    fetchImpl: async () => new Response('x'.repeat(2048), { headers: { 'content-length': '2048' } }),
  })
  const oversizedResponse = await responseLimitBridge.invoke('studio_status', {}, new AbortController().signal)
  assert.equal(oversizedResponse.status, 'response_too_large')

  let requestCalls = 0
  const requestLimitBridge = createStudioBridge({
    maxRequestBytes: 1024,
    credentials: credentialsFor([], 'test-pairing-secret'),
    fetchImpl: async () => { requestCalls += 1; return jsonResponse({}) },
  })
  const oversizedRequest = await requestLimitBridge.invoke('studio_generate_image', {
    profileId: 'profile-1', prompt: 'x'.repeat(2000), size: 'auto',
  }, new AbortController().signal)
  assert.equal(oversizedRequest.status, 'invalid_request')
  assert.equal(requestCalls, 0)

  let savedFiles = 0
  const oversizedAssetBridge = createStudioBridge({
    maxAssetBytes: 1024,
    maxResponseBytes: 1024,
    credentials: credentialsFor([], 'test-pairing-secret'),
    attachments: {
      async saveFile() { savedFiles += 1; return { attachmentId: 'unexpected', name: 'video.mp4', bytes: 1025 } },
    },
    fetchImpl: async (url) => {
      if (new URL(url).pathname === '/api/v1/jobs/video-job') {
        return jsonResponse({ status: 'succeeded', jobId: 'video-job', data: { state: 'succeeded', artifacts: [{ assetId: 'large-video', mediaType: 'video/mp4' }] } })
      }
      return new Response(new Uint8Array(1025), { headers: { 'content-type': 'video/mp4', 'content-length': '1025' } })
    },
  })
  const videoResult = await oversizedAssetBridge.invoke('studio_job_status', { jobId: 'video-job' }, new AbortController().signal)
  assert.equal(videoResult.ok, true)
  assert.deepEqual(videoResult.data.previewAttachments, [])
  assert.equal(videoResult.data.previewWarnings[0].code, 'response_too_large')
  assert.equal(savedFiles, 0)
})
