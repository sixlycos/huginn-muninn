import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from './panel'
import type { WorktreeStatusPayload } from './protocol'

const CLEAN_STATUS: WorktreeStatusPayload = {
  ok: true,
  seq: 1,
  schema_version: 1,
  version: '4.0.0',
  updated_at: 1765450000,
  workspace_path: '/workspace/demo-repo',
  is_git_repo: true,
  branch: 'main',
  worktree_name: 'demo-repo',
  blackbox_preview: null,
  external_changes: [],
  open_failures: [],
  recent_denials: [],
  cochange_stats: { tracked_pairs: 2, reminded_count: 0 },
  uncommitted_ai_writes: [],
  sibling_worktrees: []
}

test('renders empty clean state when worktree has no signals', async () => {
  const host = mockHost({
    requests: {
      'muninn.getStatus': CLEAN_STATUS
    }
  })

  const view = await mount(panel, { host })
  assert.equal(view.errors.length, 0)
  assert.ok(view.find({ text: /当前 worktree 干净/ }))
  assert.ok(view.find({ text: /main/ }))
  await view.unmount()
})

test('renders external changes, open failures, recent denials, and sibling worktree warnings', async () => {
  const richStatus: WorktreeStatusPayload = {
    ...CLEAN_STATUS,
    branch: 'feat/guard',
    blackbox_preview: '[Muninn Workspace State]\n- Ext `src/auth.ts` L40-52: // keep rule',
    external_changes: [
      {
        path: 'src/auth.ts',
        ranges: ['L40-52'],
        snippet: '// keep rule',
        last_ai_harness: 'claude',
        last_ai_at: 1765450010
      }
    ],
    open_failures: [
      {
        command: 'cargo test',
        exit_code: 101,
        occurrences: 2,
        stderr_tail: ['error[E0425]: cannot find value'],
        harness: 'claude',
        at: 1765450020
      }
    ],
    recent_denials: [
      {
        session_id: 'sess-codex-1',
        path: 'src/auth.ts',
        at: 1765450030
      }
    ],
    cochange_stats: { tracked_pairs: 5, reminded_count: 2 },
    uncommitted_ai_writes: [
      { path: 'src/auth.ts', harness: 'claude', branch: 'feat/guard', at: 1765450010 }
    ],
    sibling_worktrees: [
      {
        worktree_name: 'wt-parallel',
        branch: 'feat/other',
        path: 'src/auth.ts',
        harness: 'codex',
        at: 1765450040
      }
    ]
  }

  const host = mockHost({
    requests: {
      'muninn.getStatus': richStatus
    }
  })

  const view = await mount(panel, { host })
  assert.equal(view.errors.length, 0)
  assert.ok(view.find({ text: /外部改动 \(1\)/ }))
  assert.ok(view.find({ text: /src\/auth\.ts \(L40-52\)/ }))
  assert.ok(view.find({ text: /未清除失败命令 \(1\)/ }))
  assert.ok(view.find({ text: /cargo test/ }))
  assert.ok(view.find({ text: /兄弟 worktree 并行编辑 \(1\)/ }))
  assert.ok(view.find({ text: /wt-parallel/ }))
  assert.ok(view.find({ text: /最近改前拦截 \(1\)/ }))
  await view.unmount()
})

test('renders graceful degradation callout when muninn binary is missing', async () => {
  const missingStatus: WorktreeStatusPayload = {
    ...CLEAN_STATUS,
    ok: false,
    cm_missing: true,
    error: '未找到本机 `muninn`（或兼容别名 `cm`）可执行文件。'
  }

  const host = mockHost({
    requests: {
      'muninn.getStatus': missingStatus
    }
  })

  const view = await mount(panel, { host })
  assert.equal(view.errors.length, 0)
  assert.ok(view.find({ text: /未检测到 muninn CLI/ }))
  assert.ok(view.find({ text: /重新检测/ }))
  await view.unmount()
})
