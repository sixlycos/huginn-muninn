// Shared panel <-> worker typed contract for local.muninn-panel v7.3.0

export interface PendingItem {
  group: string
  raw: string
  text: string
  refs: string[]
  continuation: string[]
}

export interface RepeatLessonItem {
  project: string
  display: string
  slug: string
  title: string
  repeats: number
  description: string
}

export interface ProjectRow {
  dir: string
  display: string
  lifecycle: 'active' | 'paused' | 'dormant' | 'private'
  private: boolean
  paused: boolean
  is_outer: boolean
  is_global: boolean
  project_path: string
  lines: number
  chars: number
  max_lines: number
  max_chars: number
  page_full: boolean
  stuck: boolean
  noshow_alert: boolean
  curator_status: string
  curator_reason: string
  unread_logs: number
  modified_cards: number
  hard_rules: number
  decisions: number
  card_count: number
  module_count: number
  pending_owner_count: number
  pending_todo_count: number
  pending_watch_count: number
  pending_owner: PendingItem[]
  pending_todo: PendingItem[]
  pending_watch: PendingItem[]
  repeat_lessons: { slug: string; title: string; repeats: number; description: string }[]
}

export interface ProofCapsuleSummary {
  capsule_id: string
  created_at: number
  repo_root: string
  touched_count: number
  passed: boolean
  commit?: string | null
  summary: string
}

export interface RavenKernelMetrics {
  version: string
  daemon_online?: boolean
  active_spinal_rules: number
  retired_prompt_cards?: number
  saved_prompt_tokens?: number
  total_spinal_hits?: number
  captured_human_overrides: number
  active_sandboxes: number
  recent_capsules: ProofCapsuleSummary[]
}

export interface MuninnSnapshot {
  ok: boolean
  error?: string
  seq?: number
  updated_at: number
  workspace_path: string
  matched_project: string | null
  summary: {
    active_projects: number
    total_unread_logs: number
    alerts: number
    total_pending_owner: number
    total_repeat_lessons: number
  }
  projects: ProjectRow[]
  repeat_lessons: RepeatLessonItem[]
  raven_kernel?: RavenKernelMetrics
}

export interface DetailCard {
  slug: string
  title: string
  content: string
}

export interface ItemDetailResult {
  ok: boolean
  error?: string
  project?: string
  cards: DetailCard[]
}

export interface LessonDetailResult {
  ok: boolean
  error?: string
  project?: string
  slug?: string
  title?: string
  project_path?: string
  content?: string
}

export interface ActionResult {
  ok: boolean
  error?: string
  message?: string
  card_slug?: string | null
  snapshot?: MuninnSnapshot
}

declare module 'orca' {
  interface PluginRequests {
    'muninn.getSnapshot': {
      input: { force?: boolean } | undefined
      output: MuninnSnapshot
    }
    'muninn.getItemDetail': {
      input: { project: string; item: string; refs?: string[] }
      output: ItemDetailResult
    }
    'muninn.getLessonDetail': {
      input: { project: string; slug: string }
      output: LessonDetailResult
    }
    'muninn.recordDecision': {
      input: { project: string; item: string; decision: string }
      output: ActionResult
    }
    'muninn.markDone': {
      input: { project: string; item: string }
      output: ActionResult
    }
    'muninn.setProjectState': {
      input: { project: string; action: 'pause' | 'resume' }
      output: ActionResult
    }
    'muninn.sendToAgent': {
      input: {
        kind: 'pending' | 'lesson'
        project: string
        title: string
        detail?: string
        slug?: string
      }
      output: ActionResult
    }
    'muninn.curateNow': {
      input: Record<string, never> | undefined
      output: ActionResult
    }
  }

  interface PluginPanelEvents {
    'muninn.updated': MuninnSnapshot
  }
}
