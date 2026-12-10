# 福金与雾尼（Huginn & Muninn）

[English](./README.md) | [简体中文](./README.zh-CN.md) | [架构设计](./ARCHITECTURE.md) | [安全模型](./SECURITY.md)

**面向 AI 编程代理的跨平台确定性执行核、本地持久化记忆库与密码学验证闸门 —— 原生支持 macOS、Windows 与 Linux，零 Python 第三方依赖。**

大多数 AI 工作流项目把安全规则和工程纪律写在系统提示词里，寄希望于模型“自觉遵守”。**Huginn & Muninn（双鸦系统）**把信任边界从提示词下沉到了确定性代码层：

- **福金 Huginn（`cm` 执行核）**：统一接管增量测试与静态降级（`check`）、双视口改前改后视觉验收（`ui`）、同仓开发服安全复用与秒退诊断（`server`）、并发批处理与首错连杀（`batch`/`http`）以及文案去 AI 味初筛（`unslop`）。真实跑通验证后，向受保护目录签发 **HMAC-SHA256 验证回执**。
- **雾尼 Muninn（记忆库与确定性硬门禁）**：本地 SQLite FTS5 v5 全文检索 + 7 工具 STDIO MCP 服务 + `<15ms` `PreToolUse`/`PostToolUse`/`Stop` 钩子。实时追踪每个被改代码文件的磁盘 `SHA-256`，改一行即作废旧绿灯；在 `git commit` 前强制核验签名回执与视觉交付凭证。

---

## 核心层与可选适配器（Core vs. Adapters）

仓库将“纯 Python 通用核心”与“可选桌面控制面”彻底解耦，没有安装 Orca 的 Claude Code / Codex / Antigravity 开发者同样可以在 2 分钟内跑通全套核心能力：

| 层级 | 目录 | 依赖 | 能力 |
|---|---|---|---|
| **Huginn Core** | `packages/huginn/` | Python 3.10+（仅标准库） | `cm` 零配置 CLI + 8 份按需微剧本 + 零路径脱敏遥测 + 7 套自检 |
| **Muninn Core** | `packages/muninn/` | Python 3.10+（内置 SQLite FTS5） | 记忆金库、7 工具 MCP、`<15ms` 确定性门禁、三级 Bot 沙箱、每周 7 维审计、22 套自检 |
| **Harness 配置模板** | `adapters/harnesses/` | Antigravity / Claude Code / Codex | 开箱即用的 Hooks 与 MCP 配置样例 |
| **Orca 侧边栏插件**（可选） | `adapters/orca-plugin/` | Orca Desktop `>=1.4.259` | 零额度拍板落盘、两步确认划掉待办、重复教训一键拉起 Orca 原生聊天（`--surface chat`） |

---

## 为什么不用纯提示词规则？

- **防“跑绿测试后顺手改一行就提交”**：`PostToolUse` 实时计算被编辑文件的真实磁盘 `SHA-256`，内容一变立即撤销该文件的已验签标记；`git commit` 时 `PreToolUse` 逐文件比对哈希，不匹配直接拦截。
- **防“0 用例假绿灯”**：自动识别 `Ran 0 tests` / `0 passed` / `0 变更空跑`，拒绝签发有效验证回执。
- **防命令嵌套绕过**：跨 Shell（bash / zsh / PowerShell / cmd）递归拆包 `;`/`&&`/`||`/`|`、`sh -c`/`python -c`/`node -e`、`$(...)` 及 `cm batch --cmd`，超过 3 层嵌套或含敏感词的未闭合引号一律 Fail-Closed 拦截。
- **代码与隐私/策略彻底物理隔离**：仓库内不含任何个人记忆、真实路径或业务域名；私有红线统一放在本地 `.config/policy.json`（永不入仓），并由 `.githooks/pre-commit` + `scripts/privacy_audit.py` 在提交前机械扫描拦截泄露。

---

## 快速上手（macOS / Windows / Linux）

### 1. 克隆并运行全量自检

```bash
git clone https://github.com/<your-handle>/huginn-muninn.git
cd huginn-muninn
python3 -X utf8 scripts/run_all_tests.py
```

Windows PowerShell：

```powershell
python -X utf8 scripts/run_all_tests.py
```

自检依次验证：
1. **隐私与密钥扫描门禁**（`scripts/privacy_audit.py`）
2. **雾尼 22 套单测与红队对抗用例**（`packages/muninn/bin/run_tests.py`）
3. **福金 7 套 / 32 项自检**（`packages/huginn/scripts/cm_selftest.py`）
4. **Orca 插件校验与单测**（本机装有 `orca` CLI 时自动执行，未装时跳过）

### 2. 预演并安装到本机（非破坏式）

```bash
python3 -X utf8 scripts/install.py --dry-run
python3 -X utf8 scripts/install.py
```

安装脚本绝不覆盖已有记忆或策略文件，会自动完成：
- 在 `~/.local/bin` 写入 `cm` 启动垫片（macOS/Linux 为 `cm`，Windows 为 `cm.cmd` + `cm.ps1`）。
- 在 `~/.huginn-muninn/memory` 初始化干净的记忆金库模板（支持 `--memory-root` 自定义路径）。
- 在 `.config/rendered-harnesses/` 渲染好带真实路径的 Antigravity / Claude Code / Codex 配置片段。
- 自动启用本仓库的 `.githooks/pre-commit` 隐私提交门禁。

### 3. 日常高频口令

```bash
cm check [files...] [--typecheck] [--unslop]   # 增量测试 + 0 单测静态降级 -> 签发 HMAC 回执
cm ui /route [--before|--after]                # 双视口 (390x844 + 1440x900) 截图与纯 HTML 对比页
cm server [/a,/b] [--seo] [--ui /a --after]    # 复用同仓开发服或全托管启动 + 4xx/5xx 秒退
cm batch --cmd 'a::cmd1' --cmd 'cmd2' --fail-fast
cm unslop README.zh-CN.md --mode auto          # 检测双语 AI 腔套话与超标破折号
cm report [--precheck]                         # 7 天遥测 + 门禁摩擦联合审计
cm selftest                                    # 运行福金 7 套完整自检
```

---

## 可选：安装 Orca 侧边栏插件

```bash
orca plugin validate adapters/orca-plugin
orca plugin test adapters/orca-plugin
orca plugin install adapters/orca-plugin
```

---

## 开源协议

[MIT License](./LICENSE)
