# Huginn & Muninn

**换了仓库，AI 也记得上次的改法。**

福金并行跑检查，从长日志里挑出关键几行。雾尼记住哪些修复通过了验证。两者共用一个本地 Rust 可执行文件。

[English](./README.md) · [Agent 技能](./skills/muninn/SKILL.md) · [250 项测试 → 11&nbsp;tokens](./docs/BENCHMARKS.md)

<p>
  <picture>
    <source media="(max-width: 600px)" srcset="./assets/replay-compact.svg" />
    <img src="./assets/replay.svg" alt="项目 A 两次验证同一种修改后，项目 B 的 E0308 收到一行历史提示 x.to_owned()" />
  </picture>
</p>

项目 A 的同一改法通过了两次独立验证。项目 B 遇到 `&str → String` 时会收到一行提示。目标类型换成 `i32`，即使同样报 `E0308`，雾尼也会保持安静。

## 先试一次

```sh
cargo run -q --locked -- demo
```

装好 Rust 后，在仓库根目录运行。你会看到两条本机命令并行完成。接着，雾尼用模拟的 IDE 事件演示两个临时项目如何共享经验。想逐步回放，在命令末尾加 `--html target/replay.html`，打开新文件。

**Windows 便携包** · 解压后双击 `OPEN-ME.html`，无需启动服务、注册账号或填写 API Key。可在[发行页](https://github.com/sixlycos/huginn-muninn/releases)查找包含这些功能的版本，也可以[从源码构建](./docs/ADE_SETUP.md)。

## 交给你的 Agent

要在其他项目里用，先从当前源码目录安装，确认终端调用的是新版。

```sh
cargo install --locked --path crates/muninn-cli --bin muninn
```

然后把这句话发给能执行本地命令的 AI 编程助手。

> 运行 `muninn guide`，按需检查这次改动。告诉我哪些失败了、哪些还没验证。不要修改 IDE 设置。

二进制内置了[同一份技能](./skills/muninn/SKILL.md)，按 `o200k_base` 计算只有 155 个 token。无需常驻进程、MCP 服务或模型调用。想让 IDE 的日常操作也能留下经验，先用 `muninn init` 只读预览，再按需接入 [Claude Code、Codex 或 Antigravity](./docs/ADE_SETUP.md)。

## 一次调用，三项检查

```sh
muninn run --flow --focus -- cargo fmt --check ::: git diff --check :then: cargo test
```

`:::` 让格式检查和差异检查同时运行。两项都通过后，`:then:` 才会启动测试。如果检查失败，或出现零测试等无法确认结果的信号，流程会跳过后续步骤。加 `--json` 可查看退出码、耗时和跳过的序号。

做检查用 `--focus`，摘要会省略细节。读取数据时省略这个选项，保留首尾预览。

```sh
muninn run --limit 256 -- git status -sb ::: git diff --stat
```

| Windows x64 本机实测 | 直接运行 | 使用雾尼 |
| --- | ---: | ---: |
| 4 条独立 Git 查询，中位耗时 | 127.2 ms | **70.5 ms** |
| 250 个 Rust 测试全部通过，输出 token 数 | 2,139 | **11** |
| 同一组测试，中位耗时 | 105.0 ms | **115.9 ms** |

测试命令多用约 11 ms。11 个 token 含退出状态和 `250 passed`。[复测方法](./docs/BENCHMARKS.md) · [原始记录](./docs/benchmarks/windows-x86_64.json)

## 哪些经验能留下来

在 Git 仓库根目录，`muninn run` 和已启用的 Hook 会从日常开发中学习。无需执行 `remember`。雾尼不会监听其他终端、擅自重跑命令或替你修改代码。

| 开发中发生的事 | 雾尼留下什么 |
| --- | --- |
| 两个独立会话或两次运行确认同一条[标准命令](./crates/muninn-cli/src/memory/recipe.rs) | 合并成一条。新命令也经过确认后，自动替换并归档旧版 |
| Rust 或 TypeScript 检查失败，报错文件改动后，原检查通过 | 先留在项目里。同一改法反复验证后，兼容项目可按错误码和类型对复用 |
| 改了文件，还没复查就换了 Agent | 在同一工作树、分支和提交上，`run` 的待复查信息最多保留一小时 |
| 源文件经常与某个测试一起提交 | 记住本项目的关联测试。后续编辑发现关联减弱时自动归档 |

自动提示最多 120 个字符，无关提问不附加记忆。Codex 原生 Shell 事件缺少退出码时只标为本项目的 `observed`。需要确定的执行结果时，用 `muninn run`。

```sh
muninn status --short
muninn recall --auto E0308
muninn recall --auto --archived
muninn recall --html project.html
```

**记忆留在本机。** 兼容项目之间可复用已确认的标准命令、错误码、常见类型对和抽象改法。源码和项目路径不进入共享记忆。设置 `MUNINN_LEARN=project` 可限制在本仓库，`MUNINN_LEARN=off` 可关闭自动学习和召回。导出报告需要新文件名，分享前请检查其中的相对路径。[隐私与存储](./SECURITY.md)

[中文调用协议](./playbooks/code-mode.md) · [命令速查](./docs/CLI.md) · [接入 Agent](./AGENTS.md) · [架构](./ARCHITECTURE.md) · [状态 JSON](./docs/STATUS_SCHEMA.md) · [贡献指南](./CONTRIBUTING.md) · [MIT](./LICENSE)
