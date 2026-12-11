import test from 'node:test'
import assert from 'node:assert/strict'
import path from 'node:path'
import { fetchWorktreeStatus, formatStatusBarSummary, resolveCmExe } from './worker'

test('resolveCmExe prefers muninn binary over legacy cm without touching Python', () => {
  const winHome = 'C:\\Users\\dev'
  const muninnExe = path.join(winHome, '.local', 'bin', 'muninn.exe')
  const cmExe = path.join(winHome, '.local', 'bin', 'cm.exe')
  const foundPreferred = resolveCmExe({
    env: {},
    homeDir: winHome,
    platform: 'win32',
    existsSync: (p) => p === muninnExe || p === cmExe
  })
  assert.equal(foundPreferred, muninnExe)

  const foundFallback = resolveCmExe({
    env: {},
    homeDir: winHome,
    platform: 'win32',
    existsSync: (p) => p === cmExe
  })
  assert.equal(foundFallback, cmExe)

  const missing = resolveCmExe({
    env: {},
    homeDir: winHome,
    platform: 'win32',
    existsSync: () => false
  })
  assert.equal(missing, null)
})

test('fetchWorktreeStatus degrades cleanly when muninn binary is missing', async () => {
  const res = await fetchWorktreeStatus('/workspace/demo', { cmExe: null })
  assert.equal(res.ok, false)
  assert.equal(res.cm_missing, true)
  assert.ok((res.error ?? '').includes('muninn'))
  const bar = formatStatusBarSummary(res)
  assert.equal(bar.tone, 'warning')
  assert.ok(bar.text.includes('未安装'))
})

test('fetchWorktreeStatus parses real muninn status --json output with external changes', async () => {
  const raw = JSON.stringify({
    schema_version: 1,
    version: '4.0.0',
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
    cmExe: '/usr/local/bin/muninn',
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
