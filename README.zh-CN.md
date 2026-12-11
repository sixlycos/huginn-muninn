<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn v3（福金与雾尼）

**给 AI 编程工具装上“改完即查、隔离试错、自动记规矩”的轻量本地底座 —— 单文件原生运行，0 常驻 MCP 负担。**

**`0` 常驻 MCP** · **`5.3 ms` 极速钩子（`7.5 MB` 内存）** · **`1 ms` 语法与调用方检查** · **`0` 本地管道误弹窗** · **`0` 定时空转 Token**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Rust + Python](https://img.shields.io/badge/Core-Rust%20v3%20%2B%20Python%20Fallback-0F172A?style=flat-square&logo=rust)](./Cargo.toml)
[![Platforms](https://img.shields.io/badge/OS-Windows%2011%20%7C%20macOS%20%7C%20Linux-2563EB?style=flat-square)](./ARCHITECTURE.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [v3 解决了什么问题](#v3-实际解决了哪-4-个痛点) · [快速安装](#快速安装claude-code--codex--antigravity--orca) · [常用命令](#日常命令速查) · [AGENTS.md](./AGENTS.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="Huginn and Muninn 实测工程基准对比" src="./assets/benchmarks-light.svg" width="860" />
</picture>

</div>

---

## v3 实际解决了哪 4 个痛点？

平时用 Claude Code、Codex、Antigravity 写项目，最让人烦的往往是这四件事：**正常跑个本地管道老弹窗**、**改了一个函数把别处调用改崩了却没发现**、**记忆插件和 MCP 越堆越占上下文还天天弹整理窗口**、**本地开发服报错卡死 90 秒**。

v3 把所有花哨包装砍掉，只用一颗 `9 MB` 原生程序（`rvn` / `cm`）直接干四件实事：

1. **改完即查（`1 ms` 查语法、防坑规则和谁在调这个函数）**
   - AI 每次改完 `.ts` / `.tsx` / `.py` / `.rs` 文件，后台轻量守护进程（常驻仅占 **`7.5 MB` 内存**，闲置自动休眠）立刻用 `tree-sitter` 扫一遍真实语法树。
   - 如果括号没闭合、踩了项目禁令（自动跳过代码注释，**注释里提到危险词绝不误报**）、或者改了导出函数的参数个数导致下游文件调用不匹配，当场把具体文件名和行号塞回给 AI 顺手修掉；没问题则 **`0` 字符完全静默**，不再等结束时才弹窗逼它返工。
2. **从你的手改里自动学规矩 —— 越用越省 Token**
   - 彻底拔掉了常驻记忆 MCP（不再占 7 个工具 Schema），也不再高频拉起大模型开“记忆整理会”。
   - AI 刚写完代码、你看不顺眼亲手改掉或撤回的那几行，后台会默默记下前后对比（`0` Token）。**同一个坑你改过 2 次**，`rvn rules sync` 就会自动把它提炼成一条毫秒级代码检查规则，同时**把旧的文字笔记移出日常 Prompt** —— 项目越老练，每轮对话消耗的上下文反而越少。
3. **本地操作不瞎弹窗，高风险试验开隔离副本**
   - 本地管道命令（如 `Get-ChildItem | python`）**100% 直接放行，0 误弹窗**。
   - 想做大改又怕把工作区搞乱？跑 `cm sandbox start` 秒开一个独立 Git 隔离副本（自动软链共享 `node_modules` / `.venv`，不用重装依赖）；改坏了 `cm sandbox abort` 一键扔掉，改好了 `cm sandbox apply` 合回主目录。
   - 只有真正跨出本地的高危动作（`git push`、无 `--dry-run` 的线上部署/DNS 修改、远端 `curl ... | sh` 下载即执行、把真密钥写进源码文件）才会拦下来让你点头。
4. **一条 `cm` 命令搞定项目速览、开发服、双视口截图和干净提交**
   - `cm brief src/billing`：不到 `500` Token 直接列出项目技术栈、导出了哪些函数、下游谁在调用它、最近 Git 改了哪，省掉 AI 开局盲搜 10 个文件。
   - `cm server` 与 `cm ui /pricing --after`：自动复用已启动的同仓开发服，遇到 `404`/`500` `0.35s` 秒退止损，退出连根杀干净子进程树，并生成 `<512 KB` 手机+桌面双视口对比网页。
   - `cm ship -m "feat: ..."`：自动跑完防坑规则与项目检查、在 `.raven/reports/` 留一份 JSON 提交验收单，并只暂存和提交本次改动的文件。

---

## Windows 11 与跨平台实测数据

| 实测项 | 常规 MCP + Python 钩子方案 | Huginn & Muninn v3 | 实际体验差异 |
|---|---|---|---|
| **常驻 MCP 进程与工具占用** | 常驻后台进程 + 每轮带 7 个工具定义 | **`0` 常驻 MCP / `0` 工具定义税** | 上下文更干净，启动更快 |
| **每次工具调用钩子耗时 (`p50`)** | Windows 拉起 Python 约 `~110 ms`/次 | **原生 `5.3 ms`**（含 PS 管道 `10.5 ms`） | **快 10–20 倍**，完全无感 |
| **后台辅助进程内存占用** | `65 MB – 200 MB+`（Node/Python/向量库） | **`7.5 MB` 内存**（闲置自动休眠） | 几乎不占机器资源 |
| **改完文件实时检查耗时** | 无（要等回合结束拦停或手动跑测试） | **内核 `1 ms` / 全链路 `69 ms`** | 函数改崩调用方当场就能发现 |
| **本地管道命令误弹窗率** | 占全部打断的 `37%`（`\| python` 等） | **`0%`**（仅拦远端 `curl/irm \| sh`） | 写代码心流不再被切碎 |
| **长期使用的规则 Token 开销** | 笔记越积越多，Prompt 越来越长 | **越用越少**（重复笔记转成 `0` Token 代码检查） | 每轮对话直接省下 `~900+` Token |

---

## 快速安装（Claude Code · Codex · Antigravity · Orca）

### 方式 A · Rust v3 原生单文件版 *(推荐 —— `<6 ms` 无感钩子 + 改完即查)*

需本机装有 Rust（`cargo`）及 Python `>= 3.10`（供 `cm ui` / `cm server` 浏览器与开发服辅助脚本调用）：

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn

# 1. 编译原生单文件程序 (rvn / cm)
cargo build --release

# 2. 一键接入本地客户端配置（首次修改前自动备份原配置）
python3 -X utf8 scripts/install.py --component both --apply --verify --json
```

*（Windows PowerShell 下将 `target\release\rvn.exe` 复制为 `~/.local/bin/rvn.exe` 与 `~/.local/bin/cm.exe`，即可启用全链路原生极速模式；Orca 用户可运行 `orca plugin install adapters/orca-plugin` 安装侧边栏操作台。）*

### 方式 B · 纯 Python 免编译兼容版 *(适合未装 Rust 的机器)*

仅用 Python `>= 3.10` 标准库，`0` 第三方 pip 依赖：

```bash
python3 -X utf8 scripts/install.py --component both --apply --verify --json
# 或者只装 cm 命令行工具、不挂任何钩子：
python3 -X utf8 scripts/install.py --component huginn --apply --verify --json
```

### 一键回退与卸载

所有改过的客户端配置文件均留有备份，随时一行命令还原：

```bash
rvn rollback --tag pre-raven-v3
# 或通过安装脚本干净卸载：
python3 -X utf8 scripts/install.py --uninstall --component both --json
```

---

## 日常命令速查

| 命令 | 干什么用 |
|---|---|
| `cm brief [目录或文件...]` | **项目速览**：秒看技术栈、导出函数、哪些文件在调用它、最近 Git 改动 |
| `cm sandbox start [名称]` | **开隔离试验区**：秒建工作区副本（共享依赖不重装），放心试高风险改动 |
| `cm sandbox diff <id>` / `apply <id>` / `abort <id>` | 查看试验区改了哪、把满意的改动合回主目录、或一键干净丢弃 |
| `cm check [文件...] [--typecheck]` | 跑自动防坑规则 + 增量单测/类型检查 |
| `cm ui /route [--before\|--after]` | 手机（`390x844`）+ 桌面（`1440x900`）双视口截图并生成 `<512 KB` 对比页 |
| `cm server [/route] [--ui /route --after]` | 复用或启动本地开发服，`404`/`500` 秒退报错，退出时清理整棵子进程树 |
| `cm ship [-m "提交说明"] [--dry-run]` | 跑完检查、在 `.raven/reports/` 保存验收单，并只提交本次改动的文件 |
| `rvn rules list \| sync \| stats` | 查看当前生效的自动防坑规则、把重复手改提炼成规则、查看省下的 Token 数 |
| `rvn notes find <关键词>` / `rvn notes add <项目> <标题> <内容>` | 在终端搜索或记录关键项目决策（无需开常驻 MCP） |

---

## 安全边界与说明

- **不是虚拟机或容器沙箱**：本工具用于挡住日常误操作、密钥写进代码和未检查的提交，并用 Git Worktree 隔离代码试验；**不能**用来隔离来路不明的恶意程序（不可信外部代码请放进容器或虚拟机运行）。
- **数据 100% 留在本地**：规则库、笔记与 SQLite 索引全部存在你的本机目录（`~/.huginn-muninn/` 或 `~/.ai-hq/memory/`），个人私密路径规则写在本地不入库的 `policy.json`，没有任何联网上报。

更多文档：**[AGENTS.md（AI 自动安装指南）](./AGENTS.md)** · **[架构说明](./ARCHITECTURE.md)** · **[安全模型](./SECURITY.md)** · **[贡献指南](./CONTRIBUTING.md)** · **[MIT 许可证](./LICENSE)**
