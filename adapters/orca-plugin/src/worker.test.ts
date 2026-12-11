import test from 'node:test'
import assert from 'node:assert/strict'
import path from 'node:path'
import { fetchWorktreeStatus, formatStatusBarSummary, resolveCmExe } from './worker'

test('resolveCmExe finds binary via env override or ~/.local/bin without touching Python', () => {
  const winHome = 'C:\\Users\\dev'
  const expected = path.join(winHome, '.local', 'bin', 'cm.exe')
  const found = resolveCmExe({
    env: {},
    homeDir: winHome,
    platform: 'win32',
    existsSync: (p) => p === expected
  })
  assert.equal(found, expected)

  const missing = resolveCmExe({
    env: {},
    homeDir: winHome,
    platform: 'win32',
    existsSync: () => false
  })
  assert.equal(missing, null)
})

test('fetchWorktreeStatus degrades cleanly when cm binary is missing', async () => {
  const res = await fetchWorktreeStatus('/workspace/demo', { cmExe: null })
  assert.equal(res.ok, false)
  assert.equal(res.cm_missing, true)
  assert.ok((res.error ?? '').includes('cm'))
  const bar = formatStatusBarSummary(res)
  assert.equal(bar.tone, 'warning')
  assert.ok(bar.text.includes('未安装'))
})

test('fetchWorktreeStatus parses real cm status --json output with external changes', async () => {
  const raw = JSON.stringify({
    schema_version: 1,
    version: '3.1.1',
    updated_at: 1765450050,
    workspace_path: '/workspace/demo',
    is_git_repo: true,
    branch: 'feat/auth',
    worktree_name: 'demo',
    blackbox_preview: '[Muninn Workspace State]\n- Ext `src/app.ts` L1-2: // manual',
    external_changes: [
      {
        path: 'src/app.ts',
        ranges: ['L1-2'],
        snippet: '// manual',
        last_ai_harness: 'claude',
        last_ai_at: 1765450000
      }
    ],
    open_failures: [],
    recent_denials: [{ session_id: 's1', path: 'src/app.ts', at: 1765450010 }],
    cochange_stats: { tracked_pairs: 3, reminded_count: 1 },
    uncommitted_ai_writes: [{ path: 'src/app.ts', harness: 'claude', branch: 'feat/auth', at: 1765450000 }],
    sibling_worktrees: []
  })

  const res = await fetchWorktreeStatus('/workspace/demo', {
    cmExe: '/usr/local/bin/cm',
    runner: async (_exe, args) => {
      assert.deepEqual(args, ['status', '--json', '--path', '/workspace/demo'])
      return { code: 0, stdout: raw, stderr: '' }
    }
  })
  assert.equal(res.ok, true)
  assert.equal(res.branch, 'feat/auth')
  assert.equal(res.external_changes.length, 1)
  assert.equal(res.recent_denials.length, 1)
  const bar = formatStatusBarSummary(res)
  assert.equal(bar.tone, 'warning')
  assert.ok(bar.text.includes('外改 1'))
})
