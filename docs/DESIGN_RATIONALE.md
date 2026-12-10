# 视觉与叙事设计意图说明（Visual & Narrative Design Rationale）

本文档记录 `huginn-muninn` 开源门面（`assets/logo.png`、`assets/hero.webp`、`README.md`、`README.zh-CN.md`）的视觉隐喻、信息架构取舍与发布推广元数据。

---

## 1. 目标受众画像与首屏 5 秒注意力钩子

### 目标受众
1. **高频使用 AI 编程代理的一线工程师与独立开发者**（Claude Code / Codex / Antigravity / Orca 用户），已经体验过“提示词写满约束但模型依然偷跑、漏测、忘坑”的真实摩擦。
2. **关注 Agent Harness 与工程护栏的架构师/工具作者**，看重零外部依赖、低延迟（`<15ms`）、可复现的红队测试与跨平台一致性（macOS / Windows 11 / Linux）。

### 首屏 5 秒注意力钩子
首屏遵循“图标定调 -> 一句话刺穿核心机制 -> 5 枚硬指标徽章 -> 双语与深水区直达 -> 横幅收束”的视觉动线：
- **不卖概念，直接报机制**：首行定位直接点明“密码学验证闸门 + 确定性执行核（`cm`）+ 本地 FTS5 记忆”，并在第二行明确“三端原生、零 Python 第三方依赖”，5 秒内过滤出精准受众。
- **徽章全部锚定源码实测**：仅保留 Python 版本、三端支持、`<15ms` 门禁延迟、`<22MB RSS | p50 <5ms` MCP 性能与 MIT 协议 5 枚高密度徽章，拒绝堆砌无信息量的装饰徽章。

---

## 2. 视觉隐喻与反 AI 味取舍

### `assets/logo.png`（1024×1024，透明底圆角矩形徽标）
- **视觉隐喻**：左侧冷白铂金（`#F1F5F9`）渡鸦代表 **Huginn（思想/确定性执行）**，右侧暖古铜金（`#E2A84B`）渡鸦代表 **Muninn（记忆/状态留痕）**；双鸦对称内向守护中央的六边形盾形锁孔印章，直接呼应“执行校验与记忆门禁通过 HMAC-SHA256 握手闭环”的系统本质。
- **双主题适配**：主体收束在深曜石板岩色（`#0F172A`）微描边圆角矩形内，外围透明背景；无论在 GitHub 亮色模式还是暗色模式下，徽标边缘与双鸦轮廓都保持清晰高对比度。

### `assets/hero.webp`（1536×1024，转码控制在 320KB 以内）
- **构图语言**：采用北欧-瑞士极简工程蓝图风格，深哑光曜石底面叠加极细建筑网格线，双鸦剪影分列中央六边形密码学印章两侧，以极细轨道弧线与验证节点连接。
- **反 AI 味硬取舍**：明确禁用霓虹赛博朋克紫青发光、塑料 3D 渲染、发光大脑、芯片电路板纹理以及画面内伪造文字，确保技术基础设施项目的克制与专业质感。

---

## 3. README 信息架构与转化动线

融合 **Standard-Readme + Best-README + Divio** 三层结构，按访客阅读耐心分配版面：

1. **5 秒认知层（Hero + 问题定义 + 双鸦 ASCII 架构图）**：用一句话对比“提示词只是建议，代码才是硬约束”，紧接纯文本架构图展示 `cm -> ~/.cache/muninn-receipts/ -> Muninn Guard` 的密码学闭环（ASCII 图在 GitHub 亮/暗模式与终端阅读器下零渲染失真）。
2. **15 秒信任建立层（硬核工程对照表）**：横向对比“纯 Markdown 提示词”“传统 Husky / 重型 Docker 向量库”与“Huginn & Muninn”，用可证伪的工程边界（改 1 字节作废 `SHA-256`、识破 `0 tests`、跨 Shell 3 层 AST 拆包、`0` Token `--precheck`）代替空洞形容词。
3. **30 秒上手转化层（先见绿，再安装）**：Quick Start 第一步直接跑 `scripts/run_all_tests.py`（无需修改本机环境即可亲眼看到隐私审计 + 22 套雾尼 + 7 套福金全绿），第二步再走 `--dry-run` 预演、非破坏式安装与 `--doctor` 体检，最大程度降低开源试用心理门槛。
4. **分层与深水区下沉**：将 Core 与可选 `adapters/orca-plugin` 明确分层，避免非 Orca 用户误以为强绑定；将回执 JSON 结构、9 大整理员不变量、完整跨端矩阵与安全模型分别下沉至 `ARCHITECTURE.md`、`SECURITY.md` 与 `CONTRIBUTING.md`，保持主 README 紧凑耐读。

---

## 4. GitHub 仓库元数据（可直接复制）

### About Description（147 chars，严格 <= 160 chars）
```text
Cryptographic verification gates, deterministic CLI (cm), and local SQLite FTS5 memory for AI coding agents. Zero Python deps. macOS/Windows/Linux.
```

### Topics（10 个）
```text
ai-agents, coding-agents, mcp, sqlite-fts5, guardrails, verification, claude-code, codex, antigravity, developer-tools
```

---

## 5. 首发推广短文案（Hacker News / X）

### English (Show HN / X)
> **Show HN: Huginn & Muninn — Cryptographic verification gates & local FTS5 memory for AI coding agents (zero Python deps)**
>
> System prompts are advisory. If an AI agent edits one extra line after tests pass, runs a suite with `0 tests`, or forgets a recurring module pitfall next session, Markdown rules cannot stop a broken commit.
>
> We built **Huginn & Muninn** to move those guardrails into deterministic Python (stdlib + built-in SQLite FTS5, macOS/Windows/Linux):
> - **Huginn (`cm`)**: runs incremental tests (or static fallback), dual-viewport UI diffs (`390x844` + `1440x900`, `<512KB` HTML), and signs an **HMAC-SHA256 receipt** into a `0700` vault.
> - **Muninn**: `<15ms` PreToolUse/PostToolUse hooks track real disk `SHA-256` hashes (touch 1 byte and the green receipt is void), block `--no-verify`/`--amend` and nested shell tricks, and serve local FTS5 memory over 7 STDIO MCP tools (`<22MB` RSS, `p50 <5ms`).
>
> Clone and run `python3 -X utf8 scripts/run_all_tests.py` (22 Muninn + 7 Huginn suites) with zero pip installs.

### 中文首发短文案（X / 技术社区）
> 开源了我们日常在用的 AI 编程代理双鸦底座 **Huginn & Muninn**：把“跑测试、守红线、记教训”从系统提示词下沉到确定性代码层。
>
> 核心设计就三件事：
> 1. **密码学防伪闭环**：福金 `cm` 真实跑通增量测试或静态校验后，向 `0700` 金库签发 HMAC-SHA256 回执；雾尼钩子实时追踪被改文件的磁盘 `SHA-256`，测试绿灯后顺手多改 1 个字节立刻作废，`git commit` 前硬核验并封死 `--no-verify` / `--amend`。
> 2. **轻量本地记忆引擎**：内置 SQLite FTS5 v5（CJK 双字切词 + 中英同义词 + 7 个 STDIO MCP 工具），常驻 `<22MB` 内存、检索 `p50 <5ms`，无需 Docker 或外部向量库；`modules/*.md` 读文件自动提示 L1 避坑摘要，未读盲改触发 L2 拦截。
> 3. **零依赖三端同源**：纯 Python 3.10+ 标准库，macOS / Windows 11 / Linux 原生跑通。克隆后一条命令 `python3 -X utf8 scripts/run_all_tests.py` 直接验真（隐私审计 + 雾尼 22 套 + 福金 7 套自检全绿），2 分钟非破坏式接入 Claude Code / Codex / Antigravity / Orca。
