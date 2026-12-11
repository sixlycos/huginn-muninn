import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from './panel'
import type { MuninnSnapshot } from './protocol'

const SAMPLE_SNAP: MuninnSnapshot = {
  ok: true,
  seq: 1,
  updated_at: 1765320000,
  workspace_path: '/workspace/demo-app',
  matched_project: 'ai-hq',
  summary: {
    active_projects: 2,
    total_unread_logs: 1,
    alerts: 0,
    total_pending_owner: 1,
    total_repeat_lessons: 1
  },
  projects: [
    {
      dir: 'ai-hq',
      display: 'AI-HQ 双鸦控制平面',
      lifecycle: 'active',
      private: false,
      paused: false,
      is_outer: false,
      is_global: false,
      project_path: '/workspace/demo-app',
      lines: 32,
      chars: 900,
      max_lines: 200,
      max_chars: 25000,
      page_full: false,
      stuck: false,
      noshow_alert: false,
      curator_status: 'go',
      curator_reason: 'work_available',
      unread_logs: 1,
      modified_cards: 0,
      hard_rules: 1,
      decisions: 1,
      card_count: 2,
      module_count: 1,
      pending_owner_count: 1,
      pending_todo_count: 0,
      pending_watch_count: 0,
      pending_owner: [
        {
          group: '等负责人定或亲手做',
          raw: '确认启用雾尼侧边栏 〔dual-raven-architecture〕',
          text: '确认启用雾尼侧边栏',
          refs: ['dual-raven-architecture'],
          continuation: []
        }
      ],
      pending_todo: [],
      pending_watch: [],
      repeat_lessons: []
    }
  ],
  repeat_lessons: [
    {
      project: 'ai-hq',
      display: 'AI-HQ 双鸦控制平面',
      slug: 'lesson-demo',
      title: '示例重复教训',
      repeats: 2,
      description: '示例'
    }
  ],
  raven_kernel: {
    version: '3.0.0',
    daemon_online: true,
    active_spinal_rules: 6,
    retired_prompt_cards: 2,
    saved_prompt_tokens: 930,
    total_spinal_hits: 3,
    captured_human_overrides: 1,
    active_sandboxes: 0,
    recent_capsules: [
      {
        capsule_id: 'cap-1796950000-a1b2c3d4',
        created_at: 1796950000,
        repo_root: '/workspace/demo-app',
        touched_count: 5,
        passed: true,
        commit: '9f8e7d6',
        summary: 'Shipped 5 verified files in commit 9f8e7d6 (2 checks green)'
      }
    ]
  }
}

test('renders Muninn panel, opens decision console, and supports 2-step dismiss', async () => {
  let decided = false
  const host = mockHost({
    requests: {
      'muninn.getSnapshot': SAMPLE_SNAP,
      'muninn.getItemDetail': {
        ok: true,
        project: 'ai-hq',
        cards: [{ slug: 'dual-raven-architecture', title: '双鸦架构', content: '核心架构说明' }]
      },
      'muninn.recordDecision': () => {
        decided = true
        return { ok: true, card_slug: 'decision-test-123456', snapshot: { ...SAMPLE_SNAP, projects: [{ ...SAMPLE_SNAP.projects[0], pending_owner: [], pending_owner_count: 0 }] } }
      }
    }
  })

  const view = await mount(panel, { host })
  assert.equal(view.errors.length, 0)
  assert.ok(view.find({ text: /确认启用雾尼侧边栏/ }))

  await view.press({ text: /确认启用雾尼侧边栏/ })
  assert.ok(view.find({ text: /拍板操作台/ }))
  assert.ok(view.find({ text: /已办完 · 划掉/ }))

  // First click arms dismiss button
  await view.press({ text: /已办完 · 划掉/ })
  assert.ok(view.find({ text: /确认划掉（零额度）/ }))

  // Type decision and submit
  await view.type({ label: '直接拍板（零额度）' }, '同意启用')
  await view.press({ text: /拍板并落盘/ })
  assert.equal(decided, true)
  await view.unmount()
})

test('renders cleanly when optional fabricated metrics are omitted from raven_kernel', async () => {
  const minimalSnap: MuninnSnapshot = {
    ...SAMPLE_SNAP,
    raven_kernel: {
      version: '3.1.1',
      active_spinal_rules: 4,
      captured_human_overrides: 0,
      active_sandboxes: 0,
      recent_capsules: []
    }
  }
  const host = mockHost({
    requests: {
      'muninn.getSnapshot': minimalSnap
    }
  })

  const view = await mount(panel, { host })
  assert.equal(view.errors.length, 0)
  assert.ok(view.find({ text: /自动检查规则 4/ }))
  assert.equal(view.find({ text: /已转代码检查/ }), null)
  assert.equal(view.find({ text: /每轮省/ }), null)
  await view.unmount()
})
