# Huginn & Muninn

[English](./README.md)

**一轮对话，多条命令！**\
**少等结果，少用 Token。**

本地命令行工具 `muninn` 让 Codex 等编程 Agent 在一次工具调用里批量跑最多 16 条命令，默认并行。

想看仓库改了什么？一次拿齐状态、未暂存改动、已暂存改动和最新提交。

```sh
muninn run -- git status -sb ::: git diff --stat ::: git diff --cached --stat ::: git log -1 --oneline
```

| 4 条 Git 查询 | 顺序执行 | 一次调用 |
| --- | ---: | ---: |
| 总耗时 | 134.8 ms | **72.4 ms**（少等 46%） |
| 输出 Token | 5,837 | **369**（少 93.7%） |

Windows x64 下 11 次热缓存中位数，测的是另 4 条固定 Git 查询。Token 仅计命令输出，不承诺省账单。`--limit 256` 可能省略中间内容。[实测数据](./docs/BENCHMARKS.md#release-benchmarks) · [原始数据](./docs/benchmarks/windows-v4.json)

## 让 Agent 合并你的命令

无需安装，直接复制给当前仓库的编程 Agent。

```text
https://github.com/sixlycos/huginn-muninn

参考这个仓库 AGENTS.md 里的 Batch preview。
只读查看当前项目，给一条 muninn run 命令，
用一次调用看清我仓库改了什么，并说明它会跑什么。
如果没有合适的独立命令，就直接说明。
不要安装程序、不要写文件，也不要执行建议命令。
```

## 福金与雾尼如何工作

`muninn` 是原生 Rust 命令行工具，分为两部分。**福金（Huginn）** 负责 `muninn run`，用来显式批量运行非交互命令。用 `:::` 分隔彼此独立的命令，每批最多 16 条，默认 4 个并发工作线程，结果按输入顺序返回，无需 Hook。Hook 不会自动合并 Agent 分开发起的工具调用，批量命令由 Agent 主动提供。

跑测试、检查或构建时，可用单独的诊断模式 `--focus` 精简通过日志并保留失败上下文，切勿用于读取数据。在另一组 250 项通过的 Rust 测试样本（11 次中位数）中，`--focus` 把命令输出从 2,139 降到 11 Token（少 99.5%），耗时从 112.9 ms 变为 124.1 ms（多花 11.2 ms）。

<p>
  <picture>
    <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
    <img src="./assets/replay.svg" alt="仓库 A 两次验证通过的 E0308 修复，在仓库 B 命中同类问题时给出一条提示 x.to_owned()" />
  </picture>
</p>

**雾尼（Muninn）** 在本地记住验证过的命令与编译修复线索。仓库 **A** 两次验证同一 `E0308`（`&str -> String`）改法后，本地兼容仓库 **B** 再遇同报错会收到一条提示（`x.to_owned()`），换成 `i32` 则沉默。

- **多步流水线与本地召回。** 用 `--flow --focus` 和 `:then:` 串联有依赖的步骤，出错或遇到可识别的零测试结果时会拦下并保留诊断，未知格式可能无法识别。用 `muninn recall --auto` 查验证过的命令与修复，`muninn status --short` 跨会话交接，`muninn brief` 看模块调用方。[CLI 参考](./docs/CLI.md)
- **按需启用 Codex 工作流。** 运行 `muninn init --codex-workflow` 并在 `/hooks` 审核，必要时新开 Codex 会话。随时用 `muninn receipt` 查看最近一次有记录的 Codex 任务回执。[接入指南](./docs/ADE_SETUP.md#openai-codex)
- **改后自动跑 Rust/Cargo 测试。** 目前仅支持受信任工作树中明确授权的 Rust/Cargo 测试。`muninn auto list` 只读列出候选，`muninn auto try SOURCE`（如 `crates/muninn-cli/src/memory.rs`）试跑一次，`muninn auto enable SOURCE` 仅授权当前工作树的该文件，`muninn auto receipt` 查看记录。在本仓一次 Codex [实测](./docs/BENCHMARKS.md#codex-after-edit-example)里，`memory.rs` 改动的 11 次中有 8 次也改了 `learning.rs`，授权该 Cargo 测试后，2 次快速改动合并为 1 轮后台运行，25 项全部通过。[改后测试说明](./playbooks/code-mode.md#修改后自动测试)

## 试用、安装与只读预览

安装前可在受信任的本仓源码中用 Rust 跑模拟演示（加 `--html target/replay.html` 导出离线页）。Windows 无 Rust 时，从[最新发布](https://github.com/sixlycos/huginn-muninn/releases/latest)下载 `muninn-windows-x86_64.zip`，核对 `SHA256SUMS.txt` 后解压，打开 `OPEN-ME.html` 即可离线体验。

```sh
cargo run -q --locked -- demo
```

Windows、macOS、Linux 预编译包也在[最新发布](https://github.com/sixlycos/huginn-muninn/releases/latest)中。核对 `SHA256SUMS.txt` 后，把独立二进制改名为 `muninn`（Windows 下为 `muninn.exe`）并放进 `PATH`，或在受信任源码里用 Cargo 安装。

```sh
cargo install --locked --path crates/muninn-cli --bin muninn
```

装好 `muninn` 后，在任意 Git 根目录运行不带参数的 `muninn init` 即可只读预览。它会扫描近期 Git 共同提交、GitHub Actions 和项目清单，给出关联文件与首条候选检查，不写文件，也不执行项目代码。

## 权限边界与独立开关

- **无常驻后台，也不调大模型。** 获批的改后测试会拉起短暂的后台任务，跑完即退，无需常驻进程、MCP 服务或账号。已启用的 Hook 可向当前 AI 传简短本地提示。
- **用户权限与触发条件。** 命令、测试和构建脚本以当前用户权限运行且无沙箱，执行任何建议命令前请先确认。`muninn auto try SOURCE` 不授予后续权限。只有通过已启用编辑 Hook 的成功本地补丁才会触发已授权测试，普通编辑器保存不会触发。
- **学习范围与暂停触发。** `MUNINN_LEARN=project` 仅把自动学习限制在当前仓库，`MUNINN_LEARN=off` 关闭自动学习与召回，`MUNINN_AUTO=off` 仅暂停新的改后触发。
- **撤销授权与移除 Hook 独立。** 撤销单个文件授权用 `muninn auto revoke SOURCE`，移除 Hook 需单独运行 `muninn uninstall --codex-workflow`。
- **本地存储与撤销快照。** 数据只存本机，共享线索不含源码和路径。`--codex-workflow` 不存撤销快照，需要改前防覆盖和显式 `muninn undo` 可按需启用全量 Hook（`--claude`、`--codex`、`--antigravity`）。[隐私与安全](./SECURITY.md)

---

[CLI 参考](./docs/CLI.md) · [接入指南](./docs/ADE_SETUP.md) · [调用协议](./playbooks/code-mode.md) · [实测数据](./docs/BENCHMARKS.md#release-benchmarks) · [隐私与安全](./SECURITY.md) · [Agent 技能](./skills/muninn/SKILL.md) · [Agent 说明](./AGENTS.md) · [架构](./ARCHITECTURE.md) · [参与贡献](./CONTRIBUTING.md) · [MIT](./LICENSE)
