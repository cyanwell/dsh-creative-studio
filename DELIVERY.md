# dsh-creative-studio · 交付说明

> 生成于 2026-12-01 · 基线提交 `fafea989e485`

## 这是什么

把 `dsh-image-gen`（云端生图）与 `dsh-comfyui-panel`（本地丹房）合并成的**原生 Rust 桌面工作台**。
不是 WebView 套壳，是 eframe/egui 直接画的窗口。

## 目录

```
发布包：D:\AI\yanqing-soul\51-形象\形象工程\dsh-creative-studio-native\release-artifacts\
　　　　dsh-creative-studio-windows-x64-fafea989e485.zip   17.3 MB
　　　　dsh-creative-studio-source-fafea989e485.zip        1.0 MB（72 个源文件）
　　　　dsh-creative-studio-SHA256SUMS-fafea989e485.txt

源码：  D:\AI\yanqing-soul\51-形象\形象工程\dsh-creative-studio-native\
仓库：  git@github.com:cyanwell/dsh-creative-studio.git
```

## 怎么用

1. 解压 zip
2. 双击 `start-studio.cmd`（拉起 Core，默认端口 47321）
3. 再双击同目录的 `dsh-creative-studio.exe`

首次启动后到「渠道设置」填服务商、地址、模型、API Key，然后点「拉取模型列表」。

## 包内文件

| 文件 | 用途 |
|---|---|
| `dsh-creative-studio.exe` | 桌面端（22 MB） |
| `studio-server.exe` | Core 服务端（26 MB） |
| `start-studio.cmd` / `.ps1` | 启动 Core |
| `run-studio-server.cmd` | 只起服务端 |
| `release-config.json` | 端口与默认地址 |
| `LICENSE` / `THIRD_PARTY_NOTICES*.md` | 许可证 |

## 验证过的（有证据）

### 测试

```
studio-core      409 passed / 3 ignored
studio-desktop    38 passed
canvas            14 passed
gallery3d          9 passed
studio-server     21 passed
─────────────────────────────────
合计             491 passed
```

跑法：`_work\runtest.cmd`（内部是 `cargo test --workspace`）。

### 真实链路

| 链路 | 怎么验的 | 结果 |
|---|---|---|
| ComfyUI 内置丹方 | 真打本机 8188，产出一张 943 KB PNG | 通过 |
| ComfyUI 占位符工作流 | `{{prompt}}`→文本、`{{seed}}`→数字 | 通过 |
| 包内服务端 | 解压后直接跑，`GET /` 返回 200 | 通过 |
| 包内解压 | ZipFile.ExtractToDirectory 无重复条目 | 通过 |

### 界面

逐页截图核过：创作首页 / 作品图库（含三维轮播）/ 云端生图 / 提示词工坊 / 本地丹房 / 视频剪辑 / 渠道设置。

## 没有验证过的（如实说）

### 云端真实出图

Sunburst、DashScope、Google、Seedream、智谱这几家的**适配器字段**都按参考实现对齐，并有 mock 服务器测试锁住请求体形状（`/v1/images/generations`、`size`/`quality`/`background`/`seed` 等）。

但**没有用真实 API Key 跑过一次**。原因：需要花你的钱、用你的 key。

风险：字段名对不对有测试保证；但「这家实际返回什么形状」「限流怎么表现」「GIF 参数是否被接受」这类只有真跑才知道。

### 视频剪辑

界面能操作，但**没有可用的视频素材**，所以没跑过真实的「上传→切片段→导出」。

## 已知限制

- 订阅式通道（chatgpt-sub / grok-sub / google-sub / antigravity / codex / grok）**刻意不做**，你之前明确说过。
- 云端生图带参考图时会**自动改走编辑请求**——生成接口本身不收参考图，这是刻意改的（原来会静默丢弃）。
- 三维图库支持拖动翻页、点击推近、滚轮快翻；还没有键盘方向键。
- 画布（丹房页中间那块）已能摆放节点、拖动、缩放、推给 Core，但选区截图功能没做。

## 迁移完成度

按参考实现（0.6.8 基线）的功能面对照，生图主干约 72%。

分项（含未接线部分）：

| 块 | 完成度 | 说明 |
|---|---|---|
| 云端适配（7 家 × 生成/编辑） | 94% | 逐字段照搬，有测试 |
| 工作区保存/删除 | 90% | 含 lstat 拒符号链接 |
| 模型发现与探测 | 83% | 三家官方 + 中转站 |
| 画布 | 67% | 缺选区截图 |
| 素材库/配置 | 60% | 缺磁盘图床缓存 |
| 参考图解析 | 58% | 已接魔数校验；缺会话附件源 |
| ComfyUI | 50%→更高 | 占位符工作流已接线并实测 |

## 交付清单

| 目标 | 状态 |
|---|---|
| ① 图库（分页/筛选/搜索/收藏/批量/3D） | 完成 |
| ② 功能对齐 | 主干完成；ComfyUI 多工作流列表已有 |
| ③ 液态玻璃 | 玻璃层、边缘折射、悬停弹簧、统一输入框 |
| ④ 3D 动效 | 封面视差+变焦、图库环形轮播、卡片透视倾斜 |
| ⑤ 真实链路 | ComfyUI ✅ / 云端 ⚠️ 缺 key |
| ⑥ 交付 | 打包✅ 验证✅ GitHub 同步✅ |
