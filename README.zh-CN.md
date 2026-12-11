<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn（`cm` v3.1.1 纯 Rust 单文件版）

**一颗纯 Rust 单文件工具：不管你用哪款 AI 写代码工具，改完即查跨文件调用防崩、基于影子 Git 的无损撤回重做、明文规则防踩坑、零依赖原生浏览器双视口验收。**

**100% 纯 Rust 单文件 `cm`** · **`0` Python · `0` Playwright · `0` 常驻 MCP · `0` 后台进程** · **`#![forbid(unsafe_code)]`** · **导入绑定跨文件调用检查**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Pure Rust](https://img.shields.io/badge/Core-100%25%20Pure%20Rust-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Safety](https://img.shields.io/badge/unsafe__code-forbidden-D97706?style=flat-square)](./ARCHITECTURE.md)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [解决哪 4 个真痛点](#用大白话说清楚-cm-解决哪-4-个真痛点) · [三条不越界规矩](#三条绝不越界的规矩) · [全 ADE 通用接入](#全-ai-开发环境通用接入) · [10 秒上手](#10-秒快速上手) · [命令速查](#日常命令速查) · [接入指南](./docs/ADE_SETUP.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="cm v3.1 纯 Rust 实测工程指标" src="./assets/benchmarks-light.svg" width="860" />
</picture>

</div>

---

## 用大白话说清楚：`cm` 解决哪 4 个真痛点？

无论你在用 **Cursor**、**Windsurf**、**VS Code**、**Zed**、**Neovim**，还是 **Claude Code**、**OpenAI Codex**、**Google Antigravity**、**Aider**、**OpenCode**，让 AI 改代码最容易翻车的就是四件事：

1. 改了函数参数或删了导出，把别的文件里的调用悄悄改崩了。
2. 项目踩坑规范写进文档，换个会话 AI 照样忘。
3. AI 改乱了想回退，却怕把自己刚手写但还没提交的代码一起洗掉。
4. 本地开发服报 404/500 卡死 60–90 秒，或者为了截一张图还得折腾 Python + Playwright 环境。

`cm` v3.1 把所有外部运行时和常驻服务彻底砍掉，编译出来**只有一颗独立可执行文件 `cm`（Windows 下 `cm.exe`）**——**`0` Python、`0` Playwright、`0` 常驻 MCP、`0` 后台幽灵进程**，直接解决这四件事：

### 1. 多语言 Monorepo 自动识别 + `0%` 同名误报的跨文件调用检查
- 进仓库自动扫描整棵目录树子项目（`package.json`、`tsconfig.json`、`Cargo.toml`、`pyproject.toml`、`go.mod`、`pom.xml`、`build.gradle`、`*.csproj`、`CMakeLists.txt`）。
- 静态内置 **10 大主流语言** Tree-sitter 语法树（`TS`、`TSX`、`JS`、`Vue/Svelte/Astro <script>` 精确还原原文件行号、`Python`、`Rust`、`Go`、`Java`、`C`、`C++`、`C#`），并自动识别 **30+ 种扩展语言**。
- **0% 同名函数误报**：只有当下游文件通过明确的 `import` / `use` / `#include`（支持 `tsconfig` `@/*` 路径别名与 Python 相对导入）指向被改文件时，才会报参数签名断裂；两个毫不相干的文件都有 `validate()` 绝不误报。

### 2. 影子 Git 无损撤回与重做（`cm undo` / `cm redo`）
- 基于独立影子索引（`.git/cm/temp.index`）与 `refs/cm/checkpoints/<seq>` 做工作区快照，不复制目录、**不污染 `git log`**。
- 执行 `cm undo` 前会自动把当前未提交改动压入 `redo` 栈；随时跑 `cm redo` 即可 **100% 字节级（含 LF/CRLF 换行符）无损找回**。
- **Windows 11 实测耗时（`cm` v3.1.1 release，含进程启动）**：50 文件仓库下，`PreToolUse` 自动快照中位数 **261 ms**（252–283 ms）、`PostToolUse` 检查中位数 **149 ms**（138–163 ms）、`cm undo` 中位数 **340 ms**（318–456 ms）、`cm redo` 中位数 **197 ms**（178–208 ms）；500 文件仓库下，`PreToolUse` 自动快照中位数 **487 ms**，`cm undo` 中位数 **633 ms**。由于目前每次 AI 写入前的自动快照仍调用 Git 对整棵工作区建影子索引，Windows 下约在百毫秒级（计划在 v4 阶段 2 改为纯 Rust 单文件 blob 账本以大幅提速）。

### 3. 明文双层 TOML 规则 + 候选确认制
- 个人规则放 `~/.cm/rules.toml`（逛第三方开源仓库零痕迹），团队规则放 `.cm/rules.toml`，直接用 `$VAR` / `$$$` 代码模板编写；AST 自动屏蔽代码注释，**注释里提到违禁词 0 误报**。
- 你连续 2 次亲手把 AI 写的代码改成同一种写法，只会先进入 `~/.cm/candidates.toml` 待确认池，必须显式执行 `cm rules approve <id>` 才会生效。

```toml
# .cm/rules.toml — 看得懂的明文模板，自动忽略注释
[[rules]]
id = "no-raw-sql-format"
languages = ["python"]
pattern = "cursor.execute(f$$$)"
message = "请使用参数化 SQL 查询，禁止直接用 f-string 拼接 SQL。"
```

### 4. 零依赖开发服秒退止损 + 原生 Chrome/Edge CDP 双视口验收（`cm server` / `cm ui`）
- `cm server` 自动复用已运行的本地开发服，遇到 `404`/`500` 在 **`<1 s`** 内快速止损（告别 60–90 s 盲等），退出时连根清理子进程树。
- `cm ui /pricing --after` 用纯 Rust 直连本机现成 Chrome / Edge 的原生 CDP WebSocket（`0` Python、`0` Playwright），一次拍齐手机（`390×844`）+ 桌面（`1440×900`）截图、检查横向溢出与控制台报错，并生成 `<512 KB` HTML 对比页。

---

## 三条绝不越界的规矩

- **绝不拦截或触碰你的 `git push`、`ssh` 与任何远端部署命令**：推代码、发版本完全由你做主，`cm` 绝不拦路。
- **`cm init` 无参数时 100% 只读（`0` 文件修改）**：所有钩子或编辑器配置写入都必须显式传参（如 `--claude`、`--zed-lsp`），写入前自动生成 `.cm.bak` 备份；随时运行 `cm uninstall` 一键还原。
- **运行期 100% 离线、0 常驻后台进程**：`cm hook` 按需同步跑完即退，`cm lsp` 随编辑器关闭立即退出。

---

## 全 AI 开发环境通用接入

不绑定任何单一客户端，按你当前的开发环境按需接入：

| 开发环境（ADE） | 接入方式 | 一行命令 / 配置位置 |
|---|---|---|
| **Cursor / Windsurf / VS Code** | `cm lsp` 标准 STDIO Language Server | 45 行透明扩展 [`adapters/vscode-cm-lsp`](./adapters/vscode-cm-lsp) + `cm init --vscode-lsp` |
| **Zed** | `cm lsp` 原生 STDIO LSP | `cm init --zed-lsp` |
| **Neovim (`0.10+`)** | `cm lsp`（8 行 `vim.lsp.start`） | 见 [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) |
| **Claude Code** | 同步编辑钩子 | `cm init --claude`（卸载：`cm uninstall --claude`） |
| **OpenAI Codex** | 同步编辑钩子 | `cm init --codex`（卸载：`cm uninstall --codex`） |
| **Google Antigravity** | 同步编辑钩子 | `cm init --antigravity`（卸载：`cm uninstall --antigravity`） |
| **Aider / OpenCode / 纯终端** | 命令行 + Git 时间轴 + 跨工具交接便签 | `cm brief`、`cm check --fast`、`cm undo` / `cm redo`、`cm handoff` |

完整复制即用配置与一键卸载步骤见：**[`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md)**。

---

## 10 秒快速上手

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. 编译纯 Rust 单文件可执行程序（macOS / Linux / Windows，无需 Python 或 Node）
cargo build --release

# 2. 将 target/release/cm（Windows 下为 target\release\cm.exe）放入 PATH
#    例如 /Users/you/.local/bin/ 或 C:\Users\you\.local\bin\，然后体检：
cm doctor

# 3. 在任意仓库只读预览自动识别到的子项目与本机编辑器（0 文件修改！）
cm init
```

日常高频终端流水线：

```bash
cm brief                     # 秒看子项目分区、导出函数、真实导入调用方与交接便签
cm check --fast              # 跑 TOML 规则 + 0% 误报跨文件调用签名检查
cm undo                      # 影子 Git 撤回（自动把未提交改动压入 redo 栈）
cm redo                      # 100% 字节级无损找回手写进度
cm ui /pricing --after       # 原生 Chrome/Edge CDP 拍手机+桌面双视口并生成对比页
```

---

## 日常命令速查

| 命令 | 用途 |
|---|---|
| `cm init` | **只读扫描**：预览 Monorepo 子项目、语言分布与可用 ADE 接入项（`0` 文件改动） |
| `cm init [--claude\|--codex\|--antigravity\|--zed-lsp\|--vscode-lsp\|--git-hook\|--project-rules]` | 按需显式开启指定接入项（原配置自动留 `.cm.bak` 备份） |
| `cm uninstall [--all\|--claude\|...]` | 一键还原 `.cm.bak` 备份并彻底移除钩子 |
| `cm lsp` | 启动随编辑器关闭即退的标准 STDIO Language Server |
| `cm brief [路径...]` | 秒看 Monorepo 子包、导出函数、**真实导入绑定**的下游调用方与分支交接便签 |
| `cm check [文件...] [--fast]` | 跑双层 TOML 规则 + 0% 误报跨文件调用检查 + 受影响子项目检查 |
| `cm undo [步数\|cp-id]` / `cm redo` | 影子 Git 撤回与未提交改动字节级无损恢复（不污染 `git log`） |
| `cm checkpoint [label]` / `cm timeline` | 手动打影子快照并查看撤回/重做时间轴 |
| `cm sandbox <start\|list\|diff\|apply\|abort>` | 秒开共享 `node_modules` / `.venv` / `target` 的独立隔离试验区 |
| `cm server [/route] [--seo] [--ui]` | 复用或拉起本地开发服（`404`/`500` `<1 s` 快速止损并清理子进程树） |
| `cm ui <url_or_route> [--before\|--after]` | 直连本机 Chrome/Edge 原生 CDP 拍手机（`390×844`）+ 桌面（`1440×900`）双视口 `<512 KB` 对比页 |
| `cm http <url...> [--seo]` | 快速探测 HTTP 状态码、重定向链与 SEO 元信息 |
| `cm ship [-m "提交说明"] [--dry-run] [--fast]` | 跑完验收、保存 `.cm/reports/*.json` 并创建本地 commit（绝不代跑 `git push`） |
| `cm handoff ["便签"\|--show\|--clear]` | 在 `.git/cm/handoff.md` 留 `<20` 行跨工具交接便签（不进 Git，切分支自动失效） |
| `cm rules <list\|candidates\|approve\|dismiss\|stats>` | 管理 `~/.cm/rules.toml` 与 `.cm/rules.toml`，审阅并显式批准候选规则 |
| `cm lang <list\|detected>` / `cm notes <list\|find\|add>` | 查看支持/检测到的语言与轻量项目决策笔记 |
| `cm audit-privacy [--staged]` | 扫描仓库是否误带个人本机路径、机器名或真实 API 密钥 |

---

## 纯 Rust 架构与延伸文档

全仓 7 个 Crate 均开启 `#![forbid(unsafe_code)]`：

- `cm-protocol` — 公共协议类型、跨 ADE Hook 报文与跨平台规范化路径
- `cm-polyglot` — Monorepo 自动识别、10 大内置 Tree-sitter 语法树、30+ 扩展语言与导入绑定调用图
- `cm-rules` — 双层 TOML 规则（`~/.cm/rules.toml` + `.cm/rules.toml`）、AST 注释屏蔽与候选池 `~/.cm/candidates.toml`
- `cm-timeline` — 独立影子索引撤回/重做时间轴与 `cm sandbox` 隔离试验区
- `cm-lsp` — 随编辑器生灭的标准 STDIO Language Server
- `cm-web` — 本地开发服秒退管理与原生 Chrome/Edge CDP 双视口对比引擎
- `cm-cli` — 单文件 CLI 入口、跨工具交接便签与纯 Rust `cm audit-privacy`

延伸阅读：**[架构设计（ARCHITECTURE.md）](./ARCHITECTURE.md)** · **[各编辑器接入指南（docs/ADE_SETUP.md）](./docs/ADE_SETUP.md)** · **[安全模型（SECURITY.md）](./SECURITY.md)** · **[贡献指南（CONTRIBUTING.md）](./CONTRIBUTING.md)**

---

## 旧版 v2.x Python 归档与开源协议

旧版 v2.x Python 代码（已从 `main` 净删减 1.5 万+ 行）永久归档于 Git 标签 [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy)。

本项目采用 [MIT License](./LICENSE) 开源。
