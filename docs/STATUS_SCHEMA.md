# `muninn status --json` 输出 Schema（v1）

命令：

```bash
muninn status --json [--path <worktree>]
```

- 状态查询只读当前工作树、同仓工作树及其账本。自动学习启用时还会读 `<common-git-dir>/muninn/memory/learned-v2.json` 和相关源文件。查询不改账本、送达标记或 Git 对象。
- **零编造原则**：全部字段均来自当前 worktree 的真实账本与实时比对；不再输出任何无来源的估算指标（如 `saved_prompt_tokens`、`daemon_online`、`retired_prompt_cards`、`total_spinal_hits`）。

---

## 顶层字段

| 字段 | 类型 | 说明 |
|---|---|---|
| `schema_version` | `number` | 固定为 `1`（后续不兼容变更递增） |
| `version` | `string` | 当前 `muninn` 二进制版本号 |
| `updated_at` | `number` | 生成时间戳（Unix 秒） |
| `workspace_path` | `string` | 规范化后的目标工作区根目录（`/` 分隔） |
| `is_git_repo` | `boolean` | 目标路径是否位于 Git 仓库 / worktree 内 |
| `branch` | `string \| null` | 当前分支名（detached HEAD 为 `"HEAD"`，非 Git 目录为 `null`） |
| `worktree_name` | `string \| null` | 当前 worktree 目录名 |
| `blackbox_preview` | `string \| null` | 最多 600 字符的交接摘要。可能含一条 `muninn run` 的待复查诊断，无信息时为 `null` |
| `external_changes` | `ExternalChangeStatus[]` | 自上次 AI 写入后被外部改动的未提交文件与行区间 |
| `open_failures` | `OpenFailureStatus[]` | 尚未清除（24h 内、未 exit 0 且报错涉及文件未变）的命令失败记录 |
| `recent_denials` | `RecentDenialStatus[]` | 最近触发的"改前拒绝一次"防覆盖记录（最多 10 条，按时间倒序） |
| `cochange_stats` | `CochangeStatsStatus` | 共同修改缓存统计（`tracked_pairs` 与 `reminded_count`） |
| `uncommitted_ai_writes` | `UncommittedWriteStatus[]` | 当前 worktree 中最近由 AI 写入且尚未提交的文件 |
| `sibling_worktrees` | `SiblingWorktreeEdit[]` | 同仓库其他兄弟 worktree 中 24h 内未提交的 AI 写入（并行冲突风险） |

### 待复查诊断

`muninn status --short` 和 `blackbox_preview` 可以显示过去一小时内、同一工作树、分支和 HEAD 上最近一次仍待处理的直接检查。例子中的 `[changed, unverified] E0308 src/lib.rs:2:5` 表示文件已经变化，还没有同一检查通过的证据。内容未变时标为 `[last failure]`。它不增加 `open_failures` 的数量。后者来自独立的 IDE 失败账本。

## 嵌套结构

### `ExternalChangeStatus`
```json
{
  "path": "src/app.ts",
  "ranges": ["L1-2"],
  "snippet": "// external rule",
  "last_ai_harness": "claude",
  "last_ai_at": 1765450000
}
```

### `OpenFailureStatus`

0.5.0 起，兼容字段 `command` 仅含固定类别标签，`stderr_tail` 始终为空。新增 `kind` 可取 `cargo_check`、`cargo_build`、`cargo_test`、`javascript_build`、`javascript_test` 或 `shell`。`diagnostic_code` 是错误码或 `null`。`location` 是含 `path`、`line`、`column` 的对象，无法可靠确认时为 `null`。仅凭退出码无法判断未知命令是否发生同一错误，缺少可靠位置时只记最近一次。

```json
{
  "kind": "javascript_test",
  "diagnostic_code": null,
  "location": null,
  "command": "JavaScript tests",
  "exit_code": 1,
  "occurrences": 2,
  "stderr_tail": [],
  "harness": "claude",
  "at": 1765450010
}
```

### `RecentDenialStatus`
```json
{
  "session_id": "sess-b",
  "path": "src/app.ts",
  "at": 1765450020
}
```

### `CochangeStatsStatus`
```json
{
  "tracked_pairs": 4,
  "reminded_count": 1
}
```

### `UncommittedWriteStatus`
```json
{
  "path": "src/app.ts",
  "harness": "claude",
  "branch": "main",
  "at": 1765450000
}
```

### `SiblingWorktreeEdit`
```json
{
  "worktree_name": "wt-feat-b",
  "branch": "feat/b",
  "path": "src/shared.ts",
  "harness": "codex",
  "at": 1765450030
}
```

---

## 完整示例

```json
{
  "schema_version": 1,
  "version": "0.5.0",
  "updated_at": 1765450050,
  "workspace_path": "/workspace/demo-repo",
  "is_git_repo": true,
  "branch": "main",
  "worktree_name": "demo-repo",
  "blackbox_preview": "[Muninn Workspace State]\n- Ext `src/app.ts` L1-2: // external rule\n- Fail(2x) JavaScript tests (exit 1)",
  "external_changes": [
    {
      "path": "src/app.ts",
      "ranges": ["L1-2"],
      "snippet": "// external rule",
      "last_ai_harness": "claude",
      "last_ai_at": 1765450000
    }
  ],
  "open_failures": [
    {
      "kind": "javascript_test",
      "diagnostic_code": null,
      "location": null,
      "command": "JavaScript tests",
      "exit_code": 1,
      "occurrences": 2,
      "stderr_tail": [],
      "harness": "claude",
      "at": 1765450010
    }
  ],
  "recent_denials": [
    {
      "session_id": "sess-b",
      "path": "src/app.ts",
      "at": 1765450020
    }
  ],
  "cochange_stats": {
    "tracked_pairs": 4,
    "reminded_count": 1
  },
  "uncommitted_ai_writes": [
    {
      "path": "src/app.ts",
      "harness": "claude",
      "branch": "main",
      "at": 1765450000
    }
  ],
  "sibling_worktrees": []
}
```
