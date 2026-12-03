# Creative Studio MCP Adapter（全链路 13 工具 · 多宿主接入指南）

本目录提供 **Creative Studio** 宿主无关的 MCP 协议适配器，支持零依赖直接接入 **Codex、DeepSeek Harness (DSH)、Claude Code、ZCode、Antigravity** 五大平台及任意标准 JSON-RPC 2.0 MCP 客户端。

核心理念：**「换一个宿主，改动量只是填一条配置」**。所有校验、密钥保管、异步队列、渲染与导出均由本地 Rust Core（`studio-server.exe`，默认 `http://127.0.0.1:47321`）负责；本适配器只走 `/api/v1/agent/*` 本机回环通道。

---

## 一、双通道选型：stdio 腿 vs Core Streamable HTTP 腿

| 对比维度 | stdio 腿（`adapters/mcp/stdio.mjs`，推荐） | HTTP 腿（Core 内置 `POST /mcp`） |
|---|---|---|
| 运行前提 | 本机有 Node >= 20，宿主支持 spawn 子进程 | 无需 Node，宿主支持 Streamable HTTP URL |
| 接入地址 / 入口 | `node .../adapters/mcp/stdio.mjs` | `http://127.0.0.1:47321/mcp` |
| 工具契约来源 | 共享同一份 [`tools.json`](./tools.json)（13 工具） | Rust 编译期 `include_str!` 同份 [`tools.json`](./tools.json) |
| 参考图本机路径 | 支持 `studio_edit_image` 的 `paths`（绝对路径）与 `assets` | 仅支持图库 `assets`（刻意禁止读任意本机路径） |
| 安全边界 | 仅允许本机回环 HTTP、绝不发 `Origin`、不能读写渠道密钥 | 同上（受 `authorize_agent` 中间件保护） |

> 只要宿主支持本地进程，**优先选 stdio 腿**；沙箱 / 远程 / 网页端宿主可选 HTTP 腿。

---

## 二、全链路 13 工具清单

### 原有生图与素材工作台（8 工具，100% 向后兼容）

| # | 工具名 | 用途说明 | 对应 Core 路由 | 备注 |
|---|---|---|---|---|
| 1 | `studio_status` | 检查 Core 健康、已启用能力与本地 ComfyUI（丹房）状态 | `GET /health`、`/api/v1/agent/capabilities`、`/api/v1/agent/comfyui/status` | 只读，不启停 Core |
| 2 | `studio_describe` | 列出渠道（`profileId`）及每个模型的尺寸/清晰度/格式/默认值 | `GET /api/v1/agent/studio`、`/api/v1/agent/profiles` | 出图前先调它 |
| 3 | `studio_generate_image` | 云端出图（PNG/JPEG/WebP/GIF），默认轮询完成并返回预览图 | `POST /api/v1/agent/images/generate` → `GET /api/v1/agent/jobs/{jobId}` | 可能计费；默认等 170s |
| 4 | `studio_edit_image` | 参考图编辑 / 垫图（图库 `assets` 或本机绝对路径 `paths`） | `POST /api/v1/agent/images/edit` → `GET /api/v1/agent/jobs/{jobId}` | 可能计费；HTTP 腿仅收 `assets` |
| 5 | `studio_job_status` | 查询任意图像/视频/动画/导出任务状态，可选等待完成与附预览 | `GET /api/v1/agent/jobs/{jobId}` | `wait` 默认 `false` |
| 6 | `studio_gallery` | 搜索、筛选、游标分页浏览作品图库，并附缩略图预览 | `GET /api/v1/agent/gallery/page` | 支持 `media=image\|gif\|video` |
| 7 | `studio_save_to_workspace` | 将指定作品另存到配置好的工作区目录，返回落盘路径 | `POST /api/v1/agent/jobs/{jobId}/assets/{assetId}/save-workspace` | — |
| 8 | `studio_inspiration` | 检索内置 541 条已验证灵感提示词库 | `GET /api/v1/agent/inspiration/search` | 只读 |

### 新增视频 · 动画 · 剪辑 · 设计板 · 提示词工坊（5 工具）

| # | 工具名 | 用途说明 | 对应 Core 路由 | 备注 |
|---|---|---|---|---|
| 9 | `studio_generate_video` | 云端 API 文生视频 / 图库首尾帧图生视频（支持 OpenAI `/videos`、`/video/generations`、Veo、Kling、Runway、DashScope、Seedance） | `POST /api/v1/agent/video/generate` → `GET /api/v1/agent/jobs/{jobId}` | 可能计费；省略 `profileId` 自动选首个渠道；默认等 300s（最大 600s） |
| 10 | `studio_render_html_animation` | 列出内置 6 套动画模板，或用无头 Chromium + FFmpeg 将 HTML/CSS/Canvas/SVG 代码动画确定性逐帧渲染为 MP4/WebM（可选 WebM 透明通道与自动插入工程） | `GET /api/v1/agent/video/html-animation/templates`、`POST /api/v1/agent/video/html-animation/render` → 轮询 job | 支持直传 `html` 或 `templateId`；默认等 180s |
| 11 | `studio_video_project` | 多轨视频剪辑工程全链路：`list` / `create` / `get` / `delete` / `attach_gallery`（支持 Ken Burns 运镜） / `edit`（滤镜特效、`xfade` 转场、变速、字幕花字、画幅规格） / `export`（FFmpeg 导出 MP4/WebM） | `/api/v1/agent/video/projects[/{projectId}[/clips/from-gallery\|/edits\|/export]]` | `export` 默认等 300s（最大 600s） |
| 12 | `studio_canvas_design` | 无限设计板 / 分镜故事板双向协作：`digest` 读摘要、`get` 读完整状态、`push` 注入排版/文字/形状/分镜卡片并热同步到桌面端 | `GET /api/v1/agent/canvas/{session}/digest`、`GET\|POST /api/v1/agent/canvas/{session}/state` | `session` 默认 `"default"`；`push` 省略 `updatedAt` 时自动补齐当前毫秒时间戳 |
| 13 | `studio_prompt_compile` | 提示词工坊编译：将自然语言/标签串（`text`）或结构化草稿（`draft`）编译为 `moss` / `wai` / `pony` / `animagine` / `krea` 等模型规范提示词 | `POST /api/v1/agent/prompt/compile` | `formats` 默认 `["moss"]`，`includeNegative` 默认 `true` |

---

## 三、五大宿主开箱即用配置指南

`hosts/` 目录已备好 5 份即用配置模板。使用前确认：
1. **先启动 Creative Studio Core**：运行 `start-studio.cmd` 或 `studio-server.exe`（默认监听 `127.0.0.1:47321`）。
2. **路径规范**：JSON / TOML 中推荐使用正斜杠 `/`（Windows 上 Node 原生识别，无需双写反斜杠）。若 `node` 不在系统 `PATH` 中，把 `"command": "node"` 替换为本机 Node >= 20 的绝对路径（如 `"C:/Program Files/nodejs/node.exe"`）。
3. **非默认端口**：若 Core 监听非 47321 端口，修改 `env.CREATIVE_STUDIO_PORT` 或改设 `env.CREATIVE_STUDIO_ORIGIN`（仅允许 `http://127.0.0.1:<port>`、`http://localhost:<port>`、`http://[::1]:<port>`，禁止路径、账号或外网地址）。

### 1. OpenAI Codex CLI

- 模板文件：[`hosts/codex.toml`](./hosts/codex.toml)
- 目标文件：`~/.codex/config.toml`（用户全局）或 `<项目根目录>/.codex/config.toml`（项目级）
- 将 `hosts/codex.toml` 中的 `[mcp_servers.creative-studio]` 段追加进 `config.toml`；已预设 `tool_timeout_sec = 600` 以支持云端视频生成和 FFmpeg 导出长轮询。
- 或使用命令行一键注册：
  ```powershell
  codex mcp add creative-studio --env CREATIVE_STUDIO_PORT=47321 -- node "<PATH_TO_CREATIVE_STUDIO>/adapters/mcp/stdio.mjs"
  ```

### 2. DeepSeek Harness (DSH)

- 模板文件：[`hosts/dsh.json`](./hosts/dsh.json)
- 目标文件：`<DSH_HOME>/home/mcp-hub/servers.json`
- 将 `hosts/dsh.json` 中 `servers` 数组里的 `creative-studio` 条目合并到现有 `servers` 数组中，保存后**重启 DSH** 生效。
- 条目中已配置 `"toolCallTimeoutMs": 600000`（10 分钟），避免长视频任务提前被宿主超时截断。

### 3. Claude Code

- 模板文件：[`hosts/claude-code.mcp.json`](./hosts/claude-code.mcp.json)
- 目标文件：项目根目录 `.mcp.json`（团队共享）或 `~/.claude.json`（用户全局）
- 直接复制为 `.mcp.json`，或合并 `mcpServers["creative-studio"]` 节点；也可以通过 CLI 注册：
  ```powershell
  # stdio 腿（推荐）
  claude mcp add --transport stdio -e CREATIVE_STUDIO_PORT=47321 creative-studio -- node "<PATH_TO_CREATIVE_STUDIO>/adapters/mcp/stdio.mjs"

  # Streamable HTTP 腿（备选，无需 Node）
  claude mcp add --transport http creative-studio http://127.0.0.1:47321/mcp
  ```

### 4. ZCode

- 模板文件：[`hosts/zcode.json`](./hosts/zcode.json)
- 目标文件：
  - 原生格式：`~/.zcode/cli/config.json`（用户级）或 `<项目根目录>/.zcode/config.json`（工作区级，使用顶层 `mcp.servers`）
  - 跨工具兼容格式：`<项目根目录>/.agents/mcp.json`（使用顶层 `mcpServers`，可直接复用 `hosts/antigravity.mcp_config.json` 的内容）
- 首次在工作区级启用时，按 ZCode 提示确认信任该 MCP 服务器即可。

### 5. Google Antigravity

- 模板文件：[`hosts/antigravity.mcp_config.json`](./hosts/antigravity.mcp_config.json)
- 目标文件：`~/.gemini/antigravity/mcp_config.json` 或自定义插件目录下的 `mcp_config.json`
- 将 `mcpServers["creative-studio"]` 合并进去后重载 MCP 配置即可看到全部 13 个 `studio_*` 工具。

---

## 四、环境变量与安全红线

| 环境变量 | 默认值 | 说明 |
|---|---|---|
| `CREATIVE_STUDIO_ORIGIN` | `http://127.0.0.1:47321` | 完整本机回环 HTTP 源（优先于 `CREATIVE_STUDIO_PORT`），拒绝非回环域名、HTTPS、路径、认证信息、查询串 |
| `CREATIVE_STUDIO_PORT` | `47321` | 仅覆盖本机回环端口（等价 `http://127.0.0.1:<port>`） |

安全不变量：
- **不发 `Origin` 请求头**：Core 的 `/api/v1/agent/*` 通道见到 `Origin` 即判定为浏览器跨站并 401 拒绝。
- **不暴露/不写入任何渠道密钥**：Agent 通道刻意不开放写 profile/credential 路由，渠道和 API key 统一由桌面端管理并存于系统凭据库。
- **Core 离线诚实报错**：连接失败返回 `isError: true` 与 `error.code = "service_unavailable"` 及启动提示，绝不静默伪造成功。

---

## 五、本地自检与单元测试

### 1. 运行适配器单测（无需启动 Core，使用内建 mock Core）

```powershell
cd <PATH_TO_CREATIVE_STUDIO>
node --test adapters/mcp/test/stdio.test.mjs
```

### 2. 手工用 JSON-RPC 管道验证 stdio 握手与 13 工具清单

```powershell
$lines = @(
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}',
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}',
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"studio_status","arguments":{}}}'
)
($lines -join "`n") | node adapters/mcp/stdio.mjs
```

### 3. 手工用 curl 验证 Core 内置 Streamable HTTP 腿（需 Core 在线）

```powershell
'{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | curl.exe -s -X POST http://127.0.0.1:47321/mcp -H "Content-Type: application/json" -d '@-'
```
