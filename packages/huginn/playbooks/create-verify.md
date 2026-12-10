# Playbook · Create Verify（零测试仓建最小冒烟闭环）

1. **先跑探测**：运行 `cm doctor` 确认 `detect_repo` 识仓结果（若识别不准，在仓库根目录加极简 `.cm.json` 覆写 `framework` / `dev_cmd` / `ready_path` / `test_cmd`）。
2. **最小冒烟优先**：不重造测试框架，优先补 1 个 `<5s` 覆盖核心用户路径的冒烟单测或静态类型检查入口，使 `cm check` 稳定签发有效 HMAC 回执。
3. **前端站点**：确保开发服可由 `cm server / --ui / --after` 一键拉起、探活、双视口截图并退出清理进程树。
