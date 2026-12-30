<h1 align="center">Huginn &amp; Muninn · 双鸦</h1>

<p align="center"><strong>零命令静默终检 · 结构化本地记忆库 · 多语言 AST 代码建图 · 纯 Rust Merkle 瞬间撤销<br>面向 Claude Code、Codex、Antigravity 与 Orca 的离线单工作区 Rust 引擎（<code>muninn</code> + <code>h</code>，7 个 crate，<code>#![forbid(unsafe_code)]</code>，零常驻进程、零模型调用）</strong></p>

<p align="center">
  <a href="./README.md">English</a> ·
  <a href="#双鸦协同架构">双鸦架构</a> ·
  <a href="#1-零命令静默终检与自适应管线h">静默终检与 <code>h</code></a> ·
  <a href="#2-双层本地记忆muninn-memory--muninn-cortex">本地记忆引擎</a> ·
  <a href="#3-多语言-ast-代码模块建图与五层因果切片">代码模块建图</a> ·
  <a href="#4-纯-rust-merkle-瞬间撤销与并发批跑">Merkle 撤销与批跑</a> ·
  <a href="#安装与接入">安装接入</a> ·
  <a href="./docs/CLI.md">命令手册</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="Apple M4 上的一次实测，250 项测试通过。Agent 看到退出码 0 和 250 passed，输出从 2,134 个 token 减到 11 个。" />
</picture>

绝大多数开发辅助工具之所以落灰，原因只有一个：**真正在赶进度写业务时，没人会记得主动去敲一堆辅助命令，更不会手动整理笔记。**

**Huginn &amp; Muninn（双鸦）** 将完工终检、结构化本地记忆、多语言代码依赖图与工作区瞬间撤销做成了**纯本地、零常驻、默认静默工作的安全 Rust 脚手架**（全仓 `#![forbid(unsafe_code)]`、`--locked` 离线可复现构建，支持 macOS / Windows / Linux）：

1. **零命令完工静默门禁（`Stop` Autopilot）与自适应管线（`h`）** — 当 Claude Code、Codex 或 Antigravity 改完代码/多语言字典准备结束本轮回答时，双鸦在独立进程组内自动只跑受影响的前置守卫与测试锥。全绿时零输出静默放行；有回归时当场把精简报错推回给 AI 自修。终端里敲单字母 `h`（`check` / `test` / `build` / `preview` / `ship`）即可动态合成适配当前仓库的安全命令，不兼容参数自动回退自愈。
2. **双层本地记忆引擎（`muninn memory` 记忆库 + `muninn cortex` 跨项目基因）** —
   - **纯 Rust Markdown 记忆库（`muninn-vault`）**：以可读的 `MEMORY.md` 一页纸和主题卡作为唯一真相源，内置四条结构不变量（单一现行真相自动取代旧卡、已定未验与生产已验隔离屏障、120 行一页纸上限与原子 CLI 写入、基于 `.config/policy.json` 的可配置零外泄防火墙），由分段 v16 `read_at` CSR 倒排索引与 O(1) 2-stat 缓存驱动；同时统一承载 `muninn remember` / `recall` / `archive`。
   - **跨项目工具链基因库（`muninn cortex`）**：从“失败 → 修复”自动提炼剥离私名与密钥的通用经验原子（`MemoryAtom`），支持随时检索、钉选、清理与导出离线整理看板。
3. **多语言 AST 代码模块建图与因果切片（`muninn slice` · `brief` · `verify` · `contract` · `impact`）** — 内置 7 种语言 Tree-sitter 静态语法树（`TypeScript`、`TSX`、`JavaScript`、`Astro/Vue/Svelte`、`Python`、`Go`、`Rust`），精确消解 `tsconfig` 路径别名、Monorepo 工作区、桶文件重导出、跨文件调用方、声明式 `.muninn/contracts.toml` 契约与 Git 共改孪生关系。
4. **纯 Rust Merkle 瞬间撤销与并发批跑（`muninn undo` · `checkpoint` · `run`）** — 全量工作区快照与剪枝恢复完全在 Rust 内完成（零 `git` 子进程，与 `git write-tree` / `git fsck` 逐字节兼容，恢复时保留未改动文件的 mtime）；`muninn run` 支持 `:::` 并发读取、`:then:` 阶段门控与 `--focus` 失败断言提纯。

---

## 双鸦协同架构

| 核心引擎 | 职责定位 | 平时无需敲命令时的自发动作 | 主动查询或干预的 CLI 入口 |
| --- | --- | --- | --- |
| **Muninn（雾尼）**<br>*记忆库、基因库与因果图谱层* | 维护 Markdown 记忆库、跨项目工具链基因、多语言 AST 依赖图与撤销账本 | `SessionStart` 按恒定预算注入项目胶囊、`PreInvocation` 自动唤醒现行决策、`PreToolUse` 执行密钥与 `.config/policy.json` 策略拦截、`PostToolUse` 即时提示跨文件调用签名断链 | `muninn memory`（`status` / `search` / `show` / `upsert` / `brief-set` / `todo-done` / `validate` / `migrate` / `eval`）<br>`muninn cortex`（`list` / `search` / `pin` / `drop` / `prune` / `dashboard`）<br>`muninn remember` · `recall` · `archive`<br>`muninn slice` · `brief` · `contract` · `impact` |
| **Hugin（福金）**<br>*自适应管线与并发执行层* | 基于仓库技术栈指纹 + 雾尼基因动态编译命令并安全执行 | 在 AI 结束回合（`Stop`）前静默执行前置守卫、多语言对齐与受影响测试锥，采用独立进程组隔离超时与子进程 | `h`（`check` / `test` / `build` / `preview` / `ship`）<br>`muninn verify` · `muninn run`<br>`muninn checkpoint` · `timeline` · `undo` · `redo` |

工作区包含 **7 个安全 Rust 子包**（`muninn-protocol`、`muninn-polyglot`、`muninn-rules`、`muninn-recorder`、`muninn-timeline`、`muninn-vault`、`muninn-cli`）及只读 [Orca 状态面板插件（`adapters/orca-plugin`）](./adapters/orca-plugin)，架构详情见 [`ARCHITECTURE.md`](./ARCHITECTURE.md)。

---

## 1. 零命令静默终检与自适应管线（`h`）

### 三端客户端静默协同（Claude Code / Codex / Antigravity）

通过 `muninn init` 接入后，每次钩子按需同步执行并立即退出（无常驻后台进程）：

- **会话级写文件溯源**：仅对当前主代理会话亲手改过的代码与多语言字典触发 `Stop` 终检；仓库已有脏文件在只读排查、子代理运行、用户中断或纯改文档/图片时绝不误拦。
- **进程组级防死锁**：后台检查统一使用独立进程组与有界并发管道排空，彻底杜绝测试框架孙进程持有管道导致的超时卡死。随时可用 `MUNINN_AUTOPILOT=off` 或 `MUNINN_LEARN=off` 暂停。
- **改前漂移保护与多 Worktree 协同**：`PreToolUse` 以纯 Rust 写入松散 Git blob 快照；检测到上次 AI 写入后存在未合并的人工/外部改动时会拦截一次以防覆盖；若同仓其他 Git worktree 正在改动同一文件，即时发出一行提醒。

### 单字母自适应管线编译器（`h`）

跨不同技术栈仓库工作时无需记忆脚本差异，直接敲 `h`：

```bash
h                  # 自动识别脏文件 -> 合成并运行静态检查 + 受影响测试锥
h check            # 合成类型检查 / Lint / Clippy 阶段并注入已验参数
h test             # 保序跑前置守卫 + 受影响测试锥
h build            # 执行项目构建并唤醒同栈运行期经验参数
h preview          # 前台交互式启动本地预览服务
h ship             # 执行上线前验证并自动隔离高危部署/推库脚本
h --dry-run        # 仅预览合成的阶段与命中的跨项目基因，不执行命令
```

当某条新晋观察参数（`GlobalCandidate`）在新仓库水土不服时，`h` 会自动剥离并回退到基准阶段重跑过关，同时记录冲突特征掩码，永不连累已钉死铁律（`Pinned`）与已验基因（`GlobalVerified`）。

---

## 2. 双层本地记忆（`muninn memory` &amp; `muninn cortex`）

### A. 纯 Rust Markdown 记忆库（`muninn-vault`）

`muninn memory` 以人类可直接阅读的 Markdown 作为唯一存储格式，零 SQLite、零向量库、零夜间模型整理员：

- **不变量 A（单一现行真相）**：新决策通过 `--supersede` 原子归档旧卡，检索结果 0% 混入旧废案。
- **不变量 B（已定未验 vs 生产已验屏障）**：卡片严格区分 `decided` 与 `verified`；标记 `verified` 必须提供有效日期与真实证据锚点。
- **不变量 C（120 行一页纸上限 + 原子事务写入）**：`MEMORY.md` 强制控制在 120 行以内，所有写操作经锁保护原子落盘；`PreToolUse` 禁止直接裸改记忆库 Markdown 文件。
- **不变量 D（内置密钥扫描 + 可配置本地策略防火墙）**：内置两轮反混淆检测拦截常见密钥令牌（`sk_live_`、`ghp_`、`AIza`、`AKIA`、PEM 私钥、带口令数据库连接串、Bearer 令牌）；并可通过 `<vault_root>/.config/policy.json` 与 `.config/muninn.json` 自由配置禁触域名、受保护私密目录、受限 SSH 主机、屏蔽端口、停用项目写保护、隐私禁词与术语同义词映射。

```bash
muninn memory status                                   # 查看全库项目与现行/隔离卡片统计
muninn memory search --project my-app "checkout"       # 分段 CSR 倒排检索（0% 旧废案混入）
muninn memory show my-app/checkout-currency            # 查看主题卡与验证状态标识
muninn memory upsert --project my-app --slug checkout-currency --kind decision \
  --summary "结账默认保持 USD 计价" --status decided
muninn memory brief-set --project my-app --section status --content "- 结账链路运行稳定"
muninn memory todo-done --project my-app "核对 Apple Pay"
muninn memory validate                                 # 校验一页纸结构、120 行上限与核心规则闭环
muninn eval                                            # 基于本地 .config/eval_cases.json 跑离线回放评测
```

轻量级手工笔记命令（`muninn remember` / `recall` / `archive`）同样直接落盘到该 Markdown 记忆库：

```bash
muninn remember e0308 "先核对函数返回签名，再决定是否加 .to_owned()"
muninn recall e0308
muninn archive e0308
```

记忆库根目录探测顺序：
1. 环境变量 `MUNINN_MEMORY_ROOT`
2. `~/.muninn/vault.path`（单行路径，支持 `~` 展开）
3. 默认回退 `~/.muninn/vault`

### B. 跨项目工具链记忆整理台（`muninn cortex`）

```bash
muninn cortex list                         # 按「已钉死 / 已验主力 / 观察期 / 待清理」盘点全部记忆
muninn cortex search Cloudflare            # 按技术栈、场景或报错特征即时召回
muninn cortex pin 7f3a                     # 钉死高价值经验为长期规则
muninn cortex drop 9c12                    # 按 >=4 位前缀删除指定条目
muninn cortex prune                        # 清理已隔离或超 90 天未命中的旧条目
muninn cortex dashboard cortex-hub.html    # 导出纯离线、带严格 CSP 防护的可视化整理看板
```

设置 `MUNINN_LEARN=project` 可将自动学习限制在当前仓库 `<common-git-dir>/muninn/` 内；设置 `MUNINN_LEARN=off` 可完全暂停。

---

## 3. 多语言 AST 代码模块建图与五层因果切片

双鸦内置纯本地静态 AST + Git 历史代码依赖图引擎（`WorkspaceFsIndex` + SIMD 预筛 + `<git-dir>/muninn/` 增量 `postcard` 缓存）：

- **内置 7 种 Tree-sitter 静态语法树**：TypeScript、TSX、JavaScript、Astro/Vue/Svelte（含 frontmatter 与 `<script>`）、Python、Go（含 `go.work`）与 Rust（含 `mod` / `super` / `self`）。
- **工程级路径解析**：递归消解 `tsconfig.json` 的 `extends` / `references` / `paths` 别名、npm/pnpm/Cargo 多包工作区、桶文件 `export *` 重导出、Next.js `/api/...` 路由边，并支持可选的 Python `sys.audit` 与 Node `--import` 运行期读取追踪。
- **声明式契约与断链即时提醒**：`.muninn/contracts.toml` 无需调用外部 Shell 即可校验成对文件与不变量；编辑删改导出符号或参数个数时，`PostToolUse` 在跑测试前即可报出下游断链位置（`file:line`）。

```bash
muninn brief src/                      # 子项目拓扑、文件导出清单与已证实调用方地图
muninn slice discover_git_repo         # 5 层因果切片（默认 ~1,400 token 预算）
muninn verify                          # 仅运行受影响的检查与测试（BLAKE3 默克尔缓存复用）
muninn contract check                  # 校验声明式 .muninn/contracts.toml 契约
muninn impact --html impact.html       # 在本地仓库回放近期 Git 提交，实测 token 与测试节省
```

以本仓库（7 个 Rust 子包）切取 `discover_git_repo` 为例，仅用 **`1,673` 个 token** 即可替代通读 9 份完整源码（`70,068` 个 token，精简 **41.9 倍**）：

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

---

## 4. 纯 Rust Merkle 瞬间撤销与并发批跑

### 零子进程 Merkle 工作区快照（`muninn-timeline`）

`muninn-timeline` 完全使用纯 Rust 构建与比对 Merkle 树快照（零 `git` 子进程，树对象 OID 与 `git write-tree` 逐字节一致并通过 `git fsck`，剪枝恢复时完整保留未变动文件的 mtime）：

```bash
muninn checkpoint "重构前快照"          # 记录工作区快照，不污染 git log
muninn timeline                        # 查看单文件与全树快照及重做栈
muninn undo                            # 回退工作区（当前实时改动自动压入 redo 栈）
muninn redo                            # 恢复被撤销的改动
```

### 并发批跑与日志提纯（`muninn run`）

单次调用并行执行最多 16 条互不依赖的命令（`:::`）并按原序返回；使用 `--flow` 与 `:then:` 做阶段门控；使用 `--focus` 从长日志中直取失败断言：

```bash
muninn run --limit 256 -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
muninn run --flow --focus -- cargo fmt --all -- --check ::: cargo clippy --workspace --locked :then: cargo test
```

---

## 可复现实测基准

Apple M4（`macOS arm64`）与 Windows x64 上的原始数据与复现脚本详见 [`docs/BENCHMARKS.md`](./docs/BENCHMARKS.md#version-050)：

| 基准负载（Apple M4，见 `docs/BENCHMARKS.md`） | 原生直跑 | `muninn` v0.5.0 | 实测结果 |
| --- | ---: | ---: | --- |
| 4 条 Git 查询重复运行中位耗时（4 并发） | `44.55 ms` | `19.28 ms` | **提速 56.7%** |
| 4 条 Git 查询 256 B 预览输出量（`o200k_base`） | `5,837` token | `389` token | **减少 93.3% token** |
| 250 项 Cargo 通过测试 `--focus` 摘要输出量 | `2,134` token | `11` token | **减少 99.5% token** |
| 2 个真实 Cargo 断言失败的左右操作数还原 | `0 / 2`（v4.0.0） | `2 / 2` | 完整保留双操作数与文件行号 |

可在任意自有仓库运行 `muninn impact --html impact.html`，基于真实提交历史离线生成 AST 切片精简度与测试跳过率报告。

---

## 安装与接入

从源码编译安装 `muninn`、`h` 与过渡兼容别名 `cm`（需稳定版 Rust 与 Git，全仓 `#![forbid(unsafe_code)]` 且 `--locked`）：

```bash
cargo install --locked --path crates/muninn-cli
muninn --version
muninn doctor
```

先运行无参 `muninn init` 做 100% 只读探测（不改动任何文件），再按需启用对应 AI 客户端钩子（每次写入均自动生成 `.muninn.bak` 备份，并与 Orca 状态钩子无损共存）：

```bash
muninn init                                         # 纯只读探测仓库结构与本机客户端
muninn init --claude --antigravity                  # 注册 Claude Code 与 Antigravity 钩子
muninn init --codex                                 # 注册用户级 Codex 钩子（或单仓用 --codex-workflow）
muninn demo                                         # 在临时目录离线体验并发批跑示例
```

如将 Markdown 记忆库放在 `~/.muninn/vault` 之外的目录，可写入单行指针文件：

```bash
echo "~/path/to/your-memory-vault" > ~/.muninn/vault.path
# 可选：在 <vault>/.config/policy.json 配置策略规则，在 .config/muninn.json 配置术语同义词与隐私禁词
```

可选的终端零开销修复学习钩子：

```bash
# 追加到 ~/.zshrc 或 ~/.bashrc（随时可用 export MUNINN_LEARN=off 暂停）
eval "$(muninn shell-init zsh)"
```

更多细节请参阅[系统架构（`ARCHITECTURE.md`）](./ARCHITECTURE.md)、[客户端与 Orca 接入指南（`docs/ADE_SETUP.md`）](./docs/ADE_SETUP.md)、[命令行手册（`docs/CLI.md`）](./docs/CLI.md)、[离线钩子回放（`docs/REPLAY.md`）](./docs/REPLAY.md)及[安全与本地数据边界（`SECURITY.md`）](./SECURITY.md)。

[参与贡献](./CONTRIBUTING.md) · [反馈安全问题](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
