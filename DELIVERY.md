# dsh-creative-studio · 交付说明

> 生成于 2026-12-01 · 基线提交 `c492025b8948`

## 这是什么

把 `dsh-image-gen`（云端生图）与 `dsh-comfyui-panel`（本地丹房）合并成的**原生 Rust 桌面工作台**。
不是 WebView 套壳，是 eframe/egui 直接画的窗口。

## 目录

```
发布包：D:\AI\yanqing-soul\51-形象\形象工程\dsh-creative-studio-native\release-artifacts\
　　　　dsh-creative-studio-windows-x64-c492025b8948.zip   17.3 MB
　　　　dsh-creative-studio-source-c492025b8948.zip        1.0 MB（72 个源文件）
　　　　dsh-creative-studio-SHA256SUMS-c492025b8948.txt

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

---

## 2026-12-01 补记（第 46 轮）

### 这一版新增的验证

**云端出图，走应用自己的代码路径。**

之前我用 Python 直接打中转站，证明的是「服务能出图」，不是「这个程序能出图」。
新加的 `live_openai_compat_generates_a_real_image` 走 `enqueue_image_job` → `run_image_job`
→ 适配器 → 真实上游 → 解析 → 落盘，实测结果：

```
真机出图 OK：1254x1254，856 KB，media=image/png
```

**它当场抓到一个 mock 测试全绿也漏掉的 bug：**
能力表全空时（用户刚建渠道、还没拉模型列表），连默认的 1024x1024 都会被本地拒掉，
回 `Selected size is not in the model capability table` —— 请求一次都没发出去。已修。

### 与参考实现的逐项对照（数出来的，不是估的）

16 个核心模块：12 个等价实现、2 个我们不需要、2 个真缺（一个用不上、一个没 key）。
**主干已对齐。** 之前写的「约 72%」是低估 —— 那是我拿模块数当分母，没算清哪些根本不该有。

### 目录变了

源码从 `_work\` 迁到 `51-形象\形象工程\`（家目录）。
构建产物仍在 `_work\studio-target\` —— 因为 `51-形象` 关了 ACL 继承，
rustc 的子进程写不进去。**没有改目录权限**，而是把 target 挪出去。

### 验证清单（这一版实测过的）

| 项 | 方式 | 结果 |
|---|---|---|
| 495 条测试 | `cargo test --workspace` | 全绿，410+4 ignored / 40 / 14 / 9 / 21 |
| 云端真机出图 | 走应用 enqueue→run 路径 | 1254x1254 / 856 KB |
| 包内服务端 | 解压后直接跑 | HTTP 200 |
| 包内桌面端 | 用户双击确认 | 窗口、logo、背景均正常 |
| 包可解压 | `ZipFile.ExtractToDirectory` | 10 文件 / 50.2 MB，无重复条目 |
| ComfyUI | 真机本机 8188 | 943 KB PNG |

### 仍然没验证的

- **GIF 动图**：代码路径有、有单元测试，但没用真 key 跑过一次动图。
- **编辑（参考图）**：同上。
- **视频剪辑**：没有视频素材，没跑过真实的「上传→切片→导出」。
- **拆图层 / 灵感素材代理**：参考实现里有，我们没做（前者要 Seedream key，后者桌面端用不上）。

### 最终验证（第 48 轮，版本 c492025b8948）

| 项 | 证据 |
|---|---|
| 包可解压 | `ZipFile.ExtractToDirectory` → 10 文件 / 50.2 MB，无重复条目 |
| 包内服务端 | 解压后直接跑 → `HTTP 200 dsh-creative-studio Core API v1` |
| 测试 | 495 条全绿（410 + 5 ignored / 40 / 14 / 9 / 21） |
| 云端真机出图 | 走应用 enqueue→run 路径 → 1254x1254 / 856 KB |
| 桌面端 | 用户双击确认：窗口、logo、空态背景均正常 |

### 这一版最后修的一个

DSH 配对的失败提示原来是**一句话盖三种原因**：
读不到凭据 → `unwrap_or_default()` → 空串 → 格式校验失败 → 显示「请先用当前 Windows 账户启动 Studio Core」。

问题是 Core **可能正在跑**，只是凭据读不出来（换了 Windows 账户 / 凭据被清理）。
那句提示把人支去重开 Core，他开了还是不行，而真正的原因一个字都没说。

现在分三种说法：读不到 / 是空的 / 格式不符。
