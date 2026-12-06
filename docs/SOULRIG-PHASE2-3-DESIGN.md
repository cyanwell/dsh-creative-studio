# SoulRig Phase 2 & Phase 3 完整架构与验收设计

> **状态**：已对齐定案（2026-12-05）  
> **目标**：完成 **Phase 2（单图自动拆层端云协同引擎 + 热加载 `decomposer` 插件 + 真机拆活精绘砚青立绘）** 与 **Phase 3（将纯 Rust `studio-rig` 与真实活体 `*.soulrig` 装入 `AgentSoulNative.exe` 主舞台与伴随态）**，全链路闭环圆满交付。

---

## 一、Phase 2：端云协同单图自动拆层引擎

### 1.1 核心模块：`crates/studio-rig/src/decompose.rs`（100% 纯 Rust，MIT）
- **输入**：单张 PNG/JPEG/WebP 字节流 + `DecomposeOptions { project_name, mode, target_max_dim, manual_landmarks?, preset_id? }` + 可选云端盲区补全图集合 `CloudInpaintSet { face_clean?, eyes_sclera_clean?, hair_back_clean?, mouth_open_ref? }`。
- **Stage 1：前景去背与边缘颜色净化 + 动漫面部解剖定位**
  - 检测透明通道占比（`alpha == 0` 占比 `>= 8%` 直接判定为透明立绘，仅做边缘去溢净化；不透明图走外部本机 ONNX/Python 去背插件或纯 Rust 边界泛洪 + Lab 软抠图降级）；
  - `detect_anime_face_landmarks`：前景包围盒头部区暖肤色统计 + 最大脸廓连通域 → 脸内对称双峰定位左右眼框/瞳孔中心/半径 → 眉/鼻/嘴/颈/肩/发顶/左右发际线精准坐标（并输出可审计的 `AnimeFaceLandmarks`）。
- **Stage 2：云端 `gpt-image-2.6-sunburst` 并发定向盲区补全（由 `studio-server` 经 `StudioCore` 内部调度）**
  - 并行发起 3–4 路定向参考图编辑（复用用户已配置 DPAPI 渠道密钥，零明文泄露，单路独立超时容错）：
    1. `face_clean`：掀开额前刘海与侧发，补全完整额头、双眉、眼眶与颈肩皮肤；
    2. `eyes_sclera_clean`：保留五官与脸型像素不动，仅清空瞳孔与高光补全柔光眼白；
    3. `mouth_open_ref`：保留角色构图不动，仅生成自然微笑张嘴（含洁白上齿与柔粉舌头）；
    4. `hair_back_clean`（可选）：移除前景遮挡补齐后发与肩颈连续区域。
  - 若处于 `local_fast` 模式或某路云端超时，无缝降级为纯 Rust 邻域扩散修复器（额头/眼白/口腔/后发本地生成），并在 `DecomposeReport` 中如实披露每路来源（`cloud` / `local_fallback`）与误差。
- **Stage 3：纯 Rust 亚像素配准 + 色彩校准 + 16–18 层 Cubism 标准 PSD 拼装**
  - **多尺度刚性配准（`align_auxiliary_to_source`）**：1/4 → 1/2 → 1/1 金字塔 NCC + Sobel 梯度互相关，求解 `(dx, dy, scale)` 并双线性重采样对齐，将云端补全图的漂移压至 `< 1 px`（实测误差记入报告）；
  - **Reinhard 局部色彩校准**：在非遮挡公共锚区匹配均值/标准差，消除云端色偏；
  - **解剖学分层提取与柔边去色溢**：
    - `hair_back`（后发延展层）、`body`（躯干服饰）、`neck`（完整颈肩）、`ear`（耳）、`face`（完整无刘海干净脸部）、`mouth_interior` / `teeth`（clipping）/ `tongue`（clipping）、`eye_white_l` / `eye_white_r`、`eye_iris_l` / `eye_iris_r`（clipping，直接取自原画真实瞳孔！）、`eye_highlight_l` / `eye_highlight_r`（clipping）、`eye_lash_l` / `eye_lash_r`、`eyebrow_l` / `eyebrow_r`、`hair_side_l` / `hair_side_r`、`hair_front`（由 `|orig - face_clean|` 精细分离出的真实发丝刘海！）、`accessory`（头侧异色精绘发饰如蓝紫晶蝶！）。
  - 输出标准 8-bit RGBA 分层 `.psd` 字节流 + 直接调用 `auto_rig_from_layers()` 输出完整 `SoulRigDocument`。

### 1.2 热加载 `decomposer` 插件与全端接入
- 在 `<CREATIVE_STUDIO_HOME>/rig-plugins/soulrig-hybrid-decomposer/plugin.json` 自动落盘内置 `decomposer` 插件（支持热重载与启停配置，并预留可选本机 CUDA ONNX 外部脚本钩子）。
- `apps/studio-server/src/rig_routes.rs` 新增 `POST /api/v1/rigs/decompose-image` 与 `/api/v1/agent/rigs/decompose-image`（支持 `imageBase64` 或图库 `{ jobId, assetId }`，复用 `heavy_slots` 并发限流与全部安全校验）。
- `adapters/mcp/tools.json` + `mcp_routes.rs` + `studio-tools.mjs` 在 `studio_rig_project` 中新增第 18 个动作 `decompose_image`（HTTP 腿严禁 `imagePath`，stdio 腿支持 `imagePath` 含大小/魔数/TOCTOU 防护）。
- `apps/studio-desktop/src/rig_studio.rs` 顶部新增 **「单图一键拆层」** 入口（支持拖放或选取 PNG/JPG/WebP、切换 `端云精拆` / `纯本地极速` 模式、展示拆层与配准报告）。

---

## 二、Phase 3：将 `studio-rig` 与真活体砚青装入 `AgentSoulNative.exe`

### 2.1 零隐私污染的共享 Crate 布局
- 将纯 MIT、零中文路径、零个人隐私字面量的 `crates/studio-rig` 干净同步至 `<agent-soul>/native/studio-rig`。
- 在 `<agent-soul>/native/agent-soul-desktop/Cargo.toml` 中引入 `studio-rig = { path = "../studio-rig", features = ["gl-renderer"] }`（与 `AgentSoulNative` 既有的 `eframe 0.31.1` / `glow 0.16.0` / `image 0.25.10` 补丁级 100% 兼容，零版本冲突）。

### 2.2 原生活舞台控制器 `<agent-soul>/native/agent-soul-desktop/src/soulrig_stage.rs`
- **自动发现与双模兼容**：优先自动加载 `src/web/avatars/soulrig/yanqing-live.soulrig`（Phase 2 真机拆活生成的绝美精绘砚青），并在左下形象选择器无缝共存切换 SoulRig 真活体模型与旧版 PNG 36 切片立绘；提供「导入 `.soulrig`」与「从 Creative Studio 同步最新活体」快捷能力。
- **实时生命联动**：
  - 鼠标坐标 → `BehaviorEngine::set_gaze_target`（眼球追视 + 9 点伪 3D 转头 + 物理摆锤）；
  - 7 态 `Live2DAction` → 对应标准参数表情目标平滑过渡；
  - 摸头 / 碰晶蝶 / 轻戳热点 → 物理脉冲（真实发丝与晶蝶弹动）+ 表情反馈 + 既有双世界粒子；
  - SSE 对话文本能量 + 新增本机 `:8899` 砚青原声 WAV 播放与 PCM `f32` RMS 实时口型双通道驱动；
  - 主舞台与 380×540 伴随态共享同一个 `Arc<Mutex<Option<SoulRigGlRenderer>>>`，补全 `main.rs::on_exit(gl)` 销毁 GL 资源；`--self-check` 无头环境自动回退，零崩溃。

---

## 三、Phase 2 + Phase 3 端到端真机验收标准（绝不假绿）
1. `crates/studio-rig`、`studio-server`、`dsh-creative-studio-desktop`、`agent-soul-desktop` 全量 `--locked --offline` 单测 0 failed。
2. 对精绘原画 `<agent-soul>/src/web/avatars/default/base.png` 实跑 Phase 2 端云协同自动拆层 → 检查 16+ 分层透明图与配准报告 → 自动绑定成 `yanqing-live.soulrig` → 渲染正脸 + 极限转头/眨眼/张嘴帧与 24 帧动态 GIF → **用 `read_file` 亲眼像素验收**（确认真实精绘脸蛋/紫瞳/刘海/晶蝶发饰/长卷发活起来、眼白遮罩无溢出、无明显重影或白边）。
3. 将 `yanqing-live.soulrig` 部署至 `<agent-soul>/src/web/avatars/soulrig/yanqing-live.soulrig`，双端独立 QA 终审 PASS 后 Release 编译并重启部署新版 Creative Studio v4 与 `AgentSoulNative.exe`，验证 `AgentSoulNative.exe --self-check` 全绿且两进程均持久在线。
