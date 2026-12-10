<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn Logo" width="96" height="96" />

# Huginn & Muninn（福金与雾尼）

**别再靠提示词祈祷 AI 编程代理自觉守规矩。用确定性代码接管已验证提交、`1.1 ms` 本地 FTS5 记忆与秒退执行。**

**`0` 第三方依赖** · **`0.71 ms` 门禁** · **`1.11 ms` 混合检索（快 `400x`）** · **`-98.4%` 简报 Token** · **`0.35 s` 坏服秒退** · **`0` 空转巡检 Token**

[![CI](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml/badge.svg)](https://github.com/sixlycos/huginn-muninn/actions/workflows/ci.yml)
[![Python 3.10+](https://img.shields.io/badge/Python-3.10%2B%20(stdlib%20only)-3776AB?style=flat-square&logo=python&logoColor=white)](./pyproject.toml)
[![Platforms](https://img.shields.io/badge/OS-macOS%20%7C%20Windows%2011%20%7C%20Linux-0F172A?style=flat-square)](./ARCHITECTURE.md#4-dual-os-compatibility-matrix-platform_compatpy)
[![Tests](https://img.shields.io/badge/Tests-29%20suites%20%7C%2063%20checks-16A34A?style=flat-square)](./scripts/run_all_tests.py)
[![License: MIT](https://img.shields.io/badge/License-MIT-059669?style=flat-square)](./LICENSE)

[English](./README.md) · [简体中文](./README.zh-CN.md) · [实测基准](#实测基准与-token-节省) · [分合安装](#可分可合的-agent-友好安装codex--claude-code--antigravity) · [安全边界与退出开关](#安全边界退出开关与不适用场景) · [AGENTS.md](./AGENTS.md) · [架构深潜](./ARCHITECTURE.md)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./assets/benchmarks-light.svg" />
  <img alt="Huginn and Muninn 实测工程基准对比" src="./assets/benchmarks-light.svg" width="860" />
</picture>

<sub>在本机 3 秒复现全部实测数据：<code>python3 -X utf8 scripts/benchmark.py</code>（Windows PowerShell：<code>python -X utf8 scripts/benchmark.py</code>）</sub>

</div>

---

## 为什么提示词拦不住翻车（双鸦如何在物理层根治）

**福金 Huginn (`cm` v3.2)** 是零配置执行核（`check`、`ui`、`server`、`batch`、`http`、`unslop`），仅在真实单测或静态核验通过后向防伪金库签发 **HMAC-SHA256 验证回执**。**雾尼 Muninn (`v7.3.0`)** 是纯本地 SQLite FTS5 v5 记忆引擎（常驻内存 `<22 MB`，7 个 STDIO MCP 工具）与 `<15 ms` 生命周期硬门禁，原生适配 **Claude Code**、**OpenAI Codex**、**Antigravity** 与 **Orca**。

- **跑完测试偷偷改一行再提交**：
  - ❌ *无双鸦*：模型跑通 `pytest` 后顺手改了 `webhook.ts` 一行代码，直接执行 `git commit --no-verify` 或 `git commit -am` 蒙混过关。
  - ✅ *有双鸦*：`PostToolUse` 追踪磁盘真实 `SHA-256`；改动 1 字节即刻作废回执，`PreToolUse` 硬拦截未验证提交、`--no-verify`、`--amend` 与 `-am` 夹带未暂存改动。
- **开发服崩成 `500` 却盲等 90 秒**：
  - ❌ *无双鸦*：本地服务启动报错 `500` 或路由 `404`，代理傻等 60-90 秒超时，还反复起孤儿 Node 进程占死端口。
  - ✅ *有双鸦*：`cm server` `<60 ms` 自动复用同仓运行中服务；连续 `404`（`0.35 s`）或 `500`（`0.77 s`）即刻秒退报错，退出时连根清理进程树。
- **记忆全量塞爆上下文 vs. 1.5 GB 重型向量库**：
  - ❌ *无双鸦*：每轮全量注入 `MEMORY.md` 白烧 `6,500+` Token；外挂向量插件则要装 Docker、Qdrant 与付费 Embedding API。
  - ✅ *有双鸦*：Python 内置 SQLite FTS5 v5（`contentless_delete` + `WAL` + `zlib` + 中英双字切词）索引 120 张架构卡仅占 `180 KB`，简报体积直降 **`-98.4%`**，混合检索中位耗时 **`1.11 ms`**。
- **嵌套 Shell 绕过、SSRF 重定向与 Windows 中文乱码**：
  - ❌ *无双鸦*：简单正则漏放 `powershell -enc <UTF16-B64>`、`env FOO=1 bash -c` 或跳往 `127.0.0.1` / `169.254.169.254` 的 `302` 重定向；Windows 子进程输出 `` 乱码。
  - ✅ *有双鸦*：3 层跨 Shell 语法拆包（`5.19 ms p50`）、云端 IMDS 与跨源回环 SSRF 拦截，以及 UTF-8 -> GB18030/CP932/CP1252 无损回退解码。

> **Day-1 自举狗粮实证**：在 v2.0 构建与红队对测期间，双鸦靠自身门禁与回归套件提前抓出 **14 个真实漏洞与跨平台缺陷**（含 7 类 Shell/`-enc`/`git commit -am` 绕过、3 处 MCP `../` 越界、2 处 POSIX/macOS 端口绑定差异、1 处未跟踪新子目录漏检及 1 处表格横线误判）。

---

## 实测基准与 Token 节省

基于 [`scripts/benchmark.py`](./scripts/benchmark.py) 在 120 张中英双语架构卡片语料上的本机实测（`Python 3.14`，纯标准库）：

| 对比维度 | 常规 Agent / 重型向量 RAG 基线 | Huginn & Muninn（实测） | 实测收益 |
|---|---|---|---|
| **额外运行时依赖体积** | `500 MB - 2 GB+`（Docker + 向量库 + pip 包） | **`0` 个 pip 依赖**（120 卡 FTS5 索引仅 `180 KB`） | **零依赖膨胀** |
| **中英混合检索延迟 (`p50` / `p95`)** | `200 - 800 ms` 远端 Embedding + 向量查询 | **`1.11 ms` p50** / `1.19 ms` p95（`$0` 接口费） | **提速 `180x - 700x`** |
| **PreToolUse 门禁延迟 (`p50`)** | 无校验，或调慢速大模型做审查 Hook | 只读快路径 **`0.71 ms`** / 3 层拆包 + `-enc` **`5.19 ms`** | **无感拦截 (`<15 ms`)** |
| **故障开发服止损 (`404` / `500`)** | `60,000 - 90,000 ms` 盲轮询挂起 | **`354 ms`** (`404`) / **`769 ms`** (`500`) | **止损快 `80x - 250x`** |
| **项目简报上下文负载 (120 卡)** | `26,168 B`（约 6,540 Token）全量灌入 | **`427 B`**（约 110 Token，`memory_get_brief` 提纯） | **省 `-98.4%` 上下文** |
| **CLI 帮助与测试输出去噪** | `~2,800 B` 冗长 `--help` + 全量通过横幅 | **`77 B`** 单行 JSON `cm --help` + 横幅剥离（`4 KB` 硬上限） | **省 `40% - 97%` 输出** |
| **每 6 小时后台空闲记忆巡检** | 定时唤醒 LLM 空跑，月烧 `~1.8M Token` | **`14.8 ms`** 本地哈希预检 -> `exit 1`（**`0` Token**） | **砍掉 `100%` 空转消耗** |

---

## 可分可合的 Agent 友好安装（Codex · Claude Code · Antigravity）

福金与雾尼**彻底解耦，可分可合**：合装解锁 HMAC-SHA256 防伪提交握手，也可单独只装福金 `cm` 或只装雾尼记忆库（`--component both | huginn | muninn`）。首次修改宿主配置前自动留存 `.muninn.bak` 备份，`--verify --json` 装完当场执行 STDIO MCP JSON-RPC 握手与三宿主 Hook 协议冒烟自检并输出确定性 JSON 回执。

**方式 A · 直接丢给 Codex、Claude Code 或 Antigravity 执行**（仓库根目录内置 [`AGENTS.md`](./AGENTS.md) 自动引导）：

```text
克隆 https://github.com/sixlycos/huginn-muninn.git 并按 AGENTS.md 执行 `--component both --apply --verify --json`
（或只装 `huginn` / `muninn`），验收通过后用 `muninn register` 纳管我当前的项目仓库。
```

**方式 B · 终端一行确定性安装（macOS/Linux 用 `python3` · Windows 用 `python`）：**

```bash
git clone https://github.com/sixlycos/huginn-muninn.git && cd huginn-muninn

# 1. 双鸦合装（cm + muninn 双命令、FTS5 MCP、5 大生命周期 Hook 与 HMAC 提交验证）
python3 -X utf8 scripts/install.py --component both --apply --verify --json

# 2. 仅装福金 Huginn（独立 `cm` 执行核 + 8 微剧本；不改 MCP、不挂 Hook、不建记忆库）
python3 -X utf8 scripts/install.py --component huginn --apply --verify --json

# 3. 仅装雾尼 Muninn（本地 SQLite FTS5 记忆 MCP + 按需 `muninn curate` + 可选门禁）
python3 -X utf8 scripts/install.py --component muninn --apply --verify --json
```

- **精准对齐三大宿主原生规范**：支持 `--only claude`、`--only codex`、`--only antigravity`（原生写入 Antigravity 顶层 `"muninn"` 命名包 `hooks.json`、Codex `config.toml` + `hooks.json`、Claude `.claude.json` + `settings.json`）；加 `--no-hooks` 可仅启用 MCP 记忆。
- **按组件一键干净卸载**：`python3 -X utf8 scripts/install.py --uninstall --component both`（或单拆 `huginn` / `muninn`）仅移除所选双鸦条目，完好保留你原有的其他 MCP/Hook 配置与 `~/.huginn-muninn/memory` 记忆金库。

---

## 日常 `cm` 与 `muninn` 口令（按需整理记忆，无需常驻定时任务）

| 命令 / 模块 | 核心职责 |
|---|---|
| `cm check [files...] [--typecheck] [--unslop]` | 五步增量与 Monorepo 单测发现（0 单测自动回退 `tsc`、`py_compile`、`node --check`、`go vet`）并签发 HMAC 回执 |
| `cm ui /route [--before\|--after]` | 双视口（`390x844` + `1440x900`）视觉验收，生成 `<512 KB` 纯 HTML+CSS 对比页，`--before` 独立暂存不污染草稿 |
| `cm server [/a,/b] [--seo] [--ui /a --after]` | `<60 ms` 同仓开发服安全复用或托管拉起，内置 `4xx`/`5xx` 秒退探针与退出进程树清理 |
| `cm batch --cmd 'a::cmd1' --cmd 'cmd2' --fail-fast` | 并发批处理执行器；首错 `<0.2 s` 联动终止兄弟进程树（内置 `150 ms` 孤儿管道强断防挂死） |
| `muninn register [repo_path]` | 一键将本地 Git 仓库纳管进雾尼 FTS5 记忆库（每次 `git commit` 零 Token 自动向 `journal.md` 记录脱敏变更摘要） |
| `muninn curate [--project <slug>] [--force] [--run]` | **按需记忆整理**（无需配后台定时任务）：签发 30 分钟单项目写租约并强制核验 9 大整理员不变量 |
| `muninn status [--json]` / `muninn search <query>` | 秒看记忆库健康快照，或终端直跑 `1.1 ms` 中英双语 FTS5 混合检索 |
| **Muninn 7 个 STDIO MCP 工具** | `memory_search`、`memory_get_brief`、`memory_pending_decisions`、`memory_record_card`、`memory_update_lesson`、`memory_mark_done`、`memory_impact_check` |
| **Orca 桌面侧边栏插件** *(可选)* | `orca plugin install adapters/orca-plugin`（`local.muninn-panel` v7.3.0：零额度拍板台与 `--surface chat` CLI 联动） |

---

## 安全边界、退出开关与不适用场景

- **并非操作系统内核或虚拟机沙箱**：Muninn Guard 是应用层确定性策略闸门与密码学提交校验器，**不能**替代容器或 VM 隔离恶意第三方二进制程序；运行不可信外部代码请置于容器/虚拟机内。
- **私有策略 100% 本地隔离**：本机仓库路径填在 `~/.huginn-muninn/memory/.config/projects.json`，个人敏感红线（`forbidden_domains`、`forbidden_ssh_hosts`、`protected_private_dirs`、`blocked_ports`）填在本地 `policy.json`，零遥测外发。
- **明确的退出与降级开关**：
  - `--no-hooks`：只装 `cm` 与 FTS5 MCP 记忆，不挂载 `PreToolUse` / `Stop` 拦截钩子。
  - `HUGINN_FALLBACK_ENCODING=none`：关闭 CJK/本地代码页回退，强制子进程严格按 UTF-8 解码。
  - `MUNINN_DISABLE_STOP_BG=1`：关闭会话结束 `Stop` 时的后台增量索引同步。
- **哪些场景不需要装它**：用完即扔、不进 `git commit` 的一次性草稿脚本，或没有本地 Python `>= 3.10` 的纯网页云端沙盒。

进阶文档：**[架构参考](./ARCHITECTURE.md)** · **[安全与隐私模型](./SECURITY.md)** · **[贡献指南](./CONTRIBUTING.md)** · **[视觉与叙事设计说明](./docs/DESIGN_RATIONALE.md)** · **[MIT 许可证](./LICENSE)**
