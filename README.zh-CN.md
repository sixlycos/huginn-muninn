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

**0.5.0 让一次失败多回答一个问题。** 在[同一条真实 Rust 测试](./docs/BENCHMARKS.md#version-050)中，4.0.0 能定位到第 3 行。现在，Agent 在这次执行里就能看见断言两侧差了多少。

```text
[1] exit=101 summary
FAIL check_discount src/lib.rs:3:5  left: 5, right: 7
```

左右顺序来自断言本身。程序不猜哪侧是期望值。只有能可靠配对的短整数或布尔值才可能显示。遇到字符串、敏感上下文、输出交错或空间不足，两侧一起省略。雾尼不会保存断言值，也不会为补全信息自行重跑。

## 快速上手

> **从 4.0.0 升级**　0.5.0 采用新的版本编号。请核对下载页版本，若尚未提供 0.5.0 包，可从本分支源码构建。切换前暂停新触发并等旧任务结束。旧失败记录留在原处，已验证修复经验和手写记忆仍可用。自动测试需要逐个工作树重新试跑和明确授权。[升级与回退](./playbooks/code-mode.md#修改后自动测试) · [保留的 4.0.0 下载](https://github.com/sixlycos/huginn-muninn/releases/tag/v4.0.0)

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

同为 **256 字节**，普通预览在 18 份合成日志里保住了 12 份的全部必要字段，诊断模式保住 17 份。分开评分才能看出两版的变化。

| 问题 | 4.0.0 | 0.5.0 |
| --- | ---: | ---: |
| 5 种已支持格式，开头、中间、末尾都能定位吗？ | 15/15 | 15/15 |
| 自定义日志中的错误也能定位吗？ | 2/3 | 2/3 |
| 真实 Rust 断言能同时看清两侧的值吗？ | 0/2 | **2/2** |
| Git 预览能准确报告完整行数和总行数吗？ | 无行数提示 | **32/32** |

中间那条自定义报错两版都漏了。断言只测了整数和布尔值两个真实案例。Git 采用 4 条查询和 8 档预算，在终端和 JSON 逐一核对。这些结果衡量信息可见性，不能推算模型修复成功率。[样本、计分与复测](./docs/BENCHMARKS.md#version-050)

**预览里没找到，能证明定义不存在吗？** 这次 Git 搜索确实命中了 `keep_blobs_alive`，但那一行被截掉了。普通模式的标题给出了判断依据。

```text
[1] exit=0 10ms 7699B truncated 2/69 lines
```

只有 2 行完整可见。JSON 同时返回 `visible_lines: 2`、`total_lines: 69` 和 `truncated: true`。无法可靠计数时省略行数。是否再查由调用方决定。查数据时请省略 `--focus`。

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

四条 Git 查询的标题合计多了 **20 个输出 Token**。正文仍完整保留 19/265 行。新增的提示让每条命令都能说明还有多少内容没显示。

| Apple M4，耗时中位数 | 直接执行 | 4.0.0 | 0.5.0 |
| --- | ---: | ---: | ---: |
| 4 条 Git 查询，首轮 / 复测 | 72.2 / 44.6 ms | 28.8 / 19.5 ms | 26.1 / 19.3 ms |
| Git 输出 Token | 5,837 | 369 | 389 |
| 250 项 Rust 测试，首轮 / 复测 | 59.1 / 37.8 ms | 81.4 / 41.7 ms | 80.7 / 42.2 ms |
| 测试输出 Token | 2,134 | 11 | 11 |

macOS 26.5.2，每轮每种方式预热后各测 11 次，含进程启动时间。直接执行 Git 用串行，两版均用 4 路并行，每条限 256 字节。测试对比直接运行和 `--focus`。两轮耗时波动明显，不能据此断定新版更快。Token 含标题，不含模型处理和工具协议。[波动范围与方法](./docs/BENCHMARKS.md#version-050) · [实测记录](./docs/benchmarks/macos-0.5.0.json)

### 每条命令给多少字节，能看到多少 Git 输出？

<p align="center">
  <img src="./assets/git-preview.svg" width="820" alt="四条 Git 查询共 265 行。每条 256 字节时可见 19 行，消耗 389 个输出 Token。4,096 字节时首次能读到目标定义，8,192 字节时全部可见。" />
</p>

每条预算提高到 2,048 字节后，完整可见行数从 19 增至 143，但目标定义依然不可见。在这八档预算里，要到 4,096 字节才能读到它。如果只问这个符号在哪，直接按符号名精确查询更合适。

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
