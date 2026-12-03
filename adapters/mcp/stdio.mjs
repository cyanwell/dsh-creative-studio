#!/usr/bin/env node
// Creative Studio · MCP stdio 腿
//
// 宿主（Antigravity / Codex / Claude Code / DSH 的 mcp-hub …）spawn 这个进程，
// 走换行分隔的 JSON-RPC 2.0。它只做协议翻译，所有能力都在 Core 里。
// Core 不在线时**明确失败**（isError + service_unavailable + 怎么起 Core），不假装成功。
//
// 环境变量：
//   CREATIVE_STUDIO_ORIGIN  完整回环源，如 http://127.0.0.1:47322
//   CREATIVE_STUDIO_PORT    只改端口（ORIGIN 优先）

import { createInterface } from 'node:readline'
import { pathToFileURL } from 'node:url'
import { TOOLS, SERVER_NAME, SERVER_VERSION, createStudioClient, resolveOrigin } from './studio-tools.mjs'

const SUPPORTED_PROTOCOLS = ['2025-06-18', '2025-03-26', '2024-11-05']

export function createMcpServer({ client, write }) {
  async function handle(message) {
    if (!message || message.jsonrpc !== '2.0' || typeof message.method !== 'string') {
      if (message && message.id !== undefined) write({ jsonrpc: '2.0', id: message.id, error: { code: -32600, message: 'Invalid Request' } })
      return
    }
    const { id, method, params } = message
    const isNotification = id === undefined || id === null
    const reply = (result) => { if (!isNotification) write({ jsonrpc: '2.0', id, result }) }
    const fail = (code, text) => { if (!isNotification) write({ jsonrpc: '2.0', id, error: { code, message: text } }) }
    try {
      switch (method) {
        case 'initialize': {
          const requested = params?.protocolVersion
          return reply({
            protocolVersion: SUPPORTED_PROTOCOLS.includes(requested) ? requested : SUPPORTED_PROTOCOLS[0],
            capabilities: { tools: { listChanged: false } },
            serverInfo: { name: SERVER_NAME, version: SERVER_VERSION },
            instructions: 'Creative Studio（原生 Rust 创作工作台）。先 studio_status 确认 Core 在线，再 studio_describe 拿 profileId / size；出图、编辑与云端视频可能计费，仅在用户明确要求时调用。',
          })
        }
        case 'notifications/initialized':
        case 'notifications/cancelled':
          return
        case 'ping':
          return reply({})
        case 'tools/list':
          return reply({ tools: TOOLS })
        case 'tools/call': {
          const name = params?.name
          if (!TOOLS.some((tool) => tool.name === name)) return fail(-32602, 'Unknown tool: ' + name)
          return reply(await client.invoke(name, params?.arguments ?? {}))
        }
        default:
          return fail(-32601, 'Method not found: ' + method)
      }
    } catch (error) {
      return fail(-32603, error instanceof Error ? error.message : String(error))
    }
  }
  return { handle }
}

export function runStdio({ input = process.stdin, output = process.stdout, env = process.env } = {}) {
  let client
  try {
    client = createStudioClient({ origin: resolveOrigin(env) })
  } catch (error) {
    // 地址配错也要能 initialize / tools/list —— 让宿主把错误显示给人，而不是一启动就死。
    client = { invoke: async () => ({ content: [{ type: 'text', text: JSON.stringify({ ok: false, error: { code: 'invalid_origin', message: error.message } }) }], isError: true }) }
  }
  const write = (payload) => output.write(JSON.stringify(payload) + '\n')
  const server = createMcpServer({ client, write })
  const lines = createInterface({ input, crlfDelay: Infinity })
  const pending = new Set()
  lines.on('line', (line) => {
    const text = line.trim()
    if (!text) return
    let message
    try {
      message = JSON.parse(text)
    } catch {
      write({ jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } })
      return
    }
    const batch = Array.isArray(message) ? message : [message]
    for (const item of batch) {
      const task = server.handle(item).finally(() => pending.delete(task))
      pending.add(task)
    }
  })
  return new Promise((resolve) => lines.on('close', async () => { await Promise.allSettled([...pending]); resolve() }))
}

if (import.meta.url === pathToFileURL(process.argv[1] || '').href) {
  runStdio().then(() => process.exit(0))
}
