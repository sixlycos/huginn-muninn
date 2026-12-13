<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn" width="88" height="88" />

# Huginn & Muninn

**一个 Rust 可执行文件，让 AI 并行执行命令，自动记住项目怎么验证、哪些测试要一起看。**

[English](./README.md) · [使用示例](#一次调用执行多条命令) · [记忆与归档](#让决策跟着项目走) · [接入 IDE](./docs/ADE_SETUP.md) · [实测方法](./playbooks/code-mode.md)

</div>

## 先看效果

已有 Windows 便携包时，解压后在该目录打开 PowerShell，运行 `.\muninn.exe demo` 即可。

从这份源码构建后，运行 `muninn demo`。它并行执行两个本机命令，显示真实耗时和输出字节数，再用临时数据模拟两个项目问同一个问题。无需 Git 仓库、账号、Hook 或后台服务。退出时清理示例数据。

```bash
cargo install --locked --path crates/muninn-cli --bin muninn
muninn demo
```

也可以运行 `cargo build --release`，直接使用 `target/release/muninn`。Windows 下运行 `.\target\release\muninn.exe demo`。上述新命令以当前源码为准，旧版可用 `muninn --help` 检查。

```text
Replay of 4 successful sessions, no remember    How do I test this change?
  Repo A    [project passed] rust.test: cargo test --workspace
  Repo B    [global passed] rust.test: cargo test --workspace
  archived  [project passed] rust.test: cargo test
```

## 一次调用执行多条命令

任何能启动本地进程的 IDE 都可以使用 `muninn run`。用独立的 `:::` 分隔互不依赖的命令。每条命令分别返回退出码、耗时、原始字节数和输出预览，顺序与输入一致。

```bash
muninn run -- git status -sb ::: git log -1 --oneline
muninn run --json --limit 256 -- git ls-files ::: git diff --stat
```

- 默认 4 路并发，每批最多 16 条。参数直接传给程序。标准输入关闭，超时由调用方控制。写入同一文件的任务请分开执行。
- 每条命令默认保留 2,048 个 UTF-8 字节，标准输出和错误输出共用。超长时保留首尾，标记 `truncated`。元数据和 JSON 转义另计。需要日志中段时请缩小查询范围。
- 在本仓的一组 [Windows 实测](./playbooks/code-mode.md) 中，4 条 Git 查询串行中位耗时 122 ms，并行 66 ms。每条限制 256 字节后，文本输出从 5,837 降至 369 个 token，按 `o200k_base` 计算。单条短命令仍有进程开销。

## 让决策跟着项目走

在 Git 仓库根目录正常开发即可。安装对应的 [IDE Hook](./docs/ADE_SETUP.md) 后，雾尼会从工具事件里学习。没有 Hook 时，`muninn run` 也能从退出码学习。无需执行 `remember`，不会监听普通终端或自动重跑命令。

| 开发中发生的事 | 雾尼下次能提供什么 |
|---|---|
| 两个独立会话或两次 `run` 用同一条标准命令测试 | 询问怎么测试时补一行。新命令也要两次确认才替换旧版，旧版自动归档 |
| 同一会话里编译失败，报错指向的唯一源文件发生变化，原命令重跑通过 | 再遇同一错误码时提示相关文件和复查命令。两个独立会话都验证过后，兼容项目可复用错误码和复查命令 |
| 修改某个源文件，Git 历史中它和某个测试至少一起改过 5 次，且占比至少 60% | 下次提到该文件时提示关联测试。后续编辑发现关联减弱时自动归档 |

默认仅在本机兼容项目之间共享已验证的标准命令和复查提示。Codex 原生 Shell 的使用记录只标记为本项目的 `observed`。提示一次最多一条，自动经验上限 120 字符，无关或有歧义时静默。设置环境变量 `MUNINN_LEARN=project` 可限于项目，`MUNINN_LEARN=off` 关闭自动学习和自动经验召回。详见[证据与边界](./playbooks/code-mode.md)。

```bash
muninn recall --auto
muninn recall --auto E0308
muninn recall --auto --archived
```

| 什么时候用 | 命令 | 可见范围 |
|---|---|---|
| 临时交接 | `muninn pin "下一步检查重试"` | 当前工作树的当前分支，最多 120 字符 |
| 项目决策 | `muninn remember 退款 "先查幂等键，再提交退款"` | 同仓库的分支和工作树 |
| 手写全局约定 | `muninn remember --global rust "先跑 cargo fmt --check"` | 同一用户的所有本机项目 |
| 查找记录 | `muninn recall [--global] [--archived] [--limit N] [--json] [关键词...]` | 默认查项目和全局的现行记录，同名项目记录优先。默认 3 条，无匹配时文本静默 |

需要保留业务决策或原因时，可选用 `remember`。手写约定优先，每条最多 160 字符，同名更新自动归档，`muninn archive 退款` 可手动归档。请勿写入凭据。自动经验与手写内容分开存放，见[隐私说明](./SECURITY.md)。

## 按需接入 IDE

`muninn init` 默认只读预览。需要自动提示时，再选对应的 `--claude`、`--codex` 或 `--antigravity`。安装前备份配置，卸载时保留后加的设置。Orca 面板走只读的 [status JSON](./docs/STATUS_SCHEMA.md)。

- 在 Git 项目中提问，命中至少两个字符的主题名时，Hook 最多补一条相关记忆。优先匹配项目，再看全局。相同会话内去重，归档内容不会自动出现。
- `muninn status --short` 可直接查看最多 600 字符的交接摘要。没有便签、外部改动、未恢复失败或待提交 AI 改动时保持静默。
- 原有改前防覆盖、跨文件调用检查、兄弟工作树提醒和撤回能力继续可用。升级自 v3 的用户仍可用过渡别名 `cm`，旧规则读取方式见[接入指南](./docs/ADE_SETUP.md)。

## 日常命令速查

| 命令 | 用途 |
|---|---|
| `muninn init` | **只读扫描**：预览 Monorepo 子项目、语言分布与检测到的 harness（`0` 文件改动） |
| `muninn init [--claude\|--codex\|--antigravity\|--project-rules]` | 按需显式开启指定接入项（已安装自动跳过，首次写入留 `.muninn.bak` 备份） |
| `muninn uninstall [--all\|--claude\|--codex\|--antigravity]` | 移除托管 Hook，保留后续设置。配置未变时从备份原样还原 |
| `muninn doctor` | 检查本地 Git、全局配置目录（`~/.muninn`）、旧 `~/.cm` 兼容提示与生效规则数 |
| `muninn brief [路径...]` | 查看 Monorepo 子包、导出函数、导入绑定调用方与当前置顶便签 |
| `muninn status [--short\|--json] [--path <worktree>]` | 只读查询当前 worktree 状态（黑匣子预览、外部改动、失败命令、拒绝记录、兄弟 worktree） |
| `muninn check [文件...] [--fast]` | 运行双层 TOML 规则 + 导入绑定跨文件调用检查 + 受影响子项目检查 |
| `muninn undo [步数\|cp-id]` / `muninn redo` | 基于单文件 blob 账本 / 影子 Git 快照撤回与无损恢复（不污染 `git log`） |
| `muninn checkpoint [label]` / `muninn timeline` | 手动打影子快照并查看撤回/重做时间轴 |
| `muninn pin ["<一句话>"\|--show\|--clear]` | 在 `<git-dir>/muninn/pin.json` 置顶一条 `<=120` 字符的分支便签（黑匣子最高优先级） |
| `muninn rules <list\|stats>` | 查看 `~/.muninn/rules.toml` 与 `.muninn/rules.toml` 中生效的规则 |
| `muninn lang <list\|detected\|add <name>>` | 查看 7 种内置 AST 语言、仓库检测到的扩展语言，或准备 `~/.muninn/grammars` 插件目录 |

---

## 纯 Rust 架构与延伸文档

全仓 6 个 Crate 均开启 `#![forbid(unsafe_code)]`：
- `muninn-protocol` · `muninn-recorder` · `muninn-polyglot` · `muninn-rules` · `muninn-timeline` · `muninn-cli`

延伸阅读：**[架构设计（ARCHITECTURE.md）](./ARCHITECTURE.md)** · **[接入指南（docs/ADE_SETUP.md）](./docs/ADE_SETUP.md)** · **[Hook 协议事实核查（docs/HOOK_FACTS.md）](./docs/HOOK_FACTS.md)** · **[Status JSON Schema（docs/STATUS_SCHEMA.md）](./docs/STATUS_SCHEMA.md)** · **[安全模型（SECURITY.md）](./SECURITY.md)** · **[贡献指南（CONTRIBUTING.md）](./CONTRIBUTING.md)**

---

## 旧版 v2.x Python 归档与开源协议

旧版 v2.x Python 代码（已从 `main` 净删减 1.5 万+ 行）永久归档于 Git 标签 [`v2.x-python-legacy`](https://github.com/sixlycos/huginn-muninn/tree/v2.x-python-legacy)。

本项目采用 [MIT License](./LICENSE) 开源。
