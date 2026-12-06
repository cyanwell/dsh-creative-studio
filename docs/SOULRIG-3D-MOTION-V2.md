# SoulRig v2 — 3D 级自由动作与微表情 Live2D 工业产线设计规范

> 版本：v2.0.0 · 日期：2026-12-05
> 适用仓库：
> - Creative Studio Native (`dsh-creative-studio-native`)
> - AgentSoul Native 公共同步镜像 (`<agent-soul>/native/studio-rig` 与 `agent-soul-desktop`，严格通过 `privacy-guard.mjs EXIT=0`)

## 1. 目标与验收标准

将 SoulRig 从「2.5D 转头眨眼口型立绘」升级为 **「3D 级自由动作、多关节肢体、广角立体视差、细腻微表情与可编排时间轴」** 的纯 Rust MIT Live2D 核心产线，并以最新三视图（`砚青-三视图-月蝶正装-20261203.jpg`）为唯一权威蓝本产出终极 `yanqing-live.soulrig`。

### 验收硬标准
1. **向后兼容**：旧版 `*.soulrig` 容器零报错正常加载与渲染；所有新增 IR / Decompose / Behavior 字段均带 `#[serde(default)]`。
2. **四肢与裙摆分体关节**：
   - `SemanticPart` 新增 `ArmUpperLeft / ArmUpperRight / ArmForearmLeft / ArmForearmRight / Skirt`（含中英日韩四语种识别）。
   - 单图拆层器 `decompose.rs` 支持自动从 A-Pose 立绘分离左右上臂、左右前臂与裙摆，并对躯干被手臂遮挡区域做无缝补底（支持可选云端 `torso_behind_arms_clean` 或本地洁净补齐），大角度抬手/挥手不露白洞、不撕裂衣服。
3. **广角 3D 感与完整微表情参数**：
   - `ParamAngleX` `[-40, 40]`、`ParamAngleY` `[-30, 30]`、`ParamAngleZ` `[-30, 30]`；
   - `ParamBodyAngleX/Y/Z` `[-15, 15]`、`ParamBodyPosX/Y` `[-1, 1]`、`ParamBodyScale` `[0.85, 1.15]`；
   - `ParamArmLShoulder / ParamArmRShoulder` `[-90, 120]`、`ParamArmLElbow / ParamArmRElbow` `[-110, 110]`、`ParamSkirtSway` `[-1, 1]`；
   - `ParamEyeLSmile / ParamEyeRSmile` `[0, 1]`（弯月笑眼 + 饱满闭眼睫毛曲线）、`ParamEyePupilScale` `[-1, 1]`、`ParamBrowLAngle / ParamBrowRAngle` `[-1, 1]`、`ParamCheekBlush` `[0, 1]`、`ParamMouthPucker` `[-1, 1]`。
   - `BehaviorEngine::drive_lip_sync_from_pcm_f32` 升级为 RMS + 过零率/谱质心代理的多元音口型驱动（协同驱动 `ParamMouthOpenY` + `ParamMouthForm` + `ParamMouthPucker`）。
4. **3D 风格编舞时间轴引擎 (`motion.rs`)**：
   - 纯 Rust `MotionClip` / `MotionTrack` / `MotionKeyframe` / `MotionPlayer`，支持 Cubic EaseInOut 插值、平滑 Cross-Fade 融合、循环/单次播放，与物理摆锤/眨眼/口型兼容叠加。
   - 内置 10 套编舞动作：`free_idle` / `wave_hello` / `think_chin` / `happy_cheer` / `wink_playful` / `shy_fidget` / `surprised_recoil` / `bow_greet` / `butterfly_twirl` / `sleepy_yawn`。
   - 内置 10 套细腻微表情：`expr_smile` / `expr_happy_crescent` / `expr_wink` / `expr_shy` / `expr_surprised` / `expr_pout` / `expr_sad` / `expr_focus` / `expr_sleepy` / `expr_starry`。
5. **全栈透通 + 独立 QA 放行 + 像素实测验真**：
   - `studio-rig`、`studio-server`、`dsh-creative-studio-desktop`、双腿 MCP (`tools.json` + `stdio.test.mjs`)、`AgentSoulNative` 全测试 PASS；
   - 独立 QA 专家审查 PASS；
   - 实测导出并肉眼审查新三视图砚青的 6 张静态关键帧（静息、广角转头说话、弯月笑眼 Wink、元气挥手动作、害羞脸红动作、月蝶旋身动作）与 3D 动作串烧展示 GIF。

## 2. 模块改动矩阵

| 模块 | 职责与增量 |
|---|---|
| `crates/studio-rig/src/ir.rs` | 新增肢体/微表情/位移标准参数常量与 `SemanticPart` 枚举项 (`ArmUpper*`/`ArmForearm*`/`Skirt`) |
| `crates/studio-rig/src/semantic.rs` | 四语种识别上臂/前臂/手/裙摆/腮红及角色左右消歧 |
| `crates/studio-rig/src/motion.rs` | 新模块：`MotionClip`、`MotionPlayer`、10 套 3D 风格内置动作与 Cross-Fade 混合引擎 |
| `crates/studio-rig/src/autorig.rs` | 扩展 Deformer 树（新增 BodyPosScale / Left&Right Shoulder→Elbow 关节旋转链 / Skirt 物理链 / Blush 透明度网格 / 弯月笑眼 / 瞳孔缩放 / 眉角旋转 / 嘟嘴变形 / 广角 ±40° 头部视差），10 套微表情 |
| `crates/studio-rig/src/behavior.rs` | 多元音谱质心近似 PCM 口型同步，兼容动作播放器不抢占手动/动作眼嘴参数 |
| `crates/studio-rig/src/decompose.rs` | A-Pose 左右上臂/前臂、裙摆、动态腮红自动拆层 + 躯干补底 + 洁净边缘净化（无白边/无袖发粘连） |
| `crates/studio-rig/src/raster.rs` | 新增 `render_motion_gif` / `render_motion_reel_gif` 供服务与 MCP 一键渲染动作展示 GIF |
| `crates/studio-server` & `mcp-server` | 新增 `motions` 列表与 `render-motion-gif` 路由，MCP `studio_rig_project` 新增 `list_motions` / `render_motion_gif` |
| `crates/studio-desktop` (`rig_studio.rs`) | 「灵动工坊」新增 3D 动作编舞面板、10 微表情胶囊、肩肘/微表情分组滑块与广角拖拽互动 |
| `<agent-soul>/native/studio-rig` & `soulrig_stage.rs` | 同步 `studio-rig` v2；舞台集成 `MotionPlayer` + 快捷动作胶囊条 + 状态动作自动触发 |
