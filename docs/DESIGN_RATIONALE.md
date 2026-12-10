# 视觉与叙事设计意图说明（Visual & Narrative Design Rationale）

本文档记录 `huginn-muninn` 开源门面（`assets/logo.png`、`assets/benchmarks-{dark,light}.svg`、`assets/hero.webp`、`README.md`、`README.zh-CN.md`）的视觉隐喻、实证数据架构与发布推广元数据。

---

## 1. 目标受众画像与首屏 5 秒注意力钩子

### 目标受众
1. **高频使用 AI 编程代理的一线工程师与独立开发者**（Claude Code / Codex / Antigravity / Orca 用户），已经体验过“提示词写满约束但模型依然偷跑、漏测、忘坑”的真实摩擦。
2. **关注 Agent Harness 与工程护栏的架构师/工具作者**，看重零外部依赖、低延迟（`<15ms`）、可复现的红队测试与跨平台一致性（macOS / Windows 11 / Linux）。

### 首屏 5 秒注意力钩子
首屏参考高转化开源基础设施项目（`uv`、`ripgrep`、`Context7`、`fastsh`），采用“徽标定调 -> 一句话痛点与物理机制 -> 6 项实测核心数字条 -> `<picture>` 亮/暗双主题矢量基准对比图 -> 3 秒本机复现命令”的零废话动线：
- **首屏直接亮可复现数字**：`0` pip 依赖、`0.71 ms` 只读门禁、`1.11 ms` FTS5 混合检索（快 `400x`）、`-98.4%` 简报上下文压缩、`0.35 s` 坏服秒退、`0` 空转巡检 Token，并在图注直接给出 `python3 -X utf8 scripts/benchmark.py` 供访客 3 秒本机验真。
- **双主题矢量图替代首屏装饰大图**：首屏采用 `<picture>` 自适应 `assets/benchmarks-dark.svg` 与 `assets/benchmarks-light.svg`（纯矢量零乱码、`<5KB` 秒开），将品牌插画 `assets/hero.webp` 保留于 `assets/` 供社交卡片与外链宣传使用。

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

全文严格收束在 **~130 行** 高密度区间：

1. **5 秒实证首屏（钩子 + 6 项核心指标条 + `<picture>` 双主题 SVG 基准图）**：访客无需滚动即可看到相对于常规 Agent / 重型向量 RAG 的数量级提升及 3 秒复现命令。
2. **15 秒真实事故共鸣层（`❌ Without` vs `✅ With` + Day-1 自举 14 洞实证）**：直击四大高频工程事故（测试后偷改一行绕过提交、开发服 500 盲等 90 秒、全量灌入 6500 Token 或装 1.5GB 向量库、`-enc` 嵌套绕过与 Windows CJK 乱码），附上仓库自举阶段真实拦下的 14 个缺陷。
3. **30 秒可逆安装转化层（Agent 一句话指令 + `--apply` / `.muninn.bak` / `--uninstall`）**：提供可直接粘贴给 AI 代理的 2 行安装口令，以及终端 `--apply --dry-run` 预检、`.muninn.bak` 首次备份与一键干净回滚 `--uninstall`，彻底消除修改宿主配置的心理顾虑。
4. **诚实边界层（Security Boundaries, Opt-Outs & When NOT to Use This）**：明确声明应用层门禁并非 OS/VM 内核沙箱，列出 `--no-hooks`、`HUGINN_FALLBACK_ENCODING=none`、`MUNINN_DISABLE_STOP_BG=1` 退出开关与不适用场景，建立资深工程师信任。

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
