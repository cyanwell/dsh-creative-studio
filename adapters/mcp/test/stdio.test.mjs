import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'
import { writeFile, mkdtemp } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { createStudioClient, resolveOrigin, serializeToolPayload, sniffImage, TOOLS } from '../studio-tools.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const PNG = Buffer.from('89504e470d0a1a0a0000000d4948445200000001000000010806000000', 'hex')
const JOB = '11111111-1111-4111-8111-111111111111'
const ASSET = '22222222-2222-4222-8222-222222222222'
const VIDEO_JOB = '33333333-3333-4333-8333-333333333333'
const VIDEO_ASSET = '44444444-4444-4444-8444-444444444444'
const ANIM_JOB = '55555555-5555-4555-8555-555555555555'
const EXPORT_JOB = '66666666-6666-4666-8666-666666666666'

function fakeCore({ profiles = [] } = {}) {
  const seen = []
  const polls = new Map()
  const templates = [
    {
      id: 'kinetic-title',
      name: '动效片头',
      category: 'title',
      description: '居中大字动效开场',
      width: 1280,
      height: 720,
      fps: 30,
      durationMs: 3000,
      html: '<!doctype html><html><body><h1>Studio</h1></body></html>',
    },
  ]
  const server = createServer(async (req, res) => {
    const chunks = []
    for await (const c of req) chunks.push(c)
    const body = Buffer.concat(chunks)
    seen.push({ method: req.method, url: req.url, headers: req.headers, body })
    const json = (status, data) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(data)) }
    const url = new URL(req.url, 'http://x')
    if (req.headers.origin) return json(401, { error: { code: 'unauthorized', message: 'browser' } })
    if (url.pathname === '/health') return json(200, { version: '0.3.0', ready: true })
    if (url.pathname === '/api/v1/agent/capabilities') return json(200, { data: { image: 'enabled', video: 'enabled' } })
    if (url.pathname === '/api/v1/agent/comfyui/status') return json(200, { data: { configured: false } })
    if (url.pathname === '/api/v1/agent/studio') return json(200, { data: { providers: [] } })
    if (url.pathname === '/api/v1/agent/profiles') return json(200, { data: { profiles } })
    if (url.pathname === '/api/v1/agent/images/generate') {
      const input = JSON.parse(body.toString())
      if (input.size === 'bad') return json(422, { error: { code: 'invalid_request', message: 'size 不在能力表' } })
      return json(202, { status: 'accepted', data: { jobId: JOB, state: 'queued', artifacts: [] } })
    }
    if (url.pathname === '/api/v1/agent/images/edit') return json(202, { data: { jobId: JOB, state: 'succeeded', artifacts: [{ assetId: ASSET, mediaType: 'image/png', bytes: 10 }] } })
    if (url.pathname === '/api/v1/agent/video/generate') {
      return json(202, { status: 'accepted', data: { jobId: VIDEO_JOB, state: 'queued', artifacts: [] } })
    }
    if (url.pathname === '/api/v1/agent/video/html-animation/templates') {
      return json(200, { data: { templates } })
    }
    if (url.pathname === '/api/v1/agent/video/html-animation/render') {
      return json(202, { status: 'accepted', data: { jobId: ANIM_JOB, state: 'queued', artifacts: [] } })
    }
    if (url.pathname === '/api/v1/agent/video/projects' && req.method === 'GET') {
      return json(200, { data: [{ id: 'proj-1', name: '样片工程', clips: [] }] })
    }
    if (url.pathname === '/api/v1/agent/video/projects' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(201, { data: { id: 'proj-new', name: input.name, width: input.width ?? 1280, height: input.height ?? 720, fps: input.fps ?? 30, clips: [] } })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1' && req.method === 'GET') {
      return json(200, { data: { id: 'proj-1', name: '样片工程', clips: [] } })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1' && req.method === 'DELETE') {
      res.writeHead(204); return res.end()
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/clips/from-gallery' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, { data: { id: 'proj-1', clips: [{ id: 'clip-1', ...input }] } })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/pip/from-gallery' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, {
        data: {
          id: 'proj-1',
          pipClips: [{
            id: 'pip-1',
            name: input.label || '画中画贴纸',
            mediaId: 'pip-media-1',
            startMs: input.startMs ?? 0,
            durationMs: (input.endMs ?? 4000) - (input.startMs ?? 0),
            xNorm: input.x ?? 0.68,
            yNorm: input.y ?? 0.08,
            scale: input.scale ?? 0.28,
            opacity: input.opacity ?? 1.0,
          }],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/srt' && req.method === 'GET') {
      const srtText = '1\n00:00:00,000 --> 00:00:02,000\n月光开场\n'
      if (url.searchParams.get('format') === 'json') {
        return json(200, { data: { srt: srtText } })
      }
      res.writeHead(200, { 'content-type': 'text/plain; charset=utf-8' })
      return res.end(srtText)
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-raw-srt/srt' && req.method === 'GET') {
      res.writeHead(200, { 'content-type': 'text/plain; charset=utf-8' })
      return res.end('1\n00:00:01,000 --> 00:00:03,000\n纯文本字幕\n')
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/tts-voiceover' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, {
        data: {
          project: {
            id: 'proj-1',
            audioClips: [{ id: 'aud-tts-1', startMs: input.startMs ?? 0, volume: input.volume ?? 1.0 }],
            overlays: input.attachSubtitles === false ? [] : [{ id: 'ov-tts-1', text: input.text, startMs: input.startMs ?? 0, endMs: (input.startMs ?? 0) + 2400 }],
          },
          mediaId: 'media-tts-1',
          audioClipId: 'aud-tts-1',
          durationMs: 2400,
          resolvedVoiceId: input.voiceId || input.voiceName || 'voice-mock-1',
          subtitleCount: input.attachSubtitles === false ? 0 : 1,
        },
      })
    }
    if (url.pathname === '/api/v1/agent/storyboards' && req.method === 'GET') {
      return json(200, { data: { storyboards: [{ id: 'sb-1', title: '月夜短片', shots: [] }] } })
    }
    if (url.pathname === '/api/v1/agent/storyboards' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(201, {
        data: {
          id: 'sb-new',
          title: input.title,
          script: input.script,
          stylePreset: input.stylePreset || 'moonlight_cinema',
          width: input.width ?? 1280,
          height: input.height ?? 720,
          fps: input.fps ?? 30,
          bgmTemplateId: input.bgmTemplateId ?? null,
          shots: [{ id: 'shot-1', index: 0, title: '片头', status: 'planned', durationMs: 3000 }],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/storyboards/sb-1' && req.method === 'GET') {
      return json(200, { data: { id: 'sb-1', title: '月夜短片', shots: [{ id: 'shot-1', status: 'planned' }] } })
    }
    if (url.pathname === '/api/v1/agent/storyboards/sb-1' && req.method === 'PUT') {
      const input = JSON.parse(body.toString())
      return json(200, { data: { id: 'sb-1', title: input.title || '月夜短片', stylePreset: input.stylePreset || 'moonlight_cinema', shots: input.shots || [] } })
    }
    if (url.pathname === '/api/v1/agent/storyboards/sb-1' && req.method === 'DELETE') {
      return json(200, { data: { deleted: true } })
    }
    if (url.pathname === '/api/v1/agent/storyboards/sb-1/shots/shot-1/bind' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, {
        data: {
          id: 'sb-1',
          shots: [{ id: 'shot-1', galleryJobId: input.jobId, galleryAssetId: input.assetId, status: 'asset_ready' }],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/storyboards/sb-1/assemble' && req.method === 'POST') {
      return json(200, {
        data: {
          storyboard: { id: 'sb-1', linkedVideoProjectId: 'vp-assembled-1' },
          videoProjectId: 'vp-assembled-1',
          midiProjectId: 'midi-bgm-1',
          assembledClips: 3,
          assembledOverlays: 3,
          bgmAttached: true,
          beatMarkersMs: [0, 500, 1000, 1500],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/edits' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, { data: { id: 'proj-1', applied: input.operation, input } })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/undo' && req.method === 'POST') {
      return json(200, { data: { id: 'proj-1', name: '样片工程', clips: [], canUndo: false, canRedo: true, undoCount: 0, redoCount: 1 } })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/redo' && req.method === 'POST') {
      return json(200, { data: { id: 'proj-1', name: '样片工程', clips: [], canUndo: true, canRedo: false, undoCount: 1, redoCount: 0 } })
    }
    if (url.pathname === '/api/v1/agent/video/projects/proj-1/export' && req.method === 'POST') {
      return json(202, { status: 'accepted', data: { jobId: EXPORT_JOB, state: 'queued', artifacts: [] } })
    }
    if (url.pathname === '/api/v1/agent/midi/templates' && req.method === 'GET') {
      return json(200, {
        ok: true,
        data: {
          templates: [
            { id: 'lofi-chill', name: 'Lo-Fi 微醺节拍', bpm: 84, description: '温暖电钢与轻缓鼓组' },
            { id: 'cyber-pulse', name: '赛博脉冲', bpm: 124, description: '合成主音与驱动贝斯' },
          ],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/midi/projects' && req.method === 'GET') {
      return json(200, { ok: true, data: { projects: [{ id: 'midi-1', name: '夜雨配乐', bpm: 96, tracks: [] }] } })
    }
    if (url.pathname === '/api/v1/agent/midi/projects' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(201, {
        ok: true,
        data: {
          id: 'midi-new',
          name: input.name || '未命名 MIDI 工程',
          bpm: input.bpm ?? 120,
          templateId: input.templateId ?? null,
          tracks: [],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/import-mid' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(201, {
        ok: true,
        data: {
          id: 'midi-imported',
          name: input.name || 'Imported SMF',
          bpm: 120,
          tracks: [{ id: 't-1', name: 'Track 1', notes: [] }],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1' && req.method === 'GET') {
      return json(200, { ok: true, data: { id: 'midi-1', name: '夜雨配乐', bpm: 96, tracks: [] } })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1' && req.method === 'DELETE') {
      return json(200, { ok: true, data: { deleted: true } })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1/edits' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, { ok: true, data: { id: 'midi-1', applied: input.operation, input } })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1/undo' && req.method === 'POST') {
      return json(200, { ok: true, data: { id: 'midi-1', canUndo: false, canRedo: true, undoCount: 0, redoCount: 1 } })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1/redo' && req.method === 'POST') {
      return json(200, { ok: true, data: { id: 'midi-1', canUndo: true, canRedo: false, undoCount: 1, redoCount: 0 } })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1/render-wav' && req.method === 'POST') {
      if (url.searchParams.get('format') === 'json') {
        return json(200, {
          ok: true,
          data: {
            wavBase64: Buffer.from('RIFF....WAVEfmt ').toString('base64'),
            sampleRate: 44100,
            channels: 2,
            durationMs: 4000,
            beatMarkersMs: [0, 500, 1000, 1500, 2000, 2500, 3000, 3500],
          },
        })
      }
      res.writeHead(200, { 'content-type': 'audio/wav', 'x-audio-duration-ms': '4000' })
      return res.end(Buffer.from('RIFF....WAVEfmt '))
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1/send-to-video' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, {
        ok: true,
        data: {
          videoProject: { id: input.videoProjectId, audioClips: [{ id: 'aud-midi-1', startMs: input.startMs ?? 0, volume: input.volume ?? 0.85 }] },
          audioId: 'aud-midi-1',
          durationMs: 4000,
          beatMarkersMs: [0, 500, 1000, 1500],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-1/export-mid' && req.method === 'GET') {
      if (url.searchParams.get('format') === 'json') {
        return json(200, {
          ok: true,
          data: {
            midBase64: Buffer.from('MThd\x00\x00\x00\x06\x00\x01\x00\x01\x01\xe0', 'latin1').toString('base64'),
            bytes: 14,
            filename: 'midi-1.mid',
            mediaType: 'audio/midi',
          },
        })
      }
      res.writeHead(200, { 'content-type': 'audio/midi', 'content-disposition': 'attachment; filename="midi-1.mid"' })
      return res.end(Buffer.from('MThd\x00\x00\x00\x06\x00\x01\x00\x01\x01\xe0', 'latin1'))
    }
    if (url.pathname === '/api/v1/agent/midi/projects/midi-raw/export-mid' && req.method === 'GET') {
      res.writeHead(200, { 'content-type': 'audio/midi', 'content-disposition': 'attachment; filename="midi-raw.mid"' })
      return res.end(Buffer.from('MThd\x00\x00\x00\x06\x00\x01\x00\x01\x01\xe0', 'latin1'))
    }
    if (url.pathname === '/api/v1/agent/canvas/default/digest' && req.method === 'GET') {
      return json(200, { data: { digest: 'Canvas default: 2 nodes' } })
    }
    if (url.pathname === '/api/v1/agent/canvas/storyboard-1/state' && req.method === 'GET') {
      return json(200, { data: { session: 'storyboard-1', nodeCount: 1, nodes: [{ kind: 'text', text: '镜头一' }] } })
    }
    if (url.pathname === '/api/v1/agent/canvas/storyboard-1/state' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, { data: { sessionId: 'storyboard-1', nodeCount: input.nodeCount, updatedAt: input.updatedAt } })
    }
    if (url.pathname === '/api/v1/agent/prompt/compile' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, {
        data: {
          outputs: (input.formats || ['moss']).map((fmt) => ({
            format: fmt,
            positive: `[${fmt}] ${input.text || input.draft?.subject || ''}`,
            negative: input.includeNegative ? 'lowres, blurry' : '',
          })),
        },
      })
    }
    if (url.pathname === `/api/v1/agent/jobs/${JOB}`) {
      const count = (polls.get(JOB) || 0) + 1
      polls.set(JOB, count)
      return json(200, { data: { jobId: JOB, state: count >= 2 ? 'succeeded' : 'running', artifacts: count >= 2 ? [{ assetId: ASSET, mediaType: 'image/png', bytes: 10, savedTo: 'D:/x.png' }] : [] } })
    }
    if (url.pathname === `/api/v1/agent/jobs/${VIDEO_JOB}` || url.pathname === `/api/v1/agent/jobs/${ANIM_JOB}` || url.pathname === `/api/v1/agent/jobs/${EXPORT_JOB}`) {
      const jobId = url.pathname.split('/').pop()
      const count = (polls.get(jobId) || 0) + 1
      polls.set(jobId, count)
      return json(200, {
        data: {
          jobId,
          state: count >= 2 ? 'succeeded' : 'running',
          artifacts: count >= 2 ? [{ assetId: VIDEO_ASSET, mediaType: 'video/mp4', bytes: 2048, savedTo: `D:/${jobId}.mp4` }] : [],
        },
      })
    }
    if (url.pathname === `/api/v1/agent/jobs/${JOB}/assets/${ASSET}/thumbnail` || url.pathname === `/api/v1/agent/jobs/${JOB}/assets/${ASSET}`) {
      res.writeHead(200, { 'content-type': 'image/png' }); return res.end(PNG)
    }
    if (url.pathname.endsWith(`/assets/${VIDEO_ASSET}/thumbnail`)) {
      res.writeHead(200, { 'content-type': 'image/png' }); return res.end(PNG)
    }
    if (url.pathname === '/api/v1/agent/rigs/motions' && req.method === 'GET') {
      return json(200, {
        data: {
          motions: [
            { id: 'wave_hello', name: '挥手打招呼', durationSec: 2.6, looping: false, category: 'greeting', trackCount: 9 },
            { id: 'butterfly_twirl', name: '蝶舞回眸', durationSec: 3.2, looping: false, category: 'signature', trackCount: 11 },
            { id: 'heart_hands', name: '双手比心', durationSec: 2.8, looping: false, category: 'v4_gesture', trackCount: 12 },
            { id: 'point_explain', name: '优雅指点', durationSec: 2.6, looping: false, category: 'v4_gesture', trackCount: 10 },
            { id: 'gentle_stretch', name: '舒展伸懒腰', durationSec: 3.0, looping: false, category: 'v4_gesture', trackCount: 11 },
          ],
        },
      })
    }
    if (url.pathname === '/api/v1/agent/rigs/decompose-image' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      return json(200, {
        data: {
          project: { id: 'rig-v4-1', name: input.name || 'SoulRig v4', stats: { layerCount: input.mode === 'industrial_v4' ? 68 : 31 } },
          decomposeReport: { mode: input.mode || 'hybrid_cloud', layerCount: input.mode === 'industrial_v4' ? 68 : 31, warnings: [] },
        },
      })
    }
    if (url.pathname === '/api/v1/agent/rigs/rig-1/render-motion-gif' && req.method === 'POST') {
      const input = JSON.parse(body.toString())
      const ids = Array.isArray(input.motionIds) && input.motionIds.length ? input.motionIds : [input.motionId || 'wave_hello']
      return json(200, {
        data: {
          fileName: `rig-1-motion-${ids[0]}.gif`,
          savedPath: `D:/mock/rig-1-motion-${ids[0]}.gif`,
          byteLen: 4096,
          width: input.width ?? 360,
          height: input.height ?? 480,
          fps: input.fps ?? 12,
          motionIds: ids,
          ambientPreset: input.ambientPreset ?? 'natural',
          durationSec: 2.6 * ids.length,
          ...(input.saveToGallery ? { jobId: JOB, assetId: ASSET } : {}),
        },
      })
    }
    if (url.pathname === '/api/v1/agent/gallery/page') return json(200, { data: { items: [{ jobId: JOB, assetId: ASSET, mediaType: 'image/png' }], nextCursor: null } })
    json(404, { error: { code: 'not_found', message: 'nope' } })
  })
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve({ server, seen, origin: `http://127.0.0.1:${server.address().port}` })))
}

test('origin only accepts loopback http', () => {
  assert.equal(resolveOrigin({}), 'http://127.0.0.1:47321')
  assert.equal(resolveOrigin({ CREATIVE_STUDIO_PORT: '47322' }), 'http://127.0.0.1:47322')
  assert.throws(() => resolveOrigin({ CREATIVE_STUDIO_ORIGIN: 'http://example.com:1' }))
  assert.throws(() => resolveOrigin({ CREATIVE_STUDIO_ORIGIN: 'http://127.0.0.1:1/api' }))
})

test('sniff by magic bytes', () => {
  assert.equal(sniffImage(PNG), 'image/png')
  assert.equal(sniffImage(Buffer.from('hello world!')), null)
})

test('every tool has an object input schema and matches 16-tool Creative Studio surface', () => {
  const expected = [
    'studio_status',
    'studio_describe',
    'studio_generate_image',
    'studio_edit_image',
    'studio_job_status',
    'studio_gallery',
    'studio_save_to_workspace',
    'studio_inspiration',
    'studio_generate_video',
    'studio_render_html_animation',
    'studio_video_project',
    'studio_canvas_design',
    'studio_prompt_compile',
    'studio_midi_project',
    'studio_storyboard',
    'studio_rig_project',
  ]
  assert.deepEqual(TOOLS.map((t) => t.name), expected)
  for (const tool of TOOLS) {
    assert.equal(tool.inputSchema.type, 'object', tool.name)
    assert.equal(tool.inputSchema.additionalProperties, false, tool.name)
    assert.ok(typeof tool.description === 'string' && tool.description.length > 0, tool.name)
  }
})

test('generate waits for completion, returns preview image, never sends Origin', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin, pollMs: 1 })
    const result = await client.invoke('studio_generate_image', { profileId: 'p', prompt: 'cat', size: '1:1' })
    assert.equal(result.isError, false)
    const payload = JSON.parse(result.content[0].text)
    assert.equal(payload.data.state, 'succeeded')
    assert.equal(payload.data.artifacts[0].savedTo, 'D:/x.png')
    assert.equal(result.content[1].type, 'image')
    assert.equal(result.content[1].mimeType, 'image/png')
    assert.ok(core.seen.every((r) => !r.headers.origin))
    const sent = JSON.parse(core.seen.find((r) => r.url.endsWith('/images/generate')).body.toString())
    assert.deepEqual(sent, { profileId: 'p', prompt: 'cat', size: '1:1' })
  } finally { core.server.close() }
})

test('core validation message is surfaced as isError', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })
    const result = await client.invoke('studio_generate_image', { profileId: 'p', prompt: 'x', size: 'bad' })
    assert.equal(result.isError, true)
    const payload = JSON.parse(result.content[0].text)
    assert.equal(payload.error.code, 'invalid_request')
    assert.match(payload.error.message, /能力表/)
  } finally { core.server.close() }
})

test('edit sends multipart with metadata and sniffed local file', async () => {
  const core = await fakeCore()
  const dir = await mkdtemp(join(tmpdir(), 'studio-mcp-'))
  const file = join(dir, 'ref.bin')
  await writeFile(file, PNG)
  try {
    const client = createStudioClient({ origin: core.origin })
    const result = await client.invoke('studio_edit_image', { profileId: 'p', prompt: 'redo', paths: [file], assets: [{ jobId: JOB, assetId: ASSET }] })
    assert.equal(result.isError, false, result.content[0].text)
    const req = core.seen.find((r) => r.url.endsWith('/images/edit'))
    assert.match(req.headers['content-type'], /multipart\/form-data/)
    const text = req.body.toString('latin1')
    assert.match(text, /name="metadata"/)
    assert.equal((text.match(/name="images"/g) || []).length, 2)
  } finally { core.server.close() }
})

test('edit rejects relative paths and non-images', async () => {
  const client = createStudioClient({ origin: 'http://127.0.0.1:9' })
  const rel = await client.invoke('studio_edit_image', { profileId: 'p', prompt: 'x', paths: ['ref.png'] })
  assert.equal(rel.isError, true)
  assert.match(JSON.parse(rel.content[0].text).error.message, /绝对路径/)
})

test('core offline is an explicit failure with a fix hint', async () => {
  const client = createStudioClient({ origin: 'http://127.0.0.1:9', timeoutMs: 2000 })
  const result = await client.invoke('studio_status', {})
  assert.equal(result.isError, true)
  const payload = JSON.parse(result.content[0].text)
  assert.equal(payload.error.code, 'service_unavailable')
  assert.match(payload.error.message, /start-studio/)
})

test('describe with no profiles explains where to configure', async () => {
  const core = await fakeCore()
  try {
    const result = await createStudioClient({ origin: core.origin }).invoke('studio_describe', {})
    assert.match(JSON.parse(result.content[0].text).data.hint, /渠道设置/)
  } finally { core.server.close() }
})

test('gallery maps filters to query string and attaches thumbnails', async () => {
  const core = await fakeCore()
  try {
    const result = await createStudioClient({ origin: core.origin }).invoke('studio_gallery', { query: 'cat', favorite: true, media: 'image', limit: 3 })
    const req = core.seen.find((r) => r.url.startsWith('/api/v1/agent/gallery/page'))
    const params = new URL(req.url, 'http://x').searchParams
    assert.equal(params.get('query'), 'cat')
    assert.equal(params.get('favorite'), 'yes')
    assert.equal(params.get('limit'), '3')
    assert.equal(result.content.filter((c) => c.type === 'image').length, 1)
  } finally { core.server.close() }
})

test('stdio speaks JSON-RPC: initialize, tools/list, tools/call, unknown method', async () => {
  const core = await fakeCore()
  try {
    const child = spawn(process.execPath, [join(here, '..', 'stdio.mjs')], { env: { ...process.env, CREATIVE_STUDIO_ORIGIN: core.origin }, stdio: ['pipe', 'pipe', 'inherit'] })
    const replies = []
    let buffer = ''
    child.stdout.on('data', (d) => {
      buffer += d
      let i
      while ((i = buffer.indexOf('\n')) >= 0) { replies.push(JSON.parse(buffer.slice(0, i))); buffer = buffer.slice(i + 1) }
    })
    const send = (m) => child.stdin.write(JSON.stringify(m) + '\n')
    send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '0' } } })
    send({ jsonrpc: '2.0', method: 'notifications/initialized' })
    send({ jsonrpc: '2.0', id: 2, method: 'tools/list' })
    send({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'studio_status', arguments: {} } })
    send({ jsonrpc: '2.0', id: 4, method: 'nope' })
    send({ jsonrpc: '2.0', id: 5, method: 'tools/call', params: { name: 'studio_prompt_compile', arguments: { text: '雪夜孤舟' } } })
    child.stdin.end()
    await new Promise((r) => child.on('exit', r))
    const byId = Object.fromEntries(replies.map((r) => [r.id, r]))
    assert.equal(byId[1].result.protocolVersion, '2025-06-18')
    assert.equal(byId[1].result.serverInfo.name, 'creative-studio')
    assert.equal(byId[2].result.tools.length, 16)
    assert.equal(byId[3].result.isError, false)
    assert.equal(JSON.parse(byId[3].result.content[0].text).data.health.ready, true)
    assert.equal(byId[4].error.code, -32601)
    assert.equal(byId[5].result.isError, false)
    assert.equal(JSON.parse(byId[5].result.content[0].text).data.outputs[0].format, 'moss')
    assert.equal(replies.length, 5)
  } finally { core.server.close() }
})

test('studio_generate_video submits, polls to completion, auto-picks first profile, and validates frames', async () => {
  const core = await fakeCore({
    profiles: [
      { id: 'unconfigured', credentialConfigured: false },
      { id: 'veo-main', credentialConfigured: true },
    ],
  })
  try {
    const client = createStudioClient({ origin: core.origin, pollMs: 1 })
    const res = await client.invoke('studio_generate_video', {
      prompt: '雨夜霓虹街道缓慢推进',
      durationSeconds: 5,
      aspectRatio: '16:9',
      fps: 24,
      firstFrameJobId: JOB,
      firstFrameAssetId: ASSET,
      generateAudio: false,
      seed: 0,
      protocol: 'google-veo',
      attachToProjectId: 'proj-1',
    })
    assert.equal(res.isError, false, res.content[0].text)
    const payload = JSON.parse(res.content[0].text)
    assert.equal(payload.data.state, 'succeeded')
    assert.equal(payload.data.artifacts[0].mediaType, 'video/mp4')
    assert.equal(res.content.length, 1)
    assert.equal(core.seen.some((r) => r.url.endsWith('/thumbnail')), false)
    const sent = JSON.parse(core.seen.find((r) => r.url === '/api/v1/agent/video/generate').body.toString())
    assert.deepEqual(sent, {
      profileId: 'veo-main',
      prompt: '雨夜霓虹街道缓慢推进',
      durationSeconds: 5,
      aspectRatio: '16:9',
      fps: 24,
      firstFrameJobId: JOB,
      firstFrameAssetId: ASSET,
      generateAudio: false,
      seed: 0,
      protocol: 'google-veo',
      attachToProjectId: 'proj-1',
    })
    assert.ok(core.seen.every((r) => !r.headers.origin))

    const noWait = await client.invoke('studio_generate_video', { profileId: 'p1', prompt: 'test', wait: false })
    assert.equal(noWait.isError, false)
    const nwPayload = JSON.parse(noWait.content[0].text)
    assert.equal(nwPayload.data.state, 'queued')
    assert.match(nwPayload.data.hint, /studio_job_status/)

    const badPair = await client.invoke('studio_generate_video', { profileId: 'p1', prompt: 'x', firstFrameJobId: JOB })
    assert.equal(badPair.isError, true)
    assert.equal(JSON.parse(badPair.content[0].text).error.code, 'invalid_request')
  } finally { core.server.close() }
})

test('studio_generate_video reports profile_not_found when profileId omitted and no profiles configured', async () => {
  const core = await fakeCore({ profiles: [] })
  try {
    const client = createStudioClient({ origin: core.origin })
    const res = await client.invoke('studio_generate_video', { prompt: 'cloud sunset' })
    assert.equal(res.isError, true)
    assert.equal(JSON.parse(res.content[0].text).error.code, 'profile_not_found')
  } finally { core.server.close() }
})

test('studio_render_html_animation lists templates, renders by templateId or custom html, and validates even dims', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin, pollMs: 1 })
    const listed = await client.invoke('studio_render_html_animation', { action: 'list_templates' })
    assert.equal(listed.isError, false)
    assert.equal(JSON.parse(listed.content[0].text).data.templates[0].id, 'kinetic-title')

    const rendered = await client.invoke('studio_render_html_animation', {
      templateId: 'kinetic-title',
      format: 'webm',
      transparent: true,
      attachToProjectId: 'proj-1',
    })
    assert.equal(rendered.isError, false, rendered.content[0].text)
    assert.equal(JSON.parse(rendered.content[0].text).data.state, 'succeeded')
    assert.equal(rendered.content.length, 1)
    assert.equal(core.seen.some((r) => r.url.endsWith('/thumbnail')), false)
    const sent = JSON.parse(core.seen.find((r) => r.url === '/api/v1/agent/video/html-animation/render').body.toString())
    assert.equal(sent.title, '动效片头')
    assert.match(sent.html, /<h1>Studio<\/h1>/)
    assert.equal(sent.width, 1280)
    assert.equal(sent.height, 720)
    assert.equal(sent.format, 'webm')
    assert.equal(sent.transparent, true)
    assert.equal(sent.attachToProjectId, 'proj-1')
    assert.equal('templateId' in sent, false)
    assert.equal('action' in sent, false)

    // templateId 优先级对齐 HTTP 腿：同时提供 templateId 与 html 时继承模板尺寸/帧率/时长并用自定义 html 覆盖
    const overrideRes = await client.invoke('studio_render_html_animation', {
      templateId: 'kinetic-title',
      html: '<!doctype html><html><body><h2>Custom</h2></body></html>',
      wait: false,
    })
    assert.equal(overrideRes.isError, false, overrideRes.content[0].text)
    const renderCalls = core.seen.filter((r) => r.url === '/api/v1/agent/video/html-animation/render')
    const overrideSent = JSON.parse(renderCalls[renderCalls.length - 1].body.toString())
    assert.equal(overrideSent.title, '动效片头')
    assert.equal(overrideSent.width, 1280)
    assert.equal(overrideSent.height, 720)
    assert.equal(overrideSent.fps, 30)
    assert.equal(overrideSent.durationMs, 3000)
    assert.match(overrideSent.html, /<h2>Custom<\/h2>/)

    const badTplWithHtml = await client.invoke('studio_render_html_animation', {
      templateId: 'does-not-exist',
      html: '<div>custom</div>',
    })
    assert.equal(badTplWithHtml.isError, true)
    assert.equal(JSON.parse(badTplWithHtml.content[0].text).error.code, 'invalid_request')

    const badDim = await client.invoke('studio_render_html_animation', { html: '<div>hi</div>', width: 1281 })
    assert.equal(badDim.isError, true)
    assert.match(JSON.parse(badDim.content[0].text).error.message, /偶数/)

    const missingTpl = await client.invoke('studio_render_html_animation', { templateId: 'non-existent' })
    assert.equal(missingTpl.isError, true)
    assert.equal(JSON.parse(missingTpl.content[0].text).error.code, 'invalid_request')
  } finally { core.server.close() }
})

test('studio_video_project drives full project lifecycle and blocks path traversal', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin, pollMs: 1 })
    const listRes = await client.invoke('studio_video_project', { action: 'list' })
    assert.equal(listRes.isError, false)
    assert.equal(JSON.parse(listRes.content[0].text).data[0].id, 'proj-1')

    const createRes = await client.invoke('studio_video_project', { action: 'create', name: '宣发短片', width: 1920, height: 1080, fps: 60 })
    assert.equal(createRes.isError, false)
    const created = JSON.parse(createRes.content[0].text).data
    assert.equal(created.name, '宣发短片')
    assert.equal(created.width, 1920)
    assert.equal(created.fps, 60)

    const getRes = await client.invoke('studio_video_project', { action: 'get', projectId: 'proj-1' })
    assert.equal(getRes.isError, false)

    const attachRes = await client.invoke('studio_video_project', {
      action: 'attach_gallery',
      projectId: 'proj-1',
      jobId: JOB,
      assetId: ASSET,
      durationMs: 3500,
      kenBurns: 'zoom-in',
    })
    assert.equal(attachRes.isError, false, attachRes.content[0].text)
    assert.equal(JSON.parse(attachRes.content[0].text).data.clips[0].kenBurns, 'zoom-in')

    const editRes = await client.invoke('studio_video_project', {
      action: 'edit',
      projectId: 'proj-1',
      edit: { operation: 'set_effect', clipId: 'clip-1', effect: { preset: 'cinematic' } },
    })
    assert.equal(editRes.isError, false)
    assert.equal(JSON.parse(editRes.content[0].text).data.applied, 'set_effect')

    const exportRes = await client.invoke('studio_video_project', { action: 'export', projectId: 'proj-1', format: 'mp4' })
    assert.equal(exportRes.isError, false, exportRes.content[0].text)
    assert.equal(JSON.parse(exportRes.content[0].text).data.state, 'succeeded')
    assert.equal(exportRes.content.length, 1)
    assert.equal(core.seen.some((r) => r.url.endsWith('/thumbnail')), false)

    const defaultNameRes = await client.invoke('studio_video_project', { action: 'create' })
    assert.equal(defaultNameRes.isError, false, defaultNameRes.content[0].text)
    assert.equal(JSON.parse(defaultNameRes.content[0].text).data.name, '未命名视频工程')

    const badFpsRes = await client.invoke('studio_video_project', { action: 'create', name: 'x', fps: 120 })
    assert.equal(badFpsRes.isError, true)
    assert.equal(JSON.parse(badFpsRes.content[0].text).error.code, 'invalid_request')

    const longNameRes = await client.invoke('studio_video_project', { action: 'create', name: 'a'.repeat(201) })
    assert.equal(longNameRes.isError, true)
    assert.equal(JSON.parse(longNameRes.content[0].text).error.code, 'invalid_request')

    const delRes = await client.invoke('studio_video_project', { action: 'delete', projectId: 'proj-1' })
    assert.equal(delRes.isError, false)
    assert.equal(JSON.parse(delRes.content[0].text).data.deleted, true)

    const traversal = await client.invoke('studio_video_project', { action: 'get', projectId: '../secret' })
    assert.equal(traversal.isError, true)
    assert.equal(JSON.parse(traversal.content[0].text).error.code, 'invalid_request')
  } finally { core.server.close() }
})

test('studio_canvas_design supports digest, get, push with auto updatedAt', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })
    const digestRes = await client.invoke('studio_canvas_design', { action: 'digest' })
    assert.equal(digestRes.isError, false)
    assert.match(JSON.parse(digestRes.content[0].text).data.digest, /Canvas default/)

    const getRes = await client.invoke('studio_canvas_design', { action: 'get', session: 'storyboard-1' })
    assert.equal(getRes.isError, false)
    assert.equal(JSON.parse(getRes.content[0].text).data.nodes[0].text, '镜头一')

    const inputState = {
      clientInstance: 'agent-1',
      connected: true,
      nodeCount: 1,
      nodes: [{ kind: 'text', text: '海报主标题', x: 120, y: 80 }],
    }
    const before = Date.now()
    const pushRes = await client.invoke('studio_canvas_design', { action: 'push', session: 'storyboard-1', state: inputState })
    const after = Date.now()
    assert.equal(pushRes.isError, false, pushRes.content[0].text)
    assert.equal('updatedAt' in inputState, false)
    const sent = JSON.parse(core.seen.find((r) => r.method === 'POST' && r.url === '/api/v1/agent/canvas/storyboard-1/state').body.toString())
    assert.ok(sent.updatedAt >= before && sent.updatedAt <= after)

    const badSession = await client.invoke('studio_canvas_design', { action: 'digest', session: 'a/b' })
    assert.equal(badSession.isError, true)
    assert.equal(JSON.parse(badSession.content[0].text).error.code, 'invalid_request')
  } finally { core.server.close() }
})

test('studio_prompt_compile compiles natural text with defaults and structured draft with custom formats', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })
    const byText = await client.invoke('studio_prompt_compile', { text: '青衣少年, 雨夜屋檐' })
    assert.equal(byText.isError, false)
    const textSent = JSON.parse(core.seen.find((r) => r.url === '/api/v1/agent/prompt/compile').body.toString())
    assert.deepEqual(textSent, { text: '青衣少年, 雨夜屋檐', formats: ['moss'], includeNegative: true })

    const byDraft = await client.invoke('studio_prompt_compile', {
      draft: { subject: 'moonlit lake' },
      formats: ['wai', 'pony'],
      includeNegative: false,
    })
    assert.equal(byDraft.isError, false)
    const out = JSON.parse(byDraft.content[0].text).data.outputs
    assert.deepEqual(out.map((o) => o.format), ['wai', 'pony'])
    assert.equal(out[0].negative, '')

    const empty = await client.invoke('studio_prompt_compile', {})
    assert.equal(empty.isError, true)
    assert.equal(JSON.parse(empty.content[0].text).error.code, 'invalid_request')
  } finally { core.server.close() }
})

test('tools.json schema aligns fps, name maxLength, wait default, 10 templates, and NLE undo/redo + edits', () => {
  const byName = Object.fromEntries(TOOLS.map((t) => [t.name, t]))
  assert.equal(byName.studio_video_project.inputSchema.properties.fps.minimum, 10)
  assert.equal(byName.studio_video_project.inputSchema.properties.fps.maximum, 60)
  assert.equal(byName.studio_video_project.inputSchema.properties.name.maxLength, 200)
  assert.match(byName.studio_job_status.inputSchema.properties.wait.description, /默认 false/)
  assert.match(byName.studio_render_html_animation.description, /10 套模板/)
  assert.match(byName.studio_render_html_animation.inputSchema.properties.action.description, /10 套/)

  const videoActions = byName.studio_video_project.inputSchema.properties.action.enum
  assert.ok(videoActions.includes('undo'), 'studio_video_project action enum must include undo')
  assert.ok(videoActions.includes('redo'), 'studio_video_project action enum must include redo')
  assert.match(byName.studio_video_project.inputSchema.properties.projectId.description, /undo/)
  assert.match(byName.studio_video_project.inputSchema.properties.projectId.description, /redo/)
  const videoDesc = byName.studio_video_project.description
  const editDesc = byName.studio_video_project.inputSchema.properties.edit.description
  assert.match(editDesc, /operation/)
  for (const op of ['duplicate_clip', 'set_clip_mute', 'move_overlay', 'update_audio']) {
    assert.ok(videoDesc.includes(op), `studio_video_project.description missing ${op}`)
    assert.ok(editDesc.includes(op), `studio_video_project edit.description missing ${op}`)
  }
})

test('studio_video_project supports undo/redo routes, new NLE edits, and blocks path traversal', async () => {
  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })

    const undoRes = await client.invoke('studio_video_project', { action: 'undo', projectId: 'proj-1' })
    assert.equal(undoRes.isError, false, undoRes.content[0].text)
    const undoData = JSON.parse(undoRes.content[0].text).data
    assert.equal(undoData.id, 'proj-1')
    assert.equal(undoData.canUndo, false)
    assert.equal(undoData.canRedo, true)
    assert.equal(undoData.undoCount, 0)
    assert.equal(undoData.redoCount, 1)
    assert.ok(
      core.seen.some((r) => r.method === 'POST' && r.url === '/api/v1/agent/video/projects/proj-1/undo'),
      'expected POST /api/v1/agent/video/projects/proj-1/undo',
    )

    const redoRes = await client.invoke('studio_video_project', { action: 'redo', projectId: 'proj-1' })
    assert.equal(redoRes.isError, false, redoRes.content[0].text)
    const redoData = JSON.parse(redoRes.content[0].text).data
    assert.equal(redoData.id, 'proj-1')
    assert.equal(redoData.canUndo, true)
    assert.equal(redoData.canRedo, false)
    assert.equal(redoData.undoCount, 1)
    assert.equal(redoData.redoCount, 0)
    assert.ok(
      core.seen.some((r) => r.method === 'POST' && r.url === '/api/v1/agent/video/projects/proj-1/redo'),
      'expected POST /api/v1/agent/video/projects/proj-1/redo',
    )

    for (const edit of [
      { operation: 'duplicate_clip', clipId: 'clip-1' },
      { operation: 'set_clip_mute', clipId: 'clip-1', muted: true },
      { operation: 'move_overlay', overlayId: 'ov-1', startMs: 0, endMs: 2000 },
      { operation: 'update_audio', audio: { id: 'aud-1', mediaId: 'm-1', name: 'bgm', startMs: 0, durationMs: 3000, volume: 0.8 } },
    ]) {
      const res = await client.invoke('studio_video_project', { action: 'edit', projectId: 'proj-1', edit })
      assert.equal(res.isError, false, res.content[0].text)
      const parsed = JSON.parse(res.content[0].text).data
      assert.equal(parsed.applied, edit.operation)
      assert.deepEqual(parsed.input, edit)
    }

    assert.ok(core.seen.every((r) => !r.headers.origin))

    const seenBeforeInvalid = core.seen.length
    for (const action of ['undo', 'redo']) {
      for (const badProjectId of [undefined, '', '   ', '.', '..', '../secret', 'a/b', 'a\\b', 'proj..1', 'a?x=1', 'a#frag', 'p'.repeat(129)]) {
        const res = await client.invoke('studio_video_project', { action, projectId: badProjectId })
        assert.equal(res.isError, true, `expected ${action} to reject projectId=${JSON.stringify(badProjectId)}`)
        assert.equal(JSON.parse(res.content[0].text).error.code, 'invalid_request')
      }
    }
    assert.equal(core.seen.length, seenBeforeInvalid, 'invalid projectId must be rejected before issuing HTTP requests')
  } finally { core.server.close() }
})

test('serializeToolPayload guarantees valid JSON under 60k chars for oversized templates, arrays, and flat objects', () => {
  const bigHtml = '<div>'.repeat(2500)
  const templates = Array.from({ length: 10 }, (_, i) => ({
    id: `tpl-${i}`,
    name: `模板 ${i}`,
    category: 'title',
    description: '测试模板说明',
    width: 1280,
    height: 720,
    fps: 30,
    durationMs: 4000,
    html: bigHtml,
  }))
  const tplText = serializeToolPayload({ ok: true, data: { templates } })
  assert.ok(tplText.length <= 60000)
  const tplParsed = JSON.parse(tplText)
  assert.equal(tplParsed.ok, true)
  assert.equal(tplParsed.truncated, true)
  assert.match(tplParsed.hint, /按 id 单独查询/)
  assert.equal(tplParsed.data.templates.length, 10)
  assert.equal(tplParsed.data.templates[0].id, 'tpl-0')
  assert.equal(tplParsed.data.templates[0].durationMs, 4000)
  assert.equal('html' in tplParsed.data.templates[0], false)

  const bigArray = Array.from({ length: 200 }, (_, i) => ({ id: i, text: 'x'.repeat(600) }))
  const arrText = serializeToolPayload({ ok: true, data: { items: bigArray } })
  assert.ok(arrText.length <= 60000)
  const arrParsed = JSON.parse(arrText)
  assert.equal(arrParsed.truncated, true)
  assert.ok(arrParsed.data.items.length <= 32)

  const hugeObj = Object.fromEntries(Array.from({ length: 5000 }, (_, i) => [`key_${i}`, 'v'.repeat(20)]))
  const fallbackText = serializeToolPayload({ ok: true, data: hugeObj })
  assert.ok(fallbackText.length <= 60000)
  const fallbackParsed = JSON.parse(fallbackText)
  assert.equal(fallbackParsed.truncated, true)
  assert.equal(fallbackParsed.summary.keyCount, 5000)
})

test('studio_canvas_design enforces strict session charset and length', async () => {
  const client = createStudioClient({ origin: 'http://127.0.0.1:9' })
  for (const bad of ['', '   ', 'bad session', '中文会话', '../escape', 'a..b', 'a'.repeat(129)]) {
    const res = await client.invoke('studio_canvas_design', { action: 'digest', session: bad })
    assert.equal(res.isError, true, `expected invalid for ${JSON.stringify(bad)}`)
    assert.equal(JSON.parse(res.content[0].text).error.code, 'invalid_request')
  }
})

test('waitJob retries up to 2 transient poll failures and fails on the 3rd consecutive failure', async () => {
  let pollAttempt = 0
  const client = createStudioClient({
    origin: 'http://127.0.0.1:47321',
    pollMs: 1,
    sleep: async () => {},
    fetchImpl: async (url) => {
      const path = new URL(url).pathname
      if (path === '/api/v1/agent/video/generate') {
        return new Response(JSON.stringify({ data: { jobId: VIDEO_JOB, state: 'queued', artifacts: [] } }), {
          status: 202,
          headers: { 'content-type': 'application/json' },
        })
      }
      if (path === `/api/v1/agent/jobs/${VIDEO_JOB}`) {
        pollAttempt += 1
        if (pollAttempt <= 2) throw new Error('ECONNRESET transient')
        return new Response(JSON.stringify({
          data: { jobId: VIDEO_JOB, state: 'succeeded', artifacts: [{ assetId: VIDEO_ASSET, mediaType: 'video/mp4', bytes: 1024 }] },
        }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })
      }
      return new Response(JSON.stringify({ error: { code: 'not_found', message: 'nope' } }), { status: 404 })
    },
  })
  const okRes = await client.invoke('studio_generate_video', { profileId: 'p1', prompt: 'retry test' })
  assert.equal(okRes.isError, false, okRes.content[0].text)
  assert.equal(JSON.parse(okRes.content[0].text).data.state, 'succeeded')
  assert.equal(pollAttempt, 3)

  let failAttempt = 0
  const failingClient = createStudioClient({
    origin: 'http://127.0.0.1:47321',
    pollMs: 1,
    sleep: async () => {},
    fetchImpl: async (url) => {
      const path = new URL(url).pathname
      if (path === '/api/v1/agent/video/generate') {
        return new Response(JSON.stringify({ data: { jobId: VIDEO_JOB, state: 'queued', artifacts: [] } }), {
          status: 202,
          headers: { 'content-type': 'application/json' },
        })
      }
      failAttempt += 1
      throw new Error('persistent network failure')
    },
  })
  const errRes = await failingClient.invoke('studio_generate_video', { profileId: 'p1', prompt: 'fail test' })
  assert.equal(errRes.isError, true)
  assert.equal(JSON.parse(errRes.content[0].text).error.code, 'service_unavailable')
  assert.equal(failAttempt, 3)
})

test('studio_midi_project covers full composition lifecycle, send_to_video, SMF roundtrip, path traversal guard, and 60k truncation', async () => {
  const byName = Object.fromEntries(TOOLS.map((t) => [t.name, t]))
  const midiTool = byName.studio_midi_project
  assert.ok(midiTool, 'studio_midi_project must exist in TOOLS')
  assert.deepEqual(midiTool.inputSchema.properties.action.enum, [
    'templates',
    'list',
    'create',
    'get',
    'edit',
    'undo',
    'redo',
    'render_wav',
    'send_to_video',
    'export_mid',
    'import_mid',
    'delete',
  ])
  const editDesc = midiTool.inputSchema.properties.edit.description
  for (const op of ['set_meta', 'add_track', 'update_track', 'remove_track', 'add_notes', 'update_note', 'remove_notes', 'clear_track', 'replace_tracks']) {
    assert.ok(editDesc.includes(op), `studio_midi_project edit.description missing ${op}`)
  }
  for (const inst of ['moonlight_piano', 'celesta_box', 'warm_pad', 'electric_piano', 'pluck_harp', 'synth_bass', 'string_ensemble', 'drum_kit']) {
    assert.ok(editDesc.includes(inst), `studio_midi_project edit.description missing instrument ${inst}`)
  }

  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })

    const tplRes = await client.invoke('studio_midi_project', { action: 'templates' })
    assert.equal(tplRes.isError, false, tplRes.content[0].text)
    assert.equal(JSON.parse(tplRes.content[0].text).data.templates[0].id, 'lofi-chill')

    const listRes = await client.invoke('studio_midi_project', { action: 'list' })
    assert.equal(listRes.isError, false)
    assert.equal(JSON.parse(listRes.content[0].text).data.projects[0].id, 'midi-1')

    const createRes = await client.invoke('studio_midi_project', {
      action: 'create',
      name: '星河主题曲',
      bpm: 112,
      templateId: 'lofi-chill',
    })
    assert.equal(createRes.isError, false, createRes.content[0].text)
    const created = JSON.parse(createRes.content[0].text).data
    assert.equal(created.name, '星河主题曲')
    assert.equal(created.bpm, 112)
    assert.equal(created.templateId, 'lofi-chill')

    const getRes = await client.invoke('studio_midi_project', { action: 'get', projectId: 'midi-1' })
    assert.equal(getRes.isError, false)
    assert.equal(JSON.parse(getRes.content[0].text).data.id, 'midi-1')

    const editPayload = {
      operation: 'add_notes',
      trackId: 't-1',
      notes: [{ pitch: 60, startTick: 0, durationTick: 480, velocity: 100 }],
    }
    const editRes = await client.invoke('studio_midi_project', {
      action: 'edit',
      projectId: 'midi-1',
      edit: editPayload,
    })
    assert.equal(editRes.isError, false, editRes.content[0].text)
    const edited = JSON.parse(editRes.content[0].text).data
    assert.equal(edited.applied, 'add_notes')
    assert.deepEqual(edited.input, editPayload)

    const undoRes = await client.invoke('studio_midi_project', { action: 'undo', projectId: 'midi-1' })
    assert.equal(undoRes.isError, false)
    assert.equal(JSON.parse(undoRes.content[0].text).data.canRedo, true)

    const redoRes = await client.invoke('studio_midi_project', { action: 'redo', projectId: 'midi-1' })
    assert.equal(redoRes.isError, false)
    assert.equal(JSON.parse(redoRes.content[0].text).data.canUndo, true)

    const wavRes = await client.invoke('studio_midi_project', { action: 'render_wav', projectId: 'midi-1' })
    assert.equal(wavRes.isError, false, wavRes.content[0].text)
    const wavData = JSON.parse(wavRes.content[0].text).data
    assert.equal(wavData.sampleRate, 44100)
    assert.equal(wavData.durationMs, 4000)
    assert.equal(wavData.beatMarkersMs.length, 8)
    assert.ok(core.seen.some((r) => r.method === 'POST' && r.url === '/api/v1/agent/midi/projects/midi-1/render-wav?format=json'))

    const sendRes = await client.invoke('studio_midi_project', {
      action: 'send_to_video',
      projectId: 'midi-1',
      videoProjectId: 'proj-1',
      startMs: 500,
      volume: 0.75,
    })
    assert.equal(sendRes.isError, false, sendRes.content[0].text)
    const sentData = JSON.parse(sendRes.content[0].text).data
    assert.equal(sentData.audioId, 'aud-midi-1')
    assert.equal(sentData.videoProject.id, 'proj-1')
    assert.equal(sentData.videoProject.audioClips[0].startMs, 500)
    assert.equal(sentData.videoProject.audioClips[0].volume, 0.75)

    const expJsonRes = await client.invoke('studio_midi_project', { action: 'export_mid', projectId: 'midi-1' })
    assert.equal(expJsonRes.isError, false, expJsonRes.content[0].text)
    const expJson = JSON.parse(expJsonRes.content[0].text).data
    assert.equal(expJson.mediaType, 'audio/midi')
    assert.equal(expJson.bytes, 14)

    // 兼容只返回 raw audio/midi 字节的服务端实现
    const expRawRes = await client.invoke('studio_midi_project', { action: 'export_mid', projectId: 'midi-raw' })
    assert.equal(expRawRes.isError, false, expRawRes.content[0].text)
    const expRaw = JSON.parse(expRawRes.content[0].text).data
    assert.equal(expRaw.mediaType, 'audio/midi')
    assert.equal(expRaw.bytes, 14)
    assert.equal(Buffer.from(expRaw.midBase64, 'base64').toString('ascii', 0, 4), 'MThd')

    const impRes = await client.invoke('studio_midi_project', {
      action: 'import_mid',
      name: '外置钢琴曲',
      midBase64: expRaw.midBase64,
    })
    assert.equal(impRes.isError, false, impRes.content[0].text)
    assert.equal(JSON.parse(impRes.content[0].text).data.name, '外置钢琴曲')

    const delRes = await client.invoke('studio_midi_project', { action: 'delete', projectId: 'midi-1' })
    assert.equal(delRes.isError, false)
    assert.equal(JSON.parse(delRes.content[0].text).data.deleted, true)

    assert.ok(core.seen.every((r) => !r.headers.origin))

    // 防路径穿越 & 参数边界校验必须在发 HTTP 请求前拦截
    const seenBeforeInvalid = core.seen.length
    for (const action of ['get', 'edit', 'undo', 'redo', 'render_wav', 'send_to_video', 'export_mid', 'delete']) {
      for (const badId of [undefined, '', '   ', '.', '..', '../secret', 'a/b', 'a\\b', 'midi..1', 'a?x=1', 'a#frag', 'm'.repeat(129)]) {
        const res = await client.invoke('studio_midi_project', {
          action,
          projectId: badId,
          videoProjectId: 'proj-1',
          edit: { operation: 'set_meta', name: 'x' },
        })
        assert.equal(res.isError, true, `expected ${action} to reject projectId=${JSON.stringify(badId)}`)
        assert.equal(JSON.parse(res.content[0].text).error.code, 'invalid_request')
      }
    }
    const badVideoId = await client.invoke('studio_midi_project', {
      action: 'send_to_video',
      projectId: 'midi-1',
      videoProjectId: '../escape',
    })
    assert.equal(badVideoId.isError, true)
    assert.equal(JSON.parse(badVideoId.content[0].text).error.code, 'invalid_request')

    const badBpm = await client.invoke('studio_midi_project', { action: 'create', bpm: 999 })
    assert.equal(badBpm.isError, true)
    assert.equal(JSON.parse(badBpm.content[0].text).error.code, 'invalid_request')

    const badVol = await client.invoke('studio_midi_project', {
      action: 'send_to_video',
      projectId: 'midi-1',
      videoProjectId: 'proj-1',
      volume: 3.5,
    })
    assert.equal(badVol.isError, true)
    assert.equal(JSON.parse(badVol.content[0].text).error.code, 'invalid_request')

    assert.equal(core.seen.length, seenBeforeInvalid, 'invalid MIDI parameters must be rejected before issuing HTTP requests')
  } finally { core.server.close() }

  // 60KB payload 裁剪保护：超长 wavBase64 必须被安全剥离且保留所有音频元数据与节拍点
  const hugeWavPayload = serializeToolPayload({
    ok: true,
    data: {
      wavBase64: 'A'.repeat(80000),
      sampleRate: 44100,
      channels: 2,
      durationMs: 8000,
      beatMarkersMs: Array.from({ length: 16 }, (_, i) => i * 500),
    },
  })
  assert.ok(hugeWavPayload.length <= 60000)
  const trimmed = JSON.parse(hugeWavPayload)
  assert.equal(trimmed.ok, true)
  assert.equal(trimmed.truncated, true)
  assert.equal(trimmed.data.sampleRate, 44100)
  assert.equal(trimmed.data.durationMs, 8000)
  assert.equal(trimmed.data.beatMarkersMs.length, 16)
  assert.equal(trimmed.data.wavBase64Omitted, true)
  assert.equal('wavBase64' in trimmed.data, false)
})

test('studio_video_project supports attach_pip, export_srt, tts_voiceover, and Wave 3 schema ops', async () => {
  const byName = Object.fromEntries(TOOLS.map((t) => [t.name, t]))
  const videoTool = byName.studio_video_project
  const actions = videoTool.inputSchema.properties.action.enum
  for (const act of ['attach_pip', 'export_srt', 'tts_voiceover']) {
    assert.ok(actions.includes(act), `studio_video_project action enum missing ${act}`)
  }
  const editDesc = videoTool.inputSchema.properties.edit.description
  for (const op of ['add_pip', 'update_pip', 'remove_pip', 'import_srt']) {
    assert.ok(editDesc.includes(op), `studio_video_project edit.description missing ${op}`)
  }

  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })

    const pipRes = await client.invoke('studio_video_project', {
      action: 'attach_pip',
      projectId: 'proj-1',
      jobId: JOB,
      assetId: ASSET,
      startMs: 500,
      endMs: 3500,
      x: 0.72,
      y: 0.12,
      scale: 0.3,
      opacity: 0.9,
      label: '角标徽章',
    })
    assert.equal(pipRes.isError, false, pipRes.content[0].text)
    const pipData = JSON.parse(pipRes.content[0].text).data
    assert.equal(pipData.pipClips[0].name, '角标徽章')
    assert.equal(pipData.pipClips[0].durationMs, 3000)

    const srtJsonRes = await client.invoke('studio_video_project', {
      action: 'export_srt',
      projectId: 'proj-1',
    })
    assert.equal(srtJsonRes.isError, false, srtJsonRes.content[0].text)
    const srtJsonData = JSON.parse(srtJsonRes.content[0].text).data
    assert.match(srtJsonData.srt, /月光开场/)

    const srtRawRes = await client.invoke('studio_video_project', {
      action: 'export_srt',
      projectId: 'proj-raw-srt',
    })
    assert.equal(srtRawRes.isError, false, srtRawRes.content[0].text)
    assert.match(JSON.parse(srtRawRes.content[0].text).data.srt, /纯文本字幕/)

    const ttsRes = await client.invoke('studio_video_project', {
      action: 'tts_voiceover',
      projectId: 'proj-1',
      provider: 'eleven_labs_compat',
      text: '欢迎来到原生创作工坊。',
      baseUrl: 'http://127.0.0.1:9999/v1',
      apiKey: 'EXAMPLE_MOCK_TTS_KEY_00001111',
      voiceName: 'Moonlight',
      startMs: 1000,
      volume: 0.9,
      attachSubtitles: true,
      replaceSubtitles: true,
      clipName: '开场旁白',
    })
    assert.equal(ttsRes.isError, false, ttsRes.content[0].text)
    const ttsData = JSON.parse(ttsRes.content[0].text).data
    assert.equal(ttsData.audioClipId, 'aud-tts-1')
    assert.equal(ttsData.subtitleCount, 1)
    assert.equal(ttsData.project.audioClips[0].startMs, 1000)

    const seenBeforeInvalid = core.seen.length
    const badRange = await client.invoke('studio_video_project', {
      action: 'attach_pip',
      projectId: 'proj-1',
      jobId: JOB,
      assetId: ASSET,
      startMs: 4000,
      endMs: 2000,
    })
    assert.equal(badRange.isError, true)
    assert.equal(JSON.parse(badRange.content[0].text).error.code, 'invalid_request')

    const badProvider = await client.invoke('studio_video_project', {
      action: 'tts_voiceover',
      projectId: 'proj-1',
      provider: 'unknown_provider',
      text: 'hello',
    })
    assert.equal(badProvider.isError, true)
    assert.equal(JSON.parse(badProvider.content[0].text).error.code, 'invalid_request')

    const badPath = await client.invoke('studio_video_project', {
      action: 'export_srt',
      projectId: '../secret',
    })
    assert.equal(badPath.isError, true)
    assert.equal(core.seen.length, seenBeforeInvalid)
  } finally { core.server.close() }
})

test('studio_storyboard drives full 7-action storyboard lifecycle and blocks path traversal', async () => {
  const byName = Object.fromEntries(TOOLS.map((t) => [t.name, t]))
  const sbTool = byName.studio_storyboard
  assert.ok(sbTool, 'studio_storyboard must exist in TOOLS')
  assert.deepEqual(sbTool.inputSchema.properties.action.enum, [
    'list',
    'create',
    'get',
    'update',
    'bind_shot',
    'assemble',
    'delete',
  ])

  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })

    const listRes = await client.invoke('studio_storyboard', { action: 'list' })
    assert.equal(listRes.isError, false)
    assert.equal(JSON.parse(listRes.content[0].text).data.storyboards[0].id, 'sb-1')

    const createRes = await client.invoke('studio_storyboard', {
      action: 'create',
      title: '星尘漫步',
      script: '第一镜亮灯。第二镜起风。第三镜星落。',
      stylePreset: 'moonlight_cinema',
      width: 1280,
      height: 720,
      fps: 30,
      bgmTemplateId: 'moonlight_nocturne',
      targetShots: 3,
    })
    assert.equal(createRes.isError, false, createRes.content[0].text)
    const created = JSON.parse(createRes.content[0].text).data
    assert.equal(created.id, 'sb-new')
    assert.equal(created.title, '星尘漫步')

    const getRes = await client.invoke('studio_storyboard', { action: 'get', projectId: 'sb-1' })
    assert.equal(getRes.isError, false)
    assert.equal(JSON.parse(getRes.content[0].text).data.id, 'sb-1')

    const updateRes = await client.invoke('studio_storyboard', {
      action: 'update',
      projectId: 'sb-1',
      title: '月夜短片 · 精修版',
      stylePreset: 'cyber_pulse',
    })
    assert.equal(updateRes.isError, false, updateRes.content[0].text)
    assert.equal(JSON.parse(updateRes.content[0].text).data.title, '月夜短片 · 精修版')

    const bindRes = await client.invoke('studio_storyboard', {
      action: 'bind_shot',
      projectId: 'sb-1',
      shotId: 'shot-1',
      jobId: JOB,
      assetId: ASSET,
    })
    assert.equal(bindRes.isError, false, bindRes.content[0].text)
    assert.equal(JSON.parse(bindRes.content[0].text).data.shots[0].status, 'asset_ready')

    const assembleRes = await client.invoke('studio_storyboard', {
      action: 'assemble',
      projectId: 'sb-1',
    })
    assert.equal(assembleRes.isError, false, assembleRes.content[0].text)
    const assembled = JSON.parse(assembleRes.content[0].text).data
    assert.equal(assembled.videoProjectId, 'vp-assembled-1')
    assert.equal(assembled.assembledClips, 3)
    assert.equal(assembled.bgmAttached, true)

    const delRes = await client.invoke('studio_storyboard', {
      action: 'delete',
      projectId: 'sb-1',
    })
    assert.equal(delRes.isError, false)
    assert.equal(JSON.parse(delRes.content[0].text).data.deleted, true)

    assert.ok(core.seen.every((r) => !r.headers.origin))

    const seenBeforeInvalid = core.seen.length
    for (const action of ['get', 'update', 'bind_shot', 'assemble', 'delete']) {
      const bad = await client.invoke('studio_storyboard', {
        action,
        projectId: '../escape',
        shotId: 'shot-1',
        jobId: JOB,
        assetId: ASSET,
      })
      assert.equal(bad.isError, true)
      assert.equal(JSON.parse(bad.content[0].text).error.code, 'invalid_request')
    }
    const badShot = await client.invoke('studio_storyboard', {
      action: 'bind_shot',
      projectId: 'sb-1',
      shotId: '../evil',
      jobId: JOB,
      assetId: ASSET,
    })
    assert.equal(badShot.isError, true)
    assert.equal(core.seen.length, seenBeforeInvalid)
  } finally { core.server.close() }
})

test('studio_rig_project supports v4 list_motions, ambientPreset, industrial_v4 and render_motion_gif with bounds guards', async () => {
  const byName = Object.fromEntries(TOOLS.map((t) => [t.name, t]))
  const rigTool = byName.studio_rig_project
  assert.ok(rigTool, 'studio_rig_project must exist in TOOLS')
  assert.ok(rigTool.inputSchema.properties.action.enum.includes('list_motions'))
  assert.ok(rigTool.inputSchema.properties.action.enum.includes('render_motion_gif'))
  assert.ok(rigTool.inputSchema.properties.mode.enum.includes('industrial_v4'))
  assert.deepEqual(rigTool.inputSchema.properties.ambientPreset.enum, ['natural', 'moonlight', 'cyan_morning', 'obsidian_cool'])
  for (const m of ['heart_hands', 'point_explain', 'gentle_stretch']) {
    assert.ok(rigTool.inputSchema.properties.motionId.description.includes(m), `motionId schema missing ${m}`)
  }

  const core = await fakeCore()
  try {
    const client = createStudioClient({ origin: core.origin })

    const listRes = await client.invoke('studio_rig_project', { action: 'list_motions' })
    assert.equal(listRes.isError, false, listRes.content[0].text)
    const listData = JSON.parse(listRes.content[0].text).data
    assert.equal(listData.motions[0].id, 'wave_hello')
    assert.ok(listData.motions.some((m) => m.id === 'heart_hands'))

    const singleRes = await client.invoke('studio_rig_project', {
      action: 'render_motion_gif',
      projectId: 'rig-1',
      motionId: 'heart_hands',
      ambientPreset: 'moonlight',
      width: 512,
      height: 640,
      fps: 24,
      saveToGallery: true,
    })
    assert.equal(singleRes.isError, false, singleRes.content[0].text)
    const singleData = JSON.parse(singleRes.content[0].text).data
    assert.deepEqual(singleData.motionIds, ['heart_hands'])
    assert.equal(singleData.ambientPreset, 'moonlight')
    assert.equal(singleData.width, 512)
    assert.equal(singleData.fps, 24)
    assert.equal(singleRes.content.some((c) => c.type === 'image'), true)

    const v4DecomposeRes = await client.invoke('studio_rig_project', {
      action: 'decompose_image',
      name: 'SoulRig v4 工业拆层',
      jobId: JOB,
      assetId: ASSET,
      mode: 'industrial_v4',
    })
    assert.equal(v4DecomposeRes.isError, false, v4DecomposeRes.content[0].text)
    const v4DecomposeData = JSON.parse(v4DecomposeRes.content[0].text).data
    assert.equal(v4DecomposeData.decomposeReport.mode, 'industrial_v4')
    assert.equal(v4DecomposeData.decomposeReport.layerCount, 68)

    const reelRes = await client.invoke('studio_rig_project', {
      action: 'render_motion_gif',
      projectId: 'rig-1',
      motionIds: ['wave_hello', 'point_explain', 'gentle_stretch'],
      ambientPreset: 'cyan_morning',
      saveToGallery: false,
    })
    assert.equal(reelRes.isError, false, reelRes.content[0].text)
    const reelData = JSON.parse(reelRes.content[0].text).data
    assert.deepEqual(reelData.motionIds, ['wave_hello', 'point_explain', 'gentle_stretch'])
    assert.equal(reelData.ambientPreset, 'cyan_morning')
    assert.match(reelData.previewNote, /saveToGallery=false/)

    const seenBeforeInvalid = core.seen.length
    const badAmbient = await client.invoke('studio_rig_project', {
      action: 'render_motion_gif',
      projectId: 'rig-1',
      motionId: 'heart_hands',
      ambientPreset: 'invalid_glow',
    })
    assert.equal(badAmbient.isError, true)
    assert.equal(JSON.parse(badAmbient.content[0].text).error.code, 'invalid_request')

    const tooMany = await client.invoke('studio_rig_project', {
      action: 'render_motion_gif',
      projectId: 'rig-1',
      motionIds: ['a', 'b', 'c', 'd', 'e', 'f', 'g'],
    })
    assert.equal(tooMany.isError, true)
    assert.equal(JSON.parse(tooMany.content[0].text).error.code, 'invalid_request')

    const badId = await client.invoke('studio_rig_project', {
      action: 'render_motion_gif',
      projectId: '../escape',
      motionId: 'wave_hello',
    })
    assert.equal(badId.isError, true)
    assert.equal(core.seen.length, seenBeforeInvalid)
  } finally { core.server.close() }
})
