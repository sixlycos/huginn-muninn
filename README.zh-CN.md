<div align="center">

<img src="./assets/logo.png" alt="Huginn & Muninn" width="88" height="88" />

# Huginn & Muninn

**一个 Rust 可执行文件，让 AI 一次跑完多条命令，换会话也记得项目为什么这样做。**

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
Temporary example    How do I test this change?
  Repo A    Memory [project #2] test: cargo test --workspace
  Repo B    Memory [global #1] test: cargo test
  archived  [project #1] test: cargo test --lib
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

用一个稳定的主题名记录一条已确认的结论。下次决策改变时沿用主题名，旧版自动归档。重复保存相同内容不会制造新版本。

```bash
muninn remember 测试 "本地先跑 cargo test --lib"
muninn remember 测试 "提交前跑 cargo test --workspace，覆盖 CLI 集成测试"
muninn recall 测试
muninn recall --archived 测试
muninn archive 测试
```

| 什么时候用 | 命令 | 可见范围 |
|---|---|---|
| 临时交接 | `muninn pin "下一步检查重试"` | 当前工作树的当前分支，最多 120 字符 |
| 项目决策 | `muninn remember 退款 "先查幂等键，再提交退款"` | 同仓库的分支和工作树 |
| 跨项目经验 | `muninn remember --global rust "先跑 cargo fmt --check"` | 同一用户的本机项目，需显式写入 |
| 查找记录 | `muninn recall [--global] [--archived] [--limit N] [--json] [关键词...]` | 默认查项目和全局的现行记录，同名项目记录优先。默认 3 条，无匹配时文本静默 |

每条记忆最多 160 个字符。长期记忆只保存显式提交的内容，不自动收集聊天、代码或命令日志。归档保留原文，不等于删除。请勿写入凭据。存储路径见[隐私说明](./SECURITY.md)。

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
