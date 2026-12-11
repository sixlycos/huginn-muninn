<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn（`muninn` v4.0 纯 Rust 单文件版）

**专为 Claude Code、OpenAI Codex、Google Antigravity（AGY CLI）与 Orca 打造的纯 Rust 工作区状态记录器、改前防覆盖护栏与跨文件调用检查工具。**

**100% 纯 Rust 单文件（`muninn`）** · **Windows release 实测体积 `8.55 MiB`** · **`0` Python · `0` 常驻 MCP · `0` 后台进程** · **`#![forbid(unsafe_code)]`**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Pure Rust](https://img.shields.io/badge/Core-100%25%20Pure%20Rust-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Safety](https://img.shields.io/badge/unsafe__code-forbidden-D97706?style=flat-square)](./ARCHITECTURE.md)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [解决哪 4 个真痛点](#解决哪-4-个真痛点) · [实测指标](#windows-11-实测指标) · [三条不越界规矩](#三条绝不越界的规矩) · [快速上手](#快速上手) · [命令速查](#日常命令速查) · [接入指南](./docs/ADE_SETUP.md)

</div>

---

## 解决哪 4 个真痛点

在同一仓库里交替使用 **Claude Code**、**OpenAI Codex**、**Google Antigravity（AGY CLI）** 以及 **Orca** 多 worktree 并行开发时，最常遇到四个真实问题：

1. **手写改动被悄悄覆盖**：你刚手改了几行代码，下一个 agent 凭旧上下文写入同一文件，直接把你的改动冲掉。
2. **跨会话/跨工具失忆**：换到新会话或另一个 agent 时，它不知道你刚改过哪几行、哪条测试命令已经连续挂了两次、或者上个 agent 改了哪些还没提交的文件。
3. **跨文件调用悄悄改崩**：agent 改了导出函数签名，却没同步更新其他文件里的调用方。
4. **多 worktree 并行撞车与回退风险**：两个 Orca worktree 同时改同一个文件，或者想回退 AI 改动时担心洗掉自己还没提交的手写代码。

`muninn` 用**一颗独立原生可执行文件**（Windows x86_64 stripped release 实测 **`8.55 MiB`**，`0` Python、`0` 常驻 MCP、`0` 后台守护进程，运行期 100% 离线）解决这四件事：

> **从 `cm` v3.x 升级说明**：v4.0 正式更名为 `muninn`。过渡期仍提供 `cm` 别名二进制（调用时在 stderr 打印 `cm is renamed to muninn; this alias will be removed in v4.1`，其余行为一致）。全局目录迁移至 `~/.muninn/`、项目规则迁移至 `.muninn/rules.toml`，同时兼容读取旧 `~/.cm/` 与 `.cm/rules.toml`（不自动搬迁，运行 `muninn doctor` 时会给出提示）；`muninn uninstall` 同时支持还原 `.muninn.bak`/`.cm.bak` 并清理新旧 `muninn hook`/`cm hook` 条目。

### 1. 外部改动归因 + 改前“拒绝一次”防覆盖
- 在每个 worktree 独立的 `<git-dir>/muninn/writes.json` 账本中记录每次 AI 写入，并用纯 Rust 写入 Git loose blob 快照（hook 热路径不拉起 `git` 子进程）。
- AI 改文件前，用 6 步 AST 归因算法区分真实外部改动与无害漂移（格式化、仅重排 import、CRLF 规范化、Git 切分支/pull），只对真实外部改动触发拦截。
- 发现未合并的外部改动时，**改前拒绝一次**并给出精确行号与内容锚点，促使 agent 重新读取文件并保留你的手写改动（Antigravity `agy -p` 已完成真机端到端验证；Claude Code 与 Codex 的真实模型拒绝一次验证计划在 v4.0 发版前补齐）。

### 2. 新会话黑匣子（`<=600` 字符）与失败命令记账
- 新会话首次事件（`SessionStart` / `UserPromptSubmit` / `PreInvocation`）按优先级注入精简黑匣子：分支置顶便签（`muninn pin`）→ 外部改动 hunk → 未恢复的失败命令 → 最近未提交的 AI 改动；干净分支输出 `{}`（零额外噪音）。
- 仅在提供确定退出码的 harness 上采集命令失败（脱敏密钥、重复撞墙提醒），命令跑通或相关文件改动后自动清除。

### 3. 多语言导入绑定调用检查 + 明文双层 TOML 规则
- 静态内置 **7 种 Tree-sitter 语法树**：`TypeScript`、`TSX`、`JavaScript`、`Vue/Svelte/Astro（<script> 精确还原原文件行号）`、`Python`、`Go`、`Rust`。
- 其余扩展语言（含 `C`、`C++`、`Java`、`C#`、`Kotlin`、`Swift`、`Ruby`、`PHP`、`Zig` 等）继续支持仓库自动识别与 `.muninn/rules.toml` 规则，并通过本地插件目录 `~/.muninn/grammars`（`muninn lang add <name>`）扩展。
- 基于 `postcard` + `crc32fast` 维护增量反向导入索引（`<git-dir>/muninn/index.bin`），取消 800 文件扫描上限，只有存在真实解析导入绑定的调用方才会触发签名断裂告警。
- 支持个人规则（`~/.muninn/rules.toml`）与项目规则（`.muninn/rules.toml`），使用 `$VAR` / `$$$` 代码模板并由 AST 自动屏蔽注释。

### 4. Orca 只读面板与同仓兄弟 worktree 并行提醒
- `muninn status --json [--path <worktree>]` 输出当前 worktree 的真实状态（Schema 见 [`docs/STATUS_SCHEMA.md`](./docs/STATUS_SCHEMA.md)），供只读版 [`adapters/orca-plugin`](./adapters/orca-plugin) 侧边栏展示。
- 多 worktree 并行开发时，`PreToolUse` 直接在 Rust 内读取兄弟 worktree 的 `<common-git-dir>/worktrees/*/muninn/writes.json`（不调用 `git`），若目标文件在另一 worktree 中存在 24 小时内未提交的 AI 写入，则附带一行合并冲突提醒（只提醒、不拒绝）。
- `muninn undo` / `muninn redo` 支持基于单文件 blob 账本与影子 Git 快照的无损撤回与重做，不污染 `git log`。

---

## Windows 11 实测指标

以下均为 Windows 11 x86_64 stripped release 二进制（`target\release\muninn.exe`）含进程启动的真实墙钟测量值：

| 指标 | 实测结果 | 测试条件 |
|---|---|---|
| 发布二进制体积（stripped） | **`8.55 MiB`**（`8,962,048` 字节；`.text` 段 `3.2 MiB`） | v4.0 精简后实测（删减前基线为 `22.42 MiB` / `23,508,480` 字节） |
| `PreToolUse` / `PostToolUse`（仅改函数体） | **`17–25 ms`** / **`21–40 ms`** | 5,000 文件仓库 |
| `PostToolUse`（修改导出签名，全量反向导入检查） | **p50 `74.4 ms`**、**p95 `85.1 ms`**、max `98.9 ms` | 20,000 文件仓库、5,000 个调用方全部计入（`postcard` 增量索引） |

---

## 三条绝不越界的规矩

- **绝不拦截或触碰 `git push`、`ssh`、`gh`、`wrangler` 与任何远端部署命令**：推代码和发布完全由你控制。
- **`muninn init` 无参数时 100% 只读（`0` 文件修改）**：所有 hook 配置写入必须显式传参（`--claude`、`--codex`、`--antigravity`、`--project-rules`），检测到已安装自动跳过，首次修改前自动备份 `.muninn.bak`；`muninn uninstall` 一键还原且绝不触碰 `orca-status` 等第三方分组。
- **运行期 100% 离线、0 常驻后台进程**：`muninn hook` 按需同步执行、跑完即退。

---

## 支持的环境

| 环境 | 接入方式 | 安装 / 卸载命令 |
|---|---|---|
| **Claude Code** | 同步 Hooks（`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`Stop`） | `muninn init --claude`（卸载：`muninn uninstall --claude`） |
| **OpenAI Codex** | 同步 Hooks（`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`Stop`） | `muninn init --codex`（卸载：`muninn uninstall --codex`） |
| **Google Antigravity（AGY CLI）** | 命名顶层分组 `"muninn"`（与 `orca-status` 无冲突共存） | `muninn init --antigravity`（卸载：`muninn uninstall --antigravity`） |
| **Orca** | 只读侧边栏面板（`muninn status --json`）+ 兄弟 worktree 并行提醒 | [`adapters/orca-plugin`](./adapters/orca-plugin) |

配置样例与共存细节见：**[`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md)** 与 **[`docs/HOOK_FACTS.md`](./docs/HOOK_FACTS.md)**。

---

## 快速上手

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. 编译纯 Rust 单文件可执行程序（macOS / Linux / Windows，无需 Python 或 Node）
cargo build --release

# 2. 将 target/release/muninn（Windows 下为 target\release\muninn.exe）放入 PATH，然后体检：
muninn doctor

# 3. 在任意仓库只读预览子项目与检测到的 agent 环境（0 文件修改）
muninn init
```

日常高频命令：

```bash
muninn brief                     # 查看子项目分区、导出函数、真实导入调用方与分支置顶便签
muninn status                    # 查看当前 worktree 真实状态（外部改动、未恢复失败、拒绝记录、兄弟 worktree）
muninn check --fast              # 运行 TOML 规则 + 导入绑定跨文件调用签名检查
muninn pin "先完成 webhook 重试逻辑再动计费模块"  # 置顶 <=120 字分支便签到新会话黑匣子顶部
muninn undo                      # 撤回 AI 改动（自动把当前未提交改动压入 redo 栈）
muninn redo                      # 字节级无损找回撤回前的改动
```

---

## 日常命令速查

| 命令 | 用途 |
|---|---|
| `muninn init` | **只读扫描**：预览 Monorepo 子项目、语言分布与检测到的 harness（`0` 文件改动） |
| `muninn init [--claude\|--codex\|--antigravity\|--project-rules]` | 按需显式开启指定接入项（已安装自动跳过，首次写入留 `.muninn.bak` 备份） |
| `muninn uninstall [--all\|--claude\|--codex\|--antigravity]` | 还原 `.muninn.bak`/`.cm.bak` 备份并干净移除新旧 `muninn`/`cm` hook 条目 |
| `muninn doctor` | 检查本地 Git、全局配置目录（`~/.muninn`）、旧 `~/.cm` 兼容提示与生效规则数 |
| `muninn brief [路径...]` | 查看 Monorepo 子包、导出函数、导入绑定调用方与当前置顶便签 |
| `muninn status [--json] [--path <worktree>]` | 只读查询当前 worktree 状态（黑匣子预览、外部改动、失败命令、拒绝记录、兄弟 worktree） |
| `muninn check [文件...] [--fast]` | 运行双层 TOML 规则 + 导入绑定跨文件调用检查 + 受影响子项目检查 |
| `muninn undo [步数\|cp-id]` / `muninn redo` | 基于单文件 blob 账本 / 影子 Git 快照撤回与无损恢复（不污染 `git log`） |
| `muninn checkpoint [label]` / `muninn timeline` | 手动打影子快照并查看撤回/重做时间轴 |
| `muninn pin ["<一句话>"\|--show\|--clear]` | 在 `<git-dir>/muninn/pin.json` 置顶一条 `<=120` 字符的分支便签（黑匣子最高优先级） |
| `muninn rules <list\|stats>` | 查看 `~/.muninn/rules.toml` 与 `.muninn/rules.toml` 中生效的规则 |
| `muninn lang <list\|detected\|add <name>>` | 查看 7 种内置 AST 语言、仓库检测到的扩展语言，或准备 `~/.muninn/grammars` 插件目录 |

---

## 纯 Rust 架构与延伸文档

全仓 6 个 Crate 均开启 `#![forbid(unsafe_code)]`：
- `muninn-protocol` · `muninn-recorder` · `muninn-polyglot` · `muninn-rules` · `muninn-timeline` · `muninn-cli`

延伸阅读：**[架构设计（ARCHITECTURE.md）](./ARCHITECTURE.md)** · **[接入指南（docs/ADE_SETUP.md）](./docs/ADE_SETUP.md)** · **[Hook 协议事实核查（docs/HOOK_FACTS.md）](./docs/HOOK_FACTS.md)** · **[Status JSON Schema（docs/STATUS_SCHEMA.md）](./docs/STATUS_SCHEMA.md)** · **[安全模型（SECURITY.md）](./SECURITY.md)** · **[贡献指南（CONTRIBUTING.md）](./CONTRIBUTING.md)**

---

## 旧版 v2.x Python 归档与开源协议

旧版 v2.x Python 代码（已从 `main` 净删减 1.5 万+ 行）永久归档于 Git 标签 [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy)。

本项目采用 [MIT License](./LICENSE) 开源。
