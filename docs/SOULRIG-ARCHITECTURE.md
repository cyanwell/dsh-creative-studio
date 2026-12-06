# SoulRig — 纯 Rust 轻量化 Live2D 自动工业产线与热加载插件架构设计

> **状态**：已对齐定案（2026-12-04）  
> **归属**：Creative Studio v4 核心子引擎 `crates/studio-rig`（MIT，纯 Rust Clean-room 独立原创实现，零 GPL 污染，零外部 JVM/Electron 运行时依赖；设计期即面向 Creative Studio v4 与 AgentSoul v4 `AgentSoulNative.exe` 双端共享）。

---

## 一、设计目标与原则

1. **对齐 Cubism 5 工业标准，摆脱闭源授权束缚**：以行业标准的解剖学分层 PSD、ArtMesh 三角网格、拓扑排序父子 `Warp + Rotation` Deformer 树、`KeyGrid + BlendBinding(BlendLimit)` 参数体系、多段链式摆锤物理、Alpha Coverage 柔边遮罩为中立 IR 核心。
2. **完整独立核心引擎 + MCP 跨平台拓展 + 热加载插件平台**：
   - 核心 crate `crates/studio-rig` 独立于 UI 与服务器，既可直接嵌入 `dsh-creative-studio` 与 `AgentSoulNative`，也可由 `studio-server` 通过 HTTP `/api/v1/agent/rigs/*` 与双腿 MCP（stdio + Streamable HTTP `/mcp`）对外暴露 `studio_rig_project` 完整工具面；
   - 通过 `<CREATIVE_STUDIO_HOME>/rig-plugins/<id>/plugin.json` 热加载插件体系，零重启扩展四类平台能力：`semantic_pack`（多画师/多语言语义词典）、`rig_preset`（物理与自动绑定风格预设）、`exporter`（外部平台导出适配器）、`decomposer`（Phase 2 单图拆层后端适配器）。
3. **两阶段清晰演进**：
   - **Phase 1（本轮落地）**：打穿纯 Rust 工业绑定底座（标准 PSD 读写、多语种语义识别、Alpha 轮廓追踪 + CDT 三角网格、6 层 Deformer 树、护眼伪 3D 转头 + 眨眼 + 嘴型 + 呼吸 + 三区错相发丝摆锤、`*.soulrig` 紧凑容器、软光栅序列帧/GIF 导出、热加载插件平台、`egui_glow` Alpha-Coverage OpenGL 渲染器、MCP 双腿接入、Creative Studio 第 11 工作台「灵动工坊」）。
   - **Phase 2（紧随其后）**：在底座之上叠加「轻量本地 ONNX 抠边/关键点（<3 GB VRAM）+ 云端 `gpt-image-2.6-sunburst` 定向盲区补全 + 纯 Rust 亚像素配准去色溢」一键单图自动拆层工坊。

---

## 二、核心模块划分（`crates/studio-rig`）

| 模块 | 职责与核心算法 |
|---|---|
| `ir.rs` | 8 核心实体中立 IR：`CanvasMeta`、`TextureAsset`、`ParameterDef`、`DeformerNode`（扁平拓扑排序 `Warp` / `Rotation`）、`ArtMesh`（`positions/uvs/indices`、`KeyGrid`、`BlendBinding(BlendLimit)`、DrawOrder/Opacity/Multiply/Screen、`BlendMode`、`mask_meshes`、`invert_mask`）、`RenderGroup`（`PassThrough`/`Isolated`）、`PhysicsGroup`、`ExpressionDef` & `BehaviorConfig`。 |
| `psd.rs` | 纯 Rust 8-bit RGB/RGBA 分层 PSD v1 读写器：支持 Raw + PackBits RLE（正确跳过 `-128` no-op、超宽行回退 Raw）、`lsct` 文件夹组逆序栈重建、`luni` UTF-16BE 中日韩图层名、Pascal 4B 对齐、Layer Info 2B 对齐、`lyid` 稳定 ID、`clipping == 1` 剪贴标记、负 `layerCount` 兼容、Straight Alpha 保真与 Section 5 合并预览图；内置 16 层标准解剖学测试角色 PSD 合成器。 |
| `semantic.rs` | 中/英/日/韩四语种部位语义分类 + 副本/编号后缀剥离 + 文件夹上下文继承 + Alpha 包围盒质心角色左右消歧（18 类标准部件）；支持叠加热加载 `semantic_pack` 插件规则。 |
| `mesh.rs` | Alpha 双次 `[1,2,1]` 抗羽化模糊 + 95 分位自适应阈值 → 像素角点格网右手法则轮廓追踪（同时提取外轮廓与孔洞）→ Douglas-Peucker 简化 + 外扩 `outer_margin` → 内部分级撒点 + 纯 Rust Bowyer-Watson Delaunay 三角剖分 + 域外/孔洞裁切与长边加密。 |
| `autorig.rs` | 工业标准一键自动绑定：6 层父子 Deformer 树、护眼不塌脸 9 点伪 3D 转头（圆柱壳视差 + 近眼平顶保护 + 斜角共享投影面 + 瞳孔宽补偿 + 后发 40% 防露白）、抛物线闭眼（保留 `1.2px` 残厚 + 眼白自动设为瞳孔/高光 Clipping Mask）、口腔遮罩张嘴与微笑弧线、高斯胸腔呼吸、大块长发 L/C/R 三区错相弧长弯曲与多段摆锤物理；支持热加载 `rig_preset` 插件参数覆盖。 |
| `eval.rs` / `physics.rs` / `behavior.rs` | 零递归拓扑求值器（`Warp` 双线性/对角三角插值 + 越界平滑外推、`Rotation` 切向刚性旋转）；Cubism 语义多段链式摆锤物理求解器（定长子步 + 空气阻尼 + `stabilize()`）；自然行为引擎（随机眨眼、呼吸、鼠标平滑追视、音频 RMS/PCM 口型驱动）。 |
| `container.rs` / `raster.rs` | `SOULRIG1` 分块二进制容器（32B Header + TOC + `RIG_JSON` + 纹理块 + 校验和，兼容松散目录模式）；内置纯 Rust CPU 软光栅渲染器（Alpha Coverage 柔边遮罩 + Premultiplied 采样 + Normal/Add/Multiply + 调色），用于服务器端导出透明 PNG 序列帧、循环动画 GIF 与无头视觉自检。 |
| `plugins.rs` | 热加载插件适配平台：扫描 `rig-plugins/<id>/plugin.json`，跟踪目录/文件指纹实现零重启 `reload_plugins()`；支持 `semantic_pack` / `rig_preset` / `exporter` / `decomposer` 四类插件；外置 `exporter` 进程严格限定路径白名单、超时熔断与无 shell 参数列表调用。 |
| `gl_renderer.rs` | （`feature = "gl-renderer"`）双端共用 `glow` OpenGL Alpha-Coverage 渲染器：可复用 Mask FBO（支持亚像素柔边裁剪与 `invertMask`）、Premultiplied 纹理上传、固定管线 `Normal/Add/Multiply` + 调色 Shader、可选线框/Deformer/物理摆锤调试叠加层，严格保存与恢复 `egui_glow` 全套 GL 状态。 |

---

## 三、Phase 1 真机验收标准（完工即验，绝不假绿）

1. **离线锁版本编译与全量单测绿灯**：`crates/studio-rig` 零新增外部网络依赖，`cargo test -p studio-rig -p studio-core -p studio-server` 与 `cargo build --release --locked --offline` 全通过。
2. **标准 PSD 双向无损自证**：合成 16 层标准角色 PSD → 导入解析 → 语义识别 100% 命中 → 自动网格/Deformer/物理绑定 → 导出标准 PSD 复读图层、分组、剪贴标记与像素零丢失。
3. **热加载插件真机验真**：运行时向 `<CREATIVE_STUDIO_HOME>/rig-plugins/` 动态放入插件，不重启 `studio-server` 调用热重载立即生效并跑通导出/预设覆盖。
4. **MCP 双腿实测**：通过 Streamable HTTP `/mcp` 与 stdio 客户端调用 `studio_rig_project` 完成创建/导入 → 自动绑定 → 导出 `*.soulrig` 与多帧循环动画 GIF。
5. **真机像素眼验**：亲眼检查导出的真实多帧动态 GIF 与单帧渲染图，确认眼白 Alpha Coverage 柔边裁剪瞳孔无溢出、无黑边/白边、转头/眨眼/张嘴/发丝摆动清晰自然。
6. **独立 QA 审查 PASS**：全部代码改动经独立 QA 守门专家审核通过后正式部署重启上线。
