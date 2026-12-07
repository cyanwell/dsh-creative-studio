# DSH Creative Studio v4.3.0

**纯 Rust + egui/eframe 原生打造的 Windows 多模态 AI 创作工作台**——零 Electron、零 WebView 网页套壳，毫秒级冷启，一站打通 **云端/本地生图、3D 星环图库、无限设计画板、纯 Rust MIDI 多轨编曲、四轨 NVENC 视频剪辑、HTML 代码动画渲染、导演分镜流水线、SoulRig v4 商业级 60–80 层 Live2D 自由手臂/蒙皮/Soft-IK 绑定工坊** 与 **16 项标准 MCP 智能体共创工具**。

- **独立可用**：Rust Core 提供本机回环 HTTP API；原生桌面端直连 Core，不开任何宿主或 Agent 也可完整使用。
- **Agent 原生共创**：暴露宿主无关的标准 MCP 工具面（stdio 与 Core HTTP `/mcp` 双通道，共享同一份 [`adapters/mcp/tools.json`](adapters/mcp/tools.json)），可接入 Antigravity、Claude Code、Codex、DSH 等多宿主协同编排，同时所有修改自动进入桌面端「Agent 共创实况舱」并支持撤回。
- **零信任凭据边界**：Core 仅监听 `127.0.0.1` 本地回环；服务商 API Key 存入 Windows Credential Manager，绝不明文落盘、绝不回传、绝不暴露给 Agent。

---

## 硬核工程实测一览（源码实测 · 零虚标）

| 指标 | 实测值 | 说明 |
|---|---|---|
| **纯 Rust 源码规模** | **85 个 `.rs` 文件 · 183,218 行**（172,192 非空行） | 桌面端 + 本地 Core 服务端 + API + SoulRig v4 引擎 + 提示词内核全纯 Rust |
| **适配与桥接脚本** | **8 个 `.js/.mjs` 文件 · 5,444 行** | 宿主无关 MCP Server、DSH Host 桥接与 HTML 动画渲染器 |
| **Release 可执行体积** | **桌面端 31.38 MiB + Core 37.94 MiB** | `dsh-creative-studio.exe` + `studio-server.exe`，4x MSAA 硬件抗锯齿，0 网页套壳 |
| **自动化测试** | **904 / 904 全绿** | Rust 全工作区 (857 passed, 0 failed) + MCP stdio 契约 (26) + DSH Host 桥接 (15) + 发布打包门禁 (6) |
| **标准 MCP 工具面** | **16 项全链路工具** | 图像、画板、提示词、MIDI、分镜、HTML 动画、4 轨视频工程、SoulRig Live2D 全开放 |
| **开源协议** | **MIT License** | 完整代码开源，见 [`LICENSE`](LICENSE) 与 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) |

---

## 实机界面一览（100% 原生 egui GPU 渲染 · 已脱敏）

| 创作首页 · Moonlight 原生暗紫玻璃美学 | 渠道设置 · 智能协议补全与实时连通探测 |
| :---: | :---: |
| ![创作首页](docs/screenshots/01-home.jpg) | ![渠道设置](docs/screenshots/02-profiles-setup.jpg) |

| 可画式无限设计画板 · 一键光栅化直通图库/视频轨 | 纯 Rust 多轨 MIDI 钢琴卷帘编曲工坊 · 8 种内置合成音色 |
| :---: | :---: |
| ![设计画板](docs/screenshots/03-design-canvas.jpg) | ![MIDI 编曲工坊](docs/screenshots/04-midi-studio.jpg) |

| 四轨视频工坊 · V2 画中画 / V1 / T1 花字 / A1 音轨 | 导演分镜台 & Agent 共创实况舱 · 15 项 MCP 实时轨迹 |
| :---: | :---: |
| ![四轨视频工坊](docs/screenshots/05-video-nle-4track.jpg) | ![导演分镜与 Agent 实况舱](docs/screenshots/06-storyboard-mcp.jpg) |

---

## v4.3 全链路十大工作台能力（含灵动工坊三工位与持久化防丢门禁）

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
10. **SoulRig v4 灵动工坊（v4.3 三大清晰工位：精品微动 + 透明循环视频舞台 + PSD 80 层初稿拆分台）**：
    - **工位 ① 精品微动立绘（默认主推 · 保原画）**：纯 Rust 原生 14 层二游级精品微动产线（`microrig.rs`），不篡改原画面庞笔触；内置 **Alpha 反混合去污染** 剥离白底边缘雾气，提供 `#080B12` 深黑底与 `#F4F1EA` 宣纸底双底实时验边，并以 **14 层静态重拼 `PSNR >= 38.0 dB` + 深黑底亮边比** 双重数学质检硬门禁把关，一键导出标准 `.microrig` 目录与 `.microrig.zip`；
    - **工位 ② 透明循环视频舞台（`AlphaVideoStage`）**：首尾帧锁死 I2V 构造（`first_frame == last_frame`），通过 FFmpeg `CREATE_NO_WINDOW` 零闪黑静默导出 **双通道 Packed H.264/MP4**（左 RGB + 8px 纯黑 Guard Band + 右全分辨率 Alpha），一键原子推送 `.avloop` 资产至舞台目录；
    - **工位 ③ PSD 80 层初稿拆分台 + SoulRig v4 完整绑定内核**：诚实定位快速预拆分层 `.psd` 草图供 Photoshop / Inochi Creator / Live2D Cubism 人工精修，并完整保留四档自动拆层（`industrial_v4` / `industrial_v3` / `hybrid_cloud` / `local_fast`）、**2D 对偶复数蒙皮 + 2-Bone Analytical Soft-IK + FABRIK + 5 层自然度混合器 + 13 动作 / 6 手势**；
    - **商业级 GPU 画质与数据目录防漂移**：4x MSAA 硬件抗锯齿，OpenGL 3.3 修复发丝半透明边缘零白边（`smoothstep(0.65, 0.98, pm.a)` 严控顶光于不透明内部 + 全链 Mipmap 实时 VRAM 估算）；Core 数据主目录实行 `CREATIVE_STUDIO_HOME` → `home-pointer.json` → `%LOCALAPPDATA%/dsh-creative-studio` 三级防漂移锚定，并在 `/health`、`/config` 与桌面端可视化呈现当前挂载 `dataDir`。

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
| 16 | `studio_rig_project` | 驱动 SoulRig v4 纯 Rust 商业 60–80 层 Live2D 自动拆层、PSD 导入、对偶复数蒙皮/Soft-IK 自动绑定、13 动作/6 手势 3D GIF 导出、4 档环境色乘、热加载插件与 `*.soulrig` 导出 |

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

> 也可直接使用 Core 内置的 Streamable HTTP MCP 端点 `http://127.0.0.1:47321/mcp`（仅接受本机回环连接）。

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

---

## 渠道配置与安全边界

1. 打开桌面端 **渠道设置**，点击「新建渠道」；
2. 填写服务商类型、API 地址（支持仅填根域名，自动补全 `/v1`）、图片/文本模型名（或点击「拉取模型列表」自动枚举），并粘贴 API Key；
3. 点击「自动完善配置」即可一键补齐常见模型能力表（尺寸预设、准确像素表、编辑格式与超时），随后点击「保存渠道信息」与「测试连通」验证即可；
4. 所有服务商密钥仅通过 Core 管理员接口写入 **Windows Credential Manager**，绝不落入 profile JSON、SQLite、日志或 MCP 返回值。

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
```

> **诚实边界说明**：自动化测试覆盖 Core/API/GUI 逻辑、MIDI 合成、视频工程编排、MCP 工具契约与 mock HTTP 路径；实际云端生图/视频生成会产生对应服务商费用，本地 ComfyUI 与 FFmpeg 导出依赖使用者本机对应环境。

- [Core HTTP API v1 文档](docs/API-v1.md)
- [系统架构与安全边界](ARCHITECTURE.md)
- [MIT 开源许可](LICENSE)
- [第三方声明与致谢](THIRD_PARTY_NOTICES.md)

---

## 更新记录

- **v4.3.0（2026-12-07）**：
  - **灵动工坊活体制偶三工位架构升级**：
    - **工位 ① 精品微动立绘（默认主推）**：新增 `crates/studio-core/src/microrig.rs`（14 层二游级保原画微动拆层、Alpha 反混合边缘去污染、`#080B12` 深黑 / `#F4F1EA` 宣纸双底验边、静态重拼 `PSNR >= 38.0 dB` 数学质检硬门禁、标准 `.microrig` 目录与 `.microrig.zip` 导出）；
    - **工位 ② 透明循环视频舞台**：新增 `crates/studio-core/src/avloop.rs`（首尾帧锁死 `first_frame == last_frame` I2V 请求、FFmpeg `CREATE_NO_WINDOW` 零闪黑静默编码双通道 Packed H.264/MP4 `[左 RGB + 8px 纯黑 Guard Band + 右全分辨率 Alpha]`、动态路径发现一键原子推送舞台目录）；
    - **工位 ③ PSD 80 层初稿拆分台**：明确诚实横幅定位为供 Photoshop / Inochi Creator / Live2D Cubism 人工精修的快速预拆初稿，服务端新增 `/api/v1/rigs/microrig/build`、`.../export-microrig`、`/api/v1/rigs/avloop/submit-i2v`、`.../pack`、`.../push-stage` 全套 HTTP 路由；
  - **渲染画质与显存观测加固**：修复 `crates/studio-rig/src/gl_renderer.rs` 片元着色器发丝半透明边缘白边污染（改用 `smoothstep(0.65, 0.98, pm.a) * (1.0 - y_norm) * 0.12` 严控顶光于不透明内部），并新增全链 Mipmap + 遮罩 FBO 实时 VRAM 估算；
  - **数据主目录防漂移锚定与可观测性**：Core 落地 `CREATIVE_STUDIO_HOME` → `home-pointer.json` → `%LOCALAPPDATA%/dsh-creative-studio` 三级解析优先级，`/health` 与 `/config` 透出当前挂载 `dataDir`，桌面端连接面板与渠道设置页实时展示并支持一键复制，拉起本地 Core 自动透传 `CREATIVE_STUDIO_HOME`；
  - **全量实测验收**：**904 / 904 自动化测试全绿**（Rust 全工作区 `857` passed / `0` failed + MCP stdio 契约 `26` + DSH Host 桥接 `15` + 打包门禁 `6`），Release 体积 `dsh-creative-studio.exe` `31.38 MiB` + `studio-server.exe` `37.94 MiB`。
- **v4.2（2026-12-06）**：
  - **SoulRig v4 商业级纯 Rust Live2D 内核跃迁**：新增 `skinning.rs`（2D 余切拉普拉斯调和权重 + 2D 对偶复数蒙皮）、`ik.rs`（2-Bone Analytical Soft-IK + FABRIK）、`dynamics.rs`（t3ssel8r 二阶弹簧阻尼器 + 1D Simplex fBm 非对称呼吸 + 80ms 手势 Cross-Fade）；支持 **60–80+ 层商业语义与 6 套互斥手势槽**、对称二次物理圆弧、全角色底缘枢轴、5 层实时动画混合器（播动作不吞噬鼠标追视）与 **13 套动作**（新增双手比心 / 优雅指点 / 舒展）；
  - **画质与工坊交互全面升级**：桌面端开启 **4x MSAA**，OpenGL 3.3 补全 **Mipmap + 5-tap 柔和 Alpha Coverage + `BlendMode::Screen` + 透明安全 `Multiply` + 4 档实时环境光色乘**；灵动工坊新增 **舞台交互式 Soft-IK 拖手标靶**、左右手 6 手势切换与热插拔 **`industrial_v4`** 60–80 层拆层入口；
  - **严格 QA 与实测**：通过独立 QA 守门终审 `PASS`（含全链路 `NaN` 数值健壮性测试与真实 v3 31 层 `.soulrig` 容器向后兼容验证），全量验证 **872 / 872 自动化测试全绿**（Rust 846 + MCP 26）。
- **v4.1（2026-12-06）**：上线 SoulRig 工业 31 层 Live2D v3 自动拆层与 10 套 3D 动作编舞、热插拔多渠道拆层 UI 与第 16 项 MCP 工具 `studio_rig_project`（843/843 全绿）。
- **v4（2026-12-03）**：
  - 全新 **纯 Rust MIDI 多轨编曲工坊**（钢琴卷帘、8 种内置合成音色、原生低延迟音频播放、`.mid` 导入导出、WAV 合成与一键注入视频 A1 轨）；
  - **四轨视频工坊全面进化**：V2 画中画关键帧、SRT 导入导出、TTS 配音自动对齐字幕、10 套 HTML 代码动画渲染管线、40 步撤销/重做与剪辑快捷键体系；
  - 新增 **纯 Rust 局部重绘蒙版笔刷**、**设计画板一键光栅化直通图库/视频轨**、**导演分镜流水线** 与 **Agent 共创实况舱**；
  - 扩展宿主无关标准 **MCP 工具面至 15 项**（stdio + Core HTTP `/mcp` 双通道共享唯一定义）；
  - 全量验证 **750 / 750 自动化测试全绿**，补齐 README 脱敏实机长廊并完成文档隐私脱敏。
- **v3（2026-12-02）**：新增 3D 星环图库阻尼过渡动画、视频剪辑撤销/重做与快捷键、以及「渠道设置智能补全与实时连通探测」。
- **v2（2026-12-01）**：全新 Moonlight 原生暗紫玻璃界面、3D 星环图库、无限设计画板、多轨视频工坊与 NVENC 硬件加速、首批标准 MCP 工具落地。
- **0.1.0（2026-11-29）**：Windows 原生首版，确立独立 Rust Core、OpenAI 兼容渠道、Windows Credential Manager 凭据边界、Prompt Workbench、ComfyUI 与基础视频导出链路。
