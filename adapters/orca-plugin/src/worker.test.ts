import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import activate, {
  computeWorktreeIdleFingerprint,
  deactivate,
  extractPathFromWorkspaceId,
  fetchWorktreeStatus,
  formatStatusBarSummary,
  resolveCmExe
} from './worker'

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
    version: '0.5.0',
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

test('default export activate registers handlers and uses Orca host/panels APIs', async () => {
  const hostCalls: Array<{ method: string; params: unknown }> = []
  const postedEvents: Array<{ event: string; payload: unknown }> = []
  const panelHandlers = new Map<string, (input: unknown) => Promise<unknown>>()
  const commands = new Map<string, () => Promise<unknown>>()

  const fakeOrca = {
    host: {
      call: async (method: string, params?: unknown) => {
        hostCalls.push({ method, params })
        if (method === 'workspace.readContext') {
          return { workspaceId: 'ws-1', branch: 'main', displayName: 'demo', terminals: [] }
        }
        if (method === 'workspace.list') {
          return {
            workspaces: [
              { id: 'ws-1', kind: 'worktree', name: 'demo', path: process.cwd(), branch: 'main', hostId: 'local' }
            ],
            truncated: false
          }
        }
        return { ok: true }
      },
      has: () => true
    },
    panels: {
      handle: (name: string, fn: (input: unknown) => Promise<unknown>) => {
        panelHandlers.set(name, fn)
        return { dispose() {} }
      },
      post: (event: string, payload: unknown) => {
        postedEvents.push({ event, payload })
      }
    },
    commands: {
      register: (id: string, fn: () => Promise<unknown>) => {
        commands.set(id, fn)
        return { dispose() {} }
      }
    },
    events: {
      on: () => ({ dispose() {} })
    },
    log: () => {}
  } as unknown as Parameters<typeof activate>[0]

  activate(fakeOrca)
  try {
    assert.ok(panelHandlers.has('muninn.getStatus'))
    assert.ok(commands.has('muninn.refresh'))
    const status = (await panelHandlers.get('muninn.getStatus')!({ force: true })) as {
      seq?: number
      workspace_path: string
    }
    assert.ok(typeof status.seq === 'number' && status.seq >= 1)
    assert.ok(typeof status.workspace_path === 'string' && status.workspace_path.length > 0)
    assert.ok(hostCalls.some((c) => c.method === 'workspace.readContext'))
    assert.ok(hostCalls.some((c) => c.method === 'workspace.list'))
    assert.ok(hostCalls.some((c) => c.method === 'statusBar.update'))
    assert.ok(postedEvents.some((e) => e.event === 'muninn.updated'))
  } finally {
    deactivate()
  }
})

test('extractPathFromWorkspaceId parses repoId::path fallback safely', () => {
  assert.equal(
    extractPathFromWorkspaceId('74d49b41::E:/workspace/example-repo', (p) => p === 'E:/workspace/example-repo'),
    'E:/workspace/example-repo'
  )
  assert.equal(extractPathFromWorkspaceId('plain-id', () => true), '')
})

test('computeWorktreeIdleFingerprint detects HEAD, index, muninn state and linked gitdir changes', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'muninn-orca-wt-'))
  try {
    const commonGit = path.join(tmp, 'repo-git')
    const wtGit = path.join(commonGit, 'worktrees', 'wt1')
    const ws = path.join(tmp, 'wt1')
    fs.mkdirSync(wtGit, { recursive: true })
    fs.mkdirSync(path.join(commonGit, 'refs', 'heads'), { recursive: true })
    fs.mkdirSync(ws, { recursive: true })

    fs.writeFileSync(path.join(ws, '.git'), `gitdir: ${wtGit}\n`)
    fs.writeFileSync(path.join(wtGit, 'commondir'), '../..\n')
    fs.writeFileSync(path.join(wtGit, 'HEAD'), 'ref: refs/heads/main\n')
    fs.writeFileSync(path.join(commonGit, 'refs', 'heads', 'main'), '0123456789abcdef0123456789abcdef01234567\n')
    fs.writeFileSync(path.join(wtGit, 'index'), 'idx-v1')
    fs.writeFileSync(path.join(ws, 'app.ts'), 'export const x = 1;\n')

    const fp1 = computeWorktreeIdleFingerprint(ws, ['app.ts'])
    assert.ok(fp1 && fp1.length > 0)
    assert.equal(computeWorktreeIdleFingerprint(ws, ['app.ts']), fp1)

    // Updating index or tracked AI write changes the fingerprint immediately
    fs.writeFileSync(path.join(wtGit, 'index'), 'idx-v2-longer')
    const fp2 = computeWorktreeIdleFingerprint(ws, ['app.ts'])
    assert.notEqual(fp2, fp1)

    fs.writeFileSync(path.join(ws, 'app.ts'), 'export const x = 99999;\n')
    const fp3 = computeWorktreeIdleFingerprint(ws, ['app.ts'])
    assert.notEqual(fp3, fp2)
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true })
  }
})
