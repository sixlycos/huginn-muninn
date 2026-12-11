// Muninn v7.3.0 Orca Plugin Worker — Cross-Platform (macOS / Windows / Linux)
// - Avoids Node 22 CVE-2024-27980 .cmd EINVAL on Windows by invoking python / orca binaries directly
// - Launches Orca native Chat surface (--surface chat --focus) for AI discussions & lesson upgrades
// - 15s file mtime:size watcher + 30s snapshot cache + monotonic seq guard
// - 250ms debounced workspace.changed sync + 8 typed RPC handlers
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { spawn } from 'node:child_process'
import type { OrcaWorkerApi } from 'orca/worker'
import type {
  ActionResult,
  ItemDetailResult,
  LessonDetailResult,
  MuninnSnapshot
} from './protocol'

const __dirname = path.dirname(fileURLToPath(import.meta.url))

export function resolveMemoryRoot(opts?: {
  workerDir?: string
  env?: NodeJS.ProcessEnv
  homeDir?: string
}): string {
  const env = opts?.env ?? process.env
  const workerDir = opts?.workerDir ?? __dirname
  const homeDir = opts?.homeDir ?? os.homedir()

  let manifestMem = ''
  try {
    const manifestPath = path.join(
      env.HUGINN_MUNINN_HOME?.trim() || path.join(homeDir, '.huginn-muninn'),
      'install.json'
    )
    if (fs.existsSync(manifestPath)) {
      const parsed = JSON.parse(fs.readFileSync(manifestPath, 'utf-8'))
      if (parsed?.memory_root) manifestMem = String(parsed.memory_root).trim()
    }
  } catch {
    // ignore malformed manifest
  }

  const candidates = [
    env.MUNINN_MEMORY_ROOT?.trim(),
    env.MEMORY_ROOT?.trim(),
    manifestMem,
    env.HUGINN_MUNINN_HOME?.trim() ? path.join(env.HUGINN_MUNINN_HOME.trim(), 'memory') : '',
    env.AI_HQ_DIR?.trim() ? path.join(env.AI_HQ_DIR.trim(), 'memory') : '',
    path.resolve(workerDir, '..', '..', '..'),
    path.join(homeDir, '.huginn-muninn', 'memory'),
    path.join(homeDir, '.ai-hq', 'memory')
  ].filter((c): c is string => Boolean(c))

  for (const cand of candidates) {
    if (
      fs.existsSync(path.join(cand, '.config', 'bin', 'muninn_orca_precheck.py')) ||
      fs.existsSync(path.join(cand, '.config', 'projects.json'))
    ) {
      return cand
    }
  }
  return path.join(homeDir, '.huginn-muninn', 'memory')
}

export function resolveBinDir(memoryRoot: string, opts?: { workerDir?: string; env?: NodeJS.ProcessEnv }): string {
  const env = opts?.env ?? process.env
  const workerDir = opts?.workerDir ?? __dirname
  const candidates = [
    env.MUNINN_BIN?.trim(),
    path.join(memoryRoot, '.config', 'bin'),
    // In-repo monorepo layout: adapters/orca-plugin/src -> packages/muninn/bin
    path.resolve(workerDir, '..', '..', '..', 'packages', 'muninn', 'bin')
  ].filter((c): c is string => Boolean(c))

  for (const cand of candidates) {
    if (fs.existsSync(path.join(cand, 'muninn_orca_precheck.py'))) {
      return cand
    }
  }
  return path.join(memoryRoot, '.config', 'bin')
}

const MEMORY_ROOT = resolveMemoryRoot()
const BIN_DIR = resolveBinDir(MEMORY_ROOT)
const CFG_DIR = path.join(MEMORY_ROOT, '.config')

const WATCH_FILES = [
  'raven.db-wal',
  'raven.db',
  'curator-state.json',
  'last-refresh',
  'status.json',
  'projects.json',
  'muninn.json'
]

export function resolveRavenExe(platform: NodeJS.Platform = process.platform): string | null {
  if (process.env.CM_EXE?.trim() && fs.existsSync(process.env.CM_EXE.trim())) {
    return process.env.CM_EXE.trim()
  }
  if (process.env.RAVEN_EXE?.trim() && fs.existsSync(process.env.RAVEN_EXE.trim())) {
    return process.env.RAVEN_EXE.trim()
  }
  const names = platform === 'win32' ? ['cm.exe', 'rvn.exe'] : ['cm', 'rvn']
  for (const binName of names) {
    const cand = path.join(os.homedir(), '.local', 'bin', binName)
    if (fs.existsSync(cand)) return cand
  }
  return null
}

export function resolvePythonExe(platform: NodeJS.Platform = process.platform): string {
  if (process.env.MUNINN_PYTHON_EXE?.trim()) {
    return process.env.MUNINN_PYTHON_EXE.trim()
  }
  if (platform === 'win32') {
    const winCands = [
      'C:\\Python314\\python.exe',
      'C:\\Python313\\python.exe',
      'C:\\Python312\\python.exe',
      'python.exe'
    ]
    for (const c of winCands) {
      if (c === 'python.exe' || fs.existsSync(c)) return c
    }
    return 'python.exe'
  }
  const posixCands = ['/opt/homebrew/bin/python3', '/usr/local/bin/python3', '/usr/bin/python3', 'python3']
  for (const c of posixCands) {
    if (c === 'python3' || fs.existsSync(c)) return c
  }
  return 'python3'
}

export function toWorktreeSelector(workspaceId: string): string {
  if (/^(?:folder:|id:|identity:|path:)/i.test(workspaceId)) {
    return workspaceId
  }
  return `id:${workspaceId}`
}

export function buildChatLaunchArgs(workspaceId: string, prompt: string): string[] {
  return [
    'agent',
    'launch',
    '--agent',
    'antigravity',
    '--worktree',
    toWorktreeSelector(workspaceId),
    '--surface',
    'chat',
    '--focus',
    '--prompt',
    prompt,
    '--environment',
    'local',
    '--json'
  ]
}

export function resolveOrcaExe(platform: NodeJS.Platform = process.platform): string | null {
  const envCmd = process.env.ORCA_CLI_COMMAND?.trim()
  if (envCmd && fs.existsSync(envCmd)) return envCmd

  const candidates: string[] = []
  if (platform === 'win32') {
    candidates.push(path.join(os.homedir(), 'AppData', 'Local', 'Programs', 'orca', 'resources', 'bin', 'orca.exe'))
  } else if (platform === 'darwin') {
    candidates.push(
      '/Applications/Orca.app/Contents/Resources/bin/orca',
      path.join(os.homedir(), 'Applications', 'Orca.app', 'Contents', 'Resources', 'bin', 'orca')
    )
  } else {
    candidates.push('/usr/local/bin/orca', '/usr/bin/orca')
  }

  for (const c of candidates) {
    if (fs.existsSync(c)) return c
  }
  return platform === 'win32' ? null : 'orca'
}

function runExe(
  exe: string,
  args: string[],
  options: { stdin?: string; timeoutMs?: number } = {}
): Promise<{ code: number; stdout: string; stderr: string }> {
  return new Promise((resolve) => {
    const child = spawn(exe, args, {
      windowsHide: true,
      env: {
        ...process.env,
        PYTHONUTF8: '1',
        PYTHONIOENCODING: 'utf-8',
        MEMORY_ROOT,
        MUNINN_MEMORY_ROOT: MEMORY_ROOT
      }
    })
    let stdout = ''
    let stderr = ''
    let settled = false
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true
        try {
          child.kill()
        } catch {
          // ignore
        }
        resolve({ code: 124, stdout, stderr: stderr || 'timeout' })
      }
    }, options.timeoutMs ?? 20000)

    child.stdout.on('data', (chunk) => {
      stdout += String(chunk)
    })
    child.stderr.on('data', (chunk) => {
      stderr += String(chunk)
    })
    child.on('error', (err) => {
      if (!settled) {
        settled = true
        clearTimeout(timer)
        resolve({ code: 1, stdout, stderr: String(err) })
      }
    })
    child.on('close', (code) => {
      if (!settled) {
        settled = true
        clearTimeout(timer)
        resolve({ code: code ?? 1, stdout, stderr })
      }
    })
    if (options.stdin !== undefined) {
      child.stdin.write(options.stdin, 'utf-8')
    }
    child.stdin.end()
  })
}

function runPythonScript(
  scriptName: string,
  args: string[],
  options: { stdin?: string; timeoutMs?: number } = {}
): Promise<{ code: number; stdout: string; stderr: string }> {
  const py = resolvePythonExe()
  const scriptPath = path.join(BIN_DIR, scriptName)
  return runExe(py, ['-X', 'utf8', scriptPath, ...args], options)
}

function computeConfigSignature(): string {
  return WATCH_FILES.map((name) => {
    const full = path.join(CFG_DIR, name)
    try {
      const st = fs.statSync(full)
      return `${name}:${st.mtimeMs}:${st.size}`
    } catch {
      return `${name}:missing`
    }
  }).join('|')
}

let pollTimer: ReturnType<typeof setInterval> | null = null
let wsDebounce: ReturnType<typeof setTimeout> | null = null
const followUpTimers: ReturnType<typeof setTimeout>[] = []

export function deactivate(): void {
  if (pollTimer) {
    clearInterval(pollTimer)
    pollTimer = null
  }
  if (wsDebounce) {
    clearTimeout(wsDebounce)
    wsDebounce = null
  }
  while (followUpTimers.length > 0) {
    const t = followUpTimers.pop()
    if (t) clearTimeout(t)
  }
}

export default function activate(orca: OrcaWorkerApi): void {
  let lastSig = ''
  let cachedSnap: MuninnSnapshot | null = null
  let cachedAt = 0
  let currentWorkspacePath = ''
  let seq = 0

  async function resolveCurrentWorkspacePath(): Promise<string> {
    try {
      const ctx = await orca.host.call('workspace.readContext')
      if (!ctx?.workspaceId) return currentWorkspacePath
      const listed = await orca.host.call('workspace.list')
      const hit = listed.workspaces.find((w) => w.id === ctx.workspaceId)
      if (hit?.path) {
        currentWorkspacePath = hit.path
      }
    } catch {
      // keep previous path
    }
    return currentWorkspacePath
  }

  async function syncStatusBar(snap: MuninnSnapshot): Promise<void> {
    try {
      if (!snap.ok || snap.error) {
        await orca.host.call('statusBar.update', {
          id: 'muninn-status',
          text: '雾尼 · 异常',
          tone: 'danger',
          tooltip: `雾尼读取异常：${snap.error ?? '未知错误'}`
        })
        return
      }
      const { alerts, total_unread_logs: unread, total_pending_owner: pending } = snap.summary
      if (alerts > 0) {
        await orca.host.call('statusBar.update', {
          id: 'muninn-status',
          text: `雾尼 · ${alerts} 异常`,
          tone: 'danger',
          tooltip: `有 ${alerts} 个活跃项目整理异常（卡满或掉线），等我定 ${pending} 项`
        })
      } else if (unread > 0) {
        await orca.host.call('statusBar.update', {
          id: 'muninn-status',
          text: `雾尼 · ${unread} 待整理`,
          tone: 'warning',
          tooltip: `${unread} 条新日志待整理，等我定 ${pending} 项（点击刷新）`
        })
      } else {
        await orca.host.call('statusBar.update', {
          id: 'muninn-status',
          text: pending > 0 ? `雾尼 · ${pending} 待定` : '雾尼 · 正常',
          tone: pending > 0 ? 'accent' : 'success',
          tooltip: `活跃项目 ${snap.summary.active_projects} 个，等我定 ${pending} 项（点击刷新）`
        })
      }
    } catch {
      // ignore desktop-only status bar errors in headless tests
    }
  }

  async function fetchSnapshot(force = false): Promise<MuninnSnapshot> {
    const now = Date.now()
    if (!force && cachedSnap && now - cachedAt < 30_000) {
      return cachedSnap
    }
    const mySeq = ++seq
    const wsPath = await resolveCurrentWorkspacePath()
    const rvnExe = resolveRavenExe()
    let res: { code: number; stdout: string; stderr: string }
    if (rvnExe) {
      const rvnArgs = ['panel', 'snapshot']
      if (wsPath) rvnArgs.push('--path', wsPath)
      res = await runExe(rvnExe, rvnArgs, { timeoutMs: 8000 })
    } else {
      const args = ['--status-json']
      if (wsPath) args.push('--path', wsPath)
      res = await runPythonScript('muninn_orca_precheck.py', args, { timeoutMs: 15000 })
    }

    let snap: MuninnSnapshot
    try {
      snap = JSON.parse(res.stdout) as MuninnSnapshot
    } catch {
      snap = {
        ok: false,
        error: res.stderr.trim() || `precheck exited ${res.code}`,
        updated_at: Math.floor(Date.now() / 1000),
        workspace_path: wsPath,
        matched_project: null,
        summary: {
          active_projects: 0,
          total_unread_logs: 0,
          alerts: 0,
          total_pending_owner: 0,
          total_repeat_lessons: 0
        },
        projects: [],
        repeat_lessons: []
      }
    }
    snap.seq = mySeq
    if (mySeq >= seq) {
      cachedSnap = snap
      cachedAt = Date.now()
      lastSig = computeConfigSignature()
      await syncStatusBar(snap)
      orca.panels.post('muninn.updated', snap)
    }
    return snap
  }

  async function triggerCurateNow(): Promise<ActionResult> {
    const rvnExe = resolveRavenExe()
    if (rvnExe) {
      await runExe(rvnExe, ['rules', 'sync', '--quiet'], { timeoutMs: 8000 })
      await fetchSnapshot(true)
    }
    const pre = await runPythonScript('muninn_orca_precheck.py', ['--fast'], { timeoutMs: 15000 })
    if (pre.code === 1) {
      await orca.host
        .call('notifications.show', {
          title: 'Huginn & Muninn v3',
          body: '已完成自动检查规则同步与过期笔记清理（0 Token，无需拉起对话）。'
        })
        .catch(() => undefined)
      return { ok: true, message: '已同步自动检查规则（0 Token 免打扰）' }
    }
    if (pre.code !== 0) {
      return { ok: false, error: pre.stderr.trim() || `预检失败 (exit ${pre.code})` }
    }

    const orcaExe = resolveOrcaExe()
    if (!orcaExe) {
      return { ok: false, error: '未找到本机 orca CLI，请先在 Orca 自动化页手动运行“雾尼每日记忆整理”。' }
    }
    const listRes = await runExe(orcaExe, ['automations', 'list', '--environment', 'local', '--json'])
    if (listRes.code !== 0) {
      return { ok: false, error: listRes.stderr.trim() || '读取 Orca 自动化列表失败' }
    }
    let autoId = ''
    try {
      const parsed = JSON.parse(listRes.stdout)
      const list = parsed?.result?.automations ?? []
      const hit = list.find((a: { name?: string }) => a.name === '雾尼每日记忆整理')
      if (hit?.id) autoId = String(hit.id)
    } catch {
      // ignore
    }
    if (!autoId) {
      return { ok: false, error: '未找到名为“雾尼每日记忆整理”的本地定时自动化。' }
    }
    const runRes = await runExe(orcaExe, ['automations', 'run', autoId, '--environment', 'local', '--json'])
    if (runRes.code !== 0) {
      return { ok: false, error: runRes.stderr.trim() || '触发整理任务失败' }
    }
    await orca.host
      .call('notifications.show', {
        title: '雾尼 Muninn',
        body: '已触发每日记忆整理，将在后台静默更新卡片与简报。'
      })
      .catch(() => undefined)

    for (const delay of [15_000, 60_000, 150_000]) {
      const t = setTimeout(() => {
        void fetchSnapshot(true)
      }, delay)
      followUpTimers.push(t)
    }
    return { ok: true, message: '已触发雾尼每日记忆整理' }
  }

  // ---- RPC Handlers (8 actions) ----
  orca.panels.handle('muninn.getSnapshot', async (input) => {
    return fetchSnapshot(Boolean(input?.force))
  })

  orca.panels.handle('muninn.getItemDetail', async (input) => {
    const args = ['detail', '--project', input.project, '--item', input.item]
    if (input.refs && input.refs.length > 0) {
      args.push('--refs', input.refs.join(','))
    }
    const res = await runPythonScript('muninn_panel_actions.py', args)
    try {
      return JSON.parse(res.stdout) as ItemDetailResult
    } catch {
      return { ok: false, error: res.stderr.trim() || '读取卡片背景失败', cards: [] }
    }
  })

  orca.panels.handle('muninn.getLessonDetail', async (input) => {
    const res = await runPythonScript('muninn_panel_actions.py', [
      'lesson_detail',
      '--project',
      input.project,
      '--slug',
      input.slug
    ])
    try {
      return JSON.parse(res.stdout) as LessonDetailResult
    } catch {
      return { ok: false, error: res.stderr.trim() || '读取教训卡失败' }
    }
  })

  orca.panels.handle('muninn.recordDecision', async (input) => {
    const res = await runPythonScript(
      'muninn_panel_actions.py',
      ['resolve', '--project', input.project, '--item', input.item, '--mode', 'decide', '--decision-stdin'],
      { stdin: input.decision }
    )
    let parsed: ActionResult
    try {
      parsed = JSON.parse(res.stdout) as ActionResult
    } catch {
      return { ok: false, error: res.stderr.trim() || '拍板落盘失败' }
    }
    if (parsed.ok) {
      parsed.snapshot = await fetchSnapshot(true)
    }
    return parsed
  })

  orca.panels.handle('muninn.markDone', async (input) => {
    const res = await runPythonScript('muninn_panel_actions.py', [
      'resolve',
      '--project',
      input.project,
      '--item',
      input.item,
      '--mode',
      'done'
    ])
    let parsed: ActionResult
    try {
      parsed = JSON.parse(res.stdout) as ActionResult
    } catch {
      return { ok: false, error: res.stderr.trim() || '划掉待办失败' }
    }
    if (parsed.ok) {
      parsed.snapshot = await fetchSnapshot(true)
    }
    return parsed
  })

  orca.panels.handle('muninn.setProjectState', async (input) => {
    const res = await runPythonScript('muninn_panel_actions.py', [
      'set_project_state',
      '--project',
      input.project,
      '--action',
      input.action
    ])
    let parsed: ActionResult
    try {
      parsed = JSON.parse(res.stdout) as ActionResult
    } catch {
      return { ok: false, error: res.stderr.trim() || '切换项目状态失败' }
    }
    if (parsed.ok) {
      parsed.snapshot = await fetchSnapshot(true)
    }
    return parsed
  })

  orca.panels.handle('muninn.sendToAgent', async (input) => {
    const listed = await orca.host.call('workspace.list')
    const wsRes = await runPythonScript(
      'muninn_panel_actions.py',
      ['resolve_workspaces', '--project', input.project],
      { stdin: JSON.stringify(listed.workspaces) }
    )
    let targetWsId = ''
    try {
      const data = JSON.parse(wsRes.stdout)
      if (data?.workspace?.id) targetWsId = String(data.workspace.id)
    } catch {
      // ignore
    }
    if (!targetWsId) {
      const ctx = await orca.host.call('workspace.readContext')
      if (ctx?.workspaceId) targetWsId = ctx.workspaceId
    }
    if (!targetWsId) {
      return { ok: false, error: `未找到项目 ${input.project} 对应的本机 Orca 工作区。` }
    }

    const prompt =
      input.kind === 'pending'
        ? `请就项目「${input.project}」的待拍板事项与我讨论：\n\n**${input.title}**\n\n${
            input.detail ? `背景摘要：\n${input.detail.slice(0, 1200)}\n\n` : ''
          }请用产品副手视角先给出 2–3 个清晰选项（含利弊与推荐方案）供我选择题拍板；在我拍板后，请调用雾尼 MCP \`memory_record_card\` 记录决策卡并调用 \`memory_mark_done\` 从简报划掉此项。`
        : `请帮我将项目「${input.project}」的重复教训卡 \`${input.slug ?? ''}\`（${input.title}）按倒金字塔信条升级为确定性自动检查、单测或硬门禁：\n\n${
            input.detail ? `${input.detail.slice(0, 1200)}\n\n` : ''
          }固化并验证通过后，请调用雾尼 MCP \`memory_update_lesson(action="mark_upgraded")\` 标记已升级。`

    await orca.host.call('workspace.open', { workspaceId: targetWsId })
    const orcaExe = resolveOrcaExe()
    if (!orcaExe) {
      return { ok: false, error: '未找到本机 orca CLI，无法拉起 Orca 聊天窗口。' }
    }
    const launchRes = await runExe(orcaExe, buildChatLaunchArgs(targetWsId, prompt), { timeoutMs: 30_000 })
    if (launchRes.code !== 0) {
      let detail = launchRes.stderr.trim() || launchRes.stdout.trim() || `exit ${launchRes.code}`
      try {
        const parsed = JSON.parse(launchRes.stdout)
        if (parsed?.error?.message) detail = String(parsed.error.message)
      } catch {
        // ignore
      }
      return { ok: false, error: `拉起 Orca 聊天失败：${detail}` }
    }
    try {
      const parsed = JSON.parse(launchRes.stdout)
      if (!parsed?.ok) {
        return { ok: false, error: `拉起 Orca 聊天失败：${parsed?.error?.message ?? '未知错误'}` }
      }
      const kind = parsed?.result?.launch?.outcome?.kind
      if (kind && kind !== 'structured') {
        return {
          ok: false,
          error: `未能以 Orca 聊天模式打开（实际为 ${String(kind)}），请检查工作区配置。`
        }
      }
    } catch {
      // ignore non-json success
    }
    return { ok: true, message: '已在 Orca 聊天窗口拉起 AI 讨论' }
  })

  orca.panels.handle('muninn.curateNow', async () => triggerCurateNow())

  // ---- Commands ----
  orca.commands.register('muninn.refresh', async () => {
    const snap = await fetchSnapshot(true)
    return snap.ok
      ? `雾尼已刷新：活跃项目 ${snap.summary.active_projects}，等我定 ${snap.summary.total_pending_owner}`
      : `刷新失败：${snap.error}`
  })

  orca.commands.register('muninn.curateNow', async () => {
    const res = await triggerCurateNow()
    return res.ok ? res.message ?? '已触发整理' : `触发失败：${res.error}`
  })

  // ---- Events & 15s Polling ----
  orca.events.on('workspace.changed', () => {
    if (wsDebounce) clearTimeout(wsDebounce)
    wsDebounce = setTimeout(() => {
      void fetchSnapshot(true)
    }, 250)
  })

  lastSig = computeConfigSignature()
  void fetchSnapshot(true)

  pollTimer = setInterval(() => {
    const sig = computeConfigSignature()
    if (sig !== lastSig) {
      lastSig = sig
      void fetchSnapshot(true)
    }
  }, 15_000)
}
