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
