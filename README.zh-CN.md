<h1 align="center">Huginn &amp; Muninn · 双鸦</h1>

<p align="center"><strong>一轮切准可改上下文 · 并发批跑命令 · 只验受影响测试<br>面向 Claude Code、Codex 与 Antigravity 的本地单文件 Rust 引擎（零模型调用）</strong></p>

<p align="center">
  <a href="./README.md">English</a> ·
  <a href="#试一试">试一试</a> ·
  <a href="#五层因果切片与受影响锥秒验">因果引擎</a> ·
  <a href="#真实仓库离线实测">真实实测</a> ·
  <a href="./docs/ADE_SETUP.md">安装</a> ·
  <a href="./docs/CLI.md">命令手册</a> ·
  <a href="./docs/BENCHMARKS.md#version-050">复现数据</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="Apple M4 上的一次实测，250 项测试通过。Agent 看到退出码 0 和 250 passed，输出从 2,134 个 token 减到 11 个。" />
</picture>

改动和对应测试都明确时，直接走项目原有流程。需要追踪调用、判断哪些测试受影响，或担心漏改关联文件时，再用双鸦。它在本地工作。

- **定位陌生改动（`muninn slice`）** — 在默认约 1,400 个 Token 的预算内查看实现、类型、调用点、共同修改的文件和相关检查。证据不足时按需补读。
- **核对影响范围（`muninn verify`）** — 选取受影响的测试与类型检查，复用有效证明。仅需预览时用 `muninn verify --fast`，它列出计划但不执行测试。两种模式都会提示这次改动新引入的部分多语言差异，供人工复核。启用支持的编辑钩子后，双鸦可以直接指出成组消失的导航和表单项、与原有约束或测试断言冲突的改动、需要复核的临界条件，以及漏改的配对文件和多语言字段。提醒不改变测试授权。[查看范围与限制](./docs/CLI.md#previewing-checks-and-reviewing-locale-changes)
- **并发批跑与本机修复记忆（`muninn run` 与 `muninn recall`）** — 用 `:::` 一次并发执行多条独立查询，用 `--focus` 从冗长日志里直取报错行与断言值，并自动提示你本机已经验证通过过的同类编译修复。

审代码时，`git diff` 不用等 `git status` 跑完。编程助手只需调用一次终端，就能同时拿到当前分支、已暂存与未暂存改动，以及最近一次提交：

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

用 `:::` 隔开互不依赖的命令，**福金（Huginn）**就会并行执行，结果严格按书写顺序返回。[看这四条命令在 Codex 里省了多少往返时间](./docs/BENCHMARKS.md#one-tool-call-in-codex)。

跑测试或类型检查时加上 `--focus`，福金会从长日志里挑出失败用例。碰到重复出现的类型错误，**雾尼（Muninn）**还会检索本机验证记录，把[上次通过检查的改法](#上次这个错是怎么修好的)直接附在报错下方。在 [Orca 的只读面板](./docs/ADE_SETUP.md#3-orca-read-only-panel--multi-worktree-reminders)里，你还能实时查看多个工作树的文件改动与失败检查。

## 试一试

想在不改任何工作流、不装任何 Hook 的前提下，先看双鸦在**你自己的代码库**里能省下多少上下文与测试时间？直接在你的 Git 根目录跑一条只读回放：

```bash
muninn impact --html impact.html
```

它会读取仓库近期真实的非合并提交差异块，结合本地语法树与跨文件依赖图推演每笔改动的五层切片体积与受影响验证锥，生成一份完全离线的交互对比报告（纯静态素材与纯文档提交会自动剥离标注，绝不掺进分母虚刷压缩倍数）。

如果还没安装 `0.5.0`，只要本机有 Git 和 Rust，就能直接从源码体验双项目记忆联动演示：

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run --quiet --locked --bin muninn -- demo
```

演示会在两个临时项目里重现同一类编译错误，让你直观看到第一个项目里验证过的改法如何变成第二个项目里的一行提示，全程不触碰任何编辑器配置。

要看双鸦何时主动提醒，可在源码目录运行 `cargo run --quiet --locked --bin muninn -- replay examples/replay.json`。这 6 个带标注的示例全程离线，无需调用模型。还可以[用相同事件对照两个版本](./docs/REPLAY.md)，查看新增、消失或改变的提醒，以及哪些本应安静的操作受到了打扰。

[装好 `muninn` 可执行文件](./docs/ADE_SETUP.md#1-install-the-muninn-binary)后，无需配置 Hook，在任意仓库里对编程助手发这句只读指令即可上手：

> 先读一遍 `muninn guide` 的输出，再用 `muninn slice` 一轮看清目标符号的实现、跨文件类型、调用现场与守护测试，或用一条 `muninn run` 同时查完当前分支、已暂存和未暂存的改动、最近一次提交。只看，不改文件。

<details>
<summary>下载 0.5.0 或从 4.x 切换</summary>

项目在 4.0.0 之后重新编号。本页对应 **0.5.0**。在[发布页](https://github.com/sixlycos/huginn-muninn/releases)选 v0.5.0，装好后用 `muninn --version` 核对。如果只有 4.x，先用上面的源码演示。旧版自动测试授权不沿用。[切换和回滚步骤](./docs/ADE_SETUP.md#upgrading-from-4x)

</details>

## 五层因果切片与受影响锥秒验

针对不熟悉的模块，传入函数或类型名、`类型::方法`、`文件路径:起止行` 或文件路径。省略目标时读取未提交的改动块。切片结合本地语法树、Git 共同提交历史和项目契约。

```bash
muninn slice discover_git_repo
```

下面是本仓库（6 个 Rust 子包）的真实切片输出节选：仅用 **1,673 个 token** 就替代了通读 9 份完整源码（70,068 个 token，精简 **41.9 倍**；由闲置十分钟自动退出至 `0 MB` 的按需微内核驱动，热态响应低于 `50 ms`）：

```text
[Causal Slice · `discover_git_repo`] ~1673 tokens (replaces reading 9 files / ~70068 tokens · 41.9x leaner)

[2/5 Focal Implementation]
  fn `discover_git_repo` (crates/muninn-recorder/src/git_store.rs:28-67)
  fn `resolve_common_git_dir` (crates/muninn-recorder/src/git_store.rs:69-80)   # 自动补齐同文件私有辅助函数
  • Also in file: fn read_head_and_branch [L83-L102], fn compute_blob_oid [L142-L154], ...

[3/5 Boundary Types]
  struct `GitRepoPaths` (crates/muninn-recorder/src/git_store.rs:19) { repo_top, git_dir, common_git_dir }

[4/5 Proven Call Sites · 40 sites across 9 files (21 prod in 8 files, 19 test in 4 files) — showing 8]
  • By export: discover_git_repo (19 prod, 19 test), git_store (2 prod, 0 test)
  crates/muninn-cli/src/handoff.rs:10 in `current_git_branch` -> uses `discover_git_repo`
  crates/muninn-cli/src/hook.rs:142 in `extract_edited_file_paths` -> uses `discover_git_repo`
  ...

[5/5 Coupled Twins & Minimal Verifiers]
  ✓ run: `muninn verify crates/muninn-recorder/src/git_store.rs`
  ✓ run: `cargo test -p muninn-cli duplicate_hook_payloads_are_idempotent_across_writes_and_undo`
```

切片专门针对“AI 能否不补读文件直接安全落盘”做了工程收敛：目标函数调用的同文件私有辅助函数与内部常量会自动一并带出；调用现场按不同导出符号与不同文件分散抽样，避免被单一高频文件挤占预算；第 5 层行动指令控制在 80 个 token 以内，不再刷屏几百个测试文件名。

改完代码后，`muninn verify` 自动只运行因果依赖锥内的最小测试与类型检查集合：

```bash
muninn verify
```

增量验证只有在“不漏报真故障”的前提下才有价值。`muninn verify` 默认堵死了常见的假绿漏洞：

- **多语言静态语法树 + 运行期动态读文件双追踪** — 内置 TypeScript、TSX、JavaScript、Astro/Vue/Svelte（含模板头与脚本块）、Python、Go（含 `go.work`）和 Rust（含 `super`/`self`）7 种 Tree-sitter 解析，覆盖递归 `tsconfig` 继承与路径别名、Monorepo 子包引用、桶文件重导出、Next.js 接口路由调用边，以及 Python `sys.audit` 与 Node.js 多线程安全 `--import` 动态夹具文件读取追踪。
- **删减导出与契约损坏失败即阻断** — 自动比对 `HEAD` 检测被删改导出的历史调用方，对未同步修改的 `[[twins]]` 孪生文件或格式损坏的 `.muninn/contracts.toml` 直接非零退出阻断，并在多 Git 工作树间通过主仓库文件锁安全共享 BLAKE3 默克尔证明缓存。
- **绿灯基线差分排障** — 验证失败时不做 256 字节盲截断，而是减去最近一次绿灯输出模板，完整保留字符串断言差异、夹在日志中段的业务报错，以及报错点上下 5 行源码现场。

| 旧版验证路径实测（Apple M4） | 中位耗时 | 实际执行范围 |
| --- | ---: | --- |
| 全仓套件重跑（`cargo test --workspace --offline --locked`） | 53,039.6 ms | 全部 25 个测试目标 |
| `muninn verify` 单受影响集成测试（未命中缓存真跑） | 2,232.3 – 7,209.0 ms | 17 个目标中仅唤醒 1 个（快 **7.4 – 23.8 倍**） |
| `muninn verify` 因果锥 BLAKE3 证明缓存命中 | **42.4 ms** | 0 个子进程启动（快 **1,252 倍**） |

**先看验证范围。** 普通改动找不到关联测试时只提示缺口。明确点名的测试没有执行且缺少有效证明时，返回「未完成」和退出码 4。有真实失败时优先返回 1，同时保留未完成清单。类型检查和缓存复用分开显示。遇到项目专用分组、初始化或分库要求，按项目原流程补验。详见[验证结果说明](docs/CLI.md#reading-verification-evidence)。

**核对数据能否读回。** 如果同一文件里的生成和解析逻辑原本一一对应，改动后字段错位或分隔符不一致，双鸦会给出[往返检查提示](docs/CLI.md#local-relationship-checks)。检查在本地完成，不执行项目代码。

**看清测试验证了什么。** 例如改了排序结果，测试却只核对编号。双鸦会把改动行和断言行放在一起，指出还要核对哪个结果。如果输入是测试自己构造的，也会提醒确认上游实际会不会给出这个值。首批支持 Python、JavaScript 和 TypeScript 的部分写法，复用现有检查，不额外跑测试。[查看证据和限制](docs/CLI.md#what-the-assertion-checks)。

**从改动中发现值得核对的变化。** 双鸦会比较前后两个版本，检查数值边界是否遗漏、记录是否缺字段、模板是否丢失占位符，以及多处相同内容是否只更新了一部分。[查看识别范围](docs/CLI.md#discovering-changed-assumptions)或[成对回放缺陷版与修正版](docs/REPLAY.md#score-a-defect-and-its-repair)。

**跨文件追踪字段。** 即使经过多层转发、字段改名或简单条件转换，双鸦也能核对上游返回值和下游分支。可选的 Node 诊断会单独记录实际读了哪个字段，以及值在哪一步发生变化。[查看识别范围](docs/CLI.md#following-a-field-across-files)。

**检查测试有没有漏检。** 如果补丁把非空检查改成了空结果也能通过的断言，编辑钩子会提示具体位置。在可信项目里，[`muninn verify path/to/file.test.js --mutate`](docs/CLI.md#challenging-a-passing-test) 会优先挑战这类样本，也能指出上下游分别跑过、却没观察到数据传递的地方。只有显式请求才会在临时副本里额外运行同一份 Node 测试，最多两次。

**经验逐步积累。** 切片会指出可能需要核对的文案或共同修改过的文件。独立验证可增强提醒，反例会降低其优先级。`muninn contract export` 现在只供审阅。负责人逐项确认后才能用 `muninn contract twin ... --shared` 写入项目强制规则。

## 历史仓库离线实测

以下数据采集于本轮选测、验证证据与切片排序升级前。历史回放比例和切片估算值不能证明完整编程任务的 Token 或用时节省。

玩具级示例很难反映生产环境的多包复杂度。以下是在 Apple Silicon 本机对三个不同规模真实仓库的离线回放数据（`muninn` 0.5.0，统一回放各仓最近 12 笔非合并提交、默认 `1,400` token 切片预算、按约 4 字节 UTF-8 折算 1 token；纯静态素材与纯文档提交已同时从两项比率中剔除，且压缩比仅统计切片实际覆盖的文件）：

| 实测仓库画像（全量索引规模） | 12 笔窗口内有效代码提交 | 真实上下文压缩比（切片覆盖原文件 → 切片） | 冗余测试目标跳过率 | 增量验证与实战表现 |
| --- | --- | ---: | ---: | --- |
| **生产级 Next.js + TypeScript 全栈应用**<br>`2,151` 文件 · `15,751` 符号 · `508` 测试文件 | 9 / 12 笔<br>（剔除 3 笔静态） | **28.0 倍**<br>（`226,055 → 8,082` tokens） | **96.4%**<br>（仅唤醒 `166 / 4,572`） | 单模块改动（`9 / 508` 目标 + 全量类型检查）：**冷跑 `11.5 s` → 缓存热命中 `2.4 s`** |
| **生产级 Astro + TypeScript 内容站点**<br>`833` 文件 · `3,565` 符号 · `262` 条孪生规则 | 5 / 12 笔<br>（剔除 7 笔素材） | **8.4 倍**<br>（`25,459 → 3,013` tokens） | **80.0%**<br>（仅唤醒 `3 / 15`） | 精准解析 `.astro` 模板头与脚本，纯素材提交诚实归为 `Static` 不刷虚高倍数 |
| **双鸦自身仓库（6 子包 Rust 工作区）**<br>`73` 文件 · `1,230` 符号 · `52` 条孪生规则 | 7 / 12 笔<br>（剔除 5 笔文档） | **15.2 倍**<br>（`119,624 → 7,861` tokens） | **38.9%**<br>（唤醒 `77 / 126`） | 跨核心子包提交精准唤醒对应集成测试，默克尔证明热命中 **`42.4 ms`** |

**零工具“蒙眼”代理一次可直改实测（`3/3` 首次补丁全过）。** 在上述 2,151 个文件的 Next.js + TypeScript 生产库隔离副本上，我们拉起三个全新编程代理会话，彻底禁用一切读文件与搜索工具，仅向每个代理投喂一次默认预算（`1,400` tokens）的 `muninn slice` 输出，交付三项真实改动：重定向工具保留 URL `#hash` 锚点、Cookie 辅助函数安全属性升级（代理直接从切片第 4 层跨文件调用现场识破另一前端组件存在 `document.cookie` 读取，主动给出向后兼容可选参数方案，避免了线上静默失效）、以及跨 25 个文件与 4 种语言的配置联动更新。三次任务均在零补读文件的前提下一次产出精确补丁，`15/15` 项业务单测在 `805 ms` 内全部通过。

## 一次跑几条

去掉开头示例里的 `git diff --cached --stat`，就剩下三条命令。加上 `--jobs 2`，前两条一起跑，任意一条结束就开始跑第三条。

```bash
muninn run --jobs 2 -- git status -sb ::: git diff --stat ::: git log -1 --oneline
```

| 需求 | 怎么写 |
| --- | --- |
| 再加一条命令 | 用 `:::` 隔开。每批合计 1 到 16 条，分组也算在内。上限固定，超过就分批跑。 |
| 同时只跑两条 | `--jobs 2`。默认 4，可设为 1 到 16。`--jobs 1` 就是按顺序跑。 |
| 限制每条命令的输出 | `--limit 256` 给每条命令留 256 字节。范围是 1 到 65,536 字节。普通模式默认 2,048，`--focus` 默认 384。 |

要等编译检查通过再跑测试，可以这样写。

```bash
muninn run --flow -- cargo check :then: cargo test
```

加上 `--flow` 后，`:then:` 前面的命令全部通过，后面那组才会启动。前面有一条失败，同组的其他命令还会跑完。

## 测试没过，先看哪一行

看 `git diff` 时别加 `--focus`，否则成功时可能只剩退出码。跑测试或查类型时再加，让福金从长日志里找出失败的用例或报错位置。下面是四个小项目在 Mac 上的实测结果。

| 项目 | 运行命令 | 输出中的报错 |
| --- | --- | --- |
| Python | `muninn run --focus -- pytest -q` | `FAIL test_total.py::test_total` |
| TypeScript | `muninn run --focus -- tsc --noEmit` | `TS2322 price.ts:1:7  number -> string` |
| Go | `muninn run --focus -- go test ./...` | `FAIL TestDiscount price_test.go:3` |
| Rust | `muninn run --focus -- cargo test` | `FAIL check_discount src/lib.rs:3:5` |

最后那个折扣测试失败时，助手只收到了两行。

> `[1] exit=101 summary`<br>
> `FAIL check_discount src/lib.rs:3:5  left: 5, right: 7`

5 和 7 哪个是期望值？打开 `src/lib.rs` 第 3 行就知道了。双鸦按代码里的顺序列出左右两边，只显示能确认配对的[小整数和布尔值](./docs/CLI.md#understanding-assertions)。

## 上次这个错是怎么修好的

我们在一个 Rust 项目的 Git 根目录跑了这条命令。

```bash
muninn run --focus -- cargo check
```

Rust 报了 `E0308`。函数要返回 `String`，实际给了 `&str`。我们把 `"hello"` 改成 `"hello".to_owned()`，再跑一遍上面的命令，检查通过了。

这时运行 `muninn recall --auto E0308`，就能查到一条本地记录。

```text
[project recovery] E0308 (&str -> String) x.to_owned() | src/lib.rs | cargo check passed
```

`x` 代表原来的表达式。雾尼记得加过 `.to_owned()`，没有把 `"hello"` 存进去。下次在这个项目碰到同样的类型错误，报错下面会多一行 `project history: x.to_owned()`。

我们在同一个项目里又修了一次同样的错误。默认情况下，同一改法在 30 天内经过两次独立验证，雾尼才会在本机其他兼容项目里提示它。换到第二个项目，我们看到了这三行。

```text
[1] exit=101 summary
E0308 src/lib.rs:2:5  &str -> String
global history: x.to_owned()
```

如果函数要返回的是 `i32`，错误码还是 `E0308`，这条建议就不会出现。要不要采纳，由你判断。提示本身不会改文件，也不会重跑命令。

<picture>
  <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
  <img src="./assets/replay.svg" width="100%" alt="项目 A 两次验证相同改法。项目 B 遇到相同错误和类型组合时，雾尼给出一行历史提示。" />
</picture>

<details>
<summary>雾尼怎么认出这次改动？它还能记住什么？</summary>

第一次检查失败，雾尼记下报错位置、类型和出错文件的哈希值。如果你在一小时内用同一条命令复查通过，雾尼会在内存里试着去掉报错处新增的 `.to_owned()`。去掉后，整份文件的哈希值和出错时一样，它才会记下这个改法。这个过程不会改动你的源文件。

雾尼只认[这些 Rust 和 TypeScript 改法](./crates/muninn-cli/src/memory/repair.rs)。它也能记住项目用哪条命令跑测试。比如在有 `pytest.ini` 的 Python 项目里，我们分两次用双鸦跑通了 `pytest -q`。再用 `muninn recall --auto test` 查询，就能看到 `[project passed] python.test: pytest -q`。这条记录只说明测试怎么跑。

</details>

## 不想再看到这条建议

假如你想先核对函数的返回类型，再决定要不要加 `.to_owned()`，可以用错误码当标题，写一条项目笔记。

```bash
muninn remember e0308 "Check the return type before adding .to_owned()"
muninn recall e0308
```

现在 `muninn recall e0308` 会先显示你的笔记。这个项目再报 `E0308` 时，雾尼就不会附上自动建议了。原记录还在，用 `muninn recall --auto E0308` 就能查到。

用同一个标题写入新内容，旧版会自动归档。想撤下这条笔记，运行 `muninn archive e0308`。如果没有同名的全局笔记，原来的建议就能重新出现。[查看记忆命令](./docs/CLI.md#recall)

只想让雾尼在当前仓库学习和查找记录，就在调用它的环境里设置 `MUNINN_LEARN=project`。设为 `MUNINN_LEARN=off` 会关掉自动学习和自动提示，已有记录还在，手写笔记照常能用。

## 日志变短了，还能找到报错吗？

开头那 250 项测试在 Apple M4 上全部通过。加上 `--focus` 后，输出从 2,134 个 token 减到 11 个，测试反而跑得稍慢。遇到失败时，更要紧的是能不能找到出错的那一行。

我们把 6 种报错分别放在日志开头、中间和末尾。每条命令限 256 字节，定位问题所需的信息一项都没丢才算通过。

| 实测 | 保留下来的信息 |
| --- | --- |
| 18 份模拟报错，只看日志首尾 | 12 份能定位 |
| 同样的 18 份，加上 `--focus` | 17 份能定位。漏了一条夹在中间的未识别自定义报错（在 `muninn verify` 中已通过绿灯基线差分补齐）。 |
| 4 条 Git 查询 | 265 行里完整显示了 19 行，恰好漏了要找的函数定义 |

![9 档字节上限下能完整定位错误的样本数。到 8,192 字节时，两种方式都通过了全部 18 份。](./assets/diagnostics.svg)

读 Git 输出时，`truncated 2/69 lines` 表示 69 行里只完整显示了 2 行。如果要找的函数没出现，直接用 `muninn slice` 切取符号或按函数名再查一次。这组实验用于核验严格字节上限下哪些线索能存活，并不推算模型最终能自动修好多少故障。

[Git 预览曲线](./assets/git-preview.svg) · [实测数据和复现步骤](./docs/BENCHMARKS.md#version-050)

## 本地检查改动中丢失的关联

在支持的编辑和交付检查中，雾尼会比较文件改动前后的内容。原有链接只剩文字、页内跳转失去目标、转义字符露在页面上，或同一商品原来一致的价格出现分歧时，当前代理可以收到一条简短提示。钩子不会请求其他模型，也不会授予命令执行权限。

雾尼还会检查三种遗漏。JavaScript 或 TypeScript 中删掉的声明是否仍被引用，静态配置项能否找到原来对应的注册项，以及相邻目录中的同名页面仍在时，原来的链接是否消失。判断只用本机语法和 Git 记录，保存时不会额外启动项目检查工具。

简单的整数判断改变时，雾尼还能给出一个让结果发生变化的输入。表单提前改写状态时，提示会标出需要检查的失败路径。

`muninn verify --json` 会区分测试关联与实际执行证据。仅修改了测试不能证明测试通过。同类问题反复修复后可以优先提示，不会自动建立强制规则。[查看示例、隐私和限制](docs/CLI.md#local-relationship-checks)。

## 哪些数据会留在本机

全仓开启 `#![forbid(unsafe_code)]` 编译校验，不做任何模型调用或远程遥测。因果索引与多工作树共享的默克尔证明缓存在 `<common-git-dir>/muninn/` 下；自动记忆里仅可能包含相对路径、报错位置和检查命令，不保存源码正文、补丁或原始日志。同机跨项目共享的自动记录不带项目路径。

命令用你的当前权限运行，裸跑 `muninn run` 没有内置沙箱和超时。摘要里也可能包含敏感文本。[查看数据和权限说明](./SECURITY.md)

如果 `--focus` 漏掉了你最需要的那一行，欢迎用几行虚构数据[帮我们复现](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml)。请别贴真实日志。

[参与贡献](./CONTRIBUTING.md) · [提个使用场景](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) · [反馈安全问题](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
