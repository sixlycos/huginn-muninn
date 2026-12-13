// Muninn Read-Only Orca Plugin Worker — thin shell over `muninn status --json [--path <worktree>]`
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { execFile } from 'node:child_process'
import type { OrcaWorkerApi } from 'orca/worker'
import type { WorktreeStatusPayload } from './protocol'

export type ExecRunner = (
  exe: string,
  args: string[],
  timeoutMs: number
) => Promise<{ code: number; stdout: string; stderr: string; enoent?: boolean }>

export function resolveCmExe(opts?: {
  env?: NodeJS.ProcessEnv
  homeDir?: string
  platform?: NodeJS.Platform
  existsSync?: (p: string) => boolean
}): string | null {
  const env = opts?.env ?? process.env
  const homeDir = opts?.homeDir ?? os.homedir()
  const platform = opts?.platform ?? process.platform
  const exists = opts?.existsSync ?? fs.existsSync

  for (const key of ['MUNINN_EXE', 'CM_EXE']) {
    const val = env[key]?.trim()
    if (val && exists(val)) return val
  }

  const names = platform === 'win32' ? ['muninn.exe', 'cm.exe'] : ['muninn', 'cm']
  for (const binName of names) {
    const localBin = path.join(homeDir, '.local', 'bin', binName)
    if (exists(localBin)) return localBin
  }

  const pathDirs = (env.PATH ?? env.Path ?? '')
    .split(path.delimiter)
    .map((d) => d.trim())
    .filter(Boolean)
  for (const dir of pathDirs) {
    for (const binName of names) {
      const cand = path.join(dir, binName)
      if (exists(cand)) return cand
    }
  }

  return null
}

function defaultExecRunner(
  exe: string,
  args: string[],
  timeoutMs: number
): Promise<{ code: number; stdout: string; stderr: string; enoent?: boolean }> {
  return new Promise((resolve) => {
    execFile(
      exe,
      args,
      { timeout: timeoutMs, windowsHide: true, maxBuffer: 2 * 1024 * 1024 },
      (err, stdout, stderr) => {
        if (!err) {
          resolve({ code: 0, stdout: String(stdout ?? ''), stderr: String(stderr ?? '') })
          return
        }
        const errObj = err as NodeJS.ErrnoException & { code?: string | number }
        if (errObj.code === 'ENOENT') {
          resolve({
            code: 127,
            stdout: String(stdout ?? ''),
            stderr: String(stderr ?? err.message),
            enoent: true
          })
          return
        }
        const exitCode = typeof errObj.code === 'number' ? errObj.code : 1
        resolve({
          code: exitCode,
          stdout: String(stdout ?? ''),
          stderr: String(stderr ?? err.message)
        })
      }
    )
  })
}

export function emptyStatusPayload(
  workspacePath: string,
  extra: Partial<WorktreeStatusPayload> = {}
): WorktreeStatusPayload {
  return {
    ok: false,
    schema_version: 1,
    version: '',
    updated_at: Math.floor(Date.now() / 1000),
    workspace_path: workspacePath,
    is_git_repo: false,
    branch: null,
    worktree_name: null,
    blackbox_preview: null,
    external_changes: [],
    open_failures: [],
    recent_denials: [],
    cochange_stats: { tracked_pairs: 0, reminded_count: 0 },
    uncommitted_ai_writes: [],
    sibling_worktrees: [],
    ...extra
  }
}

export async function fetchWorktreeStatus(
  workspacePath: string,
  opts?: {
    cmExe?: string | null
    runner?: ExecRunner
    timeoutMs?: number
  }
): Promise<WorktreeStatusPayload> {
  const cmExe = opts?.cmExe !== undefined ? opts.cmExe : resolveCmExe()
  if (!cmExe) {
    return emptyStatusPayload(workspacePath, {
      ok: false,
      cm_missing: true,
      error: '未找到本机 `muninn`（或兼容别名 `cm`）可执行文件。请先安装并加入 PATH 或 ~/.local/bin。'
    })
  }

  const args = ['status', '--json']
  if (workspacePath.trim()) {
    args.push('--path', workspacePath.trim())
  }

  const runner = opts?.runner ?? defaultExecRunner
  const res = await runner(cmExe, args, opts?.timeoutMs ?? 8_000)

  if (res.enoent) {
    return emptyStatusPayload(workspacePath, {
      ok: false,
      cm_missing: true,
      error: `可执行文件不存在或无法启动：${cmExe}`
    })
  }

  if (res.code !== 0) {
    return emptyStatusPayload(workspacePath, {
      ok: false,
      error: res.stderr.trim() || `muninn status 返回退出码 ${res.code}`
    })
  }

  try {
    const parsed = JSON.parse(res.stdout) as Partial<WorktreeStatusPayload>
    return {
      ...emptyStatusPayload(workspacePath),
      ...parsed,
      ok: true
    }
  } catch (err) {
    return emptyStatusPayload(workspacePath, {
      ok: false,
      error: `解析 muninn status --json 输出失败：${String(err)}`
    })
  }
}

export function formatStatusBarSummary(status: WorktreeStatusPayload): {
  text: string
  tone: 'neutral' | 'warning' | 'danger' | 'success'
} {
  if (status.cm_missing) {
    return { text: 'Muninn · 未安装', tone: 'warning' }
  }
  if (!status.ok) {
    return { text: 'Muninn · 异常', tone: 'danger' }
  }
  if (!status.is_git_repo) {
    return { text: 'Muninn', tone: 'neutral' }
  }
  const parts: string[] = []
  if (status.external_changes.length > 0) parts.push(`外改 ${status.external_changes.length}`)
  if (status.open_failures.length > 0) parts.push(`失败 ${status.open_failures.length}`)
  if (status.sibling_worktrees.length > 0) parts.push(`并行 ${status.sibling_worktrees.length}`)

  if (parts.length === 0) {
    return { text: 'Muninn · 干净', tone: 'success' }
  }
  const tone = status.open_failures.length > 0 ? 'danger' : 'warning'
  return { text: `Muninn · ${parts.join(' · ')}`, tone }
}

const cleanupCallbacks = new Set<() => void>()

export function deactivate(): void {
  for (const fn of cleanupCallbacks) {
    try {
      fn()
    } catch {
      // ignore cleanup error
    }
  }
  cleanupCallbacks.clear()
}

export function extractPathFromWorkspaceId(
  workspaceId: string | undefined,
  existsSync: (p: string) => boolean = fs.existsSync
): string {
  if (!workspaceId) return ''
  const parts = workspaceId.split('::')
  for (let i = 1; i < parts.length; i++) {
    const cand = parts[i].trim()
    if (cand && existsSync(cand)) return cand
  }
  return ''
}

export default function activate(orca: OrcaWorkerApi): void {
  deactivate()
  let seq = 0
  let disposed = false
  let cached: WorktreeStatusPayload | null = null
  let currentWorkspacePath = ''
  let wsDebounce: ReturnType<typeof setTimeout> | null = null
  let pollTimer: ReturnType<typeof setInterval> | null = null

  async function resolveCurrentWorkspacePath(workspaceId?: string): Promise<string> {
    try {
      let targetId = workspaceId
      let ctxBranch: string | undefined
      let ctxDisplayName: string | undefined
      if (!targetId) {
        const ctx = await orca.host.call('workspace.readContext')
        targetId = ctx?.workspaceId
        ctxBranch = ctx?.branch
        ctxDisplayName = ctx?.displayName
      }
      if (!targetId) {
        return currentWorkspacePath
      }
      try {
        const listed = await orca.host.call('workspace.list')
        const hit =
          listed.workspaces.find((w) => w.id === targetId) ??
          listed.workspaces.find(
            (w) =>
              w.path &&
              ((ctxBranch && w.branch === ctxBranch && w.name === ctxDisplayName) ||
                targetId!.includes(`::${w.path}`))
          )
        if (hit?.path) {
          currentWorkspacePath = hit.path
          return currentWorkspacePath
        }
        orca.log?.(
          `resolveCurrentWorkspacePath: workspaceId=${targetId} not found in ${listed.workspaces.length} workspaces`
        )
      } catch (listErr) {
        orca.log?.(`resolveCurrentWorkspacePath: workspace.list failed: ${String(listErr)}`)
      }
      const fromId = extractPathFromWorkspaceId(targetId)
      if (fromId) {
        currentWorkspacePath = fromId
        return currentWorkspacePath
      }
    } catch (err) {
      orca.log?.(`resolveCurrentWorkspacePath: workspace.readContext failed: ${String(err)}`)
    }
    return currentWorkspacePath
  }

  async function refresh(force = false, workspaceId?: string): Promise<WorktreeStatusPayload> {
    if (!force && !workspaceId && cached) {
      return cached
    }
    const mySeq = ++seq
    const wsPath = await resolveCurrentWorkspacePath(workspaceId)
    const payload = await fetchWorktreeStatus(wsPath)
    if (disposed) {
      return cached ?? payload
    }
    payload.seq = mySeq
    if (mySeq >= seq) {
      cached = payload
    }

    const bar = formatStatusBarSummary(payload)
    try {
      await orca.host.call('statusBar.update', {
        id: 'muninn-status',
        text: bar.text,
        tone: bar.tone,
        visible: true
      })
    } catch {
      // ignore if statusBar update unavailable in headless host
    }
    try {
      orca.panels.post('muninn.updated', payload)
    } catch {
      // ignore if no panel attached
    }
    return payload
  }

  orca.panels.handle('muninn.getStatus', async (input) => refresh(Boolean(input?.force)))

  orca.commands.register('muninn.refresh', async () => {
    const st = await refresh(true)
    if (st.cm_missing) return st.error ?? '未找到 muninn 可执行文件'
    if (!st.ok) return `刷新失败：${st.error ?? '未知错误'}`
    return `已刷新：外部改动 ${st.external_changes.length}，未清除失败 ${st.open_failures.length}，兄弟 worktree 并行 ${st.sibling_worktrees.length}`
  })

  orca.events.on('workspace.changed', (ev) => {
    if (disposed) return
    if (wsDebounce) clearTimeout(wsDebounce)
    const wsId = (ev as { context?: { workspaceId?: string } } | undefined)?.context?.workspaceId
    wsDebounce = setTimeout(() => {
      wsDebounce = null
      if (!disposed) void refresh(true, wsId)
    }, 250)
    wsDebounce.unref?.()
  })

  void refresh(true)
  pollTimer = setInterval(() => {
    if (!disposed) void refresh(true)
  }, 15_000)
  pollTimer.unref?.()

  cleanupCallbacks.add(() => {
    disposed = true
    if (wsDebounce) {
      clearTimeout(wsDebounce)
      wsDebounce = null
    }
    if (pollTimer) {
      clearInterval(pollTimer)
      pollTimer = null
    }
  })
}
