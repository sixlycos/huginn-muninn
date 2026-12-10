# Playbook · Feature（最小垂直切片）

1. **改前摸底**：先调雾尼 `memory_impact_check` 检查涉及目录的硬规则（`profile: 项目`）与模块避坑卡（`modules/*.md`）。
2. **最小垂直切片**：先打通 1 条端到端主路径（含空态、错误态、边界校验），不顺手重构无关文件。
3. **验证与留痕**：
   - 代码改动：跑 `cm check --typecheck`。
   - 前端改动：改前 `cm ui /route --before`，改后 `cm ui /route --after` 产出 `<512KB` 双视口并排对比页。
   - 收尾检视 `git status` / `git diff`，仅暂存本次改动并本地 commit（未经批准不 push）。
