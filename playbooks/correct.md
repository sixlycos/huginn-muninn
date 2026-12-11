# Playbook · Correct（二次纠偏与护栏升级）

按倒金字塔信条：**架构/类型 > Lint/Hook/门禁 > 自动化回归测试 > 精简规则/记忆卡**。

1. **先查雾尼**：调 `memory_search` 确认该问题是否已有历史教训卡；若已存在，调 `memory_update_lesson(action="recurred")` 追加 `- 又出现 · YYYY-MM-DD：...`。
2. **升级为确定性防线**：优先把教训固化到类型约束、静态脚本、`muninn_guard.py` 红线、或单测回归中，并跑一次“先挂后过”实证。
3. **闭环销账**：固化并验证通过后，调 `memory_update_lesson(action="mark_upgraded")`（若是新坑则调 `memory_record_card(group="教训")` 建卡）；技能/护栏改动与业务代码分属不同提交。
