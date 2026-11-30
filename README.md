# dsh-creative-studio

Windows 原生图像与视频创作工作台。Rust Core 提供本地 HTTP API；egui 桌面端用于手动创作；可选 DSH Host 插件把同一组 Core 能力提供给 Agent。不开 DSH 也可使用桌面端。

项目处于开发阶段。源码与契约测试不等于真实 provider、ComfyUI 或 FFmpeg 的端到端验证；当前不承诺可直接用于生产。

## 最近更新（未发布）

- 云端生图工作区参考 Image Gen 的左侧最近作品 / 中央预览与任务 / 右侧参数分栏；窄窗纵向堆叠。丹房顶端保留引擎操作条，宽窗分出任务历史、结果预览与工作流参数，视频页分开素材和时间线。
- 提示词工坊、渠道设置和首页使用原生中文界面；首页以 Core 的最近图像/GIF 或视频封面为主视觉，空态不放占位作品。
- 丹房内置文生图 graph 移植自 `dsh-comfyui-panel`。完成任务可通过授权导入端点下载首张已完成输出并收入 Studio Gallery；history 仍保留状态投影。
- OpenAI-compatible image edits 保留原 multipart，并支持 Image Gen 的 `jsonImageUrlArray` 和 `formReferenceImages` 请求形状。profile 能力逐模型选择格式，extraBody 和尺寸继续由 Core 校验。
- DSH Host bridge 新增 `studio_preview_image_gen_profile`：用户明确触发后，只预览 Image Gen 配置里的非秘密模型、URL、尺寸表和 credential configured 状态；不写 profile、不读取或转移 key。
- Channels 支持粘贴上述安全预览 JSON 填入 Profile 草稿，沿用 Core 原有管理员保存路径；API key 不随预览导入。
- Windows x64 包提供启动脚本，分别运行独立 Core 和原生桌面端。二进制包同时携带项目 LICENSE、THIRD_PARTY_NOTICES 和移植代码所需的 Apache-2.0 LICENSE。
- 参考图张数改成 provider 级（DashScope 编辑 3 张、订阅通道 5 张、ComfyUI 编辑 1 张，其余不设限）；单张 16 MiB 与合计 48 MiB 的体积上限保留，它们是内存护栏而不是渠道语义。
- 新增 image-gen 配置全集：30 个字段与 dsh-image-gen 的 Config 同名同默认值（camelCase，含 `openaiBaseURL` 这类全大写拼法），另有 3 个本项目字段。`GET /api/v1/image-gen/settings` 读取，`PUT` 写入（需管理员令牌，因为里面有一个文件系统路径）。配置结构不含任何密钥字段。
- 生成的成品可同时写进工作区：`saveToWorkspace`（默认真）、`workspaceFolder`（默认 `dsh-image-gen`，空串表示工作区根），回执带 `savedTo` / `saveError`。工作区根没有可继承的来源（本工作台没有 agent 会话），所以是显式配置项 `workspaceRoot`；未配置时只写数据目录并在回执里说明，写失败不影响出图。
- 图像通道超时改为按通道取值且可配：云端 150 秒（对齐 Image Gen 工作台看门狗）、订阅通道 300 秒、ComfyUI 300 秒起。原先固定的 180 秒取消。`comfyuiTimeoutMs` 已按 1000–3600000 规范化，但 ComfyUI 服务仍按自己的 `comfyui.json` 范围（100–120000）校验，这条尚未接线。

本轮验证：`cargo test --workspace --locked --offline --jobs 1` 为 156 passed、0 failed、1 ignored（需要本机 FFmpeg 的测试）；`studio-server` 和 `dsh-creative-studio-desktop` release build 成功；DSH bridge Node 测试 15/15 通过。另从 Image Gen 当前已配置的 OpenAI-compatible provider 成功生成 1 张 PNG（模型 `gpt-image-2.6-sunburst`；provider 返回的 output 字段为 `1024x1024`，附件元数据为 `1254x1254`）。该调用经过 Image Gen 插件，不是 Studio Core Profile 的 provider 请求。ComfyUI 当前未运行；Host bridge 源码已安装但运行时仍 inactive，需 DSH 手动重载后才能 live 调用。原生窗口启动请求被自动审批拒绝，未做窗口截图验收。

## 功能

- **图像**：通过 OpenAI-compatible profile 调用图像生成或参考图编辑。每个模型单独声明尺寸、质量、格式、GIF、编辑能力和可选请求扩展。Core 按该能力表校验输入。
- **尺寸**：profile 可列出服务商的尺寸选项，也可声明宽高比/清晰度对应的准确像素尺寸。支持自定义时输入 WIDTHxHEIGHT；Core 校验后原样转发，不会把准确尺寸静默改成比例或预设尺寸。仍受所选模型能力约束。
- **GIF**：模型声明支持时，可在生成中指定 2–16 帧及每帧 20–2000 ms（10 ms 步进）。GIF 是生成能力，不是编辑格式。产物按 GIF 保存；目前工作台缩略预览仅显示首帧，需打开保存的 GIF 查看动画。
- **提示词**：导入使用者本地的 Prompt Workbench 目录；支持解析、编译和可选文本模型扩写。仓库不包含角色、标签或风格数据库。
- **ComfyUI**：连接用户配置的本机 ComfyUI 服务，查询状态、排队工作流和读取任务状态。输入使用 ComfyUI API-format 工作流；示例见下文。
- **本地视频工作台**：创建项目、导入视频、排列片段、裁切、拆分、重排、删除、缩放时间线；配置 FFmpeg/ffprobe 后可排队导出 MP4 或 WebM。完成的导出会进入首页最近作品。它是基础时间线操作，不是完整非线性剪辑器。FFmpeg 导出默认关闭，须在本地 video.json 明确启用。
- **可选 DSH pairing**：Host-only 插件可调用 Core 中同一组能力。DSH 不拥有或启动 Core，也不会把 provider key 暴露给 Agent。

## 运行

开发构建需要稳定版 Rust、Windows GNU 工具链和仓库指定的 x86_64-pc-windows-gnu target。PowerShell 在仓库根目录执行：

~~~powershell
cargo test --workspace --locked
cargo build --workspace --release --locked
~~~

开发构建后可在两个 PowerShell 窗口分别启动 Core 和桌面端：

~~~powershell
& "./target/x86_64-pc-windows-gnu/release/studio-server.exe"
~~~

~~~powershell
& "./target/x86_64-pc-windows-gnu/release/dsh-creative-studio.exe"
~~~

Core 默认只监听 127.0.0.1:47321；可用 CREATIVE_STUDIO_PORT 改端口。应用数据默认放在 %LOCALAPPDATA%/dsh-creative-studio；可用 CREATIVE_STUDIO_HOME 改数据目录。

Windows x64 release ZIP 解压后，优先双击同目录的 start-studio.cmd。它会先检查所选端口是否为 Creative Studio Core；端口未占用且 Core 未运行时启动 studio-server.exe，等待就绪后再打开桌面端。关闭桌面端不会停止 Core。若启动失败，可运行 run-studio-server.cmd 查看服务输出。直接运行桌面 EXE 不会自动启动 Core。桌面 API 地址默认为 http://127.0.0.1:47321；启动器指定非默认端口时会同步该地址。

## 设置渠道

1. 打开桌面端 Profiles。
2. 新建 profile，填写唯一 ID、名称、provider 类型、OpenAI-compatible API endpoint、图像模型和可选文本模型。
3. 在该模型的 capability 表中，按服务商实际支持情况填写尺寸选项/准确尺寸表、quality、output format、GIF、edit 和可选 extraBody。不要把其他模型的能力照搬过来。
4. 在 Provider key 密码框中输入该 profile 的密钥并选择 Store key。Core 通过 Windows Credential Manager 保存和按需读取密钥；密钥不写入 profile JSON、SQLite 或 DSH 配置。清理密钥用 Clear key。
5. 在 Image 页面选择 profile/model，再按能力表选择尺寸和格式。WIDTHxHEIGHT 自定义尺寸仅在该模型启用 custom size 时可用。Core 会再次验证。

自定义尺寸是像素宽高，不是服务商任意字符串。除模型能力表中的服务商预设外，其他模型需显式支持自定义尺寸。GPT Image 2.x 的准确尺寸还须满足其像素数、边长、16 像素倍数和宽高比约束。

## 可选 DSH pairing

将 [DSH Host 适配器](adapters/dsh-host-bridge)作为真实 bundle 安装到目标 profile 的 node_modules，并将包名加入 dsh.profile.bundles；宿主半首次安装或更新后需要重载 DSH 才会注册工具。把 apiOrigin 指向本地 Core（默认 http://127.0.0.1:47321）。启动 Core 后，在同一 Windows 账户下打开桌面端的 Profiles，点击 Copy for DSH。该操作只复制 Core 的普通配对令牌。把它粘贴到 DSH Host Credentials 中的 CREATIVE_STUDIO_PAIRING_TOKEN，随后清理剪贴板。

管理员令牌由桌面端用于管理渠道。Provider key 只在 Studio Profiles 中配置，由 Core 保存。

DSH 插件暴露 studio_status、studio_generate_image、studio_edit_image、studio_prompt、studio_comfyui、studio_video、studio_gallery_recent、studio_job_status。最近作品工具返回 DSH 附件引用；GIF 动画原件使用 file attachment，首帧预览单独作为 image attachment。图像编辑只接收 DSH image attachment refs，不接收文件路径或 inline base64。图像生成、扩写和视频导出可能产生服务商费用或本机资源消耗，应由用户明确请求后再执行。

## ComfyUI 配置

Core 从 Studio 数据目录读取 comfyui.json。它必须指向 loopback IP；selectedWorkflow 必须命中 workflows 中的条目。每个 workflow 保存 ComfyUI API-format 图和用于替换正向提示词的 node/input。下面仅示意配置结构；graph 必须换成包含采样和保存节点的完整、可运行 API-format 工作流：

~~~json
{
  "baseUrl": "http://127.0.0.1:8188",
  "timeoutMs": 30000,
  "inputDir": "D:\\AI\\comfyui\\ComfyUI\\input",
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

img2img 与 IPAdapter 要把本地图片放进 ComfyUI 自己的 input 目录：Studio 按文件内容（SHA-256 前 16 位）命名后搬进去，交给工作流的是文件名，所以同样的内容只落一份、同名不同图不会互相覆盖。inputDir 就是那个目录；不填时依次退到 launch.workingDirectory/input、环境变量 COMFYUI_HOME/input、本机默认值，显式写了就只认它。单张上限 32 MiB、单边上限 8192 像素，只收 PNG / JPEG / WebP（按文件头判断，不看扩展名）。清理只针对 Studio 自己写入的 studio-* 文件：超过 64 个、且放满一小时才清最旧的，用户自己的图不会被删。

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
- 2026-11-29：Profiles 新增 DSH 配对入口，`/api/v1/capabilities` 返回实际加载的 ComfyUI 和视频配置。通过 FFmpeg 验证合成视频导入和 MP4、WebM 导出。
- 0.1.0 · Windows 原生版。加入独立 Core、比例和档位尺寸表、GIF 生成、具名 OpenAI 兼容渠道、Prompt Workbench、本地 ComfyUI、视频项目和可选 DSH Host 适配器。Windows 通过 61 项 Rust 测试、10 项宿主桥接模拟测试以及 PowerShell 打包测试。
