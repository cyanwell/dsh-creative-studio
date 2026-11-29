import z from '@deepseek-ai/schemastery'
import { createStudioBridge, DEFAULT_ORIGIN } from './bridge.js'

export const name = 'dsh-creative-studio-host-bridge'
export const inject = ['tools', 'credentials', 'attachments', 'configEditor']

export const Config = z.object({
  apiOrigin: z.string().default(DEFAULT_ORIGIN).description('Creative Studio Core 的 HTTP loopback 源地址，只允许 localhost、127.0.0.0/8 或 ::1。'),
  timeoutMs: z.number().int().min(1000).max(120000).default(45000).description('单次 Core 请求超时，单位为毫秒。'),
  maxRequestBytes: z.number().int().min(1024).max(67108864).default(16777216).description('发往 Core 的 JSON 或 multipart 请求最大字节数。'),
  maxResponseBytes: z.number().int().min(1024).max(67108864).default(16777216).description('Core 响应及媒体下载的最大字节数。'),
  maxAssetBytes: z.number().int().min(1024).max(67108864).default(16777216).description('一次工具调用下载并保存的作品媒体总字节上限；图片仍受 DSH 附件策略限制。'),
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
    name: 'studio_preview_image_gen_profile',
    description: 'Preview the non-secret OpenAI-compatible channel metadata configured in DSH Image Gen. Use only after an explicit user request. Returns the Studio Profiles payload and source credential configuration status. Does not write a profile.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: { confirm: { type: 'boolean', const: true } },
      required: ['confirm'],
    },
  },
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
        operation: { type: 'string', enum: ['status', 'action', 'generate', 'history', 'import'] }, action: { type: 'string', enum: ['start', 'idle', 'stop'] },
        generation: { type: 'object', additionalProperties: false, properties: { prompt: { ...STRING, maxLength: 16000 }, workflow: { ...STRING, maxLength: 128 } }, required: ['prompt'] },
        promptId: { ...STRING, maxLength: 128, description: 'Required for history or import.' }, requestId: REQUEST_ID,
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
        operation: { type: 'string', enum: ['list', 'create', 'get', 'attach', 'edit', 'export'] },
        projectId: { ...STRING, maxLength: 128, description: 'Required for get, attach, edit, or export.' },
        project: { type: 'object', additionalProperties: false, properties: { name: { ...STRING, maxLength: 256 } }, required: ['name'] },
        mediaId: { ...STRING, maxLength: 36, description: 'Required for attach; an existing Studio media UUID.' },
        edits: { type: 'array', minItems: 1, maxItems: 100, items: ANY_OBJECT, description: 'Required for edit; typed clip edits.' },
        format: { type: 'string', enum: ['webm', 'mp4'], description: 'Required for export.' }, requestId: REQUEST_ID,
      },
      required: ['operation'],
    },
  },
  {
    name: 'studio_gallery_recent',
    description: 'List recent Studio works and return saved DSH image/file attachment references for supported images, GIFs, and videos. Does not expose raw bytes or local paths.',
    parameters: {
      type: 'object', additionalProperties: false,
      properties: { limit: { type: 'integer', minimum: 1, maximum: 20, description: 'Maximum recent works to list; defaults to 8.' } },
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
  const content = [{ type: 'text', text: typeof text === 'string' ? text.slice(0, 24000) : '' }]
  const previews = value && value.data && Array.isArray(value.data.previewAttachments) ? value.data.previewAttachments : []
  for (const preview of previews) {
    if (!preview || !preview.attachment) continue
    if (preview.type === 'image') content.push({ type: 'image', attachment: preview.attachment })
    if (preview.type === 'file') content.push({ type: 'file', attachment: preview.attachment })
  }
  return content
}

export function apply(ctx, config) {
  const bridge = createStudioBridge({
    origin: config.apiOrigin,
    timeoutMs: config.timeoutMs,
    maxRequestBytes: config.maxRequestBytes,
    maxResponseBytes: config.maxResponseBytes,
    maxAssetBytes: config.maxAssetBytes,
    credentials: ctx.credentials,
    configEditor: ctx.get?.('configEditor'),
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
