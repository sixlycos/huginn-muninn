# README 与本地回放

## 先让人看懂一条命令

[英文首页](../README.md)和[中文首页](../README.zh-CN.md)都要让读者看见实际输入和返回值。一组全通过的测试只需展示退出码和通过数。测试失败时，读者需要知道哪个用例、哪一行出了问题。版本切换、权限和各编辑器的详细设置放在[安装指南](./ADE_SETUP.md)。

记忆的例子可以用两个真实的 Cargo 项目验证。在项目 A 两次独立处理 `E0308`，给出错的表达式加上 `.to_owned()` 后分别复查通过。项目 B 再遇相同类型组合时，输出里会多一行历史提示。把期望类型换成 `i32`，提示消失。用 `cargo test --locked -p muninn-cli --test learning real_rust_recovery` 运行这个[回归用例](../crates/muninn-cli/tests/learning.rs)。

评估精简效果时，先写下这段输出应该能回答什么问题，再数 token。[诊断曲线](../assets/diagnostics.svg)按每条命令的字节上限比较定位成功的样本数。[Git 预览曲线](../assets/git-preview.svg)列出完整可见行和输出 token，两者都无法单独说明目标定义是否还在。更新图表前先核对[评分规则与原始记录](./BENCHMARKS.md#version-050)。

[桌面图](../assets/replay.svg)展示项目内的示例编辑和第二个项目的 CLI 输出。铂白与铜金对应执行和记忆。图中的轻微脉冲尊重系统的减少动态效果设置，关掉动画也能读完整个例子。[小屏图](../assets/replay-compact.svg)在窄屏上保留类型对、两次通过和最后的提示。两张 SVG 都不请求外部资源。离线回放沿用[双鸦插画](../assets/hero.webp)。

## 入口各自承担什么

- 想试用的人先从源码运行 `cargo run -q --locked -- demo`，或在 Windows 便携包里打开 `OPEN-ME.html`。示例在临时项目中回放 Hook 事件。
- Agent 运行 `muninn guide` 就能获得[按需技能](../skills/muninn/SKILL.md)。开发本仓库时先读 [AGENTS.md](../AGENTS.md)。
- IDE 作者可直接查看[命令与退出码](./CLI.md)、[记忆生命周期](../playbooks/code-mode.md)和[状态协议](./STATUS_SCHEMA.md)。检查的耗时、回传 token 和触发条件分开记录，详见[基准与复现](./BENCHMARKS.md)。

## 参考与维护

这次参考了 [RTK](https://github.com/rtk-ai/rtk) 如何展示常用命令，[agent-browser](https://github.com/vercel-labs/agent-browser) 如何把第一次操作和返回值放在一起，以及 [Claude-Mem](https://github.com/thedotmack/claude-mem) 如何从重复劳动讲起。[Context Mode](https://github.com/mksglu/context-mode) 把试用和基准测试分开，方便读者自己核实效果。这里的命令、插图和数据都来自双鸦。

改动后运行 `cargo test --locked --test entry_points --test demo`，检查链接、公开命令、技能内容与示例数据。另在窄屏和桌面宽度检查图中文字、首条命令及中英文换行。`assets/benchmarks-*.svg` 记录早期版本数据，保留原路径供历史引用。旧 Python 方案保存在 `v2.x-python-legacy`。
