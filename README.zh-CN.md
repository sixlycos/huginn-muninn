<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn（`cm` v3.1 通用纯 Rust 版）

**不管你用哪款 AI 写代码工具，都能直接用的“改完即查、秒级撤回、跨文件调用防崩与零依赖页面验收”单文件工具。**

**`100%` 纯 Rust 单文件 `cm`** · **`0` Python / `0` Playwright / `0` MCP / `0` 常驻后台** · **内置 `10` 大语言语法树** · **`0%` 同名函数跨文件误报**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Pure Rust](https://img.shields.io/badge/Core-100%25%20Pure%20Rust-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [解决了什么真痛点](#用大白话说清楚-cm-到底干哪-4-件事) · [全 ADE 支持表](#不管用什么-ade-都能直接配) · [10 秒上手](#10-秒快速上手) · [命令速查](#日常命令速查) · [各编辑器接入指南](./docs/ADE_SETUP.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="cm v3.1 实测基准" src="./assets/benchmarks-light.svg" width="860" />
</picture>

</div>

---

## 用大白话说清楚：`cm` 到底干哪 4 件事？

平时无论在 **Cursor**、**Windsurf**、**VS Code**、**Zed**、**Neovim**，还是在 **Claude Code**、**Codex**、**Antigravity**、**Aider**、**OpenCode** 里让 AI 改项目，最容易翻车的就是四件事：**改了函数参数把别处调用改崩了却没发现**、**项目禁令写进文档 AI 照样忘**、**AI 改乱了想撤回却怕把自己刚手写的代码洗掉**、**跑个截图验收还得装一堆 Python / Playwright 环境**。

`cm` v3.1 把所有外部运行时和后台进程彻底砍掉，编译出来**只有一颗独立可执行文件 `cm`（Windows 下 `cm.exe`）**，干干净净解决这四件事：

1. **多语言 Monorepo 自动识别 + `0%` 误报的跨文件调用检查**
   - 进任何仓库自动扫描整棵目录树里的子项目（`package.json`、`tsconfig.json`、`Cargo.toml`、`pyproject.toml`、`go.mod`、`pom.xml`、`build.gradle`、`*.csproj`、`CMakeLists.txt`）。
   - 静态内置 **10 大主流语言**真实语法树（`TypeScript`、`TSX`、`JavaScript`、`Vue/Svelte/Astro <script>` 精确还原原文件行号、`Python`、`Rust`、`Go`、`Java`、`C`、`C++`、`C#`），并自动识别 **30+ 种扩展语言**。
   - **宁缺毋滥，0 同名误报**：只有当下游文件通过明确的 `import` / `use` / `#include`（含 `tsconfig.json` `@/*` 路径别名、Python 相对导入、Go 包路径）指向被改文件时，参数个数不匹配或导出被删才会报警，绝不因为两个无关文件都有 `validate()` 瞎报错。
2. **`<5 ms` 秒级撤回与重做（`cm undo` / `cm redo`）**
   - 利用独立的临时 Git 索引（`.git/cm/temp.index`）和 `refs/cm/checkpoints/<seq>` 做零拷贝快照，不复制文件夹、**绝不污染 `git log` 提交历史**。
   - 执行 `cm undo` 前会自动把你当前没提交的手写代码先存进 `redo` 栈 —— 随时跑 `cm redo` 就能 100% 字节不差（包括 LF/CRLF 换行符）找回手写进度。
3. **看得懂的明文 TOML 规则 + 手改候选确认制（不乱塞黑盒规则）**
   - 个人规则放 `~/.cm/rules.toml`（逛第三方开源仓零痕迹），团队共享规则放 `.cm/rules.toml`，直接用 `$VAR` / `$$$` 代码片段写规则；语法树自动屏蔽代码注释，**注释里写违禁词绝不误报**。
   - AI 写的代码被你连续 2 次亲手改成同一种写法，只会先进入 `~/.cm/candidates.toml` 待确认池，必须由你显式执行 `cm rules approve <id>` 才会转正生效。
4. **零依赖本地开发服与原生浏览器双视口截图（`cm server` / `cm ui`）**
   - 自动复用已开的开发服端口，遇到 `404`/`500` `<1 秒` 快速报错止损，退出时连根清理子进程树。
   - `cm ui /pricing --after` 直接用纯 Rust 连接本机现成 Chrome 或 Edge 的原生 CDP 接口（**彻底告别 Python 与 Playwright**），一次拍齐手机（`390×844`）+ 桌面（`1440×900`）截图、检查横向溢出与控制台报错，并生成 `<512 KB` 前后对比单页。

---

## 三条绝不越界的规矩（不替你当爹）

- **绝不碰你的 `git push`、`ssh` 与任何远端发布命令**：推不推代码、发不发版完全是你自己的事，`cm` 绝不拦截或弹窗审问任何远端命令。
- **绝不偷偷改全局配置或偷装插件**：直接跑 `cm init` **100% 只读**（`0` 文件写入），只打印识别到的项目结构与本机编辑器；想要挂载哪家 Hook 或生成哪家配置，必须显式传参（如 `--claude`、`--zed-lsp`），且修改前必留 `.cm.bak` 备份。
- **运行期 100% 离线、零常驻幽灵进程**：`cm hook` `<5 ms` 同步跑完即退；`cm lsp` 严格跟随编辑器窗口关闭（`EOF`）立刻退出。

---

## 不管用什么 ADE 都能直接配

| 你在用的开发环境 | 接入方式 | 一行命令 / 配置位置 |
|---|---|---|
| **Cursor / Windsurf / VS Code** | `cm lsp` 标准语言服务（实时红波浪线） | [`adapters/vscode-cm-lsp`](./adapters/vscode-cm-lsp) + `cm init --vscode-lsp` |
| **Zed** | `cm lsp` 原生 STDIO LSP | `cm init --zed-lsp` |
| **Neovim (`0.10+`)** | `cm lsp` 内置 `vim.lsp.start` | 见 [`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md) 8 行配置 |
| **Claude Code** | `<5 ms` 改前快照 + 改后即查钩子 | `cm init --claude`（卸载：`cm uninstall --claude`） |
| **OpenAI Codex** | `<5 ms` 改前快照 + 改后即查钩子 | `cm init --codex`（卸载：`cm uninstall --codex`） |
| **Google Antigravity** | `<5 ms` 改前快照 + 改后即查钩子 | `cm init --antigravity`（卸载：`cm uninstall --antigravity`） |
| **Aider / OpenCode / 纯终端** | 命令行 + Git 时间轴 + 跨工具交接便签 | `cm brief`、`cm check --fast`、`cm undo`、`cm handoff` |

完整复制即用配置与一键卸载指南见：**[`docs/ADE_SETUP.md`](./docs/ADE_SETUP.md)**。

---

## 10 秒快速上手

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. 编译纯 Rust 单文件可执行程序（无需安装 Python 或 Node 依赖）
cargo build --release

# 2. 将 target/release/cm（Windows 下为 target\release\cm.exe）放入 PATH（如 ~/.local/bin/）
cm doctor

# 3. 在任意项目下只读预览识别到的子包、语言和本机编辑器（0 文件修改！）
cm init
```

---

## 日常命令速查

| 命令 | 用途 |
|---|---|
| `cm init` | **只读扫描**：打印项目子包分区、语言分布与本机可用 ADE 接入选项（`0` 文件改动） |
| `cm init [--claude\|--codex\|--antigravity\|--zed-lsp\|--git-hook\|--project-rules]` | 按需显式开启指定接入项（原配置自动备份为 `.cm.bak`） |
| `cm uninstall [--all\|--claude\|...]` | 一键还原 `.cm.bak` 备份并彻底移除钩子 |
| `cm lsp` | 启动随编辑器生灭的标准 STDIO Language Server |
| `cm brief [目录或文件...]` | 秒看 Monorepo 子包、导出函数、**真实导入绑定**的下游调用方与当前分支交接便签 |
| `cm check [文件...] [--fast]` | 跑 TOML 规则 + 0 误报跨文件调用签名检查 + 受影响子包检查 |
| `cm undo [步数\|cp-id]` / `cm redo` | `<5 ms` 零拷贝撤回与手写代码无损恢复（不污染 `git log`） |
| `cm sandbox <start\|list\|diff\|apply\|abort>` | 秒开共享 `node_modules` / `.venv` / `target` 的独立隔离试验副本 |
| `cm server [/route] [--seo] [--ui]` | 复用或拉起本地开发服（`404`/`500` 秒退止损，退出清干净整棵进程树） |
| `cm ui <url_or_route> [--before\|--after]` | 直连本机 Chrome/Edge 原生 CDP 拍手机+桌面双视口截图并生成 `<512 KB` 对比页 |
| `cm ship [-m "提交说明"] [--dry-run]` | 跑完检查、保存 `.cm/reports/*.json` 本地验收单并创建本地 commit（绝不代跑 `git push`） |
| `cm handoff ["便签"\|--show\|--clear]` | 在 `.git/cm/handoff.md` 留 `<20` 行跨工具交接便签（不进 Git，切分支自动失效防串味） |
| `cm rules <list\|candidates\|approve\|dismiss\|stats>` | 查看当前规则、审阅从手改里学到的候选规则并显式批准转正 |
| `cm audit-privacy [--staged]` | 扫描仓库是否误带个人本机路径、机器名或真实 API 密钥 |

---

## 旧版 Python 归档

旧版 v2.x Python 脚本与记忆套件已永久归档于 Git 标签 [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy)。
