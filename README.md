# dsh-creative-studio

Windows 原生图像与视频创作工作台。Rust Core 提供本地 HTTP API；egui 桌面端用于手动创作；可选 DSH Host 插件把同一组 Core 能力提供给 Agent。不开 DSH 也可使用桌面端。

项目处于开发阶段。源码与契约测试不等于真实 provider、ComfyUI 或 FFmpeg 的端到端验证；当前不承诺可直接用于生产。

## 功能

- **图像**：通过 OpenAI-compatible profile 调用图像生成或参考图编辑。每个模型单独声明尺寸、质量、格式、GIF、编辑能力和可选请求扩展。Core 按该能力表校验输入。
- **尺寸**：profile 可列出服务商的尺寸选项，也可声明宽高比/清晰度对应的准确像素尺寸。支持自定义时输入 WIDTHxHEIGHT；Core 校验后原样转发，不会把准确尺寸静默改成比例或预设尺寸。仍受所选模型能力约束。
- **GIF**：模型声明支持时，可在生成中指定 2–16 帧及每帧 20–2000 ms（10 ms 步进）。GIF 是生成能力，不是编辑格式。产物按 GIF 保存；目前工作台缩略预览仅显示首帧，需打开保存的 GIF 查看动画。
- **提示词**：导入使用者本地的 Prompt Workbench 目录；支持解析、编译和可选文本模型扩写。仓库不包含角色、标签或风格数据库。
- **ComfyUI**：连接用户配置的本机 ComfyUI 服务，查询状态、排队工作流和读取任务状态。输入使用 ComfyUI API-format 工作流；示例见下文。
- **本地视频工作台**：创建项目、导入视频、排列片段、裁切、拆分、重排、删除、缩放时间线；配置 FFmpeg/ffprobe 后可排队导出 MP4 或 WebM。它是基础时间线操作，不是完整非线性剪辑器。FFmpeg 导出默认关闭，须在本地 video.json 明确启用。
- **可选 DSH pairing**：Host-only 插件可调用 Core 中同一组能力。DSH 不拥有或启动 Core，也不会把 provider key 暴露给 Agent。

## 运行

开发构建需要稳定版 Rust、Windows GNU 工具链和仓库指定的 x86_64-pc-windows-gnu target。PowerShell 在仓库根目录执行：

~~~powershell
cargo test --workspace --locked
cargo build --workspace --release --locked
~~~

构建后在两个 PowerShell 窗口分别启动 Core 和桌面端：

~~~powershell
& "./target/x86_64-pc-windows-gnu/release/studio-server.exe"
~~~

~~~powershell
& "./target/x86_64-pc-windows-gnu/release/dsh-creative-studio.exe"
~~~

Core 默认只监听 127.0.0.1:47321；可用 CREATIVE_STUDIO_PORT 改端口。应用数据默认放在 %LOCALAPPDATA%/dsh-creative-studio；可用 CREATIVE_STUDIO_HOME 改数据目录。

桌面端顶部的 API 是 Core 地址。默认端口不变时通常无需修改。Core 离线时，先启动 studio-server.exe；桌面端不会自动启动 Core。

## 设置渠道

1. 打开桌面端 Profiles。
2. 新建 profile，填写唯一 ID、名称、provider 类型、OpenAI-compatible API endpoint、图像模型和可选文本模型。
3. 在该模型的 capability 表中，按服务商实际支持情况填写尺寸选项/准确尺寸表、quality、output format、GIF、edit 和可选 extraBody。不要把其他模型的能力照搬过来。
4. 在 Provider key 密码框中输入该 profile 的密钥并选择 Store key。Core 通过 Windows Credential Manager 保存和按需读取密钥；密钥不写入 profile JSON、SQLite 或 DSH 配置。清理密钥用 Clear key。
5. 在 Image 页面选择 profile/model，再按能力表选择尺寸和格式。WIDTHxHEIGHT 自定义尺寸仅在该模型启用 custom size 时可用。Core 会再次验证。

自定义尺寸是像素宽高，不是服务商任意字符串。除模型能力表中的服务商预设外，其他模型需显式支持自定义尺寸。GPT Image 2.x 的准确尺寸还须满足其像素数、边长、16 像素倍数和宽高比约束。

## 可选 DSH pairing

DSH 集成是可选的 Host-only adapter：安装/启用 adapters/dsh-host-bridge 后，将 apiOrigin 指向 Core 的 loopback 地址（默认 http://127.0.0.1:47321），并在 DSH Host 的 Credentials 管理界面配置凭据引用 CREATIVE_STUDIO_PAIRING_TOKEN。适配器只通过 Host Credentials API 解析它；不会要求把密钥写入插件配置或工具参数。Core pairing/admin token 由应用写入 Windows Credential Manager，桌面端可在当前进程中使用手动输入覆盖值。

不要用命令行打印、读取或复制机器上真实的 token/key。只在应用或 DSH 提供的凭据输入界面中处理凭据。provider key 仍只配置在 Studio Profiles，由 Core 保存；不要填入 DSH Credentials。

DSH 插件暴露 studio_status、studio_generate_image、studio_edit_image、studio_prompt、studio_comfyui、studio_video、studio_job_status。图像编辑只接收 DSH image attachment refs，不接收文件路径或 inline base64。图像生成、扩写和视频导出可能产生服务商费用或本机资源消耗，应由用户明确请求后再执行。

## ComfyUI 配置

Core 从 Studio 数据目录读取 comfyui.json。它必须指向 loopback IP；selectedWorkflow 必须命中 workflows 中的条目。每个 workflow 保存 ComfyUI API-format 图和用于替换正向提示词的 node/input。下面仅示意配置结构；graph 必须换成包含采样和保存节点的完整、可运行 API-format 工作流：

~~~json
{
  "baseUrl": "http://127.0.0.1:8188",
  "timeoutMs": 30000,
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
~~~

baseUrl 必须是 http://127.0.0.1、其他 127.x.x.x 或 http://[::1] 的 HTTP loopback 地址。timeoutMs 范围为 100–120000。若要让 Studio 启停它自己启动的 ComfyUI 进程，提供 launch，其字段为 executable、可选 args 和 workingDirectory；没有启动配置时可连接已运行的 ComfyUI，但进程启停能力不可用。Core 不调用 DSH model-statusbar。

## 本地视频与 FFmpeg

视频项目、片段和导入的媒体引用保存在 Studio 数据目录中，不是仓库里的 JSON 项目文件。视频设置文件是同一数据目录下的 video.json。先安装并确认 ffmpeg.exe 与 ffprobe.exe 可由 Core 访问，再按本机位置配置：

~~~json
{
  "ffmpegProgram": "C:/Tools/ffmpeg/bin/ffmpeg.exe",
  "ffprobeProgram": "C:/Tools/ffmpeg/bin/ffprobe.exe",
  "allowExport": true,
  "maxMediaBytes": 52428800,
  "commandTimeoutMs": 1800000
}
~~~

allowExport 未设置时默认为 false；关闭时项目编辑仍可用，但导出会明确拒绝。maxMediaBytes 默认为 50 MiB，且服务端最大请求体为 512 MiB。也可通过 STUDIO_FFMPEG / FFMPEG_PATH 与 STUDIO_FFPROBE / FFPROBE_PATH 覆盖可执行文件位置，环境变量优先于文件配置。路径示例只适用于本机，按实际安装位置调整。

## Prompt Workbench 导入

在桌面端 Prompt Workbench 页面选择本地目录后执行导入。必需文件为非空的 tags_cn.json 和 styles.json；经确认的 chars_extra.json、chars_app.json 可选。导入使用文件选择器和 Core 校验，不接受 DSH 工具传入任意路径。角色、标签、风格目录由使用者提供，不能默认它们可再分发。具体 schema 见 [导入格式](crates/prompt-workbench/IMPORT_SCHEMA.md)；现有算法归属及 MIT 原声明见 [Prompt Workbench 第三方声明](crates/prompt-workbench/THIRD_PARTY_NOTICES.md)。

## 测试与文档

~~~powershell
cargo test --workspace --locked
node --test adapters/dsh-host-bridge/test/bridge.test.js
~~~

Cargo tests 覆盖 Core/API/GUI 逻辑与 mock HTTP 路径，Node tests 覆盖 DSH 桥接契约。它们不等于对真实服务商账号、真实 ComfyUI workflow、实际 FFmpeg 编码器、DSH 安装后的 Host Credential 解析做过端到端验证。本次文档更新未运行这些真实服务，也未声称验证通过。

- [Core HTTP API v1](docs/API-v1.md)
- [架构与运行边界](ARCHITECTURE.md)
- [MIT 许可](LICENSE)
- [第三方声明](THIRD_PARTY_NOTICES.md)

## 更新记录

- 2026-11-29：补充项目定位、设置说明、尺寸/GIF 能力边界、本地 ComfyUI 与视频配置样例、开发和验证边界；新增顶层 MIT 许可及第三方声明。没有发布版本号；端到端服务验证未在本次完成。
- 0.1.0 · Windows 原生版。加入独立 Core、比例和档位尺寸表、GIF 生成、具名 OpenAI 兼容渠道、Prompt Workbench、本地 ComfyUI、视频项目和可选 DSH Host 适配器。Windows 通过 61 项 Rust 测试、10 项宿主桥接模拟测试以及 PowerShell 打包测试。
