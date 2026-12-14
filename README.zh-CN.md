<h1 align="center">Huginn &amp; Muninn</h1>

<p align="center"><strong>定位报错那一行，记住上次怎么修。</strong></p>

<p align="center">
  <a href="./README.md">English</a> ·
  <a href="#快速上手">快速上手</a> ·
  <a href="#精简日志保留了哪些线索">信息保留</a> ·
  <a href="#mac-实测">Mac 实测</a>
</p>

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="在 Apple M4 上运行 muninn run --focus -- cargo test，返回退出码和 250 passed，输出从 2,134 个 Token 减至 11 个。" />
</picture>

**福金（Huginn）** 把独立命令并行跑完，从长日志里找出报错。**雾尼（Muninn）** 记住哪些检查通过了、哪些改法值得再试。编程 Agent 只需调用一个本地 Rust 程序 `muninn`。

[在 Mac 实测中](#mac-实测)，250 项测试全部通过时，结果只占 11 个输出 Token。我们又故意写错一个 Rust 断言，这次返回了失败的测试名、文件、行号和列号。

```text
[1] exit=101 summary
FAIL check_discount src/lib.rs:3:5
```

这两行足够让 Agent 跳到出错的断言。要看期望值和实际值相差多少，还得读完整报错。

## 快速上手

从[发布页](https://github.com/sixlycos/huginn-muninn/releases/latest)下载对应 macOS、Linux 或 Windows 的文件。核对 `SHA256SUMS.txt`，将可执行文件改名为 `muninn`（Windows 用 `muninn.exe`），放进 `PATH`。Windows 用户也可解压 ZIP，打开 `OPEN-ME.html` 离线体验。

```sh
muninn demo
```

演示会给两条本地命令计时，再用临时 Git 仓库回放模拟的编辑器事件。无需账号、模型调用、常驻服务或 IDE 配置。想看自己的项目适合跑哪些检查，可在 Git 根目录运行 `muninn init`。预览只读，不写文件，也不执行项目代码。

<details>
<summary>从源码试用，或用 Cargo 安装</summary>

装好 Rust 和 Git 后，在可信环境中运行。

```sh
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run -q --locked -- demo
```

确认要安装时，运行 `cargo install --locked --path crates/muninn-cli --bin muninn`。安装后可用 `muninn demo --html replay.html` 导出交互式离线演示，请选一个尚不存在的文件名。

</details>

<details>
<summary>安装前，让 Agent 先给你看一次批量查询方案</summary>

```text
请阅读 https://github.com/sixlycos/huginn-muninn 的 AGENTS.md 中
Batch preview 一节。只读查看我当前的项目，拟一条 muninn run 命令，
一次看清仓库改了什么。解释每项查询的用途，以及预览可能漏掉什么。
没有适合并行的查询就直说。不要安装、写文件或执行拟好的命令。
```

</details>

## 精简日志保留了哪些线索？

我们把 6 种报错分别放在日志开头、中间和末尾。只有**定位所需的字段全部保留**才算通过。例如 Rust 类型错误要同时保留错误码、文件、行列号，以及顺序正确的实际类型和期望类型。

<p align="center">
  <img src="./assets/diagnostics.svg" width="800" alt="每条命令限 256 字节时，18 份合成故障日志中，诊断模式完整保留了 17 份的定位字段，普通预览保留了 12 份。上限提高到 8,192 字节时两种模式均保留 18 份。" />
</p>

每条命令同样限制在 **256 字节**，普通预览保留了 **12/18** 份日志的全部定位信息，`--focus` 保留了 **17/18** 份。两者都漏掉了藏在中间的一条自定义报错。这个实验只衡量合成日志里的线索是否可见，无法据此推算 Agent 修好问题的概率。[样本、评分规则和复测方法](./docs/BENCHMARKS.md#diagnostic-coverage)

**查数据时别开 `--focus`。** 同样的字节上限下，4 条真实 Git 查询的 265 行输出只留下 **19 行**完整内容。定义 `keep_blobs_alive` 的那一行就被截掉了。预览里没找到，先缩小查询范围或调高上限再下结论。

## 这个仓库刚改了什么？

分支状态、未暂存改动、已暂存改动和最近一次提交，**一次工具调用**就能一起查。

```sh
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

用 `:::` 分开独立命令。每批最多 16 条非交互命令，默认 4 路并行，结果按输入顺序返回。Agent 需要主动把命令写在一起。运行 `muninn guide` 可让它按需读取简短说明。

如果 Agent 本来就能并行，一次调用还能省多少时间？我们在 Codex 里测了上面这组命令。

| Codex 工作区 | 4 次串行 | 4 次并行 | 1 次批量 |
| --- | ---: | ---: | ---: |
| 新克隆的仓库 | 1,595 ms | 472 ms | **435 ms** |
| 已接入 3 个项目 Hook | 2,901 ms | 1,127 ms | **969 ms** |

三种方式都在一轮内完成。与原生并行相比，批量调用在这两个工作区分别少用 **7.9%** 和 **14.0%** 的时间。表中每格是 Windows x64 上 5 轮脚本驱动实测的中位数，包含宿主开销，排除云端推理和网络耗时。[方法与逐轮记录](./docs/BENCHMARKS.md#one-tool-call-in-codex)

### 检查通过后才跑测试

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

格式和差异检查同时跑，两项都通过才执行 `:then:` 后的测试。联合使用 `--flow --focus` 时，即使程序返回 0，识别到实际跑了 0 项测试也会拦住下一组。陌生的日志格式可能漏判。[退出码和跳过规则](./docs/CLI.md#run-checks)

## 这个错以前修过吗？

演示里的 Rust 编译器需要 `String`，拿到的却是 `&str`。在项目 A，两次独立修复都给出错的表达式加上了 `.to_owned()`，每次修改后 `cargo check` 都通过了。

<picture>
  <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
  <img src="./assets/replay.svg" width="100%" alt="项目 A 两次验证通过的改法，在项目 B 遇到相同的 E0308 和类型组合时显示为一条历史提示。" />
</picture>

本机的兼容项目 B 遇到**相同错误码和类型组合**时，雾尼会在诊断旁提示这一条历史改法。把期望类型换成 `i32`，提示就消失了。雾尼不会自动改代码，改法仍需在 B 里验证。

| 想知道什么 | 运行 |
| --- | --- |
| 以前怎么处理这个编译错误 | `muninn recall --auto E0308` |
| 当前工作区还有什么没做完 | `muninn status --short` |
| 本仓库里谁调用了这个模块 | `muninn brief crates/muninn-cli/src/memory.rs` |

## Mac 实测

在 Apple M4 上，四条 Git 查询一起跑能缩短等待。对本来就很快的测试，精简结果反而多花了约 5 毫秒。

| 任务 | 直接运行 | 使用福金 |
| --- | ---: | ---: |
| 4 条固定 Git 查询耗时 | 55.1 ms | **23.0 ms** |
| Git 输出 Token | 5,837 | **369** |
| 250 项通过的 Rust 测试耗时 | **39.5 ms** | 44.5 ms |
| 测试输出 Token | 2,134 | **11** |

macOS 26.5.2，每种方式预热后测 11 次，取含进程启动的中位数。Git 使用[另一组输出较长的固定查询](./docs/BENCHMARKS.md#parallel-execution)，比较顺序执行和 4 路并行加 `--limit 256`。测试比较直接运行 `cargo test` 和开启 `--focus`。Token 只计算命令输出和标题，无法直接换算成账单节省。[波动范围与复测方法](./docs/BENCHMARKS.md#apple-silicon) · [原始数据](./docs/benchmarks/macos-arm64.json)

### 每条命令给多少字节，能看到多少 Git 输出？

<p align="center">
  <img src="./assets/git-preview.svg" width="780" alt="4 条 Git 查询完整输出 5,837 个 Token。每条限 256 字节时为 369 个，2,048 字节时为 2,513 个，8,192 字节时连同标题为 5,893 个。" />
</p>

`--limit` 按**每条命令**分配字节。先看概况可以少给一些。长输出只保留首尾，中间的命中行可能消失。需要精确答案时，缩小查询范围或调高上限。这组查询到 8,192 字节就能全部放下，加上标题总量略高于直接运行 Git。[查看 8 档上限分别保留多少完整行](./docs/BENCHMARKS.md#git-output-coverage)

## 哪些内容留在本机？

雾尼只从 `muninn run` 和已启用的 Hook 学习支持的命令。默认情况下，本机的兼容项目可以共享已确认的命令与修复提示。自动共享记录不含源码、路径和原始日志。Hook 可能把匹配的提示交给当前 Agent 及其模型。

- **限制学习范围。** `MUNINN_LEARN=project` 将自动学习限制在当前仓库，`MUNINN_LEARN=off` 关闭自动学习与召回。
- **逐条审阅命令。** 程序以当前用户权限执行，没有内置沙箱或超时。摘要可能遗漏细节，也可能显示敏感内容。
- **按需接入 Hook。** [Codex 项目工作流](./docs/ADE_SETUP.md#openai-codex)提供检查和 `muninn receipt` 回执。全量记录另有防覆盖检查和撤销快照，避免重复启用同类处理器。[Claude Code、Codex、Antigravity 和 Orca 接入指南](./docs/ADE_SETUP.md)

<details>
<summary>改完指定文件后，自动跑一项已批准的 Cargo 测试</summary>

如需接入 Codex 项目工作流，先运行 `muninn init --codex-workflow`，再到 `/hooks` 审核。已启用全量记录的工作树应避免重复接入。

在已启用编辑 Hook 的可信工作树中，用 `muninn auto list` 查看候选项。把 `SOURCE` 换成列表中的源码路径。`muninn auto try SOURCE` 只试跑一次，通过后还要用 `muninn auto enable SOURCE` 单独授权。普通编辑器保存不会触发。

[一次 Codex 实测](./docs/BENCHMARKS.md#codex-after-edit-example)里，两次连续补丁合并成一轮后台运行，25 项测试全部通过。用 `muninn auto receipt` 查看实际记录，`MUNINN_AUTO=off` 暂停新触发，`muninn auto revoke SOURCE` 撤销授权。移除项目 Hook 另用 `muninn uninstall --codex-workflow`。[改后测试说明](./playbooks/code-mode.md#修改后自动测试)

</details>

<p align="center">
  <a href="#快速上手"><img src="./assets/hero.webp" width="270" alt="双鸦福金和雾尼，点击回到快速上手。" /></a>
</p>

[中文调用指南](./playbooks/code-mode.md) · [CLI 参考](./docs/CLI.md) · [隐私与安全](./SECURITY.md) · [实测数据](./docs/BENCHMARKS.md) · [Agent 技能](./skills/muninn/SKILL.md) · [Agent 说明](./AGENTS.md) · [架构](./ARCHITECTURE.md) · [参与贡献](./CONTRIBUTING.md) · [MIT](./LICENSE)
