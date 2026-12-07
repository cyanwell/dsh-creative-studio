# DSH Creative Studio v4.3.1

**纯 Rust + egui/eframe 原生打造的 Windows 多模态 AI 创作工作台**——零 Electron、零 WebView 网页套壳，毫秒级冷启，一站打通 **云端/本地生图、3D 星环图库、无限设计画板、纯 Rust MIDI 多轨编曲、四轨 NVENC 视频剪辑、HTML 代码动画渲染、导演分镜流水线、SoulRig 纯 Rust 2D 角色微动/蒙皮/Soft-IK 绑定工坊与分层 `.psd` 预拆初稿工具** 与 **16 项标准 MCP 智能体共创工具**。

- **独立可用**：Rust Core 提供本机回环 HTTP API；原生桌面端直连 Core，不开任何宿主或 Agent 也可完整使用。
- **Agent 原生共创**：暴露宿主无关的标准 MCP 工具面（stdio 与 Core HTTP `/mcp` 双通道，共享同一份 [`adapters/mcp/tools.json`](adapters/mcp/tools.json)），可接入 Antigravity、Claude Code、Codex、DSH 等多宿主协同编排，同时所有修改自动进入桌面端「Agent 共创实况舱」并支持撤回。
- **本机回环与分级鉴权边界**：Core 仅监听 `127.0.0.1` 本地回环并真实校验对端 `ConnectInfo<SocketAddr>`；服务商 API Key 存入 Windows Credential Manager，绝不明文落盘、绝不回传、绝不向 Agent 暴露；桌面端默认纯本地免费拆层，任何会上传原图或产生第三方云端 API 费用的操作均需弹窗显式确认。

---

## 工程实测一览（源码实测 · 如实口径）

| 指标 | 实测值 | 说明 |
|---|---|---|
| **纯 Rust 源码规模** | **85 个 `.rs` 文件 · 184,765 行**（173,632 非空行） | 桌面端 + 本地 Core 服务端 + API + SoulRig 2D 引擎 + 提示词内核全纯 Rust |
| **适配与桥接脚本** | **8 个 `.js/.mjs` 文件 · 5,450 行** | 宿主无关 MCP Server、可选 DSH Host 桥接与 HTML 动画渲染器 |
| **Release 构建形态** | **`dsh-creative-studio.exe` + `studio-server.exe`** | 纯原生 Windows x64 双二进制，4x MSAA 硬件抗锯齿，0 网页套壳（v4.3.0 实测体积 31.38 MiB + 37.94 MiB） |
| **自动化测试** | **920 passed / 0 failed** | Rust 全工作区（873 passed, 0 failed, 5 ignored）+ MCP stdio 契约（26）+ DSH Host 桥接（15）+ 发布打包门禁（6） |
| **标准 MCP 工具面** | **16 项全链路工具** | 图像、画板、提示词、MIDI、分镜、HTML 动画、4 轨视频工程、SoulRig 2D 绑定全开放 |
| **开源协议与协作** | **MIT License** | 完整代码开源，见 [`LICENSE`](LICENSE)、[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 与 [`CONTRIBUTING.md`](CONTRIBUTING.md) |

---

## 实机界面一览（100% 原生 egui GPU 渲染 · 已脱敏）

| 创作首页 · Moonlight 原生暗紫玻璃美学 | 渠道设置 · 智能协议补全与实时连通探测 |
| :---: | :---: |
| ![创作首页](docs/screenshots/01-home.jpg) | ![渠道设置](docs/screenshots/02-profiles-setup.jpg) |

| 可画式无限设计画板 · 一键光栅化直通图库/视频轨 | 纯 Rust 多轨 MIDI 钢琴卷帘编曲工坊 · 8 种内置合成音色 |
| :---: | :---: |
| ![设计画板](docs/screenshots/03-design-canvas.jpg) | ![MIDI 编曲工坊](docs/screenshots/04-midi-studio.jpg) |

| 四轨视频工坊 · V2 画中画 / V1 / T1 花字 / A1 音轨 | 导演分镜台 & Agent 共创实况舱 · MCP 实时轨迹 |
| :---: | :---: |
| ![四轨视频工坊](docs/screenshots/05-video-nle-4track.jpg) | ![导演分镜与 Agent 实况舱](docs/screenshots/06-storyboard-mcp.jpg) |

---

## v4.3.1 全链路十大工作台能力（含灵动工坊三工位与安全加固）

1. **创作首页与双境工作流**：实时展示 Core 健康态、本地/云端双境自动切换、最近作品与一键进入各工坊；空态不虚构占位作品。
2. **智能渠道设置（Profile Auto-Complete）**：支持 OpenAI 兼容中转、DashScope、订阅通道、本地 ComfyUI 等多渠道；仅填服务地址、API Key 与模型名即可一键「自动完善配置」（智能补全 `/v1` 端点与协议形态、拉取模型列表、自动补齐尺寸/质量/编辑能力表、实时探活连通性），API Key 存入 Windows Credential Manager。
3. **云端生图、多模型对比 & 纯 Rust 局部重绘蒙版笔刷**：支持文生图、多参考图编辑（按渠道自动适配 `multipart` / `jsonImageUrlArray` / `formReferenceImages`）、GIF 动图生成、多模型同词并列对比，以及原生羽化蒙版笔刷局部重绘。
4. **GPU 3D 星环作品图库**：平面网格与 3D 星环沉浸展厅双模式切换，丝滑阻尼转场动画、滚轮旋转、关键词/媒体类型/收藏检索、逐像素放大镜、一键打包 ZIP，以及直通设计画板或视频时间线。
5. **可画式无限设计画板（Design Canvas）**：支持海报/分镜模板、自由画板/文字/形状/贴纸/便签图层栈、拖拽缩放与 40 步撤回/重做；可离线光栅化 PNG 一键送入图库或视频 V1/V2 轨，并支持与 Agent 双向实时热同步。
6. **纯 Rust 多轨 MIDI 编曲工坊（MIDI Studio）**：原生钢琴卷帘、调式高亮、力度编辑、8 种内置纯 Rust 合成器音色（月影钢琴、月光八音盒、星云铺底、弦乐、鼓组等）、内置风格模板、实时低延迟原生音频回放、标准 `.mid` 导入导出、离线合成 WAV 并输出节拍点，支持一键注入视频工程 A1 轨实现声画节拍联动。
7. **四轨专业视频工坊（Video NLE & HTML 代码动画）**：
   - **四轨编排**：V2 贴纸画中画（支持关键帧定位/缩放/透明度）、V1 主轨（支持 Ken Burns 运镜、裁剪/分割/复制/静音/滤镜调色/xfade 转场/变速）、T1 字幕花字（支持 SRT 导入导出与 TTS 自动配音字幕对齐）、A1 音轨波形与节拍吸附；
   - **效率体验**：完整 40 步撤销/重做（`Ctrl+Z` / `Ctrl+Y`）与剪辑快捷键体系；
   - **代码动效 & 硬件加速**：内置 10 套 HTML/CSS/Canvas/SVG 代码动效模板（支持自定义确定性 HTML 动画逐帧渲染为 MP4/WebM），支持 FFmpeg + NVIDIA NVENC（自动检测回落 x264）高速导出；
   - **云端 AI 视频**：支持 OpenAI `/videos`、中转 `/video/generations`、Veo、Kling、Runway、DashScope、Seedance 首尾帧/文生视频。
8. **提示词工坊与本地丹房（ComfyUI）**：导入本地 Prompt Workbench 词库进行结构化解析/编译/扩写（内置 541 条灵感提示词）；直连本机回环 ComfyUI，支持内置工作流排队、SHA-256 去重搬运参考图、历史查询与一键导入图库。
9. **导演分镜流水线 & Agent 共创实况舱**：输入一句话灵感或完整剧本即可智能拆镜、绑定图库画面、选择导演风格包与 MIDI 配乐，一键装配为可继续精修的四轨视频工程；右上角「Agent 实况」抽屉实时呈现 MCP 调用记录、上下文速递与一键定位，支持随时接管与撤回。
10. **SoulRig 灵动工坊（三工位清晰分层 · 本地优先）**：
    - **工位 ① 精品微动立绘（默认主推 · 纯本地保原画）**：纯 Rust 原生 14 层保原画微动产线（`microrig.rs`），不篡改原画面庞笔触；内置 **Alpha 反混合去污染** 剥离白底边缘雾气，提供 `#080B12` 深黑底与 `#F4F1EA` 宣纸底双底实时验边，并以 **14 层静态重拼 `PSNR >= 38.0 dB` + 深黑底亮边比** 双重数学质检把关，一键导出标准 `.microrig` 目录与 `.microrig.zip`；
    - **工位 ② 透明循环视频舞台（`AlphaVideoStage`）**：首尾帧锁死 I2V 构造（`first_frame == last_frame`，发起云端请求前弹出上传与计费确认框），通过本机 FFmpeg `CREATE_NO_WINDOW` 静默编码 **双通道 Packed H.264/MP4**（左 RGB + 8px 纯黑 Guard Band + 右全分辨率 Alpha），一键原子推送 `.avloop` 资产至舞台目录；
    - **工位 ③ 分层 `.psd` 预拆初稿台 + SoulRig 2D 绑定内核**：
      - 单图拆层默认采用 **`LocalFast` 纯本地免费模式（本地 ≤27 层快速预拆 `.psd` 初稿供 Photoshop / Inochi Creator / Live2D Cubism 人工精修）**，绝不在未获用户明确同意时静默上传原图或自动切换云端模式；
      - 随包参考模型实测为 **31 层、8,905 顶点**；高级拆层模式（`hybrid_cloud` / `industrial_v3` / `industrial_v4`）依赖用户另行配置的云端图像编辑渠道或独立安装的外部拆层组件，桌面端提交前必经 **云端上传同意与 API 费用确认弹窗**；
      - 绑定引擎内置 2D 对偶复数蒙皮、2-Bone Analytical Soft-IK + FABRIK、5 层自然度动画混合器与 13 动作 / 6 手势；v4.3.1 已同步合入 `studio-rig` **5 项稳定性与动画修复**（崩溃防护、`f64` 长时计时防精度漂移、手势槽无空档/阶跃切换、同层交叉淡出及对应回归测试）；
    - **GPU 渲染与数据目录防漂移**：4x MSAA 硬件抗锯齿，OpenGL 3.3 约束半透明发丝边缘顶光以消除白边污染（`smoothstep(0.65, 0.98, pm.a)` + 全链 Mipmap VRAM 估算）；Core 数据主目录实行 `CREATIVE_STUDIO_HOME` → `home-pointer.json` → `%LOCALAPPDATA%/dsh-creative-studio` 三级防漂移锚定，并在 `/health`、`/config` 与桌面端可视化呈现当前挂载 `dataDir`。

---

## 16 项标准 MCP 工具全表

所有工具共享唯一定义 [`adapters/mcp/tools.json`](adapters/mcp/tools.json)，同时可通过 **stdio**（`node adapters/mcp/stdio.mjs`）或 **Core HTTP `/mcp`** 接入任意兼容 MCP 的客户端（Antigravity、Claude Code、Codex、Cursor、DSH 等）：

| # | 工具名 | 能力摘要 |
|---|---|---|
| 1 | `studio_status` | 读取 Core 健康状态、已启用能力与本地 ComfyUI（丹房）状态 |
| 2 | `studio_describe` | 列出已配置渠道、支持模型及合法尺寸/清晰度/能力表 |
| 3 | `studio_generate_image` | 调用已配置云端渠道文生图（支持比例/准确像素/档位，自动回传预览与落盘路径） |
| 4 | `studio_edit_image` | 基于图库作品或本机参考图进行垫图编辑与局部再生成 |
| 5 | `studio_job_status` | 查询异步任务状态（`queued`/`running`/`succeeded`/`failed`/`cancelled`）与产物 |
| 6 | `studio_gallery` | 检索/分页浏览作品图库（提示词、模型、媒体类型、收藏筛选） |
| 7 | `studio_save_to_workspace` | 将指定图像或视频作品另存至工作区输出目录 |
| 8 | `studio_inspiration` | 在内置 541 条已验证灵感提示词库中按关键词/分类检索 |
| 9 | `studio_generate_video` | 调用云端视频渠道文生视频或基于图库首尾帧图生视频 |
| 10 | `studio_render_html_animation` | 将 HTML/CSS/Canvas/SVG 代码动画确定性逐帧渲染为 MP4/WebM，可选直插视频轨 |
| 11 | `studio_video_project` | 全链路操控四轨视频工程（创建、撤销/重做、V1/V2/T1/A1 剪辑、画中画、SRT、TTS 配音、导出） |
| 12 | `studio_canvas_design` | 与无限设计画板双向协作（读取摘要/节点、推送海报/分镜卡片并热同步到桌面端） |
| 13 | `studio_prompt_compile` | 调用提示词工坊编译规范提示词（支持 `moss` / `wai` / `pony` / `animagine` / `krea` 等格式） |
| 14 | `studio_midi_project` | 驱动纯 Rust MIDI 多轨编曲（模板、音轨与音符编辑、撤回/重做、WAV 渲染、SMF 导入导出、直通视频 A1 轨） |
| 15 | `studio_storyboard` | 剧本智能拆镜、镜头绑定图库素材、一键装配成四轨视频工程与原创配乐 |
| 16 | `studio_rig_project` | 驱动 SoulRig 纯 Rust 2D 绑定工坊：本地快速拆层（默认 `local_fast` ≤27 层 `.psd` 预拆初稿，高级拆层需另行安装外部组件）、PSD 导入、对偶复数蒙皮/Soft-IK 自动绑定、13 动作/6 手势与 GIF 导出、4 档环境色乘、热加载插件与 `*.soulrig` 导出 |

### MCP 快速接入示例（stdio）

```json
{
  "mcpServers": {
    "creative-studio": {
      "command": "node",
      "args": ["/path/to/dsh-creative-studio/adapters/mcp/stdio.mjs"],
      "env": {
        "CREATIVE_STUDIO_ORIGIN": "http://127.0.0.1:47321"
      }
    }
  }
}
```

> 也可直接使用 Core 内置的 Streamable HTTP MCP 端点 `http://127.0.0.1:47321/mcp`（强制本机回环校验；若服务端启用了 `STUDIO_AGENT_TOKEN` 或 `<dataDir>/agent-token`，在 `env` 中一并配置 `STUDIO_AGENT_TOKEN` 或通过 `Authorization: Bearer <token>` / `X-Studio-Agent-Token` 携带即可）。

---

## 快速开始

### 方式一：下载 Windows x64 Release 免编译体验

1. 前往本仓库 **Releases** 下载最新压缩包并解压；
2. 直接双击目录中的 `start-studio.cmd`：脚本会自动检测 `127.0.0.1:47321` 并拉起 `studio-server.exe`，等待 Core 就绪后启动原生桌面端 `dsh-creative-studio.exe`；
3. 关闭桌面端不会终止后台 Core；如需查看服务日志，可运行 `run-studio-server.cmd`。

### 方式二：从源码编译（Windows x64）

需要稳定版 Rust 工具链（见 [`rust-toolchain.toml`](rust-toolchain.toml)，目标架构 `x86_64-pc-windows-gnu`）：

```powershell
git clone https://github.com/cyanwell/dsh-creative-studio.git
cd dsh-creative-studio

# 运行全量工作区自动化测试
cargo test --workspace --locked

# 构建 Release 二进制
cargo build --workspace --release --locked
```

构建完成后，分别在两个终端启动本地 Core 与桌面端：

```powershell
& "./target/x86_64-pc-windows-gnu/release/studio-server.exe"
```

```powershell
& "./target/x86_64-pc-windows-gnu/release/dsh-creative-studio.exe"
```

- **自定义端口**：设置环境变量 `CREATIVE_STUDIO_PORT`（默认 `47321`，始终绑定 `127.0.0.1`）
- **自定义数据目录**：设置环境变量 `CREATIVE_STUDIO_HOME`（默认 `%LOCALAPPDATA%/dsh-creative-studio`）
- **可选 Agent 写操作令牌**：设置环境变量 `STUDIO_AGENT_TOKEN`，或在数据目录放置非空 `agent-token` 文件，即可为 `/api/v1/agent/*` 与 `/mcp` 的写/删/计费/插件执行请求启用恒定时间令牌鉴权。

---

## 渠道配置与安全边界（诚实模型说明）

1. **渠道设置与凭据隔离**：
   - 打开桌面端 **渠道设置**，点击「新建渠道」，填写服务商类型、API 地址（支持仅填根域名，自动补全 `/v1`）、图片/文本模型名并粘贴 API Key，点击「自动完善配置」「保存渠道信息」与「测试连通」即可；
   - 所有服务商密钥仅通过 Core 管理员接口（需独立 Admin Bearer Token）写入 **Windows Credential Manager**，绝不落入 profile JSON、SQLite、日志或 MCP 返回值；`/api/v1/agent/*` 路由刻意不包含任何凭据写/删接口。
2. **`/api/v1/agent/*` 与 `/mcp` 真实回环 + 读写分级鉴权**：
   - Core 仅监听 `127.0.0.1`，并通过 `into_make_service_with_connect_info::<SocketAddr>()` 真实获取客户端对端地址：非回环连接或缺失 `ConnectInfo` 一律按 **fail-closed 返回 `403 Forbidden`**；
   - 所有 Agent/MCP 请求均拒绝浏览器 `Origin` 头（`401`）、拒绝 `Sec-Fetch-Site: cross-site`（`403`）与非回环 `Host` 头（防 DNS rebinding，`401`）；
   - **只读拉取（`GET`/`HEAD`）**：通过上述回环与防跨站校验即可直通，确保本机配套运行时只读拉取模型/图库状态稳定连通；
   - **写/删/计费/外部插件执行（`POST`/`PUT`/`DELETE`/`PATCH`，含 `POST /mcp`）**：若配置了环境变量 `STUDIO_AGENT_TOKEN` 或本机数据目录 `agent-token` 文件，必须携带匹配的 `Authorization: Bearer <token>` 或 `X-Studio-Agent-Token`（恒定时间比较），未携带或错误返回 `401`；未配置令牌时退回回环 + 防跨站浏览器模式以保持向后兼容。每次响应均在 `X-Studio-Agent-Auth` 头中如实声明当前生效策略。
3. **云端图像上传与 API 费用确认**：
   - 桌面端灵动工坊单图拆层默认采用 **`LocalFast` 纯本地免费模式**，不会在检测到已启用插件或云端渠道时静默切离本地模式；
   - 当用户主动切换至云端拆层（`HybridCloud` / `IndustrialV3` / `IndustrialV4`）或在工位 ② 提交云端 I2V 视频生成时，系统先弹出明确的 **云端上传同意与 API 费用确认弹窗**（含「确认并继续」「本次会话不再提醒」勾选与「取消」），未确认前不发出任何上传或计费请求。

---

## 本地子系统配置指南

### 1. 本地 ComfyUI（丹房）

在 Studio 数据目录下创建 `comfyui.json`（`baseUrl` 仅允许 `127.0.0.1` / `127.x.x.x` / `[::1]` 本机回环地址）：

```json
{
  "baseUrl": "http://127.0.0.1:8188",
  "timeoutMs": 30000,
  "inputDir": "C:/ComfyUI/input",
  "launch": null,
  "selectedWorkflow": "default",
  "workflows": {
    "default": {
      "graph": {
        "4": {
          "class_type": "CLIPTextEncode",
          "inputs": {
            "text": "replace with prompt",
            "clip": ["1", 1]
          }
        }
      },
      "positivePrompt": {
        "nodeId": "4",
        "inputName": "text"
      }
    }
  }
}
```

> 参考图搬运会自动按文件内容 SHA-256 前 16 位去重命名为 `studio-*` 文件（单张 ≤ 32 MiB、单边 ≤ 8192 px，按文件头识别 PNG/JPEG/WebP），自动清理只作用于 `studio-*` 前缀文件，不触碰用户原有素材。

### 2. 本地视频与 FFmpeg

在 Studio 数据目录下创建 `video.json`（或通过环境变量 `STUDIO_FFMPEG` / `FFMPEG_PATH`、`STUDIO_FFPROBE` / `FFPROBE_PATH` 指定路径）：

```json
{
  "ffmpegProgram": "C:/Tools/ffmpeg/bin/ffmpeg.exe",
  "ffprobeProgram": "C:/Tools/ffmpeg/bin/ffprobe.exe",
  "allowExport": true,
  "maxMediaBytes": 52428800,
  "commandTimeoutMs": 1800000
}
```

> `allowExport` 默认 `false`（关闭时可正常剪辑，导出会明确提示）；开启后自动探测 NVIDIA NVENC 硬编并在无支持显卡时回落多线程 x264。

### 3. Prompt Workbench 词库导入

在桌面端「提示词工坊」通过原生文件选择器导入个人本地词库目录（必需非空的 `tags_cn.json` 与 `styles.json`，`chars_extra.json` / `chars_app.json` 可选）。仓库不包含任何外部角色或标签数据；具体格式见 [`IMPORT_SCHEMA.md`](crates/prompt-workbench/IMPORT_SCHEMA.md)。

### 4. 可选 DSH Host Pairing（经典桥接）

除标准 16 工具 MCP 外，仓库仍完整保留 `adapters/dsh-host-bridge` 宿主插件桥接，支持通过 `CREATIVE_STUDIO_PAIRING_TOKEN` 与 DSH Host Credentials / Attachments 联动，详见 [`ARCHITECTURE.md`](ARCHITECTURE.md)。

---

## 测试、文档与验证边界

```powershell
# Rust 全工作区单元测试与集成测试
cargo test --workspace --locked

# 标准 MCP stdio 契约测试
node --test adapters/mcp/test/stdio.test.mjs

# DSH Host 桥接契约测试
node --test adapters/dsh-host-bridge/test/bridge.test.js

# 发布打包与安全门禁测试
powershell -ExecutionPolicy Bypass -File scripts/test-package.ps1
```

> **诚实边界说明**：自动化测试覆盖 Core/API/GUI 逻辑、MIDI 合成、视频工程编排、SoulRig 内核、MCP 工具契约、打包安全门禁与 mock HTTP 路径；实际云端生图/视频生成与端云拆层会产生对应服务商费用，本地 ComfyUI、FFmpeg 导出与高级外部拆层组件依赖使用者本机对应环境。

- [Core HTTP API v1 文档](docs/API-v1.md)
- [系统架构与安全边界](ARCHITECTURE.md)
- [贡献指南与合规红线](CONTRIBUTING.md)
- [MIT 开源许可](LICENSE)
- [第三方声明与致谢](THIRD_PARTY_NOTICES.md)

---

## 更新记录

- **v4.3.1（2026-12-07）**：
  - **云端隐私与费用防误触加固（A1）**：桌面端灵动工坊单图拆层默认模式由 `HybridCloud` 调整为纯本地免费 **`LocalFast`**（本地 ≤27 层快速预拆 `.psd` 初稿，绝不静默上传原图）；移除检测到插件/云端渠道后的静默模式自动升级，改为仅展示可用提示；在云端拆层（`HybridCloud` / `IndustrialV3` / `IndustrialV4`）与工位 ② 首尾帧锁死云端 I2V 提交前增加明确的 **云端上传同意与 API 费用确认弹窗**（含「确认并继续」「本次会话不再提醒」「取消」）；
  - **本机 Agent 通道真实回环与分级鉴权加固（A2）**：服务端正式接线 `into_make_service_with_connect_info::<SocketAddr>()`，消除 `ConnectInfo` 死代码并按 fail-closed 拒绝非回环或缺失连接来源的请求（`403`）；对 `/api/v1/agent/*` 与 `/mcp` 落实只读 `GET`/`HEAD` 回环直通 + 写/删/计费/插件执行接口可选 `STUDIO_AGENT_TOKEN` / `<dataDir>/agent-token` 恒定时间令牌鉴权，阻断跨站 `Origin` 与 `Sec-Fetch-Site: cross-site`，并通过 `X-Studio-Agent-Auth` 响应头诚实宣告生效策略；MCP stdio 适配器同步支持透传 `STUDIO_AGENT_TOKEN`；
  - **`studio-rig` 内核同步 5 项稳定性与动画修复**：同步合入崩溃防护、`f64` 长时计时防精度漂移、手势槽无空档/阶跃切换、同层交叉淡出等修复及对应回归测试（`studio-rig` 实测 `85 passed / 0 failed`）；
  - **文档口径收口、历史归档与贡献规范**：清理 README 早期夸大宣称改为实测口径（本地 ≤27 层预拆初稿、随包参考模型 31 层 / 8,905 顶点、高级拆层依赖外部组件），将早期交付过程文档归档至 `docs/history/`，新增公开脱敏版 [`CONTRIBUTING.md`](CONTRIBUTING.md)；
  - **全量实测验收**：**920 passed / 0 failed**（Rust 全工作区 `873 passed, 0 failed, 5 ignored` + MCP stdio 契约 `26` + DSH Host 桥接 `15` + 发布打包门禁 `6`）。
- **v4.3.0（2026-12-07）**：
  - **灵动工坊三工位架构升级**：
    - **工位 ① 精品微动立绘（默认主推）**：新增 `crates/studio-core/src/microrig.rs`（14 层纯本地保原画微动拆层、Alpha 反混合边缘去污染、`#080B12` 深黑 / `#F4F1EA` 宣纸双底验边、静态重拼 `PSNR >= 38.0 dB` 数学质检硬门禁、标准 `.microrig` 目录与 `.microrig.zip` 导出）；
    - **工位 ② 透明循环视频舞台**：新增 `crates/studio-core/src/avloop.rs`（首尾帧锁死 `first_frame == last_frame` I2V 请求、FFmpeg `CREATE_NO_WINDOW` 静默编码双通道 Packed H.264/MP4 `[左 RGB + 8px 纯黑 Guard Band + 右全分辨率 Alpha]`、动态路径发现一键原子推送舞台目录）；
    - **工位 ③ 分层 `.psd` 初稿拆分台**：明确诚实横幅定位为供 Photoshop / Inochi Creator / Live2D Cubism 人工精修的快速预拆初稿，服务端新增 `/api/v1/rigs/microrig/build`、`.../export-microrig`、`/api/v1/rigs/avloop/submit-i2v`、`.../pack`、`.../push-stage` 全套 HTTP 路由；
  - **渲染画质与显存观测加固**：修复 `crates/studio-rig/src/gl_renderer.rs` 片元着色器发丝半透明边缘白边污染（改用 `smoothstep(0.65, 0.98, pm.a) * (1.0 - y_norm) * 0.12` 严控顶光于不透明内部），并新增全链 Mipmap + 遮罩 FBO 实时 VRAM 估算；
  - **数据主目录防漂移锚定与可观测性**：Core 落地 `CREATIVE_STUDIO_HOME` → `home-pointer.json` → `%LOCALAPPDATA%/dsh-creative-studio` 三级解析优先级，`/health` 与 `/config` 透出当前挂载 `dataDir`，桌面端连接面板与渠道设置页实时展示并支持一键复制，拉起本地 Core 自动透传 `CREATIVE_STUDIO_HOME`；
  - **全量实测验收**：904 / 904 自动化测试通过（Rust 全工作区 `857` passed / `0` failed + MCP stdio 契约 `26` + DSH Host 桥接 `15` + 打包门禁 `6`），Release 体积 `dsh-creative-studio.exe` `31.38 MiB` + `studio-server.exe` `37.94 MiB`。
- **v4.2（2026-12-06）**：
  - **SoulRig 纯 Rust 2D 绑定内核升级**：新增 `skinning.rs`（2D 余切拉普拉斯调和权重 + 2D 对偶复数蒙皮）、`ik.rs`（2-Bone Analytical Soft-IK + FABRIK）、`dynamics.rs`（二阶弹簧阻尼器 + 1D Simplex fBm 非对称呼吸 + 80ms 手势 Cross-Fade）；支持多语义图层结构、6 套互斥手势槽、对称二次物理圆弧、全角色底缘枢轴、5 层实时动画混合器（播动作不吞噬鼠标追视）与 **13 套内置动作**（新增双手比心 / 优雅指点 / 舒展）；
  - **渲染与工坊交互升级**：桌面端开启 **4x MSAA**，OpenGL 3.3 补全 **Mipmap + 5-tap 柔和 Alpha Coverage + `BlendMode::Screen` + 透明安全 `Multiply` + 4 档实时环境光色乘**；灵动工坊新增 **舞台交互式 Soft-IK 拖手标靶**、左右手 6 手势切换与热插拔外部拆层插件入口；
  - **回归验证**：覆盖典型非有限数值边界与随包 31 层（8,905 顶点）`.soulrig` 容器向后兼容验证，全量验证 872 / 872 自动化测试通过（Rust 846 + MCP 26）。
- **v4.1（2026-12-06）**：上线 SoulRig 31 层参考绑定管线、10 套动作编舞、热插拔外部拆层插件 UI 与第 16 项 MCP 工具 `studio_rig_project`（843/843 通过）。
- **v4（2026-12-03）**：
  - 全新 **纯 Rust MIDI 多轨编曲工坊**（钢琴卷帘、8 种内置合成音色、原生低延迟音频播放、`.mid` 导入导出、WAV 合成与一键注入视频 A1 轨）；
  - **四轨视频工坊全面进化**：V2 画中画关键帧、SRT 导入导出、TTS 配音自动对齐字幕、10 套 HTML 代码动画渲染管线、40 步撤销/重做与剪辑快捷键体系；
  - 新增 **纯 Rust 局部重绘蒙版笔刷**、**设计画板一键光栅化直通图库/视频轨**、**导演分镜流水线** 与 **Agent 共创实况舱**；
  - 扩展宿主无关标准 **MCP 工具面至 15 项**（stdio + Core HTTP `/mcp` 双通道共享唯一定义）；
  - 全量验证 750 / 750 自动化测试通过，补齐 README 脱敏实机长廊并完成文档隐私脱敏。
- **v3（2026-12-02）**：新增 3D 星环图库阻尼过渡动画、视频剪辑撤销/重做与快捷键、以及「渠道设置智能补全与实时连通探测」。
- **v2（2026-12-01）**：全新 Moonlight 原生暗紫玻璃界面、3D 星环图库、无限设计画板、多轨视频工坊与 NVENC 硬件加速、首批标准 MCP 工具落地。
- **0.1.0（2026-11-29）**：Windows 原生首版，确立独立 Rust Core、OpenAI 兼容渠道、Windows Credential Manager 凭据边界、Prompt Workbench、ComfyUI 与基础视频导出链路。
