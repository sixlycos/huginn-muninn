# README 与本地回放

## 让读者看清精简输出保留了什么

[英文首页](../README.md)和[中文首页](../README.zh-CN.md)先并排交代两种结果。250 项测试通过时，首图保留退出码和通过数。断言失败时，正文给出实际返回的测试名、位置和允许展示的左右值，并说明省略条件。[诊断曲线](../assets/diagnostics.svg)比较相同字节预算下可见的定位字段，[Git 预览曲线](../assets/git-preview.svg)同时展示字节上限、完整可见行与输出 Token。更新图表前先核对[评分规则与原始记录](./BENCHMARKS.md#diagnostic-coverage)。

第二个案例展示跨仓库复用。项目 A 两次独立处理 `E0308`，同一处表达式加入 `.to_owned()` 后复查通过。项目 B 再遇匹配的类型对时，只看到一行历史。把期望类型换成 `i32`，提示消失。

[桌面图](../assets/replay.svg)展示项目内的示例编辑和第二个项目的 CLI 输出。铂白与铜金对应执行和记忆。图中的轻微脉冲尊重系统的减少动态效果设置，关掉动画也能读完整个例子。[小屏图](../assets/replay-compact.svg)在窄屏上保留类型对、两次通过和最后的提示。两张 SVG 都不请求外部资源。离线回放沿用[双鸦插画](../assets/hero.webp)。

## 入口各自承担什么

- 想试用的人先从源码运行 `cargo run -q --locked -- demo`，或在 Windows 便携包里打开 `OPEN-ME.html`。示例在临时项目中回放 Hook 事件。
- Agent 运行 `muninn guide` 就能获得[按需技能](../skills/muninn/SKILL.md)。开发本仓库时先读 [AGENTS.md](../AGENTS.md)。
- IDE 作者可直接查看[命令与退出码](./CLI.md)、[记忆生命周期](../playbooks/code-mode.md)和[状态协议](./STATUS_SCHEMA.md)。检查的耗时、回传 token 和触发条件分开记录，详见[基准与复现](./BENCHMARKS.md)。

## 参考与维护

参考了 [RTK](https://github.com/rtk-ai/rtk) 的命令效果演示、[agent-browser](https://github.com/vercel-labs/agent-browser) 的短命令流程与按需技能，以及 [Context Mode](https://github.com/mksglu/context-mode) 对本地运行和使用边界的说明。示意图、命令和数据都来自本仓库。

改动后运行 `cargo test --locked --test entry_points --test demo`，检查链接、公开命令、技能内容与示例数据。另在窄屏和桌面宽度检查图中文字、首条命令及中英文换行。`assets/benchmarks-*.svg` 记录早期版本数据，保留原路径供历史引用。旧 Python 方案保存在 `v2.x-python-legacy`。
