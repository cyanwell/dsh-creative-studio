import test from 'node:test'
import assert from 'node:assert/strict'
import { createStudioBridge, DEFAULT_ORIGIN, PAIRING_TOKEN_REF } from '../bridge.js'

const EXPLICIT_REQUEST_ID = '8c68337d-03ba-42fc-ae4b-0b348d819321'
const JOB_ID = 'b02f2440-8876-4d92-b90f-918b87494df7'
const ASSET_ID = 'd87c1195-e8ca-4d42-9b84-f6a7eea52e6b'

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

test('job polling stores Core GIF artifacts as Host attachment refs', async () => {
  const refs = []
  const calls = []
  const saved = []
  const bridge = createStudioBridge({
    origin: DEFAULT_ORIGIN,
    credentials: credentialsFor(refs, 'test-pairing-secret'),
    attachments: {
      imageLimits: { maxImageBytes: 1024, mediaTypes: ['image/gif'] },
      async saveImage(input) {
        saved.push({ bytes: input.data.byteLength, mediaType: input.mediaType })
        return { attachmentId: 'host-gif-1', mediaType: input.mediaType, bytes: input.data.byteLength, width: 160, height: 120 }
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
            artifacts: [{ assetId: ASSET_ID, mediaType: 'image/gif', bytes: 6, width: 160, height: 120 }],
          },
        })
      }
      if (path === '/api/v1/jobs/' + JOB_ID + '/assets/' + ASSET_ID) {
        return new Response(new Uint8Array([71, 73, 70, 56, 57, 97]), { status: 200, headers: { 'content-type': 'image/gif' } })
      }
      throw new Error('unexpected route')
    },
  })
  const result = await bridge.invoke('studio_job_status', { jobId: JOB_ID }, new AbortController().signal)
  assert.equal(result.ok, true)
  assert.equal(result.status, 'succeeded')
  assert.equal(result.requestId, EXPLICIT_REQUEST_ID)
  assert.equal(result.jobId, JOB_ID)
  assert.deepEqual(calls, ['/api/v1/jobs/' + JOB_ID, '/api/v1/jobs/' + JOB_ID + '/assets/' + ASSET_ID])
  assert.deepEqual(saved, [{ bytes: 6, mediaType: 'image/gif' }])
  assert.equal(result.data.previewAttachments[0].attachment.attachmentId, 'host-gif-1')
  assert.equal(result.data.previewAttachments[0].attachment.mediaType, 'image/gif')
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

test('local model history and video media use fixed API paths', async () => {
  const observed = []
  const bridge = createStudioBridge({
    credentials: credentialsFor([], 'test-pairing-secret'),
    fetchImpl: async (url, init) => {
      const request = new Request(url, init)
      observed.push([request.method, new URL(url).pathname, request.method === 'POST' ? await request.json() : null])
      return jsonResponse({ status: 'succeeded', data: {} })
    },
  })
  const promptId = 'comfy-1'
  const mediaId = ASSET_ID
  assert.equal((await bridge.invoke('studio_comfyui', { operation: 'history', promptId })).ok, true)
  assert.equal((await bridge.invoke('studio_video', { operation: 'get', projectId: JOB_ID })).ok, true)
  assert.equal((await bridge.invoke('studio_video', { operation: 'attach', projectId: JOB_ID, mediaId })).ok, true)
  assert.equal((await bridge.invoke('studio_comfyui', { operation: 'history', promptId: '../outside' })).status, 'invalid_request')
  assert.deepEqual(observed, [
    ['GET', '/api/v1/comfyui/history/' + promptId, null],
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
