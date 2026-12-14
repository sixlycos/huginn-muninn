# Huginn & Muninn · 双鸦

[English](./README.md) · [安装](./docs/ADE_SETUP.md) · [命令手册](./docs/CLI.md) · [实测](./docs/BENCHMARKS.md#version-050)

`muninn` 是给 Codex 和 Claude Code 用的本地命令行工具。它帮你从长日志里找出报错。如果同样的编译错误以前修过，它还能告诉你上次是怎么改好的。

拿一个 Rust 项目举例。我们用 `muninn` 跑测试，发现算折扣的那项没过。加了 `--focus`，助手收到的完整输出就两行。

```bash
muninn run --focus -- cargo test
```

> `[1] exit=101 summary`<br>
> `FAIL check_discount src/lib.rs:3:5  left: 5, right: 7`

直接看 `src/lib.rs` 第 3 行，就知道 5 和 7 哪个是期望值。左右顺序和代码里一样。摘要只会显示[小整数或布尔值](./docs/CLI.md#understanding-assertions)。

再看一组全部通过的测试。这次只需要退出码和通过数。

<picture>
  <source media="(max-width: 600px)" srcset="./assets/focus-compact.svg" />
  <img src="./assets/focus.svg" width="100%" alt="Apple M4 上的一次实测，250 项测试通过。Agent 看到退出码 0 和 250 passed，输出从 2,134 个 token 减到 11 个。" />
</picture>

## 试一试

装好后直接运行 `muninn demo`。如果手头有 Git 和 Rust，也可以先从源码试跑。

```bash
git clone https://github.com/sixlycos/huginn-muninn.git
cd huginn-muninn
cargo run --quiet --locked --bin muninn -- demo
```

演示会建两个临时项目。你能看到第一个项目里验证过的改法，怎么在第二个项目里派上用场。整个过程不会改动编辑器设置。

要在自己的项目里用，按[安装指南](./docs/ADE_SETUP.md#1-install-the-muninn-binary)装好 `muninn`，让助手读一次 `muninn guide` 的输出就可以了。无需配置 Hook。

<details>
<summary>下载 0.5.0 或从 4.x 切换</summary>

项目在 4.0.0 之后重新编号。本页对应 **0.5.0**。在[发布页](https://github.com/sixlycos/huginn-muninn/releases)选 v0.5.0，装好后用 `muninn --version` 核对。如果只有 4.x，先用上面的源码演示。旧版自动测试授权不沿用。[切换和回滚步骤](./docs/ADE_SETUP.md#upgrading-from-4x)

</details>

## 复用上次的改法

Rust 里很多类型错误都叫 `E0308`，但修法可能完全不同。

我们在一个项目里试了两次。函数应该返回 `String`，实际返回了 `&str`。每次都在表达式后面加上 `.to_owned()`，再用双鸦跑 `cargo check`，两次都通过了。

换到同一台电脑上的另一个项目，再遇到这个问题时，`muninn run --focus -- cargo check` 的输出里多了一行。

```text
[1] exit=101 summary
E0308 src/lib.rs:2:5  &str -> String
global history: x.to_owned()
```

如果这次函数要的是 `i32`，报错编号还是 `E0308`，这条建议就不会出现。双鸦不会替你改代码。

<picture>
  <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
  <img src="./assets/replay.svg" width="100%" alt="项目 A 两次验证相同改法。项目 B 遇到相同错误和类型组合时，雾尼给出一行历史提示。" />
</picture>

## 并行跑几条 Git 命令

想让助手看看改了哪些文件、改动有多大，可以把两条命令用 `:::` 连起来。它们并行跑，结果按你写的顺序返回。看 Git 输出时别加 `--focus`，否则可能只剩退出码。

```bash
muninn run -- git status -sb ::: git diff --stat
```

读 `git grep` 的结果时，留意 `truncated 2/69 lines` 这样的提示。Git 返回了 69 行，预览里只完整显示了 2 行。没看到要找的函数，最好再按函数名查一次。

## 短日志漏掉了什么

我们选了 6 种报错，分别放在日志开头、中间和末尾。每条命令的输出限 256 字节，定位问题所需的信息一项都没丢才算通过。

| 实测 | 保留下来的信息 |
| --- | --- |
| 18 份模拟报错，只看日志首尾 | 12 份能定位 |
| 同样的 18 份，加上 `--focus` | 17 份能定位。漏了一条夹在中间的自定义报错 |
| 4 条 Git 查询 | 265 行里完整显示了 19 行，恰好漏了要找的函数定义 |

![9 档字节上限下能完整定位错误的样本数。到 8,192 字节时，两种方式都通过了全部 18 份。](./assets/diagnostics.svg)

在 Apple M4 上，开头那 250 项测试的输出从 2,134 个 token 减到了 11 个，跑完却多花了点时间。我们测了日志里还看得见哪些线索。至于助手最终能修好多少问题，这组实验回答不了。

[Git 预览曲线](./assets/git-preview.svg) · [实测数据和复现步骤](./docs/BENCHMARKS.md#version-050)

## 本地数据与权限

`muninn` 本身不调用模型，也不保存原始运行日志。同一台机器上的兼容项目默认可以复用验证过的改法。只想在当前仓库里用，可以设置 `MUNINN_LEARN=project`。设置 `MUNINN_LEARN=off` 则关闭自动学习和召回。

命令用你的权限运行，没有内置沙箱和超时。摘要仍可能含有敏感内容。[数据和权限说明](./SECURITY.md)

如果 `--focus` 漏掉了你最需要的那一行，欢迎用几行虚构数据[帮我们复现](https://github.com/sixlycos/huginn-muninn/issues/new?template=bug.yml)。请别贴真实日志。

[参与贡献](./CONTRIBUTING.md) · [提个使用场景](https://github.com/sixlycos/huginn-muninn/issues/new?template=use-case.yml) · [反馈安全问题](./SECURITY.md#reporting-a-security-issue) · [MIT](./LICENSE)
