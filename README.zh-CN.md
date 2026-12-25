<h1 align="center">Huginn &amp; Muninn · 双鸦</h1>

<p align="center"><strong>零命令静默终检 · 跨项目活体记忆 · 多语言 AST 代码模块建图<br>面向 Claude Code、Codex 与 Antigravity 的纯本地单二进制 Rust 引擎（`muninn` + `h`，零模型调用）</strong></p>

<p align="center">
  <a href="./README.md">English</a> ·
  <a href="#双鸦协同架构">双鸦架构</a> ·
  <a href="#零命令静默自发执行与记忆盘点">静默终检与记忆整理台</a> ·
  <a href="#多语言代码模块建图与五层因果切片">代码模块建图</a> ·
  <a href="#自适应单字母管线编译器-h">自适应管线 `h`</a> ·
  <a href="./docs/ADE_SETUP.md">安装接入</a> ·
  <a href="./docs/CLI.md">命令手册</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="Apple M4 上的一次实测，250 项测试通过。Agent 看到退出码 0 和 250 passed，输出从 2,134 个 token 减到 11 个。" />
</picture>

绝大多数开发工具之所以落灰，原因只有一个：**真正在赶进度写业务时，没人会记得主动去敲一堆辅助命令，更不会手动整理踩坑笔记。**

新版 **Huginn & Muninn（双鸦）** 将跨项目踩坑记忆、受影响测试窄化验证与多语言代码依赖图做成了**默认静默、自发工作的基础脚手架**：

1. **零命令完工静默门禁（`Stop` Autopilot）** — 当 Claude Code、Codex 或 Antigravity 改完代码/多语言文案准备结束本轮回答时，双鸦在后台 `< 3.5s` 内自动只跑受影响的前置守卫与测试锥。全绿时 `0` 输出静默放行；有漏改或回归时当场把精简报错推回给 AI 自修。纯问答会话与只改文档/图片时 `0 ms` 直接放行。
2. **跨项目无感记忆提炼与随时盘点（`muninn cortex`）** — 任何一次“命令报错 → 修复跑通”，雾尼都会自动剥离所有项目私有路径、包名与密钥，提炼为按技术栈特征门控的通用记忆原子（`MemoryAtom`），切入新项目毫秒级自动唤醒；若某条新晋参数不兼容，`< 100 ms` 内自动回退自愈并隔离，绝不伤及已钉死铁律。
3. **内置多语言 AST 代码模块建图（`muninn brief` · `muninn slice` · `muninn verify`）** — 纯 Rust 离线内置 7 种语言 Tree-sitter 语法树建图，精确索引每个文件的导出符号、参数个数签名、跨文件导入边、调用现场、`tsconfig` 路径别名、Monorepo 子包、桶文件重导出及 Git 历史共改孪生关系。
4. **单字母自适应管线（`h`）与并发批跑（`muninn run`）** — 无需背诵各仓库脚本差异，敲 `h`（`check` / `test` / `build` / `preview` / `ship`）即可在 `< 2 ms` 热态合成最贴合当前项目的安全命令；`muninn run` 支持 `:::` 并发读取、`:then:` 阶段门控与 `--focus` 失败断言提纯。

---

## 双鸦协同架构

| 核心引擎 | 职责定位 | 平时无需敲任何命令时的自发动作 | 需要主动查看或干预时的入口 |
| --- | --- | --- | --- |
| **Muninn（雾尼）**<br>*跨项目记忆与因果图谱层* | 记住避坑直觉、管好记忆盘点、维护多语言代码依赖图 | 自动捕获 `失败 → 修复` 提炼跨站基因、拦截一切密钥/私名落盘、遇到同类报错自动递上一行处方、编辑破坏跨文件调用签名时即时提醒 | `muninn cortex`（`list` / `search` / `pin` / `drop` / `prune` / `dashboard`）<br>`muninn slice` · `muninn brief` · `muninn impact` |
| **Hugin（福金）**<br>*自适应管线与并发执行层* | 基于仓库技术栈指纹 + 雾尼历史基因动态编译命令并安全执行 | 在 AI 结束回合（`Stop`）前静默执行前置守卫、多语言对齐与受影响测试锥，采用独立进程组隔离超时与孙进程 | `h`（`check` / `test` / `build` / `preview` / `ship`）<br>`muninn verify` · `muninn run` |

---

## 零命令静默自发执行与记忆盘点

### 1. 自发工作机制（不打扰、不误拦、不挂死）

通过 `muninn init` 接入 **Claude Code**、**OpenAI Codex** 或 **Google Antigravity** 后，全程无需手工触发：

- **会话级写文件溯源**：仅对**当前主代理会话亲手改过的代码与多语言字典**触发终检；仓库原有未提交脏文件在只读排查、子代理运行、用户中途取消或纯改 Markdown/图片时绝不误触发慢测试。
- **守卫保序与因果窄化**：自动保留项目原有的前置守卫链（如发布数据同步、私稿防泄漏脚本、仓库校验脚本）与多语言键对齐测试，同时按模块调用图裁掉无关慢测试。
- **进程组级防死锁**：后台检查统一建立独立进程组并做并发管道有界排空，彻底消除测试框架 worker 孙进程持有管道导致的超时挂死。随时可通过 `MUNINN_AUTOPILOT=off` 或 `MUNINN_LEARN=off` 一键暂停。

### 2. 记忆随时召回、盘点与可视化整理（`muninn cortex`）

你可以直接用自然语言吩咐 AI（如*“盘点一下目前的跨项目记忆”*、*“把 #7f3a 钉为长期铁律”*、*“清理掉冲突和过期记忆”*），也可随时运行命令或导出交互式网页看板：

```bash
muninn cortex list                         # 按「已钉死铁律 / 跨站主力 / 新晋观察 / 待清理」分档盘点全部记忆
muninn cortex search Next.js               # 按技术栈、场景或报错特征词即时召回记忆
muninn cortex pin 7f3a                     # 将高价值记忆钉为长期铁律（永不随时间衰减淘汰、回退免疫）
muninn cortex drop 9c12                    # 按 >=4 位短编号精准移除指定记忆
muninn cortex prune                        # 一键清理所有冲突已隔离及超 90 天未命中的旧记忆
muninn cortex dashboard cortex-hub.html    # 导出纯离线、带严格 CSP 防护的可视化记忆盘点整理网页
```

所有进入跨项目全局库的记忆均经过零外泄防火墙校验：各类密钥令牌（`sk_live_`、`AIza`、`ghp_`、`*_KEY=`、`--env-file`）、连接串、包名与本机目录路径在落盘前一律剥离或拒收；设置 `MUNINN_LEARN=project` 可将自动学习严格限制在当前仓库 `<common-git-dir>/muninn/` 内。

---

## 多语言代码模块建图与五层因果切片

双鸦内置纯本地多语言 **AST 代码模块依赖图引擎**（`PolyglotGraph` 与 `CausalWorkspaceGraph`），无需外部图数据库或云端索引：

- **内置 7 种 Tree-sitter 静态语法树**：原生解析 TypeScript、TSX、JavaScript、Astro/Vue/Svelte（含 frontmatter 与 `<script>` 块）、Python、Go（含 `go.work`）与 Rust（含 `mod` / `super` / `self`）。
- **工程级跨文件边解析**：完整消解递归 `tsconfig.json` `extends` / `references` / `paths` 别名、pnpm/npm/Cargo 多包工作区、桶文件 `export *` 重导出、Next.js `/api/...` 路由调用边，并支持可选的 Python `sys.audit` 与 Node `--import` 运行期动态文件读取追踪。
- **三种高频用图方式**：

```bash
# 1. 查看子项目拓扑、文件导出符号清单与已证实的上游调用方地图
muninn brief src/

# 2. 按 ~1,400 Token 默认预算切出「焦点实现 + 私有辅助函数 + 跨文件边界类型 + 分散调用现场 + 最小验证命令」五层切片
muninn slice discover_git_repo

# 3. 在你自己的仓库上只读回放近期 Git 提交，实测依赖图切片与受影响锥能省多少上下文与测试耗时
muninn impact --html impact.html
```

以本仓库（6 个 Rust 子包）切取 `discover_git_repo` 为例，仅用 **`1,673` 个 token** 即替代通读 9 份完整源码（`70,068` 个 token，精简 **41.9 倍**；由闲置 10 分钟自动退出归零至 `0 MB` 的按需微内核驱动，热态响应 `< 50 ms`）：

```text
[Causal Slice · `discover_git_repo`] ~1673 tokens (replaces reading 9 files / ~70068 tokens · 41.9x leaner)

[2/5 Focal Implementation]
  fn `discover_git_repo` (crates/muninn-recorder/src/git_store.rs:28-67)
  fn `resolve_common_git_dir` (crates/muninn-recorder/src/git_store.rs:69-80)   # 自动补齐同文件私有辅助函数

[3/5 Boundary Types]
  struct `GitRepoPaths` (crates/muninn-recorder/src/git_store.rs:19) { repo_top, git_dir, common_git_dir }

[4/5 Proven Call Sites · 40 sites across 9 files — 按导出符号与文件分散抽样]
  crates/muninn-cli/src/handoff.rs:10 in `current_git_branch` -> uses `discover_git_repo`
  crates/muninn-cli/src/hook.rs:142 in `extract_edited_file_paths` -> uses `discover_git_repo`

[5/5 Coupled Twins & Minimal Verifiers]
  ✓ run: `muninn verify crates/muninn-recorder/src/git_store.rs`
```

当 AI 编辑代码删掉导出函数或改变参数个数时，`PostToolUse` 会直接查询增量持久化的 `postcard` 图索引缓存（`<git-dir>/muninn/`），在还没跑测试前就即时报出下游断链文件与行号。

---

## 自适应单字母管线编译器（`h`）

在终端跨不同技术栈项目工作时，无需查 `package.json` 或记忆参数，直接敲 `h`（或 `muninn h`）：

```bash
h                  # 自动识别未提交改动 -> 合成并执行静态检查 + 受影响测试锥
h check            # 合成类型检查 / Lint / Clippy 阶段并自动注入跨项目已验参数
h test             # 保序跑前置守卫 + 受影响测试（自动处理 Node v20+ [id] 动态路由转义与锁库串行化）
h build            # 执行项目构建并自动唤醒同栈运行期经验（如 Next.js 构建堆内存参数）
h preview          # 前台交互式直连启动本地预览服务
h ship             # 执行上线前只读总检（自动识别并隔离部署、推库、对账等高危副作用脚本）
h --dry-run        # 仅预览动态合成的 DAG 阶段与当前命中的跨项目记忆基因，不执行命令
```

采用「铁律/已验基因先落定 → 拍回退快照 → 每阶段最多挂载 1 条新晋观察基因」两阶段保护：一旦观察期参数在新仓库水土不服，福金会在 `< 100 ms` 内自动剥离回退重跑过关，并为其打上冲突特征掩码，永不连累已钉死铁律。

---

## 并发批跑与日志提纯（`muninn run`）

互不依赖的只读命令用 `:::` 并行发起并按原序返回；有先后依赖的检查用 `--flow` 与 `:then:` 门控；长日志排障加 `--focus` 直取失败断言行：

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --all -- --check ::: cargo clippy --workspace --locked :then: cargo test
```

需要人工覆盖某类报错提示时，仍可随时写入项目或全局手写笔记：

```bash
muninn remember e0308 "Check the return signature before adding .to_owned()"
muninn recall e0308
muninn archive e0308
```

---

## 跨项目实测计分卡与历史基准

随时可运行 `muninn eval`（及 `muninn eval --baseline`）在 6 类隔离沙盒与本仓真实工作区上复现完整五维核验指标：

| 核心评测维度（统计口径与样本量） | `v0.5.0` 旧基线 | 重构后 Hugin × Muninn |
| --- | ---: | ---: |
| **跨项目记忆召回率**（覆盖 Next.js/Cloudflare、ESM/Python、Rust 共 `30` 个跨仓迁移场景） | 6.67%（`2/30`） | **100.0%（`30/30`）** |
| **跨技术栈串味误触发率**（`60` 组异构项目负样本交叉压测） | 0.0%（`0/60`） | **0.0%（`0/60`）** |
| **毒丸参数自动回退自愈率**（`6` 组注入不兼容参数与并发锁库冲突） | 0.0%（`0/6`） | **100.0%（`6/6`）** |
| **私有信息与密钥零外泄率**（`50` 组含真密钥格式、本机绝对路径与私有脚本的脏命令压测） | 100.0%（`50/50`） | **100.0%（`50/50`）** |
| **受影响快验平均提速与漏检率**（`3` 类多模块仓库单文件改动 · `30` 次真实物理缺陷注入） | 0% 提速 | **平均提速 `86.7%` · `30/30` 缺陷全拦截** |
| **管线调度耗时**（`6` 仓 × 各连续采样 `11` 轮） | — | **热态 P50 `0.42 ms`（P95 `1.63 ms`） · 冷扫 P95 `24.8 ms`** |

此前在生产级 Next.js 应用（`2,151` 文件，切片精简 **28.0 倍**、跳过 **96.4%** 冗余测试）、Astro 站点（`833` 文件，精简 **8.4 倍**）与本仓库（精简 **15.2 倍**、默克尔缓存热命中 **`42.4 ms`**）上的 12 笔真实提交离线回放数据，详见 [`docs/BENCHMARKS.md`](./docs/BENCHMARKS.md#version-050)。

---

## 本机安装与三端接入

全仓启用 `#![forbid(unsafe_code)]` 与 `--locked` 离线可复现构建，一条命令同时安装 `muninn`、`h` 与兼容别名 `cm` 到 `~/.cargo/bin`：

```bash
cargo install --locked --path crates/muninn-cli
muninn --version
muninn doctor
```

先运行无参 `muninn init` 做 100% 只读环境预览（不改任何文件），再按需挂载对应 AI 客户端钩子（每次安装均自动生成 `.muninn.bak` 备份，并与 Orca 状态钩子及全局红线守卫无损共存）：

```bash
muninn init                                         # 纯只读探测仓库结构与本机已装 AI 客户端
muninn init --claude --antigravity                  # 挂载 Claude Code 与 Antigravity 静默钩子（含 Stop 完工终检）
muninn init --codex                                 # 挂载用户级 Codex 钩子（或单项目用 --codex-workflow）
muninn demo                                         # 在临时目录离线体验双项目记忆迁移回放
```

如需在平时手敲终端命令时也自动捕获“报错 → 修复”经验，可在 `~/.zshrc` 追加一行零开销钩子：

```bash
# 随时可通过 export MUNINN_LEARN=off 暂停
eval "$(muninn shell-init zsh)"
```

更多细节请参阅[安装、备份与卸载指南（`docs/ADE_SETUP.md`）](./docs/ADE_SETUP.md)、[命令行手册（`docs/CLI.md`）](./docs/CLI.md)、[离线钩子回放对比（`docs/REPLAY.md`）](./docs/REPLAY.md)及[安全与本地数据边界（`SECURITY.md`）](./SECURITY.md)。

[参与贡献](./CONTRIBUTING.md) · [反馈安全问题](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
