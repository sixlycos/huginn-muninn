// 雾尼 Muninn v7.3.0 Orca 原生侧边栏面板（零构建，明暗主题自适应）
import {
  atom,
  Badge,
  Box,
  Button,
  Callout,
  Card,
  Collapsible,
  EmptyState,
  Heading,
  Input,
  KeyValue,
  List,
  ListItem,
  Markdown,
  plugin,
  read,
  Row,
  Select,
  Separator,
  set,
  Spinner,
  Stack,
  Tab,
  Tabs,
  Text,
  Textarea,
  type PanelContext
} from 'orca'
import type {
  DetailCard,
  MuninnSnapshot,
  PendingItem,
  ProjectRow,
  RepeatLessonItem
} from './protocol'

type MainTab = 'pending' | 'health' | 'lessons'

const activeTab = atom<MainTab>('muninnTab', 'pending', { persist: 'plugin' })
const snapshotAtom = atom<MuninnSnapshot | null>(null)
const selectedProjectAtom = atom<string>('')
const loadingAtom = atom<boolean>(true)
const busyActionAtom = atom<boolean>(false)
const toastAtom = atom<{ tone: 'success' | 'danger' | 'neutral'; text: string } | null>(null)

// 等我定（拍板操作台）状态
const searchQueryAtom = atom<string>('')
const openPendingAtom = atom<PendingItem | null>(null)
const pendingCardsAtom = atom<DetailCard[]>([])
const pendingDetailLoading = atom<boolean>(false)
const decisionDraftAtom = atom<string>('')
const dismissArmedAtom = atom<boolean>(false)
let pendingDetailSeq = 0

// 待升级教训状态
const openLessonAtom = atom<RepeatLessonItem | null>(null)
const lessonContentAtom = atom<string>('')
const lessonDetailLoading = atom<boolean>(false)
let lessonDetailSeq = 0

function pickDefaultProject(snap: MuninnSnapshot, prevSelected: string): string {
  const rows = snap.projects
  if (prevSelected && rows.some((r) => r.dir === prevSelected)) {
    return prevSelected
  }
  if (snap.matched_project && rows.some((r) => r.dir === snap.matched_project)) {
    return snap.matched_project
  }
  const activeWithPending = rows.find((r) => r.lifecycle === 'active' && r.pending_owner_count > 0)
  if (activeWithPending) return activeWithPending.dir
  const firstActive = rows.find((r) => r.lifecycle === 'active')
  return firstActive?.dir ?? rows[0]?.dir ?? ''
}

function applySnapshot(snap: MuninnSnapshot, allowSwitchProject: boolean): void {
  set(snapshotAtom, snap)
  set(loadingAtom, false)

  // 防打断保护：展开详情或拍板框有草稿时，后台推送绝不切走当前查看项目
  const hasOpenWork = Boolean(read(openPendingAtom) || read(decisionDraftAtom).trim() || read(openLessonAtom))
  const prev = read(selectedProjectAtom)
  if (!prev || (allowSwitchProject && !hasOpenWork)) {
    set(selectedProjectAtom, pickDefaultProject(snap, allowSwitchProject ? '' : prev))
  }
}

async function refreshSnapshot(force = true): Promise<void> {
  set(busyActionAtom, true)
  try {
    const snap = await plugin.request('muninn.getSnapshot', { force })
    applySnapshot(snap, false)
  } catch (err) {
    set(toastAtom, { tone: 'danger', text: `刷新失败：${String(err)}` })
  } finally {
    set(busyActionAtom, false)
  }
}

async function openPendingItem(projectDir: string, item: PendingItem): Promise<void> {
  set(openPendingAtom, item)
  set(decisionDraftAtom, '')
  set(dismissArmedAtom, false)
  set(pendingCardsAtom, [])
  set(pendingDetailLoading, true)
  const mySeq = ++pendingDetailSeq
  try {
    const res = await plugin.request('muninn.getItemDetail', {
      project: projectDir,
      item: item.raw,
      refs: item.refs
    })
    if (mySeq !== pendingDetailSeq) return
    set(pendingCardsAtom, res.cards ?? [])
  } catch {
    if (mySeq === pendingDetailSeq) set(pendingCardsAtom, [])
  } finally {
    if (mySeq === pendingDetailSeq) set(pendingDetailLoading, false)
  }
}

async function openLessonItem(lesson: RepeatLessonItem): Promise<void> {
  set(openLessonAtom, lesson)
  set(lessonContentAtom, '')
  set(lessonDetailLoading, true)
  const mySeq = ++lessonDetailSeq
  try {
    const res = await plugin.request('muninn.getLessonDetail', {
      project: lesson.project,
      slug: lesson.slug
    })
    if (mySeq !== lessonDetailSeq) return
    set(lessonContentAtom, res.content ?? '')
  } catch {
    if (mySeq === lessonDetailSeq) set(lessonContentAtom, '（读取教训卡失败）')
  } finally {
    if (mySeq === lessonDetailSeq) set(lessonDetailLoading, false)
  }
}

async function submitDecision(projectDir: string, item: PendingItem): Promise<void> {
  const draft = read(decisionDraftAtom).trim()
  if (!draft) {
    set(toastAtom, { tone: 'danger', text: '请先填写拍板结论' })
    return
  }
  set(busyActionAtom, true)
  try {
    const res = await plugin.request('muninn.recordDecision', {
      project: projectDir,
      item: item.raw,
      decision: draft
    })
    if (!res.ok) {
      set(toastAtom, { tone: 'danger', text: res.error ?? '拍板落盘失败' })
      return
    }
    set(openPendingAtom, null)
    set(decisionDraftAtom, '')
    set(dismissArmedAtom, false)
    set(toastAtom, { tone: 'success', text: `已落盘决策卡 ${res.card_slug ?? ''} 并从简报移除` })
    if (res.snapshot) applySnapshot(res.snapshot, false)
  } finally {
    set(busyActionAtom, false)
  }
}

async function confirmMarkDone(projectDir: string, item: PendingItem): Promise<void> {
  if (!read(dismissArmedAtom)) {
    set(dismissArmedAtom, true)
    return
  }
  set(busyActionAtom, true)
  try {
    const res = await plugin.request('muninn.markDone', {
      project: projectDir,
      item: item.raw
    })
    if (!res.ok) {
      set(toastAtom, { tone: 'danger', text: res.error ?? '划掉待办失败' })
      return
    }
    set(openPendingAtom, null)
    set(dismissArmedAtom, false)
    set(toastAtom, { tone: 'success', text: '已零额度划掉待办（不唤醒整理员）' })
    if (res.snapshot) applySnapshot(res.snapshot, false)
  } finally {
    set(busyActionAtom, false)
  }
}

async function toggleProjectPause(proj: ProjectRow): Promise<void> {
  const action = proj.paused ? 'resume' : 'pause'
  set(busyActionAtom, true)
  try {
    const res = await plugin.request('muninn.setProjectState', {
      project: proj.dir,
      action
    })
    if (!res.ok) {
      set(toastAtom, { tone: 'danger', text: res.error ?? '状态切换失败' })
      return
    }
    set(toastAtom, {
      tone: 'success',
      text: action === 'pause' ? `已将「${proj.display}」设为静默` : `已恢复「${proj.display}」为活跃`
    })
    if (res.snapshot) {
      set(snapshotAtom, res.snapshot)
      if (action === 'pause') {
        const nextAct = res.snapshot.projects.find(
          (r) => r.lifecycle === 'active' && r.pending_owner_count > 0
        )
        if (nextAct) set(selectedProjectAtom, nextAct.dir)
      }
    }
  } finally {
    set(busyActionAtom, false)
  }
}

export function setup(ctx: PanelContext): void {
  const sub = plugin.on('muninn.updated', (snap) => {
    applySnapshot(snap, false)
  })
  ctx.subscriptions.push(sub)

  void plugin
    .request('muninn.getSnapshot', { force: false })
    .then((snap) => applySnapshot(snap, true))
    .catch((err) => {
      set(loadingAtom, false)
      set(toastAtom, { tone: 'danger', text: `初始化失败：${String(err)}` })
    })
}

function lifecycleTone(lc: ProjectRow['lifecycle']): 'success' | 'warning' | 'neutral' {
  if (lc === 'active') return 'success'
  if (lc === 'paused') return 'neutral'
  return 'warning'
}

function lifecycleLabel(lc: ProjectRow['lifecycle']): string {
  if (lc === 'active') return '活跃'
  if (lc === 'paused') return '已静默'
  if (lc === 'dormant') return '休眠'
  return '隐私隔离'
}

export default function MuninnPanel() {
  const loading = read(loadingAtom)
  const snap = read(snapshotAtom)
  const busy = read(busyActionAtom)
  const toast = read(toastAtom)
  const tab = read(activeTab)
  const selectedDir = read(selectedProjectAtom)
  const openPending = read(openPendingAtom)
  const openLesson = read(openLessonAtom)

  if (loading && !snap) {
    return (
      <Box padding="md">
        <Stack gap="sm" align="center">
          <Spinner label="正在加载雾尼记忆状态…" />
          <Text muted size="sm">
            正在读取本机雾尼记忆库（0 Token）…
          </Text>
        </Stack>
      </Box>
    )
  }

  if (!snap || !snap.ok) {
    return (
      <Box padding="md">
        <Stack gap="sm">
          <Callout tone="danger" title="雾尼状态读取失败" icon="error">
            {snap?.error ?? '未知错误'}
          </Callout>
          <Button icon="refresh" onPress={() => void refreshSnapshot(true)} disabled={busy}>
            重试刷新
          </Button>
        </Stack>
      </Box>
    )
  }

  const currentProj = snap.projects.find((p) => p.dir === selectedDir) ?? snap.projects[0]
  const activeProjects = snap.projects.filter((p) => p.lifecycle === 'active')
  const pausedProjects = snap.projects.filter((p) => p.lifecycle === 'paused' || p.lifecycle === 'dormant')
  const isolatedProjects = snap.projects.filter((p) => p.private || p.is_outer)

  const q = read(searchQueryAtom).trim().toLowerCase()
  const ownerItems = (currentProj?.pending_owner ?? []).filter(
    (it) => !q || it.raw.toLowerCase().includes(q)
  )

  return (
    <Box padding="sm">
      <Stack gap="sm">
        {/* 顶栏：工作区识别态 + 刷新 / 立即整理 */}
        <Row justify="between" align="center" wrap>
          <Row gap="xs" align="center">
            <Heading level={3}>雾尼 Muninn</Heading>
            {snap.matched_project ? (
              <Badge tone="accent">{snap.matched_project}</Badge>
            ) : (
              <Badge tone="neutral">全局视角</Badge>
            )}
          </Row>
          <Row gap="xs">
            <Button
              size="xs"
              variant="outline"
              icon="refresh"
              disabled={busy}
              onPress={() => void refreshSnapshot(true)}
            >
              刷新
            </Button>
            <Button
              size="xs"
              variant="outline"
              icon="play"
              disabled={busy}
              onPress={async () => {
                set(busyActionAtom, true)
                try {
                  const r = await plugin.request('muninn.curateNow', undefined)
                  set(toastAtom, {
                    tone: r.ok ? 'success' : 'danger',
                    text: r.ok ? r.message ?? '已触发整理' : r.error ?? '整理失败'
                  })
                } finally {
                  set(busyActionAtom, false)
                }
              }}
            >
              立即整理
            </Button>
          </Row>
        </Row>

        {toast ? (
          <Callout tone={toast.tone} icon={toast.tone === 'danger' ? 'error' : 'info'}>
            <Row justify="between" align="center">
              <Text size="sm">{toast.text}</Text>
              <Button size="xs" variant="ghost" onPress={() => set(toastAtom, null)}>
                关闭
              </Button>
            </Row>
          </Callout>
        ) : null}

        {/* Huginn & Muninn 自动检查状态 */}
        {snap.raven_kernel ? (
          <Card
            title={`Huginn & Muninn v${snap.raven_kernel.version}`}
            description={
              typeof snap.raven_kernel.daemon_online === 'boolean'
                ? snap.raven_kernel.daemon_online
                  ? '后台实时检查已开启（改完即查 · 0 MCP 占用）'
                  : '按需自动启动（原生单文件 · 0 MCP 占用）'
                : '原生单文件检查已就绪（按需触发 · 0 常驻进程）'
            }
          >
            <Stack gap="xs">
              <Row gap="xs" wrap>
                <Badge tone="success">自动检查规则 {snap.raven_kernel.active_spinal_rules}</Badge>
                {typeof snap.raven_kernel.retired_prompt_cards === 'number' ? (
                  <Badge tone="accent">已转代码检查 {snap.raven_kernel.retired_prompt_cards}</Badge>
                ) : null}
                {typeof snap.raven_kernel.saved_prompt_tokens === 'number' ? (
                  <Badge tone="neutral">每轮省 ~{snap.raven_kernel.saved_prompt_tokens} Token</Badge>
                ) : null}
                {snap.raven_kernel.active_sandboxes > 0 ? (
                  <Badge tone="warning">隔离试验区 {snap.raven_kernel.active_sandboxes}</Badge>
                ) : null}
              </Row>
              {snap.raven_kernel.recent_capsules.length > 0 ? (
                <Collapsible
                  title={`最近验收记录 (${snap.raven_kernel.recent_capsules.length})`}
                  defaultOpen={false}
                >
                  <List label="最近验收记录">
                    {snap.raven_kernel.recent_capsules.map((cap) => (
                      <ListItem
                        key={cap.capsule_id}
                        icon={cap.passed ? 'check' : 'warning'}
                        title={cap.summary}
                        description={`${cap.capsule_id}${cap.commit ? ` · ${cap.commit}` : ''}`}
                      />
                    ))}
                  </List>
                </Collapsible>
              ) : null}
            </Stack>
          </Card>
        ) : null}

        {/* 项目选择器与指标栏 */}
        {currentProj ? (
          <Card>
            <Stack gap="xs">
              <Row gap="xs" align="center" justify="between">
                <Box grow>
                  <Select
                    label="当前项目"
                    labelHidden
                    value={currentProj.dir}
                    options={snap.projects.map((p) => ({
                      value: p.dir,
                      label: `${p.display}${p.pending_owner_count > 0 ? ` (${p.pending_owner_count})` : ''}`
                    }))}
                    onChange={(val) => {
                      set(selectedProjectAtom, val)
                      set(openPendingAtom, null)
                      set(decisionDraftAtom, '')
                      set(dismissArmedAtom, false)
                    }}
                  />
                </Box>
                <Badge tone={lifecycleTone(currentProj.lifecycle)}>
                  {lifecycleLabel(currentProj.lifecycle)}
                </Badge>
              </Row>

              <Row justify="between" align="center" wrap>
                <Row gap="xs" wrap>
                  <Badge tone="neutral">硬规则 {currentProj.hard_rules}</Badge>
                  <Badge tone="neutral">决定 {currentProj.decisions}</Badge>
                  <Badge tone={currentProj.pending_owner_count > 0 ? 'warning' : 'success'}>
                    等我定 {currentProj.pending_owner_count}
                  </Badge>
                </Row>
                {!currentProj.is_global && !currentProj.private ? (
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={busy}
                    onPress={() => void toggleProjectPause(currentProj)}
                  >
                    {currentProj.paused ? '恢复活跃' : '设为静默'}
                  </Button>
                ) : null}
              </Row>
            </Stack>
          </Card>
        ) : null}

        {/* 三大 Tabs */}
        <Tabs
          label="雾尼工作区视图"
          value={tab}
          onChange={(v) => set(activeTab, v as MainTab)}
        >
          <Tab value="pending" label={`等我定 (${currentProj?.pending_owner_count ?? 0})`} icon="flag">
            <Stack gap="sm">
              {openPending && currentProj ? (
                <Card title="拍板操作台" description={currentProj.display}>
                  <Stack gap="sm">
                    <Row justify="between" align="center">
                      <Badge tone="warning">待负责人定</Badge>
                      <Button
                        size="xs"
                        variant="ghost"
                        onPress={() => {
                          set(openPendingAtom, null)
                          set(decisionDraftAtom, '')
                          set(dismissArmedAtom, false)
                        }}
                      >
                        返回列表
                      </Button>
                    </Row>
                    <Text weight="semibold">{openPending.text}</Text>

                    {read(pendingDetailLoading) ? (
                      <Spinner label="正在读取卡片背景…" />
                    ) : read(pendingCardsAtom).length > 0 ? (
                      <Stack gap="xs">
                        {read(pendingCardsAtom).map((c) => (
                          <Box key={c.slug} padding="xs" border radius="sm" background="muted">
                            <Stack gap="xs">
                              <Text size="xs" weight="semibold">
                                卡片背景 · {c.title} ({c.slug})
                              </Text>
                              <Markdown content={c.content} />
                            </Stack>
                          </Box>
                        ))}
                      </Stack>
                    ) : (
                      <Text size="xs" muted>
                        暂无关联背景卡片。
                      </Text>
                    )}

                    <Separator />

                    <Button
                      size="sm"
                      variant="outline"
                      icon="agent"
                      disabled={busy}
                      onPress={async () => {
                        set(busyActionAtom, true)
                        try {
                          const detailTxt = read(pendingCardsAtom)
                            .map((c) => `${c.title}\n${c.content}`)
                            .join('\n\n')
                          const r = await plugin.request('muninn.sendToAgent', {
                            kind: 'pending',
                            project: currentProj.dir,
                            title: openPending.text,
                            detail: detailTxt
                          })
                          set(toastAtom, {
                            tone: r.ok ? 'success' : 'danger',
                            text: r.ok ? r.message ?? '已拉起 AI 讨论' : r.error ?? '拉起失败'
                          })
                        } finally {
                          set(busyActionAtom, false)
                        }
                      }}
                    >
                      交给 AI 讨论并出选择题
                    </Button>

                    <Textarea
                      label="直接拍板（零额度）"
                      placeholder="输入你的最终决定，直接写入决策卡并从简报移除…"
                      rows={3}
                      value={read(decisionDraftAtom)}
                      onChange={(val) => set(decisionDraftAtom, val)}
                      onSubmit={() => void submitDecision(currentProj.dir, openPending)}
                    />

                    <Row gap="xs" justify="between" wrap>
                      <Button
                        size="sm"
                        variant="solid"
                        tone="accent"
                        icon="check"
                        disabled={busy || !read(decisionDraftAtom).trim()}
                        onPress={() => void submitDecision(currentProj.dir, openPending)}
                      >
                        拍板并落盘
                      </Button>
                      <Button
                        size="sm"
                        variant={read(dismissArmedAtom) ? 'solid' : 'outline'}
                        tone={read(dismissArmedAtom) ? 'danger' : 'neutral'}
                        disabled={busy}
                        onPress={() => void confirmMarkDone(currentProj.dir, openPending)}
                      >
                        {read(dismissArmedAtom) ? '确认划掉（零额度）' : '已办完 · 划掉'}
                      </Button>
                    </Row>
                  </Stack>
                </Card>
              ) : (
                <Stack gap="xs">
                  <Input
                    label="筛选待拍板"
                    labelHidden
                    type="search"
                    placeholder="搜索当前项目待拍板事项…"
                    value={read(searchQueryAtom)}
                    onChange={(v) => set(searchQueryAtom, v)}
                  />
                  {ownerItems.length === 0 ? (
                    <EmptyState
                      icon="check"
                      title="暂无待拍板事项"
                      description="当前项目所有需负责人拍板的事项均已清零。"
                    />
                  ) : (
                    <List label="待拍板事项列表">
                      {ownerItems.map((it, idx) => (
                        <ListItem
                          key={`${it.raw}-${idx}`}
                          icon="flag"
                          title={it.text}
                          description={it.refs.length > 0 ? `背景卡：${it.refs.join('、')}` : '点击查看背景或直接拍板'}
                          onPress={() => currentProj && void openPendingItem(currentProj.dir, it)}
                        />
                      ))}
                    </List>
                  )}
                </Stack>
              )}
            </Stack>
          </Tab>

          <Tab value="health" label={`记忆体检 (${snap.summary.total_unread_logs})`} icon="activity">
            <Stack gap="sm">
              <KeyValue
                items={[
                  { label: '活跃项目', value: snap.summary.active_projects },
                  { label: '未整理日志', value: snap.summary.total_unread_logs, tone: snap.summary.total_unread_logs > 0 ? 'warning' : 'success' },
                  { label: '异常警报', value: snap.summary.alerts, tone: snap.summary.alerts > 0 ? 'danger' : 'success' }
                ]}
              />
              <List label="活跃项目体检">
                {activeProjects.map((p) => (
                  <ListItem
                    key={p.dir}
                    icon={p.stuck || p.noshow_alert ? 'warning' : 'book'}
                    title={`${p.display} (${p.lines}/${p.max_lines} 行)`}
                    description={`卡片 ${p.card_count} · 模块 ${p.module_count} · 未读日志 ${p.unread_logs} · 等我定 ${p.pending_owner_count}`}
                    current={p.dir === currentProj?.dir}
                    onPress={() => {
                      set(selectedProjectAtom, p.dir)
                      set(activeTab, 'pending')
                    }}
                  />
                ))}
              </List>

              {pausedProjects.length > 0 ? (
                <Collapsible title={`已静默 / 休眠项目 (${pausedProjects.length})`} defaultOpen={false}>
                  <List label="已静默项目">
                    {pausedProjects.map((p) => (
                      <ListItem
                        key={p.dir}
                        icon="pause"
                        title={p.display}
                        description={`${lifecycleLabel(p.lifecycle)} · 卡片 ${p.card_count}`}
                        onPress={() => set(selectedProjectAtom, p.dir)}
                      />
                    ))}
                  </List>
                </Collapsible>
              ) : null}

              {isolatedProjects.length > 0 ? (
                <Collapsible title={`隐私与兜底隔离 (${isolatedProjects.length})`} defaultOpen={false}>
                  <List label="隔离项目">
                    {isolatedProjects.map((p) => (
                      <ListItem
                        key={p.dir}
                        icon="folder"
                        title={p.display}
                        description={p.private ? '隐私隔离（不入检索与外显）' : '外层工作区兜底容器'}
                      />
                    ))}
                  </List>
                </Collapsible>
              ) : null}
            </Stack>
          </Tab>

          <Tab value="lessons" label={`待升级教训 (${snap.summary.total_repeat_lessons})`} icon="zap">
            <Stack gap="sm">
              {openLesson ? (
                <Card title={openLesson.title} description={`${openLesson.display} · 已复发 ${openLesson.repeats} 次`}>
                  <Stack gap="sm">
                    <Row justify="between" align="center">
                      <Badge tone="danger">未升级重复教训</Badge>
                      <Button size="xs" variant="ghost" onPress={() => set(openLessonAtom, null)}>
                        返回列表
                      </Button>
                    </Row>
                    {read(lessonDetailLoading) ? (
                      <Spinner label="正在加载教训卡全文…" />
                    ) : (
                      <Markdown content={read(lessonContentAtom) || '（无正文）'} />
                    )}
                    <Button
                      size="sm"
                      variant="solid"
                      tone="accent"
                      icon="wrench"
                      disabled={busy}
                      onPress={async () => {
                        set(busyActionAtom, true)
                        try {
                          const r = await plugin.request('muninn.sendToAgent', {
                            kind: 'lesson',
                            project: openLesson.project,
                            title: openLesson.title,
                            slug: openLesson.slug,
                            detail: read(lessonContentAtom)
                          })
                          set(toastAtom, {
                            tone: r.ok ? 'success' : 'danger',
                            text: r.ok ? r.message ?? '已交 AI 升级护栏' : r.error ?? '拉起失败'
                          })
                        } finally {
                          set(busyActionAtom, false)
                        }
                      }}
                    >
                      交给 AI 升级成自动检查或硬门禁
                    </Button>
                  </Stack>
                </Card>
              ) : snap.repeat_lessons.length === 0 ? (
                <EmptyState
                  icon="check"
                  title="无待升级的重复教训"
                  description="同类踩坑出现 2 次且未固化为检查/门禁时会自动出现在这里。"
                />
              ) : (
                <List label="待升级重复教训列表">
                  {snap.repeat_lessons.map((rl) => (
                    <ListItem
                      key={`${rl.project}/${rl.slug}`}
                      icon="warning"
                      title={`${rl.title}（复发 ${rl.repeats} 次）`}
                      description={`${rl.display} · ${rl.slug}`}
                      onPress={() => void openLessonItem(rl)}
                    />
                  ))}
                </List>
              )}
            </Stack>
          </Tab>
        </Tabs>
      </Stack>
    </Box>
  )
}
