# Huginn & Muninn

**250 个测试全过，Agent 只读 11 个 token。A 仓库修过，B 仓库给一行线索。**

Huginn & Muninn 是单个本地 Rust CLI，没有守护进程、MCP 服务、账号或模型调用。福金（Huginn）并行跑检查并精简日志。雾尼（Muninn）记住验证过的改法，无需 `remember` 就能在其他本地仓库给出提示。

[English](./README.md) · [实测](./docs/BENCHMARKS.md) · [Agent 技能](./skills/muninn/SKILL.md) · [安装](./docs/ADE_SETUP.md) · [Code Mode](./playbooks/code-mode.md)

## 零安装先跑一遍

本机装了 Rust 的话，在仓库根目录直接跑这条命令。

```sh
cargo run -q --locked -- demo
```

<p>
  <picture>
    <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
    <img src="./assets/replay.svg" alt="仓库 A 两次验证通过的 E0308 修复，在仓库 B 命中同类问题时给出一条提示 x.to_owned()" />
  </picture>
</p>

仓库 **A** 两次独立验证 `E0308`（`&str → String`）的相同改法后，兼容项目 **B** 匹配到同一错误码和类型对才会收到一条提示（`x.to_owned()`）。类型换成 `i32` 就沉默。

演示先并行执行两条真实的本地命令，再用临时仓库里的模拟 IDE 事件展示跨仓库提示。加 `--html target/replay.html` 可生成交互式回放页。

在 Windows x64 上，从[最新发布页](https://github.com/sixlycos/huginn-muninn/releases/latest)下载 `muninn-windows-x86_64.zip`。对照 `SHA256SUMS.txt` 校验后解压，双击 `OPEN-ME.html` 即可离线体验。同一页面也提供 macOS 和 Linux 的独立程序。

## 安装并交给 Agent

在源码仓库根目录本地安装，并确认 Cargo 的 `bin` 目录在 `PATH` 中。

```sh
cargo install --locked --path crates/muninn-cli --bin muninn
```

如果使用 [releases](https://github.com/sixlycos/huginn-muninn/releases) 里的预编译包，把 `muninn` 放进 `PATH` 即可。装好后把下面这句话发给 Agent。

> 运行一次 `muninn guide`，用它来跑当前任务需要的检查。把失败项和尚未验证的部分告诉我，不要改动 IDE 设置。

第一次进项目，在仓库根目录运行 **`muninn init`**。雾尼会从近期 Git 提交里找出经常一起改的源码和测试、文档或配置，结合 GitHub Actions 和项目清单，尽量给出一条可试跑的检查。预览不写文件，也不执行项目命令。

内置 `muninn guide` 与 [Agent 技能](./skills/muninn/SKILL.md) 一致（`o200k_base` 下 155 tokens）。[Claude Code、Codex 或 Antigravity Hook](./docs/ADE_SETUP.md) 可按需启用。

## 让 Codex 接手日常检查

在 Git 根目录运行 `muninn init` 预览。想在当前工作树启用时，运行 `muninn init --codex-workflow`，再到 Codex 的 `/hooks` 审核三个项目处理器。如果当前会话尚未加载新 Hook，请新开一个 Codex 会话。`.codex/hooks.json` 含本机程序的绝对路径，请保留在本地。

Codex 发起 `cargo test --workspace --locked` 这类能在项目清单中核对的检查时，福金接手执行一次。成功时只保留退出状态，失败或没有测到用例时留下诊断。雾尼只在本地补丁成功后触发下方已授权的测试。这套项目接入不会保存撤销快照。

本轮有记录时，Codex 会收到一条给人看的回执。用 `muninn receipt` 重看最近一次有记录的任务，用 `muninn uninstall --codex-workflow` 移除接入。[接入范围与限制](./docs/ADE_SETUP.md#openai-codex)

## 修改后自动跑关联测试

在可信的 Rust 仓库运行 `muninn auto list`，查看源码、关联测试、共同提交比例和具体命令。例如在本仓库，`muninn auto try crates/muninn-cli/src/memory.rs` 会试跑一次 `learning` 测试组。试跑通过后，只有明确执行输出中的 `muninn auto enable` 命令才会授权。

已接入的编辑 Hook 会在后台合并指向同一测试命令的连续修改，停笔 500 毫秒后验证最新版本。快速撤回改动时，仍然有效的通过结果可以复用。成功时保持安静。用 `muninn auto status` 查看结果，用 `muninn auto revoke crates/muninn-cli/src/memory.rs` 撤销。普通编辑器保存不会触发。详见[接管与撤销](./playbooks/code-mode.md#修改后自动测试)。

任务结束时运行 `muninn auto receipt`，查看当前工作树最近最多 32 批检查。连续改了五次、实际只跑一次，就记四次合并。复用上次通过结果单独计数。回执还会列出当前待验证的文件数量，成功时不向 Agent 注入回执。[计数口径](./playbooks/code-mode.md#修改后自动测试)

## 福金并行跑检查、精简日志

`:::` 并行跑独立命令，`:then:` 按组衔接后续命令。

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

`--flow` 下，任一命令非零退出，后续组就会跳过。再加 `--focus`，还能拦住已识别的“零测试”等存疑结果。摘要会省略细节。`--json` 可查看退出码、耗时和跳过的序号。

需要原始输出时，`--limit` 返回首尾截断预览。

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```

在 250 个测试全部通过的 Rust 样本项目中，`muninn run --focus -- cargo test` 只返回两行。

```text
[1] exit=0 summary
250 passed
```

| Windows x64 实测 | 直接运行 | 经 Muninn |
| --- | ---: | ---: |
| 4 条独立 Git 查询中位耗时 | 127.2 ms | **70.5 ms** |
| 250 条 Rust 测试输出 token | 2,139 | **11** |
| 同组 250 条测试中位耗时 | 105.0 ms | **115.9 ms** |

token 仅统计回传文本。该测试样本单次额外花约 11 ms。[复现步骤](./docs/BENCHMARKS.md) · [实测数据](./docs/benchmarks/windows-x86_64.json)

## 雾尼自动记下验证过的经验

记忆只来自已启用的 Hook，或在 Git 根目录经 `muninn run` 执行的[受支持检查](./crates/muninn-cli/src/memory/recipe.rs)。普通终端不会被读取，也不会监听全局命令。

- **常用命令** — 两次独立运行或会话确认同一项受支持检查后保存命令。新命令确认后会归档旧记录。
- **项目专属测试** — 例如 `cargo test -p muninn-cli --test learning`，两次独立通过后可用 `muninn recall --auto learning` 查看。定向测试与全量检查分别保留，测试名只存在本项目。已有源文件关联时，新会话也能从文件名找到对应命令。
- **修复线索** — Rust 或 TypeScript 检查失败，修改报错文件后再跑同一检查，通过后雾尼会在本地记下这次修复。两次独立验证相符后，才会把抽象改法连同错误码和常见类型对分享给本机兼容项目。跨项目共享的记录不含源码和路径。
- **交接与测试关联** — 换 Agent 时，`muninn status --short` 最多显示一条来自 `run` 的待复查提示，只在同一工作树、分支和提交上保留至多一小时。源文件与测试文件反复共同提交会建立本地关联，关联变弱时自动归档。

雾尼自动写入本地记忆。建议本身不会触发代码修改或命令重跑。自动提示不超过 120 个字符，未命中就沉默。无退出码的原生 Codex shell 事件只以 `observed` 留在本地，需要验证结果请用 `muninn run`。

## 查看记录与开关

```sh
muninn status --short
muninn recall --auto E0308
muninn recall --auto --archived
muninn recall --html project.html
```

所有记录只存本机。`MUNINN_LEARN=project` 将学习限制在当前仓库。`MUNINN_LEARN=off` 关闭自动学习与自动召回，手写笔记不受影响。导出 HTML 必须用新文件名，文件里可能带本地路径。[隐私与存储](./SECURITY.md)

[CLI 参考](./docs/CLI.md) · [Agent 说明](./AGENTS.md) · [架构](./ARCHITECTURE.md) · [状态 JSON](./docs/STATUS_SCHEMA.md) · [参与贡献](./CONTRIBUTING.md) · [MIT](./LICENSE)
