# Contributing to DSH Creative Studio

感谢你对 **DSH Creative Studio** 的关注与贡献。本文档说明本仓库的分支流程、工程规范、跨仓镜像同步规则、PR 验收门禁以及开源合规红线。

---

## 1. 受保护主线与分支流程

- `main` 为受保护发布主线，不直接合入未经审查与验证的改动。
- 所有新功能、缺陷修复与文档修订请从最新 `main` 切出独立分支（如 `feat/...`、`fix/...`、`docs/...`），通过 Pull Request 提交审查。
- PR 描述应简明列出：**改动动机、涉及范围、实测验证命令与结果**；涉及安全边界或外部 API 行为变更的 PR 必须同步更新相关文档（`README.md`、`ARCHITECTURE.md`、`docs/API-v1.md`）。

---

## 2. Rust-First 工程规范

- **核心纯 Rust**：Core 服务端（`apps/studio-server`）、原生桌面端（`apps/studio-desktop`）及所有领域 crate（`crates/*`）坚持纯 Rust 实现，不引入 Electron、WebView 或前端框架套壳。
- **轻量适配层边界**：仅宿主无关 MCP stdio 适配器（`adapters/mcp`）与可选宿主桥接（`adapters/dsh-host-bridge`）使用零重型依赖的 Node.js ESM 脚本；禁止在适配器或桌面端复制 Core 业务规则。
- **单一职责与显式错误**：异常路径严禁静默吞错或返回伪造的成功状态；输入校验与安全边界以 Core 为权威入口。
- **本机优先与显式同意**：任何会将用户本地图像/媒体上传至第三方云端服务或触发 API 计费的能力，默认必须保持纯本地免费模式，且在发起云端调用前提供明确的用户确认机制。

---

## 3. `studio-rig` 单一真相源镜像同步规则

本仓库中的 [`crates/studio-rig`](crates/studio-rig) 与配套运行时仓库中的 `dsh-agent-soul/native/studio-rig` 共享同一份纯 Rust 2D 绑定与渲染内核源码：

1. 任何对 `crates/studio-rig/src/*` 或 `crates/studio-rig/tests/*` 的核心修改（包括 IR、行为系统、动力学、自动绑定、动作混合与回归测试），必须与 `dsh-agent-soul/native/studio-rig` 保持严格镜像一致，避免两处出现不可追踪的功能漂移。
2. 跨仓镜像同步 PR 必须在摘要中明确标注来源 PR / 提交哈希，并在两个仓库分别执行全量 `studio-rig` 测试确认全部通过后再合入。
3. 严禁在 `studio-rig` 中硬编码任何单一宿主路径或非公开资产引用，确保该 crate 可独立编译与测试。

---

## 4. PR 验收门禁（合并前必过）

提交 PR 前请在本地完整执行以下检查，并确保全部通过：

```powershell
# 1. Rust 代码格式检查
cargo fmt --all -- --check

# 2. Rust 全工作区编译与自动化测试（0 failed）
cargo test --workspace --locked

# 3. 标准 MCP stdio 契约测试
node --test adapters/mcp/test/stdio.test.mjs

# 4. 可选 DSH Host 桥接测试
node --test adapters/dsh-host-bridge/test/bridge.test.js

# 5. 发布打包与安全门禁自检
powershell -ExecutionPolicy Bypass -File scripts/test-package.ps1
```

### 隐私与凭据零泄露红线

- 严禁在任何源码、测试夹具、注释、文档、截图或提交记录中引入：
  - 个人本机绝对路径（例如用户主目录或私有工作盘路径）；
  - 真实个人姓名、非公开昵称、社交账号、邮箱或联系方式；
  - API Key、Bearer Token、Cookie、私钥、`.env` 文件或真实凭据快照；
  - 私有 Prompt 词库、未授权角色原画或运行时缓存/数据库文件。
- 发布打包脚本 [`scripts/package-release.ps1`](scripts/package-release.ps1) 内置排除路径与疑似凭据扫描，请勿绕过或削弱该检查。

---

## 5. 开源合规红线

以下条款为不可妥协的合规底线：

1. **Clean-Room 独立实现**：本项目中的所有 2D 绑定 IR、网格蒙皮、IK 求解、弹簧物理、PSD 解析与封装格式（`.soulrig` / `.microrig` / `.avloop`）均为洁净室独立设计与实现。
2. **严禁逆向专有格式**：禁止对 Live2D Cubism SDK、`.moc3` 等闭源专有格式或二进制组件进行反编译、逆向分析、协议搬运或二次分发。
3. **尊重上游社区意愿（含禁 AI 参与声明）**：严格尊重第三方开源项目及维护者的许可协议与治理规则，特别尊重 **Inochi2D** 与 **ayagami** 等社区/作者关于「禁止 AI 生成内容参与项目贡献」的明确立场——请勿向相关上游提交 AI 辅助生成的代码、PR 或议题，也不要将其受限或协议不兼容的源码复制进本仓库。
4. **如实记录第三方声明**：若参考公开协议或适配兼容 MIT / Apache-2.0 的算法，必须在 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) 中如实注明来源、版本与适用边界，并完整保留上游许可证文本。
