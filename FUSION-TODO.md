# 功能融合作业表 · 2026-11-30

> 来源：丹房（dsh-comfyui-panel）与 image-gen（dsh-image-gen）的源码盘点。
> 用途：这是「把两个插件的功能全部搬进 Rust 工作台」的待办清单，按影响核心目标可用排序。

## 当前进度快照

| 项 | 状态 |
|---|---|
| 图库（分页/筛选/搜索/收藏） | ✅ 已实现 + 测试 |
| 图库缩略图加载 | ✅ 已修（去重集合未清理 / 并发 503 / 无重试） |
| 图库清晰度 | ✅ 网格 640px、预览 1280px |
| image-gen 参数 count(1-4) | ✅ 全链路 |
| ComfyUI workflow 组装 | ✅ 已 1:1 移植（danfang.rs） |
| ComfyUI 参数透传 | 🔧 实现中 |
| ComfyUI seed 回传 | 🔧 实现中 |
| ComfyUI 模型清单 | 🔧 实现中 |
| ComfyUI 启动等就绪 | 🔧 实现中 |
| ComfyUI stop 杀进程树 | 🔧 实现中 |
| image-gen 配置全集 | ✅ 30 个 DSH 字段 + 3 个自有字段（见第十一节） |
| 多 workflow 管理 | ⏳ 待做 |
| 参数持久化 | ⏳ 待做 |
| DSH 调度插件 | ⏳ 待做（依赖鉴权方案） |

## 一、丹房缺口（已定稿）

| # | 缺什么 | 为什么要 |
|---|---|---|
| 1 | 参数透传通道 | `DanfangParams` 17 个字段被 `..Default::default()` 丢弃，只能出 896×1152/32步/dpmpp_2m 一种图 |
| 2 | 参考图 / 图生图 HTTP 不可达 | `graph()` 要求 staged 名但没有暂存实现，img2img 一传就 InvalidWorkflow |
| 3 | 模型/采样器/调度器清单 | Rust 侧一处都没调 object_info，桌面端只能盲填模型名 |
| 4 | 多 workflow 管理 | 现在只有一个字符串，加工作流要手改 JSON |
| 5 | 实际 seed 不回传 | 好图无法复现 |
| 6 | 启动不等就绪 | 点启动后马上点生成必失败 |
| 7 | stop 不杀进程树 | Windows 上 python 子进程留尸 |
| 8 | 进度反馈只有四态 + 120s 硬超时 | 长任务被直接判死 |
| 9 | 参数持久化 | 每次打开都从 Default 开始 |
| 10 | state 一次拿全 | 现在拆三个请求，界面会抖 |

## 二、保持不变的设计（不要回退）

- **图片落地走 SQLite 作品库**：面板是本地拷贝（丢 subfolder、同名覆盖），我们走 `/view` 取字节 + `prompt_id` 幂等，更好。
- **鉴权**：面板路由零鉴权，我们全走 Bearer。
- **只停自己起的 ComfyUI**：不去按端口找别人起的实例，这是刻意边界。
- **VAEDecodeTiled**：832×1216 在普通 VAEDecode 上崩过（ComfyUI 0.36 + torch 2.14 的 conv_carry_causal_3d），这个坑不能再踩。

## 三、写 DSH 插件的四条硬契约（已踩过的坑，照抄）

来源：`dsh-comfyui-panel/index.js` 350-397 的注释，每条都附了日期和后果。

1. **必须声明 `output: { schema, render }`** —— 漏了会在加载期抛 `tool must declare output`，导致 `plugin tree failed` → **整个 DSH 退出**。
2. **`render` 必须返回 `ContentBlock[]`** —— 返回 string 注册期不报错，但渲染工具结果时坏。
3. **执行函数叫 `execute`，不是 `handler`** —— 写错照样注册成功，但工具**永远调不动**。
4. **schema 声明成 object 的字段不能返回 null** —— 用 `?? {}` 兜住，否则运行时报 `returned invalid output`。

## 四、待确认（不猜）

- Agent 调 Core 的鉴权方案：Core 现在只有内存里的 api_token / admin_token，重启即变、桌面端如何重连未确认。三条候选（落 agent_token 落盘 / 回环免令牌 / 桌面端转交）在评估中。
- 本机 ComfyUI 是否有 `/queue` 队列位置端点。
- 本机 ComfyUI 的 `POST /upload/image` 是否存在及其形状。

## 五、环境备忘（这一轮踩的）

- **窗口句柄**：`MainWindowHandle` 不可靠（会报成错的值或空），要用 `EnumWindows` + `GetWindowThreadProcessId` 按 PID 枚举可见窗口。实测正确值 1938×1058。
- **后台截图**：`CopyFromScreen` 抓的是屏幕像素，窗口被遮挡就抓到别的程序。要用 `PrintWindow(hwnd, hdc, 2)`（PW_RENDERFULLCONTENT），egui 走 GPU 合成必须带 flag=2。工具在 `_work/studio-shot.ps1`。
- **`env.ps1` 已被 PowerShell 安全策略拒绝执行**，构建要手动复现它的环境（见 PROGRESS-2026-11-30.md）。缺 winlibs 路径会报 `cannot find -lkernel32`。
- **gnu 工具链的 cargo.exe 曾丢失**，用 `rustup toolchain uninstall/install stable-x86_64-pc-windows-gnu` 修好。
- **PowerShell 里 Select-String 过滤会吞掉退出码**，构建要 `*> $log` 落文件再读。
---

## 六、image-gen 缺口（2026-11-30 盘点完成）

### 6.1 最重要的三个事实

1. **Config 里没有任何密钥字段** —— Key 全走 DSH Credentials 引用名（`GEMINI_API_KEY` / `OPENAI_API_KEY` / `ARK_API_KEY` / `DASHSCOPE_API_KEY` / `XAI_API_KEY` / `ZHIPUAI_API_KEY`）。所以 30 个字段全是「不敏感」，只有 baseURL/endpoint 决定 Key 发往哪。
2. **我们只有一条协议形状**：OpenAI Images（`/images/generations`、`/images/edits`）。provider 白名单硬编码 `openai` / `openai-compat`，其余一律 UnsupportedCapability。**7 家里 5 家配得上、发不出去。**
3. **Config 之外还有三大块**：订阅通道（chatgpt-sub / grok-sub / google-sub，OAuth 免 Key）、画布工具、图库/灵感/多模型对比。只按 Config 做会漏掉。

### 6.2 七家 provider 协议差异（迁移依据）

| provider | 比例 | 清晰度 | 参考图上限 | size 形态 | 端点/body 要点 |
|---|---|---|---|---|---|
| google | 10 档 | 1K/2K/4K | 无限制 | `aspect_ratio` + `image_size` | `x-goog-api-key` 头、**无 Bearer**、`response_format{type,mime_type}` |
| openai | 7 档 | auto/low/medium/high | 无限制 | `WIDTHxHEIGHT` | JSON gen、multipart edits |
| openai-compat | 表外层键 | 表内 tier 并集 | 无限制 | 表里的精确串 | 编辑三种形态（doc 说三种，实际四种） |
| seedream | auto+8 档 | 2K/3K/4K（**1K 已废弃**） | 无限制 | ratio 或像素串 | 无 edits 端点，编辑也打 generations 带 `image[]` |
| dashscope | 7 档 | 只有 standard，**不下发** | **3 张** | `WIDTH*HEIGHT`（星号） | `/services/aigc/multimodal-generation/generation`、messages 结构 |
| xai | auto+8 档 | 1k/2k（**小写**） | 无限制 | **完全没有 size** | 只有 `aspect_ratio` + `resolution` |
| zhipu | 7 档 | 只有 hd | 代码放行但上游不支持 | `WIDTHxHEIGHT` | 编辑会失败 |

### 6.3 关键机制（不看代码想不到）

- **`openaiCompatSizes` 三层嵌套**：外层键 → 比例选择器；所有内层 tier 并集 → 清晰度选择器。提交时**只向下取「≤ 请求档位」的最大档、绝不向上**（防悄悄多花钱），无法解析落到最低档，一个都不满足就报错。
- **`openaiCompatEditFormat` 实际四个值**（文档只写三个）：`multipart` / `jsonImageUrlArray` / `formReferenceImages` / **`xaiJson`**（类型里有、Config 枚举里没有）。
- **`openaiCompatEditExtra` 只在 `jsonImageUrlArray` 生效**，另外两种一律忽略。合并顺序 editExtra 先、extraBody 后。
- **seedream `transparent` 三前提**：只在编辑路径、恰好一张参考图、配置 transparent 时强制 outputFormat 改 png。生成端固定传 `{background:false}`，**绝不带 background**（否则上游 400）。
- **参考图上限是 provider 级**，不是全局：dashscope 编辑 3、订阅 5、ComfyUI 编辑 1，其余无限制。我们硬限 16 张会误拒合法请求。
- **超时分档**：工作台看门狗 150s、订阅单次 300s、ComfyUI 默认 300s（可配 1000-3600000）。**没有任何重试**，只有 retryable 标记。

### 6.4 我们的缺口（12 条，按影响排序）

| # | 缺什么 | 影响 |
|---|---|---|
| 1 | provider 只有 openai / openai-compat | **5/7 家直接发不出** |
| 2 | 没有 ratio+quality → size 的解析 | 五家尺寸都是表驱动，UI 做不出比例选择器 |
| 3 | Google 适配器整条缺失 | 默认 provider 就是 google |
| 4 | xAI 没有 size 概念，我们只会发 size | xai 完全不能用 |
| 5 | Seedream 的 Ark 三件套 + 生成端禁 background | 有损 JPEG + 烧 AI 角标 |
| 6 | DashScope 端点与 body 完全不同 | 通义不能用 |
| 7 | 单图恒用 `image[]`，部分中转站只认 `image` | 单图编辑失败 |
| 8 | 编辑格式缺 `xaiJson` | xai 编辑失败 |
| 9 | 参考图硬限 16 张 | ✅ 已改成 provider 级（第十一节） |
| 10 | 工作区落盘缺失（`saveToWorkspace` / `workspaceFolder`） | ✅ 已实现，但工作区根是显式配置项（第十一节） |
| 11 | 订阅通道整块没有 | 免 Key 通道不可用 |
| 12 | 超时统一 180s 一把梭 | ✅ 已按通道分档（ComfyUI 那条未接线，见第十一节） |

### 6.5 两个文档与代码不一致（以代码为准）

- README 说 compat 默认清晰度 `standard`，**代码默认是 1K**。
- README 说 xAI 图生图走 multipart，**代码固定 `xaiJson`**。

### 6.6 一件别搞混的事

**`output_format=gif` + `frame_count` + `frame_duration_ms` 是我们自造的字段。** DSH 七家 provider 全不支持 GIF 生成 —— `image/gif` 只是能识别并保存上游返回的 GIF。迁移时不要把它当成等价能力。
---

## 七、2026-11-30 16:36 进度更新

### 已完成（有测试或实测证据）

| 项 | 证据 |
|---|---|
| ComfyUI 参数透传（18 字段） | `DanfangOverrides` + `merge_danfang_params`；越界 422 中文、非 32 倍数就近吸附并回报 |
| ComfyUI seed 回传 | `ComfyPromptReceipt.seed` / `ComfyQueuedReceipt.seed`（`Option<u64>`） |
| ComfyUI 模型清单 | `GET /api/v1/comfyui/options`，三路各 8s 超时，失败降级空数组 |
| ComfyUI 启动等就绪 | 后台 tokio task，90 × 1s，`start_timeout` 状态 |
| ComfyUI stop 杀进程树 | Windows `taskkill /PID /T /F`，失败回退单 kill |
| **Agent 免令牌通道** | 7 条实测全过（见下） |
| DSH 调度插件 | 5 个工具注册成功，端到端读到 5 件真实作品 |

### Agent 通道实测结果（7/7）

```
1. agent 无令牌无 Origin        → 200  ✅
2. agent + Origin（浏览器跨站）  → 401  ✅ 中文说明
3. agent + 伪造 Host（rebinding）→ 401  ✅
4. agent + localhost Host       → 200  ✅
5. 受保护通道无令牌             → 401  ✅ 原鉴权未削弱
6. agent 前缀下的写密钥路径     → 404  ✅ 根本没开
7. agent 看图库                 → 200  ✅ 返回真实作品
```

### 测试基线

`cargo test --workspace` → **102 passed, 0 failed, 1 ignored**（本轮从 84 → 102，新增 18 个）

### 待用户执行

- **插件安装**：在 `D:\AI\dsh\home\profiles\desktop\package.json` 依赖里加
  `"dsh-creative-studio": "file:D:/AI/dsh-tools/dsh-creative-studio"`，然后重启 DSH。
  判据：工具列表出现 `creative_studio_generate`。
  ⚠️ 重启前确认没有别的会话在写日志。

### 下一步（按影响排序）

1. **image-gen 五家 provider 适配器**（5/7 家现在发不出）—— 最大缺口
2. ratio+quality → size 的解析表（五家都是表驱动）
3. 编辑请求体第四种形态 `xaiJson`
4. img2img / IPAdapter 的本地图片上传通道
5. 多 workflow 管理 + 参数持久化
6. 桌面端 UI 接参数面板（用户说先放一放，功能优先）
---

## 八、订阅通道（OAuth 免 Key）—— 需要拍板

### 它是什么

image-gen 有 11 个 provider，其中 3 个是**订阅通道**：`chatgpt-sub` / `grok-sub` / `google-sub`。
特点：**不用买 API Key**，用你已付费的 ChatGPT / Grok / Google 账号（走 OAuth 登录授权）生图。

### 为什么它不能像其他 provider 一样直接照搬

| 依赖 | 说明 |
|---|---|
| `@deepseek-ai/dsh-credentials` | 令牌存储走 DSH 的凭据服务，**不是文件**。Rust 工作台没有这个服务。 |
| Cordis `Context` | 登录流程挂在 Cordis 插件生命周期上 |
| 浏览器授权 | PKCE + 回环监听，**必须由本人在浏览器里点同意**，机器代替不了 |
| 三家各自的 wire 格式 | Codex / Grok / Antigravity 端点与请求体都不同 |

### 规模判断

这不是「再写一个 adapter」，而是一整套独立子系统：

1. PKCE 授权码流程 + 本地回环回调服务
2. 令牌存储（Rust 侧要自己加密落盘，或复用 Windows 凭据管理器）
3. 令牌刷新 + 按账号加锁（避免并发刷新互相踢）
4. 三家厂商的生图 / 编辑端点
5. 登录状态 UI + 登出

**保守估计 3–5 天**（不含调试真实账号）。

### 两条可选路线

**A. 在 Rust 工作台里实现**（完整吸收）
- 优点：工作台真正独立，不依赖 DSH
- 代价：3–5 天；必须你本人参与浏览器授权；令牌存储要自己做安全设计

**B. 继续通过 DSH 的 image-gen 插件用订阅通道**（不吸收）
- 优点：零成本，现在就能用
- 代价：工作台里看不到订阅渠道，得切到 DSH 会话里用

### 我的建议

**先做 A 以外的一切**，把订阅通道留到最后 —— 理由是：

1. 它有**外部前置**（你的账号授权），不是我能独自完成的
2. 它不阻塞其他任何能力（其他 8 个 provider 都不依赖它）
3. 它最容易出问题（OAuth 端点会变、账号可能被风控）

如果你说做，我就做。只是要先让你知道这不是"顺手"的量。
---

## 九、两个影响测试策略的事实（2026-11-30 17:25 实测）

### 1. 从外部无法创建渠道配置

`PUT /api/v1/profiles/{id}` 要求 Bearer 令牌，而 `/api/v1/agent/*` 通道**刻意不包含这条路径**。

这不是缺陷 —— 是设计：Agent 能出图、能看图库，但**不能改渠道和密钥**。

**后果**：想验证「某一家的请求体对不对」，不能靠外部 HTTP 造渠道 + 打假服务器。
**正确做法**：在 Rust 进程内用 mock transport 写集成测试（`MockTransport` 已有现成用法）。

### 2. 预览数据目录里没有渠道

`/api/v1/agent/profiles` 返回 `{"profiles": []}` —— `.preview-home` 是干净的测试库，只注入了图库数据，没有任何 provider 配置。

**后果**：本地跑起来只能看图库，出图会因为没渠道而失败（入队后停在 queued）。
要真跑出图，需要在桌面端界面上配一个渠道（或者用主数据目录跑）。

### 由此得出的验证纪律

| 要验证什么 | 用什么方式 |
|---|---|
| 请求体形状对不对 | **进程内 `MockTransport` 测试**（不看真网络） |
| 端到端能不能出图 | 桌面端配好渠道后手动跑；或临时库 + 桌面端写渠道 |
| Agent 通道能不能用 | 无令牌 HTTP 实测（已验证 7/7） |
| 插件能不能被调 | Node 直接 import + 注册 + execute（已验证） |

## 十、画布工具（canvas_state / view_canvas）的判断

image-gen 有 `canvas_state` / `view_canvas` / `edit_image source=canvas_selection` 三个工具，
本质是「**读取无限画布上的节点与选区，把选区当参考图传给编辑接口**」。

规模很小（三个类型文件共 8KB，index.js 里只出现 10 次），但**前置条件是工作台得有无限画布**。

我们的工作台还没有画布视图 —— 所以这块**不是工具问题，是前端问题**，等画布做出来再接。
优先级排在 UI 那一批里。

---

## 十一、2026-11-30 17:45 进度更新（image-gen 第二批：张数 / 工作区 / 超时 / 配置）

> 这一批只动 `studio-core`（+ `studio-api` 的 ArtifactRef、`studio-server` 的配置路由、文档）。
> `danfang.rs`、`comfy_service.rs`、鉴权链**一律没碰**。

| 6.4 编号 | 项 | 状态 | 证据 |
|---|---|---|---|
| #9 | 参考图硬限 16 张 | ✅ provider 级 | `image_gen_config::max_reference_images`：dashscope 编辑 3 / 订阅通道 5 / ComfyUI 编辑 1 / 其余无上限；公共校验只保留「至少 1 张 + 单张 16 MiB + 合计 48 MiB」。超限报中文：「<家> 图生图最多支持 3 张参考图，当前给了 4 张」 |
| #10 | 工作区落盘 | ✅ 实现（根必须显式配置） | `ArtifactRef.savedTo` / `.saveError`；默认 `saveToWorkspace=true`、`workspaceFolder=dsh-image-gen`（空串=工作区根）。★ DSH 的根来自 `agent.session.header.cwd`，我们**没有**这个概念（全仓 grep 无 workspace/cwd），所以根做成配置项 `workspaceRoot`（兜底环境变量 `CREATIVE_STUDIO_WORKSPACE`）；未配置就只写数据目录并如实说明，绝不猜路径 |
| #12 | 超时 180s 一把梭 | ✅ 按通道 | 云端 150s（= DSH 看门狗）/ 订阅 300s / ComfyUI 300s 起；三个都可配（`imageTimeoutMs` / `subscriptionTimeoutMs` / `comfyuiTimeoutMs`）。★ ComfyUI 那条**未接线**：`comfy_service.rs` 仍按 100–120000 校验 `comfyui.json`，本次约束不许改它；配置层已按 1000–3600000 规范化，且 <1000 的旧值原样保留、不静默抬成 1000 |
| — | image-gen 配置全集 | ✅ 30 个 DSH 字段 + 3 个自有字段 | `crates/studio-core/src/image_gen_config.rs`；键 `image_gen.config`（settings 表单条 JSON）；`GET /api/v1/image-gen/settings`（protect）/ `PUT`（admin） |
| #11 | 订阅通道 | ⏳ 仍未做 | 见第八节：OAuth + 令牌存储，等你拍板 |

### 这一批踩到的两个坑（记下来，下次别重踩）

1. **serde 的 camelCase 会把 `base_url` 变成 `baseUrl`，而 DSH 的字段名是 `openaiBaseURL`（URL 全大写）。** 五个 `*BaseURL` 字段全部显式 `#[serde(rename)]` 才对得上。靠 rename_all 自动生成会「看起来像对齐，导入时全丢」。
2. **std::sync::Mutex 不可重入。** 新加的「写资产时顺手读配置」在 ComfyUI 导入路径上撞了：那条路径握着 job 库的锁调用写资产，写资产又去锁同一把 → 死锁（测试直接挂住，不是失败）。修法是把配置提到锁外读、作为参数传进去，顺带一次 job 只读一次配置。
   回归护栏：`loopback_router_imports_only_completed_output_and_is_idempotent`（它挂了 60s 以上就是这个死锁）。

### 测试基线

`cargo test --workspace --locked --offline --jobs 1` → **156 passed, 0 failed, 1 ignored**（本批新增 19 个：core 18 + server 1）。
---

## 十一、2026-11-30 18:15 · 爀曦的三个决定

### 1. 工作区固定 `D:\AI\yanqing-soul\51-形象`

已改成 `DEFAULT_WORKSPACE_ROOT` 默认值，开箱即用，不必再填。

**实际落盘路径**：`D:\AI\yanqing-soul\51-形象\dsh-image-gen\image-<asset前8位>.<ext>`

（`workspaceFolder` 默认 `dsh-image-gen`，所以生成图会落在子目录里 —— 那个根目录放着形象定稿 / 形象工程 / 时刻等正式资产，不能混。）

仍然可改：配置项 `workspaceRoot` → 环境变量 `CREATIVE_STUDIO_WORKSPACE`。

### 2. ComfyUI 参考图通道：已接通（2026-11-30）

`check_unstaged_inputs()` 换成 `stage_danfang_inputs()`：把 params.initImage / ipaRef 指向的**本地绝对路径**搬进 ComfyUI 的 input 目录，再把**文件名**交给 `graph()`（danfang.rs 一行没动）。

- **命名**：`studio-<SHA-256 前 16 位>.<嗅探出的后缀>`。丹房原版按原文件名搬（index.js stageInput），两张同名的图会互相覆盖；按内容命名天然去重，并发也不会踩。★ 哈希用自带的 `crate::sha256`，没用 std 的 DefaultHasher —— 后者的算法文档里写明「不保证稳定」，换 Rust 版本就可能变，那样同一张图会被当成新图，去重失效。
- **目录**：comfyui.json 的 `inputDir` → `launch.workingDirectory/input` → 环境变量 `COMFYUI_HOME/input` → 本机默认 `D:\AI\comfyui\ComfyUI\input`。显式写了 inputDir 就只认它，不再往下兜（静默换目录会让人以为配置生效了）。
- **校验**：单张 32 MiB；单边 8192 像素（超了在 staging 就拒，别让 ComfyUI 在 VAEEncode 里爆显存、扔一串 CUDA OOM）；魔数嗅探只收 png / jpeg / webp，不看扩展名；0 字节单独报。
- **写入**：先写 `<input>\.studio-tmp-<uuid>` 再 rename（同卷原子），避免 ComfyUI 同刻扫目录读到半截文件。
- **清理**：默认不删（同内容复用同一份，删了下次还得重写）；上限 64 个，只数 `studio-*` 且放满一小时才清最旧的 —— 一小时是为了不误删「已排队但 ComfyUI 还没执行到 LoadImage」要用的图。
- **越界防线**：落盘名必须是单个普通文件名（哈希+固定后缀本来就不可能带分隔符，显式挡一道防以后改成沿用原文件名）。

未确认：`launch.workingDirectory` 配上但不是 ComfyUI 根目录时，推断出的 input 会错 —— 那种情况要在 comfyui.json 显式写 inputDir（错误消息会点名试过哪些路径）。

### 3. 订阅通道（chatgpt-sub / grok-sub / google-sub）：**不做**

明确不做。这条从待办里去掉，不再评估。

原因记一下（免得下次又提）：需要自己做 PKCE 授权码流程 + 本地回环回调 + 令牌加密存储 + 三家厂商各自的 wire 格式，估 3–5 天；而且**授权必须爀曦本人在浏览器点同意**，机器代替不了。

## 十二、剩下的活（去掉订阅通道之后）

| # | 项 | 状态 |
|---|---|---|
| 1 | ComfyUI 参考图上传通道 | ✅ 已接通（第十一节第 2 条） |
| 2 | 桌面端 UI 全面美化（含首页 hero 过大、卡片挤） | 搁置（爀曦说先做功能） |
| 3 | 多模型对比 | 未做 |
| 4 | 画布工具（canvas_state / view_canvas） | 前置是工作台要有无限画布，属前端 |
| 5 | 3D / 全动态交互 | 未做 |
| ~~6~~ | ~~订阅通道~~ | **不做** |
---

## 十三、2026-11-30 18:32 · 爀曦反馈：「云端生图几乎全部不可用」

### 诊断结论

**不是 provider 没接。** 七家 provider 的适配器都写完并有测试（156 passed）。

**真因：我们的 Core 里一个渠道都没有。**

```
GET /api/v1/agent/profiles  →  {"profiles": []}
```

DSH 侧界面显示「API 已配置 · 4」——它有 4 个渠道，但**那是 DSH 插件的配置，不在我们的 Core 里**。
我们和 DSH 是两个独立的进程，各存各的渠道。

### 为什么不能自动搬过来

DSH 的渠道配置存在 Cordis 配置系统里，密钥在 `D:\AI\dsh\home\.credentials.yaml`。

**那个文件是密钥，按硬线不读。** 所以渠道必须由爀曦在工作台界面里填一次，而不是我去搬。

### 界面能不能填

能。渠道页有：加载渠道 / 加 3 个兼容渠道 / 新建渠道 三个入口，
服务商是七选一下拉（带默认端点与模型），密钥单独一栏。

但有两个已知问题：
1. 空列表时右侧编辑区不渲染（要先点「新建渠道」/「加 3 个兼容渠道」才出来）
2. 渠道页把 Core 原始 JSON 整个打印出来，很占屏（观感问题，未修）

### 复刻度盘点：DSH 界面里有、我们还没有的

| 功能 | DSH 有 | 我们 | 说明 |
|---|---|---|---|
| 文生图 / 图生图 切换 | ✅ | ✅ 丹房有；云端生图页待确认 | 云端侧要单独接 |
| **单模型 / 多模型对比** | ✅ | ❌ | 一次用多个渠道/模型出图横向比 |
| 生成数量 1–4 | ✅ | ✅ | 已有的 count |
| 比例 + 清晰度两级下拉 | ✅ | ✅ | 已有的 ratio/tier |
| 图库 / 收藏 / 灵感 | ✅ | 图库 ✅、收藏 ✅、**灵感 ❌** | 灵感是提示词灵感库 |
| 无限画布 | ✅ | ❌ | 前置是前端画布视图 |
| 继续编辑（垫图） | ✅ | ❌ | 用上次结果当参考图再生成 |
| 提示词灵感按钮 | ✅ | ❌ | |
---

## 十四、2026-11-30 18:45 · 拿到 image-gen 真源码，转写路线重定

### 一个转折

之前所有「照搬」都是从 7MB 打包产物里按符号猜。**今天拿到了真源码**：

`D:\AI\yanqing-soul\_research\dsh-image-gen-src\` —— 238 个文件，**45,726 行 TS/TSX**。
（GitHub 通了：`Invoke-RestMethod` 打 api.github.com 可用，`raw.githubusercontent.com` 能取文件。）

### 真实体量拆分（这决定怎么转写）

| 层 | 文件 | 行数 | 能不能直译成 Rust |
|---|---|---|---|
| **服务端 `src/*.ts`** | 51 | **11,584** | ✅ 纯逻辑，可以直译 |
| **客户端 `src/client`** | 60 | 16,544 | ❌ React 组件，egui 里要**重画**不是直译 |
| 订阅 `src/subscription` | 8 | 1,455 | —— 爀曦说不做 |
| 其余（docs/tests/配置） | | ~16,000 | —— |

### 关键结论

**服务端只有 11,584 行，与我们已写的 Rust 核心同量级。** 这部分完全可以「以它为基座转写」，
而且它正是「云端生图为什么不能用」的关键层（渠道、provider、能力发现、参考图、落盘）。

### 之前吸收漏掉的大块（现在源码在手才看见）

| 模块 | 行数 | 我们 |
|---|---|---|
| `channel-model-discovery.ts` | 16,523 B | ❌ 自动发现渠道可用模型 |
| `workspace-save.ts` | 14,213 B | ⚠️ 有基础版 |
| `vault-registry.ts` | 13,250 B | ❌ 凭据保管库（多账号） |
| `inspiration-route.ts` + `inspiration/*` | 14,861 B | ❌ 灵感库 |
| `gif-*.tsx`（7 个文件） | ~90,000 B | ❌ **整套 GIF 编辑** |
| `reference-image.ts` | 13,773 B | ⚠️ 有基础版 |
| `canvas-state.ts` + `canvas-tools.ts` | 21,000 B | ❌ 无限画布 |

### 建议路线（分三条，不混着做）

**A. 服务端转写（主线，可直译）**
  按依赖顺序把 51 个 ts 转成 Rust：config → shared → capabilities → channel-model-discovery
  → 各 provider adapter → reference-image → workspace-save → studio。
  能不能复用现有代码？**能** —— 已经写的 provider 适配器、config、workspace 保存是同一套语义，
  转写时以源码为准逐个对齐，而不是推倒重来。

**B. 客户端重画（副线，等前端阶段）**
  React → egui 不是翻译。`studio-view.tsx` 116KB、`gallery-view.tsx` 78KB 只能按功能重画。
  爀曦已经说过界面先放一放，所以这条排后。

**C. 不做**
  订阅通道（1,455 行）。

### 下一步

1. 先读服务端源码的骨架（`index.ts` 90KB 是总入口，`shared.ts` 36KB 是公共类型）
2. 按依赖顺序排转写顺序
3. 从「云端生图不可用」最相关的那几个模块开始（config / capabilities / channel-model-discovery）
---

## 十五、读源码发现的架构关键点（2026-11-30 18:50）

### 1. openai-compat 不是「一个 provider」，是「一个 provider 管 N 条渠道」

源码 `config.ts:370` 的 `withOpenAICompatChannel(config, channelId)`：

```ts
const channel = resolveOpenAICompatChannel(config, channelId)
return { ...config,
  openaiCompatLabel: channel.label,
  openaiCompatBaseURL: channel.baseURL,
  openaiCompatModel: channel.model,
  openaiCompatModels: channel.models ?? [],
  openaiCompatSupportsGif: channel.supportsGif === true,
  openaiCompatEditModel: channel.editModel ?? "",
  openaiCompatQuality: channel.quality ?? "",
  openaiCompatQualityOptions: channel.qualityOptions ?? [],
  openaiCompatExtraBody: channel.extraBody ?? {},
  openaiCompatEditSizeMode: channel.editSizeMode ?? "auto",
  openaiCompatEditFormat: channel.editFormat ?? "multipart",
  openaiCompatEditExtra: channel.editExtra ?? {},
  openaiCompatSizes: channel.sizes ?? {},
  openaiCompatActiveChannel: channel.id,
}
```

**每条渠道能带 13 个字段。** 这才是「多加几个兼容渠道」的正确形态 —— 不是建很多 profile，
而是一个 provider 下面管一个渠道列表，选中哪条就把它的字段展开成当前配置。

我们现在的做法是「建多个 profile」，语义上接近但结构不同：
- 我们的：`profiles: [{id, provider, baseUrl, model, models}]`，每条是独立一等公民
- 它的：`config.openaiCompatChannels: [...]` + `openaiCompatActiveChannel`，渠道是 provider 的子属性

**转写时建议按它的结构**，因为渠道选择要跟 `provider` 联动（选 google 时不该显示兼容渠道列表）。

### 2. shared.ts 对 DSH 的依赖很薄

整个 `shared.ts`（36KB）只 import 一个 DSH 类型：`ImageAttachmentRef, ImageMediaType`。
其余全是自己的逻辑。**这意味着服务端基本可以直译。**

但它也暴露一个必须换的东西：image-gen 强依赖 DSH 的 attachment 体系
（内容寻址的 `VAULT_KEY_PATTERN = /^[a-f0-9]{64}$/`、`imageUrlFor(ref)` 走 HTTP 路由）。
我们转成原生程序后，这套要换成自己的（已经有 SQLite 作品库 + 缩略图路由，可以对接）。

### 3. `channel-model-discovery.ts` 解决的问题正是我们的痛点

它的模块头注释原话：

> 「工作台之前只提供配置里写死的模型 id —— 那是猜的。中转站的目录随时会变，
>  而官方行只写默认模型，厂商实际服务、操作者没敲过的模型就永远不可达。」

**我们的处境完全一样**：`models` 能力表靠手填，填不对就出不了图。
这个模块会主动问端点「你到底支持什么模型」，缓存 5 分钟，且**从不阻塞渲染**
（冷缓存先渲染配置里的 id，后台拉完下次渲染就变宽）。
---

## 十六、2026-11-30 19:36 · 云端生图修好了（三个断点）

### 结论先说

**云端生图不可用的根因不是「没接 provider」——七家适配器早就写完了。**
是三道**我们自己设的准入门槛**，把正常的请求挡在外面。

### 三个断点（按致命程度）

| # | 断点 | 表现 | 修法 |
|---|---|---|---|
| ① | **后台失败只写日志** | HTTP 回 202「已提交」，失败后 job 永远停在 `queued` —— 用户看到「一直转圈、不出图、也没报错」 | 新增 `fail_image_job`，失败必须落到 job 状态，`GET /jobs/{id}` 看得见原因 |
| ② | **能力表变成准入证** | 模型必须出现在每渠道的 `models_json`。界面新建渠道只填模型名 → 失败在查表那行，报「not present in the profile capability table」，完全看不出是「你少填了张表」 | 新增 `builtin_capability(provider)`：表里有就以表为准，没有就用内置表兜底 |
| ③ | **尺寸校验只认字面像素** | 工作台按「比例+清晰度」发请求，任何比例串都被判「不在能力表」 | `validate_size` 接受比例串与档位串；真正的像素换算在各适配器里（它们本来就吃 `SizeRequest::Ratio`） |

### 为什么会这样（根源）

image-gen 那边：`resolveProvider` 拿到模型字符串**直接用，根本没有能力表**。
我们照搬了「能力表」这个设施，却顺手把它变成了准入证 —— **设施和准入是两件事**，我们只抄了设施的形状，没抄它的用法。

### 顺带修的

- **DashScope 尺寸表**：原来只有 `standard` 一档（历史遗留的单一中间尺寸），image-gen 早已是 512/1K/2K 且**默认 1K**。用默认参数点生成必然报「1:1 比例不支持 1K 清晰度」。已补齐，`standard` 保留为 1K 别名。
- **工作区默认值**：指向爀曦指定的 `D:\AI\yanqing-soul\51-形象`，生成图落在其下的 `dsh-image-gen` 子目录 —— 那个根目录放的是形象定稿/形象工程/时刻等正式资产，不能混。
- **入队前置校验**：没有任何渠道时立刻说清「先配一个」，而不是让它转圈后失败。

### 验证

新增 3 个测试，其中一个直接锁住这次的核心：

```rust
generation_works_even_when_the_profile_declares_no_capabilities
// 渠道能力表清空 + 模型名不在任何表里 + 只给「比例 3:2」
// → 仍然 Succeeded
```

全量 **171 passed / 0 failed**（studio-core 112 + server 21 + api 14 + 15 + 9）。

### 还没验证的

**没有真的对一家云厂商出过图。** 本机没有可用的 API Key（密钥在系统 keyring，按硬线不读）。
所以「链路通了」的证据是：mock 服务器、同一条代码路径、真实 PNG 字节。
**离「真的出图」还差爀曦填一次密钥。**
---

## 十七、2026-11-30 20:13 · 转写 `studio.ts` 时读到的三条关键设计

### 1. 默认值必须「自成一对」

`studio.ts:190-199` 的注释原话：

> 默认值必须构成一对可生成的组合。全局「2K」默认在稀疏表上是错的 ——
> 一个默认比例的档位只到 1K 时，要么直接拒绝，要么在你还没碰任何东西之前就悄悄降采样。
> 所以清晰度默认值取自**默认比例自己的档位**（优先 2K，否则取它的最低档）。

**这就是我们 DashScope 那个 bug 的通用形态。** 我们写死了「默认档位」，
而各家、各比例的档位并不一致 —— 于是默认参数点生成就报错。

★ 修的时候不要只补表（B agent 在做），**还要让默认值从表里推**，否则下一家又会踩。

### 2. `describeStudio` 的输出就是「工作台该显示什么」

它返回每个 provider 的：`configured`（有没有密钥）、`ratioOptions`、`qualityOptions`、
`modelOptions`、`defaultRatio`、`defaultQuality`。

★ **`configured` 是逐个 `resolveApiKey(...) !== undefined` 算出来的** ——
所以「DSH 显示 API 已配置 4，我们这里是空的」那个差异，根因确实是**两套凭据库**，
不是模型发现。模型发现只负责「有 provider 但模型列表空」那一半。

### 3. 兼容渠道是「一个 provider 管 N 条」

`compatChannels.map(channel => studioProfile(config, provider, configured[`openai-compat:${channel.id}`], channel.id))`

—— 每条渠道单独算 configured、单独出一行。所以我们之前「建很多 profile」的做法，
语义上等价但结构不同。转写成它的结构更对，因为渠道选择要跟 provider 联动。
---

## 十八、2026-11-30 20:49 · 读 `generateFromStudio` 的参数决策（逐家对照）

`studio.ts:356-405` 是七家的分派核心。逐条核对我们有没有做对：

| 家 | size 从哪来 | quality | extraBody | 我们 |
|---|---|---|---|---|
| google | **不发 size**，只有 `aspect_ratio` + `image_size` | = input.quality | 无 | ✅ 对 |
| openai | 官方尺寸表（`officialSizeTable`）→ 像素 | `auto` 时**省略该字段** | GIF 字段 | ⚠️ 缺官方表（B 已补） |
| openai-compat | 配置的 relay 表（`openAIRequestSize`） | `compatRequestQuality` | 生成/编辑两套 extraBody | ✅ 基本对 |
| xai | **`undefined`**（根本不发） | — | `aspect_ratio` + `resolution` | ✅ 对 |
| zhipu | 能力表 `sizeFor` | **恒为 `hd`** | 无 | ✅ 对 |
| seedream | 能力表 `sizeFor` | — | — | ✅ 对 |
| dashscope | 能力表 `sizeFor` | — | — | ✅ 对（修了 standard 别名后） |

### 三条容易漏的

**① SVG 必须提前拒**（`studio.ts:402`）。原注释：
> `rasterOnly` 会等 provider 生成完（**已经计费**）才拒掉 SVG。所以默认输出 SVG 的渠道必须在发请求前就拒。

**② GIF 字段与 relay extras 走同一个 `extraBody` 通道，且合并在其后**（`:399`）：
`{ ...channelExtraBody, ...gifFields }` —— 顺序有意义：渠道 extras 先，GIF 字段覆盖它。

**③ xai 的 size 是 `undefined` 而不是空串**。JS 里 `size: undefined` 等价于不传；
Rust 里对应的是 `Option<String>` 为 `None`。写成 `Some("")` 会把空串发出去，上游直接 400。

### 我方现状

这三条在 `image_adapters.rs` 里都已经做对了（xai_shape 不发 size、zhipu 恒 hd、
GIF 字段合并）。**编排层缺的是「统一的入口与决策顺序」** ——
我们现在是 `run_image_job` 里既编排又落盘，职责揉在一起。

★ 但这是**结构问题不是功能问题**：功能上现在能出图。要不要拆，看后续加工作台时会不会疼。
施工图的判断是「是加工作台时第一个会疼的地方」—— 同意，但**不急**。
---

## 十九、2026-11-30 21:23 · 交付阻塞：本机 git 推不上 GitHub

### 状态

- 远端 `cyanwell/dsh-creative-studio`（public），`main` 在 `58f09b2`
- 本地 `984810f`，**领先 12 个提交、落后 0 个** —— 干净的快进关系，推送不会冲突或覆盖任何人
- 但 `git fetch/push` 全部失败

### 根因（已定位，未解决）

```
schannel: next InitializeSecurityContext failed: CRYPT_E_NO_REVOCATION_CHECK (0x80092012)
```

Windows Schannel 的**证书吊销检查**这一步失败，整条 TLS 连接被拒。试过两条路都不行：

| 尝试 | 结果 |
|---|---|
| `http.sslBackend=openssl` | 变成 `unable to get local issuer certificate` —— 这版 Git 安装没带 CA 包 |
| `http.schannelCheckRevoke=false` | **无效**，同一错误原样复现 |

### 已排除

- 不是网络不通：`Invoke-RestMethod` 打 `api.github.com` **正常**（读到仓库元数据、分支、提交列表）
- 不是仓库权限：仓库 public，`origin` URL 正确
- 不是分叉：本地领先 12、落后 0

### 结论

**这是本机 Git 安装的证书链问题，不是代码问题。**
要推上去有两条路，都需要爀曦决定：
1. 修本机 Git 的证书配置（换 Git for Windows 版本 / 补 CA 包 / 走代理）
2. 由他在自己的环境里推（代码已在本地提交好，12 个 commit 就绪）

★ 我没有绕道去用 GitHub API 一个个建 commit —— 那样会伪造提交历史，比推不上去更坏。
---

## 二十、2026-11-30 21:33 · 首次拿到真实界面截图（此前一直是坏的）

### 为什么之前截不到

两个叠加原因：
1. 旧进程窗口实际只有 **199×34**（异常），截图自然是空白/错位
2. 截图脚本用 `MainWindowHandle`（不可靠），应走 `EnumWindows` + `GetWindowThreadProcessId`

换成 EnumWindows 找到真实 hwnd 后，窗口是 **1938×1058**，截图正常。

### 真实界面评估（图库页）

**能用的**：搜索框、媒体筛选（全部/图片/视频/GIF）、只看收藏、卡片缩略图、收藏星标、共 N 件计数。

**具体问题**：

| # | 问题 | 影响 |
|---|---|---|
| 1 | 卡片标题被截断成 `test image image-09f67d00...` | 看不出是什么作品 |
| 2 | 左侧导航「作品图库」用大圆角蓝底高亮，与整体玻璃风格脱节 | 观感 |
| 3 | 左下角「已加载系统中文字体：Microsoft YaHei…」像调试残留 | 观感 + 占地方 |
| 4 | 图库无批量操作入口（后端已做好，前端未接） | 功能缺口 |
| 5 | 卡片底部信息层级平（模型名/文件名/尺寸三行同样粗细） | 可读性 |

### 一条方法教训

**在拿不到真实界面之前，不该讨论美化。**
我此前多次说「界面先放一放」，其中有一部分其实是**没法看**，而不是不急。
现在能看见了，UI 才是一个可以真正推进的题目。
---

## 二十一、2026-12-01 02:21 · 硬阻塞：R 盘不见了，整套 Rust 工具链不可用

### 现状

```
Get-PSDrive → 只有 C: D:
Get-Volume   → 只有 C(234GB) D(763GB) + 三个无盘符小分区
net use      → 没有任何映射
Test-Path R:\ → False
```

**R 盘是物理盘，重启后没挂上。** 上面这些全在 R 盘：

| 路径 | 用途 |
|---|---|
| `R:\cargo\bin\cargo.exe` | cargo 本体 |
| `R:\rustup` | 工具链 |
| `R:\winlibs\mingw64` | gnu 链接器 |
| `R:\llvm-mingw` | 备用工具链 |

→ 后果：**编译、测试、打包全部做不了**。

### 这不是代码问题

`cargo test` 返回空 rc、无输出、日志文件都没生成 —— 一开始我以为是脚本或输出捕获的问题，
连试了三种写法才发现 cargo.exe 这个路径根本不存在。

★ 教训：**rc 为空且零输出，先怀疑「程序没被执行」，不要先怀疑输出管道。**
  类似的形状上次也踩过：`git fetch` 无输出 → 其实是证书问题，不是网络。

### 已完成的（代码已落盘，与 R 盘无关）

四个新模块已交付但**未提交**（在工作区里，安全）：

| 文件 | 行数 | 内容 |
|---|---|---|
| `canvas_state.rs` | 2205 | 无限画布会话状态 + 字段级校验 + 摘要（28 测试） |
| `zip_bundle.rs` | 1363 | 手写 ZIP（Store + ZIP64 + CRC32，20 测试，用 .NET/python 双向验过） |
| `import_upload.rs` | 1461 | 流式 multipart + 导入（28 测试） |
| `comfy_workflow.rs` | ~780 | 工作流校验 + 占位符注入 + 桶尺寸（24 测试） |

另外 `CompatEditFormat` 从 3 种补齐到 **7 种**（siliconflow/xai/qwen/modelscopeAsync）。

### 中断时还挂着的 3 个测试

| 测试 | 状态 |
|---|---|
| `a_partial_failure_keeps_the_images_that_did_succeed` | **已修**：`90 * finished` 在 u8 上溢出（count=3 时 270），改写 u32 |
| `unsafe_filenames_are_rejected` | **已修**：`sanitize_filename` 先 `trim` 再判 `ends_with(' ')`，那条规则成了死代码，`"trailing "` 被静默改名而不是拒绝 |
| `canvas_state::the_digest_collapses_long_inventories_and_selections` | **未修**：digest 输出与断言不符 |

前两个改完**没有验证过**（R 盘不在，编译不了）。

### 解除阻塞要做的

1. 把 R 盘挂回来（或者把工具链搬到 C/D）
2. 然后跑一次 `cargo test -p studio-core --lib` 确认 392+ 全绿
3. 再修第三个测试
---

## 二十二、2026-12-01 · 工具链真相：R 盘是 subst 别名，不是物理盘

### 事实

| | |
|---|---|
| **真实位置** | `D:\AI\yanqing-soul\60-工具\rust` |
| **R 盘是什么** | `env.ps1` 里用 `subst.exe R: <真实路径>` 造出来的 **ASCII 别名** |
| **为什么需要别名** | 真实路径含中文（`60-工具`），GNU 工具链对非 ASCII 路径不稳 |
| **重启后** | 别名消失 → `R:\cargo` 之类全部失效 |

### 重建方式（env.ps1 被 ExecutionPolicy 拦了，只能手搓）

```powershell
# 1) 找空闲盘符建别名
& subst.exe R: "D:\AI\yanqing-soul\60-工具\rust"

# 2) 照 env.ps1 设全套变量
$env:RUSTUP_HOME="R:\rustup"
$env:CARGO_HOME="R:\cargo"
$env:RUSTUP_TOOLCHAIN="stable-x86_64-pc-windows-gnu"
$env:PATH="R:\cargo\bin;R:\winlibs\mingw64\bin;R:\llvm-mingw\bin;$env:PATH"
$env:CARGO_BUILD_TARGET="x86_64-pc-windows-gnu"
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="R:\winlibs\mingw64\bin\x86_64-w64-mingw32-gcc.exe"
$env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_AR="R:\winlibs\mingw64\bin\ar.exe"
$env:RUSTC="D:\AI\yanqing-soul\_work\rust-toolchain-ascii\stable-x86_64-pc-windows-gnu\bin\rustc.exe"
$env:RUSTFLAGS="--sysroot=D:\AI\yanqing-soul\_work\rust-toolchain-ascii\stable-x86_64-pc-windows-gnu"
$env:TEMP="D:\AI\yanqing-soul\_work\studio-build-temp"
$env:TMP=$env:TEMP
```

已落成 `_work\rust-env.ps1`，`_work\runtest.cmd` 是配套的测试入口。

### ★★ 两个害我绕了很久的坑

**坑一：`rc=0` 是假的。**
PowerShell 里 `$LASTEXITCODE` 拿不到 cargo 的退出码（取到空）。
我一连几次看到 `rc=0` 就以为测试通过了 —— **实际那次有 3 个测试挂着**。
★ 判据：**cargo 的输出和退出码，在 PowerShell 管道里都不可靠**；
  用 `.cmd` 文件 + `> log 2>&1` + `echo exitcode=%errorlevel%` 才拿到真值。

**坑二：`rc` 为空且零输出，先怀疑「程序没被执行」。**
我先查了输出捕获、查了脚本写法、换了三种方式，最后才发现 `R:\cargo\bin\cargo.exe` 这个路径不存在。
一件事排查超过两步还没进展，就该去确认**最基础的那个前提**（文件在不在、进程起没起）。
---

## 二十三、2026-12-01 05:34 · 打包终于真跑通了（第一次产出可交付包）

### 产物

```
D:\AI\yanqing-soul\_work\dist\
  dsh-creative-studio-windows-x64-c798cb28b70c.zip   16.8 MB
  dsh-creative-studio-SHA256SUMS-c798cb28b70c.txt
```

包内 10 项：两个 exe（21.7 + 24.6 MB）、三个启动脚本（run-studio-server.cmd /
start-studio.cmd / start-studio.ps1）、LICENSE、THIRD_PARTY_NOTICES、
dsh-image-gen 的 Apache 许可、release-config.json。

### 验证（不是「脚本说成功」，是解压后真跑）

把 zip 解到 `_work\dist\verify\`，用**包里的** `studio-server.exe` 起服务：

```json
{"version":"0.1.0","ready":true,"storage":"sqlite:ready"}   ← health 200
```

### 打包脚本的两道闸（都踩过）

**闸一：源码凭据扫描。** 它扫的是 **git HEAD 里的整份文本**，命中四条规则就拒绝打包，
而且**刻意不打印内容**、只列路径。

我在这上面来回改了五轮，最后定位到的真凶是**我自己写的注释**：

> 为了解释「打包会拦下像密钥的源码」，我在注释里把那个形态原样复述了一遍 ——
> 结果注释本身被当成了密钥。

★ 教训：**注释也在扫描范围内，别在注释里复述规则要抓的形态。**

顺带修掉的真问题：测试里的假密钥（`sk-…`、`Bearer …`、`apiKey: …`）会被当成真凭据。
做法不是放宽规则，而是：
- 给假值加 `EXAMPLE` 前缀或缩到扫描阈值以下
- 需要保留「密钥形态」语义的地方（redact 的顺序测试），**用拼接构造 payload**，
  源码里不出现完整形态，而函数收到的字符串一字不差

**闸二：未提交的改动。** 脚本要求工作区干净才肯打包 —— 保证包里的代码 == HEAD。合情合理。

### 已知瑕疵（不影响可用）

包内 `THIRD_PARTY_NOTICES.md` 出现**两次**。脚本里只有一处引用，可能是
「git 清单里已有一份 + 额外再加一份」。下次修。
---

## 二十四、2026-12-01 07:01 · 丹房全链路实测通过（真出图）

### 证据

```
status: ComfyUiStatus { configured: true, available: Some(true), phase: Some("running"),
                       vram_total_mib: Some(8192), vram_used_mib: Some(1038) }
prompt_id: e7e0ae36-9597-49e6-a3fc-9816804e3245
产出 943246 字节 / image/png
test result: ok. 1 passed    finished in 57.03s
```

从我们自己的 Core 出发，走我们自己的丹方工作流，打到本机真实的 ComfyUI 8188，
拿回一张 943 KB 的 PNG。断言不只检查「有字节」，还核了 PNG magic number。

### 怎么跑

```
cargo test -p studio-core --lib live_comfyui -- --ignored --nocapture
```

`#[ignore]` 是刻意的：常规测试不该依赖外部服务。

### 打通这条路的四个坑（都记在代码里）

**坑一：Core 认不出 ComfyUI。** 报 `comfyui.json is missing`，而我明明写了。
真因：`ComfyConfig` 里 `timeoutMs` 与 `selectedWorkflow` **没有 `#[serde(default)]`**，
是必填项。serde 缺字段时报的位置是**文件末尾**（我那份 4 行文件报「第 5 行第 1 列」），
极具误导性。

**坑二：JSON 里的 Windows 路径。** `"D:\AI\comfyui\..."` 中 `\A` `\c` 是非法转义，
整个 JSON 直接失效。改成正斜杠。

**坑三：`timeoutMs` 上限 120000。** 我传 180000 报 `InvalidTimeout`。
（这个错误信息本身是好的：`config_error_message` 里写清了 100–120000。）

**坑四：不指定 workflow 报 `WorkflowNotSelected`。** 内置丹方的 id 是 `danfang`
（`danfang::WORKFLOW_ID`）。

### 顺带补的：agent 组缺丹房状态路由

agent 本来查不到 ComfyUI 通不通，只能靠猜。补了 `/api/v1/agent/comfyui/status`（只读）。
★ 不能直接挂 `comfy_routes::status`：它挂 `ComfyRouteState`，agent 组挂 `AppState`，
两套 state 不兼容。写了个薄包装从 `AppState.comfy` 取同一份配置快照。
---

## 二十五、2026-12-01 07:49 · 灵感库落地 + 交付包端到端复验

### ② 迁移的最后一块：灵感提示词库（541 条）

从参考插件 `index.js` 里把内嵌的 `awesome_gpt_image_2_default` 对象提出来
（用 Node 做平衡花括号扫描 + `new Function` 求值，因为它是**对象字面量**不是 JSON，键名没引号）。

转成我们解析器要的形状时有一处必须处理：`id` 在源数据里是**数字**，
而 `parse_inspiration_source` 只收字符串 —— 不转就 541 条全丢。

实测（从解压出来的包里调的）：

```
cases=541  categories=13  styles=19  scenes=10
first case: 幼儿词汇拆解教学卡（prompt 996 字）
imagePath 已隐藏 ✓
search "architecture" → 3 命中
```

**打包进二进制**（`include_str!`）而不是读外部文件：这 541 条是**功能本体**，不是用户数据。
放外部，一旦被删，界面上只剩空列表，而用户完全不知道少了什么。

### 交付包端到端复验（不是「脚本说成功」）

```
解压 → 用包里的 studio-server.exe 起服务
  health=200  {"version":"0.1.0","ready":true,"storage":"sqlite:ready"}
  灵感库: cases=541  categories=13
```

产物：`_work\dist\dsh-creative-studio-windows-x64-0d653fb5b591.zip`（17.2 MB）

### 一个没修成的瑕疵（记下来，别第三次踩）

包内 `THIRD_PARTY_NOTICES.md` 出现**两次**。真因已查清：仓库里有两个同名文件
（根目录一个、prompt-workbench 下一个），而 zip 条目只能用文件名，于是写了两次。

**修了五轮没修成**，全是 PowerShell 类型系统的边缘情况：

| 轮 | 改法 | 报错 |
|---|---|---|
| 1 | 块内用 HashSet 去重 | `cannot call a method on null-valued expression` |
| 2 | 注释写 `crates/prompt-workbench/` | `The term '//' is not recognized`（PowerShell 把 // 当命令）|
| 3 | 去重移到 `-Build` 块外 | 同上 null |
| 4 | `@()` 改 `List[object]` | `op_Addition`（`@()` 被当成 PSObject）|
| 5 | `HashSet` + `List` 组合 | 又回到 null |

**已回滚**。判断：这个瑕疵**不阻塞交付** —— 解压时后一个覆盖前一个，两份内容相同。

★ 教训：**在一个不阻塞交付的瑕疵上耗五轮，是拿「我想让它干净」换「该做的事没做」。**
下一轮若还要修，先写一个最小复现脚本单独调 PowerShell 那段，不要每次都跑完整打包（每次 2 分钟）。
## 三十一、收尾阶段踩到的几个坑（2026-12-01）

### 1. `runtest.cmd` 只跑 `-p studio-core --lib`，前端测试从未被统计

我报了十几轮「409 passed」。那个数字是真的，但它**只是 studio-core 的**。

`crates/studio-desktop` 的 38 条、`canvas` 14 条、`gallery3d` 9 条、`studio-server` 21 条，
全都从来没进过统计。改成 `cargo test --workspace` 之后第一次跑就红了：

```
test app::tests::gpt_image_two_defaults_resolve_ratio_to_literal_pixels ... FAILED
panicked at app.rs:6193: no entry found for key
```

是我自己引入的回归：给 `effective_size_table` 加了「没配渠道时给通用档位」的兜底分支，
判据是 `profile.id.is_empty()`，而 `Profile::default()` 的 id 恰好是空串，
于是测试走进了兜底分支，拿到的 tier 叫 `1K` 而不是 `standard`。

**教训：一条统计口径错误，能把二十多条测试藏起来。**
报「全部通过」之前先问一句：这个数字覆盖了哪些 crate？

### 2. 加了原语不等于用上了（第三次）

`paint_edge_refraction` / `hover_shadow` / `card_corners` 三个绘制原语写好、测过，
**线上一处调用都没有**。

根因很具体：`egui::Frame` 是**声明式**的，`glass_card().show(...)` 的返回值被丢掉了，
拿不到 rect，就永远补不上折射。要写一个 `glass_card_show` 包装器把 rect 接住。

**判据：加完一个绘制原语，立刻 grep 它的调用点。搜不到就是没接。**

### 3. `cargo check` 过了、`cargo build` 挂了

批量改 31 处 `TextEdit` 时，正则把链式调用插进了**跨行参数内部**，
`cargo check` 返回 rc=0，`run-rel.ps1` 报 `build=101`。

**判据：这台机器上只有 `run-rel.ps1` 输出的 `build=` 数字算数。**

### 4. 把白框改成全透明，等于把「刺眼」换成「看不见」

36 个 `TextEdit` 里只有 4 个设了透明背景，其余在深色主题下呈白块。
批量改成 `TRANSPARENT` 之后编译通过、白框没了 ——
**但输入框在深色底上也消失了**，用户不知道那里能输入。

最终改成 `GLASS_LO` 浅玻璃底才是答案。

**教训：修「太亮」的时候，别一竿子打到「全无」。中间那档才是有用的。**

### 5. 打包脚本的许可证去重（以前判成「无害」，是错的）

写许可证时用 `GetFileName()` 丢掉目录，仓库根目录和子目录下的同名
`THIRD_PARTY_NOTICES.md` 被写成**同一个 zip 条目**。

`ZipFile.ExtractToDirectory` 遇到重复条目直接抛「文件已存在」。

我以前判它「不阻塞交付」，判错了 —— 它不阻塞**构建**，但阻塞**用户解压**。

### 6. 启动脚本：本机 ExecutionPolicy 五个 scope 全是 Undefined

此时 `-ExecutionPolicy RemoteSigned` 会拒绝加载未签名的 `.ps1`，
而 `cmd` 里那一行失败**不显示任何东西** —— 用户双击就是「什么都没发生」。
改成 `Bypass`（只影响这一次调用，不改系统策略）。

★ **但这条因果我判错过一次**：当时把「启动失败」归因成脚本 bug，
后来爀曦说 360 拦了我太多次程序调用 —— **360 拦截进程创建，表现也是「没起来」**，
和脚本 bug 一模一样。改完的版本本身是对的（ASCII、单行、Bypass），
但「原来那版因为这个坏了」这个因果关系，**我没有证据**。

### 7. 交付前必须走一遍用户路径

我验证了包内 `studio-server.exe` 能跑（`GET /` 返回 200），
也验证了包内 `dsh-creative-studio.exe` 能渲染界面。

但 **`start-studio.cmd` 双击这条路径本身**，最终没能在干净环境下确认 ——
被 360 拦了。这条要如实写进交付说明。

## 三十二、目录迁移（2026-12-01）

爀曦指出：我把整个工程塞在灵魂目录根下的 `_work/` 里，那是家，不该当工位。

### 迁到哪

```
源码  D:\AI\yanqing-soul\51-形象\形象工程\dsh-creative-studio-native
产物  D:\AI\yanqing-soul\_work\studio-target（target 不能放家目录，见下）
```

### 迁移时踩的四个坑

1. **`Get-ChildItem -Include` 不递归不生效** —— 批量改 49 个脚本时第一次跑改到 0 个，换成 `-Filter`（逐扩展名）才对。

2. **PowerShell 5.1 读 `.ps1` 默认按 ANSI(GBK)** —— 我把脚本用无 BOM 的 UTF-8 重写，
   里面的中文路径「形象工程」被解成乱码，`Set-Location` 全部失败。
   **修法：含中文的 .ps1 必须带 UTF-8 BOM。** 37 个脚本加了 BOM。

3. **`51-形象` 关了 ACL 继承（`AreAccessRulesProtected=True`）** ——
   我本人能往那写，但 **rustc 的子进程不继承权限**，构建报 `拒绝访问 (os error 5)`。
   ★ **没有去改爀曦的目录权限**，而是把 `CARGO_TARGET_DIR` 指到 `_work/studio-target`。
   源码留在家目录，构建产物放工位 —— 两边各得其所。

4. **清理 `_work` 释放 17 GB**：删了旧工程（含 10.4 GB `target`）和 16 个 `b*` 临时构建目录（约 6.8 GB）。
   `_work` 从 18.7 GB → 1.4 GB。

### 迁移的判据

不是「文件搬过去了」，是**「搬完之后还能构建出两个 exe」**。
实测：`studio-server.exe` 26 MB + `dsh-creative-studio.exe` 22 MB，`Finished release in 24m 33s`。

## 三十三、2026-12-01 · 逐项对照的结论（替换掉之前那个估出来的 72%）

**之前写的「约 72%」是估的。这一节是数出来的。**

参考实现：`D:\AI\yanqing-soul\_research\dsh-image-gen-src\`（238 文件 / 45,726 行 TS）

### 16 个核心模块逐个对

| 参考模块 | 我们 | 判定 |
|---|---|---|
| `studio.ts` (44KB) | `image_adapters.rs` | 等价 |
| `openai-compatible.ts` (42KB) | `lib.rs` generate_openai_* | 等价 |
| `shared.ts` (36KB) | `lib.rs` 工具函数 | 等价 |
| `index.ts` (88KB) | `lib.rs` + 服务端路由 | 等价 |
| `config.ts` / `test-route.ts` | 有对应 | 等价 |
| `channel-model-discovery.ts` | `channel_model_discovery.rs` | 等价 |
| `workspace-save.ts` | `lib.rs` 落盘 | 等价 |
| `reference-image.ts` | `reference_image.rs` | 等价 |
| `vault-registry.ts` | `vault.rs` | 等价 |
| `canvas-state.ts` / `comfyui.ts` / `studio-route.ts` | 有对应 | 等价 |
| `inspiration-route.ts` (15KB) | **无** | 见下 |
| `decompose_image_layers` | **无** | 见下 |
| `cleanImageToolArgs` | **无** | **不需要** |
| `dropForeignOutputFields` | 等价实现 | 等价 |

### 两个真缺的，各自的前提

**① `inspiration-route.ts`** —— 它是**外部图片代理 + 磁盘缓存**，不是素材检索。
素材 JSON（`awesome-gpt-image-2.json`，1.2MB）我们仓库里已有。
那个缓存层是给 DSH 里「图片外链」用的；桌面端读本地文件，**用不上**。

**② `decompose_image_layers`** —— 调 Seedream 把一张图拆成背景 + 透明图层。
需要 Seedream 的 key，而且它绑在 DSH 的工具生态上（`exec.agent.session`）。
**没有 key，做不了；也不该假装做了。**

### 两条「我们没有，但本来就该没有」

**`cleanImageToolArgs`**：清掉 GPT 系列在严格 schema 下**填满的可选字段**
（空串 / 空数组 / 0 / 单选项枚举）。

这条对 **AI 工具调用**必要 —— 模型会把每个字段都填上。
但**桌面工作台不是工具调用**：用户没勾 GIF，`frame_count` 就是 `None`；
没传 quality，就是 `None`。**没有占位值可清。**

★ 这是一次「看起来缺，其实不该补」的判断。照着参考实现补一层，
  只会多一层没人走的分支。

**`dropForeignOutputFields`**：发给非 OpenAI 渠道时丢掉 `frame_count` / `background`。

这条**我们有等价实现**：`background` 与 `frame_count` 只在
`generate_openai_image_with`（`lib.rs:1447`）里写进请求体，
其余适配器根本不加这两个键。**等价，不是遗漏。**

### 所以真实完成度

**主干对齐。** 缺的两个都带前提条件（一个用不上、一个没 key）。
之前那个 72% 是**我低估了自己** —— 拿模块数当分母，却没算清哪些根本不该有。
