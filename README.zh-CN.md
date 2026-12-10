<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="108" height="108" />

# 福金与雾尼（Huginn & Muninn）

**面向 AI 编程代理的跨平台确定性执行核（`cm`）、本地 FTS5 记忆引擎与密码学验证闸门。**

原生同源支持 macOS、Windows 11 与 Linux，零第三方 Python 依赖。

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Python 3.10+](https://img.shields.io/badge/Python-3.10%2B%20(%E4%BB%85%E6%A0%87%E5%87%86%E5%BA%93)-3776AB?style=flat-square&logo=python&logoColor=white)](./pyproject.toml)
[![Platforms](https://img.shields.io/badge/OS-macOS%20%7C%20Windows%2011%20%7C%20Linux-0F172A?style=flat-square)](./ARCHITECTURE.md#4-dual-os-compatibility-matrix-platform_compatpy)
[![Guard Latency](https://img.shields.io/badge/%E9%97%A8%E7%A6%81%E5%BB%B6%E8%BF%9F-%3C15ms-D97706?style=flat-square)](./SECURITY.md)
[![Memory MCP](https://img.shields.io/badge/FTS5%20MCP-%3C22MB%20RSS%20%7C%20p50%20%3C5ms-1E293B?style=flat-square)](./ARCHITECTURE.md#3-muninn-memory-vault--guard)
[![License: MIT](https://img.shields.io/badge/License-MIT-16A34A?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [架构设计](./ARCHITECTURE.md) · [安全模型](./SECURITY.md) · [贡献指南](./CONTRIBUTING.md) · [视觉与叙事设计说明](./docs/DESIGN_RATIONALE.md)

<br />

<img src="./assets/hero.webp" alt="Huginn & Muninn 双鸦架构横幅" width="840" />

</div>

---

## 核心痛点：提示词只是建议，代码才是硬约束

大多数 AI 编程工作流把工程纪律和安全边界写在 Markdown 系统提示词里，指望模型自觉跑测试、守住红线、记住上周踩过的坑。

**Huginn & Muninn（双鸦系统）**把信任边界从提示词下沉到确定性 Python 代码层：

- **福金 Huginn（`cm` v3.2 执行核）**：零配置统一 CLI（`check` / `ui` / `server` / `batch` / `http` / `unslop` / `doctor` / `report` / `selftest`）加 8 份按需微剧本。真实跑通增量测试或静态校验后，向 `0700` 受保护金库签发 **HMAC-SHA256 验证回执**。内置 **7 大套件 34 项自检断言**。
- **雾尼 Muninn（`v7.3.0` 记忆库与硬门禁）**：本地持久化记忆引擎（SQLite FTS5 v5，`contentless_delete` + `WAL` + `zlib` 预览 + CJK 双字切词 + 中英领域同义词；常驻 MCP `<22MB` RSS，检索 `p50 <5ms`，7 个 STDIO MCP 工具）搭配 **`<15ms` 单进程 PreToolUse / PostToolUse / Stop 门禁**。实时追踪被改文件的磁盘 `SHA-256`，顺手多改 1 个字节立刻作废绿灯，并在 `git commit` 前硬核验签名回执与视觉对比页，同时封死 `--no-verify` 与 `--amend`。内置 **22 大套件 25 项单测与红队对抗用例**。

```text
          AI 编程代理（Antigravity / Claude Code / Codex / Orca）
              |                                               |
       [工具调用与 Hooks]                               [7 个 STDIO MCP 工具]
              v                                               v
  +---------------------------+                   +---------------------------+
  |    雾尼门禁 (<15ms)        |                   |   雾尼记忆金库 (FTS5 v5)   |
  | - 跨 Shell 3 层 AST 拆包   |                   | - MEMORY.md (<=200 行)    |
  | - PowerShell -enc 解码     |                   | - 扁平卡片与 14 天滚动日志  |
  | - 三级 Bot 角色沙箱        |                   | - modules/*.md L1/L2 护栏 |
  | - SHA-256 提交硬门禁       |                   | - 本地 policy.json 隔离   |
  +-------------+-------------+                   +-------------+-------------+
                ^                                               ^
                | 核验 HMAC-SHA256 签名 + 真实磁盘 SHA-256       |
         +------+-----------------------------------------------+------+
         |          ~/.cache/muninn-receipts/ (0700, .key 0600)        |
         +------------------------------^------------------------------+
                                        | 验证全绿后签发回执
                           +------------+------------+
                           |    福金 Huginn (`cm`)    |
                           | check | ui | server     |
                           | batch | http | unslop   |
                           +-------------------------+
```

---

## 为什么选择 Huginn & Muninn？

| 工程维度 | 纯 Markdown 提示词规则 | 传统 Husky / 重型 Docker 向量库 | Huginn & Muninn |
|---|---|---|---|
| **测试通过后顺手改一行再提交** | 全靠模型自觉，极易漏检 | Husky 每次提交跑全量钩子，耗时高 | `PostToolUse` 实时计算磁盘 `SHA-256`，改 1 字节立即作废回执，`PreToolUse` 拦截 `git commit` |
| **0 用例假绿灯** | 模型看到退出码 `0` 就宣称通过 | 通常不校验实际用例数 | 自动识破 `Ran 0 tests` / `0 passed` / `0 变更空跑`，无单测仓库自动降级为静态校验（`tsc` / `py_compile` / `go vet`） |
| **嵌套命令与绕过提交门禁** | 容易被子 Shell 或编码参数绕过 | 无法防护工具调用层 | 跨 Shell 3 层 AST 递归拆包（含 PowerShell `-enc` 解码），封死 `--no-verify` 与 `--amend`，未闭合引号 Fail-Closed |
| **跨会话记忆与资源开销** | 上下文压缩后直接失忆 | 需维护 Docker、向量库与常驻大内存 | 本地 SQLite FTS5 v5（`<22MB` RSS，`p50 <5ms`），`modules/*.md` 读送 L1 避坑摘要、未读盲改触发 L2 `blind_edit_guard` |
| **前端视觉回归验收** | 只能靠模型文字脑补布局 | 需单独搭建 Playwright CI 流程 | `cm ui` 抓 `390x844` + `1440x900` 双视口，生成 `<512KB` 纯 HTML+CSS 对比页，暂存区隔离防 `--before` 污染 |
| **后台巡检空转烧 Token** | 定时任务每次都唤醒大模型 | 不适用 | `--precheck` 无新增日志或触发条件时直接返回 `1` 静默退出（`0` Token 消耗） |

---

## 2 分钟快速上手

### 1. 克隆仓库，先跑全量自检亲眼见绿

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
python3 -X utf8 scripts/run_all_tests.py
```

Windows PowerShell：

```powershell
python -X utf8 scripts/run_all_tests.py
```

预期输出：
- **隐私审计门禁**：`PASS`（`0 leaks`）
- **雾尼 Muninn**：`22/22 suites passed (25 tests, 0 failures)`
- **福金 Huginn**：`7/7 suites passed (34 assertions, 0 failures)`
- **Orca 插件**：`validate` / `check` / `test` `4/4 passed`（未安装 `orca` CLI 时自动跳过）

### 2. 预演、安装与环境体检（非破坏式）

```bash
python3 -X utf8 scripts/install.py --dry-run
python3 -X utf8 scripts/install.py
python3 -X utf8 scripts/install.py --doctor
```

安装脚本绝不覆盖已有记忆或策略文件，会自动完成：
1. 在 `~/.local/bin` 写入 `cm` 启动垫片（macOS/Linux 为 `cm`，Windows 为 `cm.cmd` 与 `cm.ps1`）。
2. 在 `~/.huginn-muninn/memory` 初始化干净的本地记忆金库（支持 `--memory-root` 自定义目录）。
3. 在 `~/.huginn-muninn/memory/.config/rendered-harnesses/` 渲染带本机真实路径的 Hooks 与 MCP 配置片段。
4. 启用本仓库 `.githooks/pre-commit`，提交前自动执行 `scripts/privacy_audit.py --staged`。

### 3. 配置本地项目表与私有红线策略

请仅在本地私有记忆金库内编辑以下两份文件（绝不提交到公开仓库）：
- `~/.huginn-muninn/memory/.config/projects.json`：登记本机仓库路径、别名与 Git Remote。
- `~/.huginn-muninn/memory/.config/policy.json`：填写私有 `forbidden_domains`、`forbidden_ssh_hosts`、`protected_private_dirs` 与 `blocked_ports`。

### 4. 日常 `cm` 口令速查

| 命令 | 作用 |
|---|---|
| `cm check [files...] [--typecheck] [--unslop]` | 5 步增量单测发现（含 0 单测静态降级），通过后签发 HMAC 验证回执 |
| `cm ui /route [--before\|--after]` | `390x844` + `1440x900` 双视口截图与 `<512KB` 纯 HTML+CSS 对比页 |
| `cm server [/a,/b] [--seo] [--ui /a --after]` | `<60ms` 复用同仓开发服或托管启动，连续 4xx/5xx 秒退诊断 |
| `cm batch --cmd 'a::cmd1' --cmd 'cmd2' --fail-fast` | 并发批处理，首错 `<0.2s` 连根终止兄弟进程树 |
| `cm http https://... [--seo]` | HTTP 状态、重定向与 SEO 探测，内置安全红线拦截 |
| `cm unslop README.zh-CN.md --mode auto` | 中英双语去 AI 味套话与破折号密度初筛 |
| `cm doctor` | 检查 Python、SQLite FTS5、Git、`cm` 垫片与记忆金库健康状态 |
| `cm report [--precheck]` | 7 天执行遥测与门禁摩擦融合周报 |
| `cm selftest` | 运行福金 7 大自检套件（34 项断言） |

---

## 核心层与可选适配器（Core vs. Optional Adapters）

仓库将纯 Python 通用核心与可选桌面控制面彻底解耦。没有安装 Orca 的 Claude Code、Codex 与 Antigravity 开发者同样可以在 2 分钟内跑起完整核心能力：

| 层级 | 目录 | 依赖 | 能力 |
|---|---|---|---|
| **Huginn Core** | `packages/huginn/` | Python 3.10+（仅标准库） | `cm` v3.2 CLI + 8 份按需微剧本 + 脱敏遥测 + 7 套自检 |
| **Muninn Core** | `packages/muninn/` | Python 3.10+（内置 SQLite FTS5） | 记忆金库、7 工具 STDIO MCP、`<15ms` 门禁、三级 Bot 沙箱、22 套自检 |
| **Harness 配置模板** | `adapters/harnesses/` | Antigravity / Claude Code / Codex | 开箱即用的 Hooks 与 MCP 配置样例 |
| **Orca 侧边栏插件**（可选） | `adapters/orca-plugin/` | Orca Desktop `>=1.4.259` | `local.muninn-panel` v7.3.0：零额度拍板、两步划掉待办、一键拉起 `--surface chat` 原生聊天（`4/4` 单测全绿） |

可选安装 Orca Desktop 侧边栏插件：

```bash
orca plugin validate adapters/orca-plugin
orca plugin test adapters/orca-plugin
orca plugin install adapters/orca-plugin
```

---

## 跨平台工程细节与延伸文档

所有跨系统原语集中在 `packages/muninn/bin/platform_compat.py`，并在 CI 矩阵（`ubuntu-latest` / `macos-latest` / `windows-latest`）持续验证：
- 统一路径规范化（`canon_path`），确保不同斜杠与盘符大小写下的 HMAC `cwd_tag` 严格一致。
- 跨端排他文件锁（POSIX 使用 `fcntl.flock`，Windows 使用 1 字节 `msvcrt.locking` 加 `.holder.json`）。
- 进程树连根终止（POSIX 使用 `os.killpg`，Windows 使用 `CREATE_NEW_PROCESS_GROUP` 加 `taskkill /F /T`）。
- SQLite 安全索引重建（使用 `sqlite3.Connection.backup()`，避免 Windows 覆盖已打开句柄报错）。

延伸阅读：
- **[架构参考（`ARCHITECTURE.md`）](./ARCHITECTURE.md)**：回执签名结构、跨子目录隔离、三级锁序、整理员 9 大不变量与双系统对照矩阵。
- **[安全与隐私模型（`SECURITY.md`）](./SECURITY.md)**：`policy.json` 物理隔离、通用工程红线、三阶段敏感信息脱敏与提交前隐私扫描。
- **[贡献指南（`CONTRIBUTING.md`）](./CONTRIBUTING.md)**：零依赖原则、三端同源测试与“先写复现再修复”的 PR 规范。
- **[视觉与叙事设计说明（`docs/DESIGN_RATIONALE.md`）](./docs/DESIGN_RATIONALE.md)**：受众痛点、Logo 与横幅隐喻、README 转化动线及仓库发布元数据。

---

## 开源协议

[MIT License](./LICENSE)
