# Playbook · 交付一项功能

1. 用 `muninn slice <模块或符号>` 查看焦点实现、跨文件边界类型、真实调用点与孪生契约（查看子项目拓扑可用 `muninn brief`；核对规则与契约运行 `muninn contract list` 或 `muninn rules list`）。
2. 先打通一条可验证的用户路径，覆盖空状态、失败和边界。先检查项目已有实现，避免无关重构。
3. 运行 `muninn verify` 执行受影响锥增量验证与类型检查（毫秒级内存预检可用 `muninn verify --fast`）。界面改动在真实视口复核。
4. 检视 `git status` 和 `git diff`，隔离任务变更。遵循用户对本地提交和发布的授权。
