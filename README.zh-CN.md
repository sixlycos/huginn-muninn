<h1 align="center">Huginn &amp; Muninn · 双鸦</h1>

<p align="center"><strong>一轮对话，多条命令！<br>少等结果，少用 Token。</strong></p>

<p align="center">
  <a href="./README.md">English</a> ·
  <a href="#试一试">试一试</a> ·
  <a href="#五层因果切片与受影响锥秒验">因果引擎</a> ·
  <a href="./docs/ADE_SETUP.md">安装</a> ·
  <a href="./docs/CLI.md">命令手册</a> ·
  <a href="./docs/BENCHMARKS.md#version-050">实测</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="Apple M4 上的一次实测，250 项测试通过。Agent 看到退出码 0 和 250 passed，输出从 2,134 个 token 减到 11 个。" />
</picture>

审代码时，`git diff` 不用等 `git status` 跑完。用 `muninn`，编程助手只需调用一次终端，就能看到当前分支、已暂存和未暂存的改动，还有最近一次提交。

```bash
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

用 `:::` 隔开互不依赖的命令，**福金**就会并行执行，结果按你写的顺序返回。[看这四条命令在 Codex 里花了多久](./docs/BENCHMARKS.md#one-tool-call-in-codex)

跑测试时，加上 `--focus` 就能让福金从长日志里挑出失败的用例。碰到类型错误，**雾尼**还会查本机的修复记录。找到匹配的记录时，[上次通过检查的改法](#上次这个错是怎么修好的)就跟在报错下面。

这两项功能都在本地命令行工具 `muninn` 里。你可以在终端直接用，也可以让 Codex、Claude Code 或 Antigravity 调用它。在 [Orca 的只读面板](./docs/ADE_SETUP.md#3-orca-read-only-panel--multi-worktree-reminders)里还能查看文件改动和失败记录。

## 试一试

装好了 0.5.0 就直接跑 `muninn demo`。还没装的话，有 Git 和 Rust 就能从源码试跑。

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run --quiet --locked --bin muninn -- demo
```

演示会在两个临时项目里重现同一个错误。你能看到雾尼怎样把第一个项目里验证过的改法带到第二个项目。整个过程不会改动编辑器设置。

[装好双鸦](./docs/ADE_SETUP.md#1-install-the-muninn-binary)后，在自己的项目里对编程助手说这句话就能试，不用配置 Hook。

> 先读一遍 `muninn guide` 的输出，再用 `muninn slice` 一轮看清目标符号的跨文件类型与调用点，或用 `muninn run` 一次查完当前分支、已暂存和未暂存的改动、最近一次提交。只看，不改文件。

想在零配置、零改动的条件下直接看看双鸦能在**你自己的项目**里省下多少上下文额度与跑测等待？在 Git 根目录跑一条只读回放：

```bash
muninn impact --html impact.html
```

它会读取本仓最近的真实提交，结合本地语法树与跨文件依赖图推演每笔改动的五层切片体积与受影响验证锥，生成一份完全离线的交互对比战报网页。

<details>
<summary>下载 0.5.0 或从 4.x 切换</summary>

项目在 4.0.0 之后重新编号。本页对应 **0.5.0**。在[发布页](https://github.com/sixlycos/huginn-muninn/releases)选 v0.5.0，装好后用 `muninn --version` 核对。如果只有 4.x，先用上面的源码演示。旧版自动测试授权不沿用。[切换和回滚步骤](./docs/ADE_SETUP.md#upgrading-from-4x)

</details>

## 五层因果切片与受影响锥秒验

改一个陌生模块前，编程助手往往要连发五到十轮搜索和读文件命令，才能凑齐定义、跨文件类型、上下游调用点和测试。`muninn slice` 直接从本地语法树、共同提交历史和仓库契约里一次切出这五层信息。

```bash
muninn slice discover_git_repo
```

在 Apple M4 上对本仓库（6 个子包）实测：通读涉及的 10 份完整源码需要 77,790 个 token；五层因果切片仅用 **931 个 token** 就完整返回了目标实现、跨包数据结构、真实调用点与守护测试命令（同一 `o200k_base` 口径精简 **83.6 倍**，由闲置十分钟自动退出的按需微内核驱动，热态中位数 **42.8 ms**，闲置常驻内存 `0 MB`）。5 个跨包核心符号平均从 **44,789 个 token** 压至 **904 个 token**（精简 **49.6 倍**）。

改完代码后，`muninn verify` 无需逐文件手动审批，自动仅唤醒因果依赖锥内的最小测试目标（含 Python `sys.audit` 与 Node.js `--import` 运行期动态打开的 JSON 或夹具文件追踪）：

```bash
muninn verify
```

| 本仓库验证路径实测（Apple M4） | 中位耗时 | 实际执行范围 |
| --- | ---: | --- |
| 全仓套件重跑（`cargo test --workspace --offline --locked`） | 53,039.6 ms | 全部 25 个测试目标 |
| `muninn verify` 单受影响集成测试（未命中缓存真跑） | 2,232.3 – 7,209.0 ms | 17 个目标中仅唤醒 1 个（快 **7.4 – 23.8 倍**） |
| `muninn verify` 因果锥 BLAKE3 证明缓存命中 | **42.4 ms** | 0 个子进程启动（快 **1,252 倍**） |

验证失败时，`muninn verify` 不做 256 字节硬截断，而是与最近一次绿灯输出基线做结构差分，在剥离重复构建进度的同时，完整保留字符串断言对比值、夹在日志中间的自定义业务报错，以及报错位置的 5 行源码现场。当改了甲文件反复导致测试失败、直到同步更新乙文件才转绿时，雾尼会自动在本机记下“漏改孪生”抗体，并可通过 `muninn contract export` 导出为零脚本、零时间戳的声明式契约（`.muninn/contracts.toml`）随代码库零冲突共享。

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
| 同样的 18 份，加上 `--focus` | 17 份能定位。漏了一条夹在中间的自定义报错 |
| 4 条 Git 查询 | 265 行里完整显示了 19 行，恰好漏了要找的函数定义 |

![9 档字节上限下能完整定位错误的样本数。到 8,192 字节时，两种方式都通过了全部 18 份。](./assets/diagnostics.svg)

读 Git 输出时，`truncated 2/69 lines` 表示 69 行里只完整显示了 2 行。如果要找的函数没出现，按函数名再查一次。这组实验能告诉你哪些线索还在，无法推算助手最终能修好多少问题。

[Git 预览曲线](./assets/git-preview.svg) · [实测数据和复现步骤](./docs/BENCHMARKS.md#version-050)

## 哪些数据会留在本机

`muninn` 本身不调用模型。自动记忆里可能有相对路径、报错位置和检查命令，不保存源码、补丁或原始日志。同机跨项目共享的自动记录不带项目路径。

命令用你的权限运行，没有内置沙箱和超时。摘要里也可能有敏感内容。[查看数据和权限说明](./SECURITY.md)

如果 `--focus` 漏掉了你最需要的那一行，欢迎用几行虚构数据[帮我们复现](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml)。请别贴真实日志。

[参与贡献](./CONTRIBUTING.md) · [提个使用场景](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) · [反馈安全问题](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
