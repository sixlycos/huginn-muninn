// Shared read-only panel <-> worker typed contract aligned with `docs/STATUS_SCHEMA.md` (v1)

export interface ExternalChangeStatus {
  path: string
  ranges: string[]
  snippet: string
  last_ai_harness: string
  last_ai_at: number
}

export interface OpenFailureStatus {
  // Optional for clients that can also connect to a 4.x binary.
  kind?: 'cargo_check' | 'cargo_build' | 'cargo_test' | 'javascript_build' | 'javascript_test' | 'shell'
  diagnostic_code?: string | null
  location?: { path: string; line: number; column: number } | null
  command: string
  exit_code: number
  occurrences: number
  stderr_tail: string[]
  harness: string
  at: number
}

export interface RecentDenialStatus {
  session_id: string
  path: string
  at: number
}

export interface CochangeStatsStatus {
  tracked_pairs: number
  reminded_count: number
}

export interface UncommittedWriteStatus {
  path: string
  harness: string
  branch: string
  at: number
}

export interface SiblingWorktreeEdit {
  worktree_name: string
  branch: string
  path: string
  harness: string
  at: number
}

export interface WorktreeStatusPayload {
  ok: boolean
  cm_missing?: boolean
  error?: string
  seq?: number
  schema_version: number
  version: string
  updated_at: number
  workspace_path: string
  is_git_repo: boolean
  branch: string | null
  worktree_name: string | null
  blackbox_preview: string | null
  external_changes: ExternalChangeStatus[]
  open_failures: OpenFailureStatus[]
  recent_denials: RecentDenialStatus[]
  cochange_stats: CochangeStatsStatus
  uncommitted_ai_writes: UncommittedWriteStatus[]
  sibling_worktrees: SiblingWorktreeEdit[]
}

declare module 'orca' {
  interface PluginRequests {
    'muninn.getStatus': {
      input: { force?: boolean } | undefined
      output: WorktreeStatusPayload
    }
  }

  interface PluginPanelEvents {
    'muninn.updated': WorktreeStatusPayload
  }
}
