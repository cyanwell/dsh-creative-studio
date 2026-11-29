import z from '@deepseek-ai/schemastery'
import { createStudioBridge, DEFAULT_ORIGIN } from './bridge.js'

export const name = 'dsh-creative-studio-host-bridge'
export const inject = ['tools', 'credentials', 'attachments']

export const Config = z.object({
  apiOrigin: z.string().default(DEFAULT_ORIGIN),
  timeoutMs: z.number().int().min(1000).max(120000).default(45000),
  maxRequestBytes: z.number().int().min(1024).max(67108864).default(16777216),
  maxResponseBytes: z.number().int().min(1024).max(67108864).default(16777216),
})

const OUTPUT_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  properties: {
    ok: { type: 'boolean' },
    status: { type: 'string' },
    requestId: { type: 'string' },
    jobId: { type: 'string' },
    data: { type: 'object', additionalProperties: true },
    error: { type: 'object', additionalProperties: true },
  },
  required: ['ok', 'status', 'requestId', 'jobId', 'data', 'error'],
}

const STRING = { type: 'string' }
const IMAGE_REF = {
  type: 'object',
  additionalProperties: false,
  properties: {
    attachmentId: { type: 'string', description: 'DSH ImageAttachmentRef. Never pass a file path or encoded image.' },
    mediaType: { type: 'string', enum: ['image/png', 'image/jpeg', 'image/webp', 'image/gif'] },
    bytes: { type: 'integer' },
    width: { type: 'integer' },
    height: { type: 'integer' },
    name: { type: 'string' },
  },
  required: ['attachmentId', 'mediaType', 'bytes', 'width', 'height'],
}
const ANY_OBJECT = { type: 'object', additionalProperties: true }
const REQUEST_ID = { type: 'string', maxLength: 128, description: 'Optional UUID or stable caller id for retrying a job-creating request.' }

const TOOLS = [
  {
    name: 'studio_status',
    description: 'Read the dsh-creative-studio Core health and enabled capabilities. Does not start or stop Core.',
    parameters: { type: 'object', properties: {}, additionalProperties: false },
  },
  {
    name: 'studio_generate_image',
    description: 'Generate an image through Studio Core. This may incur provider cost; call only after an explicit user request. The DSH tool accepts profile ids, never provider keys.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: {
        profileId: { ...STRING, maxLength: 128 }, model: { ...STRING, maxLength: 256 }, prompt: { ...STRING, maxLength: 16000 }, size: { ...STRING, maxLength: 32 },
        quality: { ...STRING, maxLength: 64 }, output_format: { type: 'string', enum: ['png', 'jpeg', 'webp', 'gif'] },
        frame_count: { type: 'integer', minimum: 2, maximum: 16 }, frame_duration_ms: { type: 'integer', minimum: 20, maximum: 2000 }, requestId: REQUEST_ID,
        extraBody: { ...ANY_OBJECT, description: 'Provider-specific JSON object. Secrets, local paths, and inline image data are rejected.' },
      },
      required: ['profileId', 'prompt', 'size'],
    },
  },
  {
    name: 'studio_edit_image',
    description: 'Edit DSH image attachments through Studio Core. This may incur provider cost; call only after an explicit user request. Attachments are resolved by Host and sent as bounded multipart bytes.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: {
        profileId: { ...STRING, maxLength: 128 }, model: { ...STRING, maxLength: 256 }, prompt: { ...STRING, maxLength: 16000 }, size: { ...STRING, maxLength: 32 },
        quality: { ...STRING, maxLength: 64 }, output_format: { type: 'string', enum: ['png', 'jpeg', 'webp'] },
        images: { type: 'array', minItems: 1, maxItems: 8, items: IMAGE_REF }, requestId: REQUEST_ID,
      },
      required: ['profileId', 'prompt', 'images'],
    },
  },
  {
    name: 'studio_prompt',
    description: 'Use Studio Core prompt parsing, compilation, or expansion. Expansion may incur provider cost; call only after an explicit user request.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: {
        operation: { type: 'string', enum: ['parse', 'compile', 'expand'] }, text: { ...STRING, maxLength: 16000 }, draft: ANY_OBJECT,
        formats: { type: 'array', items: { type: 'string', enum: ['moss', 'wai', 'pony', 'animagine', 'krea'] } }, includeNegative: { type: 'boolean' }, showNsfw: { type: 'boolean' },
        profileId: { ...STRING, maxLength: 128 }, textModel: { ...STRING, maxLength: 256 }, prompt: { ...STRING, maxLength: 16000 }, nsfw: { type: 'boolean' }, requestId: REQUEST_ID,
      },
      required: ['operation'],
    },
  },
  {
    name: 'studio_comfyui',
    description: 'Read or operate Studio-owned ComfyUI, or queue generation. Does not invoke DSH model-statusbar and does not manage Core lifecycle.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: {
        operation: { type: 'string', enum: ['status', 'action', 'generate', 'history'] }, action: { type: 'string', enum: ['start', 'idle', 'stop'] },
        generation: ANY_OBJECT, promptId: { ...STRING, maxLength: 128 }, requestId: REQUEST_ID,
      },
      required: ['operation'],
    },
  },
  {
    name: 'studio_video',
    description: 'List, create, edit, or export a Studio video project using fixed typed project routes. Export queues a job and may be expensive; call only after an explicit user request.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: {
        operation: { type: 'string', enum: ['list', 'create', 'get', 'attach', 'edit', 'export'] }, projectId: { ...STRING, maxLength: 128 }, project: ANY_OBJECT, mediaId: { ...STRING, maxLength: 36, description: 'An existing Studio media UUID.' },
        edits: { type: 'array', minItems: 1, maxItems: 100, items: ANY_OBJECT }, format: { type: 'string', enum: ['webm', 'mp4'] }, requestId: REQUEST_ID,
      },
      required: ['operation'],
    },
  },
  {
    name: 'studio_job_status',
    description: 'Poll one Studio job and return its explicit queued/running/succeeded/failed/cancelled state and receipt.',
    parameters: { type: 'object', additionalProperties: false, properties: { jobId: { ...STRING, maxLength: 128 } }, required: ['jobId'] },
  },
]

function renderResult(_args, value) {
  let text
  try {
    text = JSON.stringify(value, null, 2)
  } catch {
    text = '{"ok":false,"status":"internal_error","data":{},"error":{"code":"internal_error"}}'
  }
  return [{ type: 'text', text: typeof text === 'string' ? text.slice(0, 24000) : '' }]
}

export function apply(ctx) {
  const bridge = createStudioBridge({
    origin: ctx.config.apiOrigin,
    timeoutMs: ctx.config.timeoutMs,
    maxRequestBytes: ctx.config.maxRequestBytes,
    maxResponseBytes: ctx.config.maxResponseBytes,
    credentials: ctx.credentials,
    attachments: ctx.attachments,
  })
  ctx.effect(() => {
    const disposers = []
    for (const definition of TOOLS) {
      disposers.push(ctx.tools.register({
        ...definition,
        timeoutMs: 120000,
        output: { schema: OUTPUT_SCHEMA, render: renderResult },
        execute: async (args, exec) => bridge.invoke(definition.name, args, exec.signal),
      }))
    }
    return () => {
      for (const dispose of disposers.reverse()) dispose()
    }
  }, 'dsh-creative-studio-host-bridge: tools')
}
