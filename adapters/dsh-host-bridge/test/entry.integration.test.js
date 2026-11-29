import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { registerHooks } from 'node:module'

const SCHEMASTERy_SHIM = 
  `function chain(type) {
    const value = { type }
    value.int = () => value
    value.min = () => value
    value.max = () => value
    value.default = (fallback) => { value.defaultValue = fallback; return value }
    value.description = (text) => { value.descriptionText = text; return value }
    return value
  }
  export default {
    string: () => chain('string'),
    number: () => chain('number'),
    object: (shape) => ({ type: 'object', shape }),
  }`

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@deepseek-ai/schemastery') {
      return { url: 'data:text/javascript;charset=utf-8,' + encodeURIComponent(SCHEMASTERy_SHIM), shortCircuit: true }
    }
    return nextResolve(specifier, context)
  },
})

const { apply, Config, name } = await import('../index.js')
const TEST_TOKEN = 'test-only-studio-pairing-token'
const PAIRING_REF = 'CREATIVE_STUDIO_PAIRING_TOKEN'
const imageBytes = new Uint8Array([71, 73, 70, 56, 57, 97])
const animatedGifBytes = new Uint8Array([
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
const videoBytes = new Uint8Array([0, 0, 0, 18, 102, 116, 121, 112, 109, 112, 52, 50])

function sendJson(response, value, status = 200) {
  const body = Buffer.from(JSON.stringify(value))
  response.writeHead(status, { 'content-type': 'application/json', 'content-length': String(body.byteLength) })
  response.end(body)
}

async function readBody(request) {
  const chunks = []
  for await (const chunk of request) chunks.push(chunk)
  return Buffer.concat(chunks).toString('utf8')
}

async function listen(server) {
  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', resolve)
  })
  return server.address().port
}

async function closeServer(server) {
  await new Promise((resolve, reject) => {
    server.close((error) => error ? reject(error) : resolve())
    server.closeAllConnections()
  })
}

function makeAttachments() {
  const savedImages = []
  const savedFiles = []
  const imageRef = { attachmentId: 'test-input-image', mediaType: 'image/gif', bytes: imageBytes.byteLength, width: 1, height: 1 }
  const service = {
    imageLimits: {
      maxImageBytes: 1024,
      maxImagesPerMessage: 2,
      maxMessageImageBytes: 2048,
      maxImagePixels: 10000,
      maxImageDimension: 100,
      mediaTypes: ['image/png', 'image/jpeg', 'image/webp', 'image/gif'],
    },
    async readImage(ref, signal) {
      assert.deepEqual(ref, imageRef)
      assert.equal(signal.aborted, false)
      return { ref, data: imageBytes }
    },
    async saveImage(input) {
      assert.ok(input.data instanceof Uint8Array)
      savedImages.push({ mediaType: input.mediaType, bytes: input.data.byteLength, name: input.name })
      return { attachmentId: 'test-image-' + savedImages.length, mediaType: input.mediaType, bytes: input.data.byteLength, width: 1, height: 1, name: input.name }
    },
    async saveFile(input) {
      assert.ok(input.data instanceof Uint8Array)
      savedFiles.push({ bytes: new Uint8Array(input.data), name: input.name })
      return { attachmentId: 'test-file-' + savedFiles.length, bytes: input.data.byteLength, name: input.name }
    },
  }
  return { service, savedImages, savedFiles, imageRef }
}

function mountPlugin({ origin, paired = true, attachments = makeAttachments().service, imageGenRows }) {
  const definitions = new Map()
  const effects = []
  const config = {
    apiOrigin: origin,
    timeoutMs: 3000,
    maxRequestBytes: 1024 * 1024,
    maxResponseBytes: 1024 * 1024,
    maxAssetBytes: 1024 * 1024,
  }
  const ctx = {
    config: { ...config, apiOrigin: 'http://127.0.0.1:1' },
    get(service) {
      assert.equal(service, 'configEditor')
      return imageGenRows && { configuration: () => imageGenRows }
    },
    credentials: {
      async describe(ref) {
        assert.equal(ref, 'DSH_IMAGE_GEN_OPENAI_COMPAT_KEY')
        return { configured: false, writable: true }
      },
      async resolve(ref) {
        assert.equal(ref, PAIRING_REF)
        return paired ? { value: TEST_TOKEN, source: 'mock' } : undefined
      },
    },
    attachments,
    tools: {
      register(definition) {
        assert.equal(definitions.has(definition.name), false)
        definitions.set(definition.name, definition)
        return () => definitions.delete(definition.name)
      },
    },
    effect(register) {
      effects.push(register())
    },
  }
  apply(ctx, config)
  return {
    definitions,
    async dispose() {
      for (const dispose of effects.reverse()) await dispose()
      assert.equal(definitions.size, 0)
    },
  }
}

function coreServer() {
  const requests = []
  let resolvePromptStarted
  let resolvePromptClosed
  const promptStarted = new Promise((resolve) => { resolvePromptStarted = resolve })
  const promptClosed = new Promise((resolve) => { resolvePromptClosed = resolve })
  const server = createServer(async (request, response) => {
    const url = new URL(request.url || '/', 'http://127.0.0.1')
    requests.push({ method: request.method, path: url.pathname, query: url.search, authorization: request.headers.authorization || '' })
    if (url.pathname !== '/health' && request.headers.authorization !== 'Bearer ' + TEST_TOKEN) {
      sendJson(response, { error: { code: 'unauthorized', message: 'test auth required' } }, 401)
      return
    }
    if (request.method === 'GET' && url.pathname === '/health') {
      sendJson(response, { status: 'succeeded', data: { ready: true } })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/capabilities') {
      sendJson(response, { status: 'succeeded', data: { image: true, video: true } })
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/v1/images/generate') {
      const body = JSON.parse(await readBody(request))
      assert.equal(body.prompt, 'test image')
      sendJson(response, { requestId: body.requestId, status: 'accepted', jobId: 'job-1', data: { jobId: 'job-1', state: 'queued', artifacts: [] } }, 202)
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/v1/images/edit') {
      await readBody(request)
      sendJson(response, { requestId: request.headers['x-request-id'], status: 'accepted', jobId: 'edit-job', data: { jobId: 'edit-job', state: 'queued' } }, 202)
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/v1/prompts/parse') {
      const body = JSON.parse(await readBody(request))
      if (body.text === 'cancel-request') {
        resolvePromptStarted()
        response.once('close', resolvePromptClosed)
        return
      }
      sendJson(response, { status: 'succeeded', data: { tags: ['mock'] } })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/comfyui/status') {
      sendJson(response, { status: 'succeeded', data: { running: false } })
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/v1/comfyui/generate') {
      const body = JSON.parse(await readBody(request))
      assert.deepEqual(body, { prompt: 'mock comfy', workflow: 'small' })
      sendJson(response, { status: 'accepted', jobId: 'comfy-job', data: { state: 'queued' } }, 202)
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/video/projects') {
      sendJson(response, { status: 'succeeded', data: { projects: [] } })
      return
    }
    if (request.method === 'POST' && url.pathname === '/api/v1/video/projects') {
      const body = JSON.parse(await readBody(request))
      assert.deepEqual(body, { name: 'mock project' })
      sendJson(response, { status: 'succeeded', data: { id: 'project-1', name: body.name } })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/video-job') {
      sendJson(response, { status: 'succeeded', jobId: 'video-job', data: { jobId: 'video-job', state: 'succeeded', artifacts: [{ assetId: 'video-export', mediaType: 'video/mp4', bytes: videoBytes.byteLength }] } })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/video-job/assets/video-export') {
      response.writeHead(200, { 'content-type': 'video/mp4', 'content-length': String(videoBytes.byteLength) })
      response.end(Buffer.from(videoBytes))
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/job-1') {
      sendJson(response, { status: 'succeeded', jobId: 'job-1', data: { jobId: 'job-1', state: 'succeeded', artifacts: [{ assetId: 'poll-gif', mediaType: 'image/gif', bytes: animatedGifBytes.byteLength, width: 1, height: 1 }] } })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/cancelled-job') {
      sendJson(response, { status: 'succeeded', jobId: 'cancelled-job', data: { jobId: 'cancelled-job', state: 'cancelled' } })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/gallery/recent') {
      sendJson(response, {
        status: 'succeeded',
        data: { items: [
          { jobId: 'job-1', assetId: 'gif-1', mediaType: 'image/gif', createdAt: '2026-11-29T18:00:00Z', width: 1, height: 1 },
          { jobId: 'job-2', assetId: 'video-1', mediaType: 'video/mp4', createdAt: '2026-11-29T17:00:00Z', width: 320, height: 240 },
        ] },
      })
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/job-1/assets/poll-gif') {
      response.writeHead(200, { 'content-type': 'image/gif', 'content-length': String(animatedGifBytes.byteLength) })
      response.end(Buffer.from(animatedGifBytes))
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/job-1/assets/gif-1') {
      response.writeHead(200, { 'content-type': 'image/gif', 'content-length': String(animatedGifBytes.byteLength) })
      response.end(Buffer.from(animatedGifBytes))
      return
    }
    if (request.method === 'GET' && url.pathname === '/api/v1/jobs/job-2/assets/video-1') {
      response.writeHead(200, { 'content-type': 'video/mp4', 'content-length': String(videoBytes.byteLength) })
      response.end(Buffer.from(videoBytes))
      return
    }
    sendJson(response, { error: { code: 'invalid_request', message: 'mock route not found' } }, 404)
  })
  return { server, requests, promptStarted, promptClosed }
}

test('imports the Host entry, registers tools, executes against mock Core, and disposes them', async (t) => {
  assert.equal(name, 'dsh-creative-studio-host-bridge')
  assert.ok(Config.shape.maxAssetBytes.descriptionText.includes('图片'))
  assert.deepEqual(Object.keys(Config.shape).sort(), ['apiOrigin', 'maxAssetBytes', 'maxRequestBytes', 'maxResponseBytes', 'timeoutMs'])

  const mock = coreServer()
  const port = await listen(mock.server)
  t.after(async () => closeServer(mock.server))
  const attachments = makeAttachments()
  const mounted = mountPlugin({ origin: 'http://127.0.0.1:' + port, attachments: attachments.service })
  t.after(() => mounted.dispose())

  const expectedNames = [
    'studio_preview_image_gen_profile', 'studio_status', 'studio_generate_image', 'studio_edit_image', 'studio_prompt',
    'studio_comfyui', 'studio_video', 'studio_gallery_recent', 'studio_job_status',
  ]
  assert.deepEqual([...mounted.definitions.keys()].sort(), expectedNames.sort())
  for (const definition of mounted.definitions.values()) {
    assert.deepEqual(definition.output.schema.required, ['ok', 'status', 'requestId', 'jobId', 'data', 'error'])
    assert.equal(typeof definition.execute, 'function')
  }
  assert.deepEqual(mounted.definitions.get('studio_generate_image').parameters.required, ['profileId', 'prompt', 'size'])
  assert.deepEqual(mounted.definitions.get('studio_edit_image').parameters.required, ['profileId', 'prompt', 'images'])
  assert.deepEqual(mounted.definitions.get('studio_prompt').parameters.required, ['operation'])
  assert.deepEqual(mounted.definitions.get('studio_comfyui').parameters.required, ['operation'])
  assert.deepEqual(mounted.definitions.get('studio_comfyui').parameters.properties.operation.enum, ['status', 'action', 'generate', 'history', 'import'])
  assert.deepEqual(mounted.definitions.get('studio_video').parameters.required, ['operation'])
  assert.deepEqual(mounted.definitions.get('studio_job_status').parameters.required, ['jobId'])
  assert.equal(mounted.definitions.get('studio_gallery_recent').parameters.properties.limit.maximum, 20)
  assert.deepEqual(mounted.definitions.get('studio_comfyui').parameters.properties.generation.required, ['prompt'])
  assert.deepEqual(mounted.definitions.get('studio_video').parameters.properties.project.required, ['name'])

  const execute = (toolName, args = {}, signal = new AbortController().signal) => mounted.definitions.get(toolName).execute(args, { signal })
  const missing = await execute('studio_preview_image_gen_profile', { confirm: true })
  assert.equal(missing.status, 'service_unavailable')
  const configured = mountPlugin({ origin: 'http://127.0.0.1:' + port, paired: false, imageGenRows: [{
    entry: { name: 'dsh-image-gen' },
    override: { openaiCompatBaseURL: 'https://relay.example/v1', openaiCompatModel: 'gpt-image-2' },
  }] })
  t.after(() => configured.dispose())
  const profilePreview = await configured.definitions.get('studio_preview_image_gen_profile').execute({ confirm: true }, { signal: new AbortController().signal })
  assert.equal(profilePreview.data.profileId, 'image-gen-openai-compat')
  assert.equal(profilePreview.data.sourceCredentialConfigured, false)
  assert.equal(profilePreview.data.imported, false)
  assert.equal(mock.requests.length, 0)
  const status = await execute('studio_status')
  assert.equal(status.ok, true)
  assert.equal(status.data.health.ready, true)
  assert.equal(status.data.capabilities.image, true)

  const generated = await execute('studio_generate_image', { profileId: 'mock-profile', prompt: 'test image', size: '1x1' })
  assert.equal(generated.ok, true)
  assert.equal(generated.status, 'queued')
  assert.equal(generated.jobId, 'job-1')

  const edited = await execute('studio_edit_image', { profileId: 'mock-profile', prompt: 'edit', images: [attachments.imageRef] })
  assert.equal(edited.ok, true)
  assert.equal(edited.jobId, 'edit-job')
  assert.equal(attachments.service.readImage instanceof Function, true)

  const prompt = await execute('studio_prompt', { operation: 'parse', text: 'ordinary prompt' })
  assert.equal(prompt.ok, true)
  assert.deepEqual(prompt.data.tags, ['mock'])

  const comfy = await execute('studio_comfyui', { operation: 'status' })
  assert.equal(comfy.ok, true)
  assert.equal(comfy.data.running, false)
  const comfyGeneration = await execute('studio_comfyui', { operation: 'generate', generation: { prompt: 'mock comfy', workflow: 'small', ignored: 'not forwarded' } })
  assert.equal(comfyGeneration.ok, true)
  assert.equal(comfyGeneration.status, 'queued')

  const video = await execute('studio_video', { operation: 'list' })
  assert.equal(video.ok, true)
  assert.deepEqual(video.data.projects, [])
  const createdProject = await execute('studio_video', { operation: 'create', project: { name: 'mock project', ignored: 'not forwarded' } })
  assert.equal(createdProject.ok, true)
  assert.equal(createdProject.data.id, 'project-1')

  const job = await execute('studio_job_status', { jobId: 'job-1' })
  assert.equal(job.ok, true)
  assert.equal(job.status, 'succeeded')
  assert.equal(job.jobId, 'job-1')
  assert.equal(Buffer.from(animatedGifBytes).toString('hex').match(/21f904/g)?.length, 2)
  assert.deepEqual(job.data.previewAttachments.map((item) => item.type), ['file', 'image'])
  assert.equal(job.data.previewAttachments[0].attachment.name, 'creative-studio-poll-gif.gif')
  assert.deepEqual(attachments.savedFiles[0].bytes, animatedGifBytes)
  assert.equal(attachments.savedFiles[0].name, 'creative-studio-poll-gif.gif')
  const polledGifParts = mounted.definitions.get('studio_job_status').output.render({}, job)
  assert.deepEqual(polledGifParts.map((part) => part.type), ['text', 'file', 'image'])
  assert.deepEqual(polledGifParts[1].attachment, job.data.previewAttachments[0].attachment)
  assert.equal(JSON.stringify(job).includes(Buffer.from(animatedGifBytes).toString('base64')), false)

  const cancelledJob = await execute('studio_job_status', { jobId: 'cancelled-job' })
  assert.equal(cancelledJob.ok, false)
  assert.equal(cancelledJob.status, 'cancelled')
  assert.equal(cancelledJob.error.code, 'cancelled')

  const gallery = await execute('studio_gallery_recent', { limit: 2 })
  assert.equal(gallery.ok, true)
  assert.equal(mock.requests.some((request) => request.path === '/api/v1/gallery/recent' && request.query === '?limit=2'), true)
  assert.deepEqual(gallery.data.items, [
    { jobId: 'job-1', assetId: 'gif-1', mediaType: 'image/gif', createdAt: '2026-11-29T18:00:00Z', width: 1, height: 1 },
    { jobId: 'job-2', assetId: 'video-1', mediaType: 'video/mp4', createdAt: '2026-11-29T17:00:00Z', width: 320, height: 240 },
  ])
  assert.deepEqual(gallery.data.previewAttachments.map((item) => item.type), ['file', 'image', 'file'])
  assert.equal(gallery.data.previewAttachments[0].attachment.attachmentId, 'test-file-2')
  assert.equal(gallery.data.previewAttachments[0].attachment.name, 'creative-studio-gif-1.gif')
  assert.equal(gallery.data.previewAttachments[1].attachment.attachmentId, 'test-image-2')
  assert.equal(gallery.data.previewAttachments[2].attachment.attachmentId, 'test-file-3')
  assert.deepEqual(attachments.savedImages, [
    { mediaType: 'image/gif', bytes: animatedGifBytes.byteLength, name: 'creative-studio-poll-gif-preview' },
    { mediaType: 'image/gif', bytes: animatedGifBytes.byteLength, name: 'creative-studio-gif-1-preview' },
  ])
  assert.deepEqual(attachments.savedFiles.slice(0, 3), [
    { bytes: animatedGifBytes, name: 'creative-studio-poll-gif.gif' },
    { bytes: animatedGifBytes, name: 'creative-studio-gif-1.gif' },
    { bytes: videoBytes, name: 'creative-studio-video-1.mp4' },
  ])
  const exportedVideo = await execute('studio_job_status', { jobId: 'video-job' })
  assert.equal(exportedVideo.ok, true)
  assert.equal(exportedVideo.data.previewAttachments[0].type, 'file')
  assert.equal(exportedVideo.data.previewAttachments[0].attachment.attachmentId, 'test-file-4')
  assert.equal(attachments.savedFiles[3].name, 'creative-studio-video-export.mp4')
  assert.equal(mounted.definitions.get('studio_job_status').output.render({}, exportedVideo).some((part) => part.type === 'file'), true)

  const rendered = mounted.definitions.get('studio_gallery_recent').output.render({}, gallery)
  assert.deepEqual(rendered.map((part) => part.type), ['text', 'file', 'image', 'file'])
  assert.deepEqual(rendered[1].attachment, gallery.data.previewAttachments[0].attachment)
  assert.equal(rendered[0].text.includes(Buffer.from(animatedGifBytes).toString('base64')), false)
  const fileSaveFailure = mountPlugin({
    origin: 'http://127.0.0.1:' + port,
    attachments: { ...attachments.service, async saveFile() { throw new Error('mock file storage failure') } },
  })
  t.after(() => fileSaveFailure.dispose())
  const failedGallery = await fileSaveFailure.definitions.get('studio_gallery_recent').execute({ limit: 1 }, { signal: new AbortController().signal })
  assert.match(failedGallery.data.previewWarnings[0].message, /无法保存 GIF 动画原件；文件未附加。/)
  const failedText = fileSaveFailure.definitions.get('studio_gallery_recent').output.render({}, failedGallery)[0].text
  assert.match(failedText, /无法保存 GIF 动画原件；文件未附加。/)
  assert.equal(failedText.includes('mock file storage failure'), false)
  const serialized = JSON.stringify(gallery)
  assert.equal(serialized.includes(TEST_TOKEN), false)
  assert.equal(serialized.includes('data:image'), false)
  assert.equal(serialized.includes('D:\\AI\\'), false)
  assert.equal(serialized.includes(Buffer.from(animatedGifBytes).toString('base64')), false)

  const beforeUnpaired = mock.requests.length
  const unpaired = mountPlugin({ origin: 'http://127.0.0.1:' + port, paired: false, attachments: attachments.service })
  const missingPairing = await unpaired.definitions.get('studio_generate_image').execute({ profileId: 'mock-profile', prompt: 'test image', size: '1x1' }, { signal: new AbortController().signal })
  assert.equal(missingPairing.status, 'credential_unconfigured')
  assert.equal(mock.requests.length, beforeUnpaired)
  await unpaired.dispose()

  const controller = new AbortController()
  const pending = execute('studio_prompt', { operation: 'parse', text: 'cancel-request' }, controller.signal)
  await mock.promptStarted
  controller.abort()
  const cancelled = await pending
  await mock.promptClosed
  assert.equal(cancelled.status, 'cancelled')
  assert.equal(cancelled.error.code, 'cancelled')
})

test('reports Core offline without leaking the test pairing value', async (t) => {
  const unused = createServer()
  const port = await listen(unused)
  await closeServer(unused)
  const mounted = mountPlugin({ origin: 'http://127.0.0.1:' + port })
  t.after(() => mounted.dispose())
  const result = await mounted.definitions.get('studio_status').execute({}, { signal: new AbortController().signal })
  assert.equal(result.ok, false)
  assert.equal(result.status, 'service_unavailable')
  assert.equal(JSON.stringify(result).includes(TEST_TOKEN), false)
})
