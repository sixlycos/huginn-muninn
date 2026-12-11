// 雾尼 Muninn 只读 Orca 侧边栏面板（数据源：`muninn status --json`）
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
  KeyValue,
  List,
  ListItem,
  Markdown,
  plugin,
  read,
  Row,
  set,
  Spinner,
  Stack,
  Text,
  type PanelContext
} from 'orca'
import type { WorktreeStatusPayload } from './protocol'

const statusAtom = atom<WorktreeStatusPayload | null>(null)
const loadingAtom = atom<boolean>(true)
const refreshingAtom = atom<boolean>(false)
const errorAtom = atom<string | null>(null)

function applyStatus(next: WorktreeStatusPayload): void {
  set(statusAtom, next)
  set(loadingAtom, false)
  set(errorAtom, null)
}

async function refreshStatus(force = true): Promise<void> {
  set(refreshingAtom, true)
  try {
    const res = await plugin.request('muninn.getStatus', { force })
    applyStatus(res)
  } catch (err) {
    set(loadingAtom, false)
    set(errorAtom, `刷新失败：${String(err)}`)
  } finally {
    set(refreshingAtom, false)
  }
}

export function setup(ctx: PanelContext): void {
  const sub = plugin.on('muninn.updated', (st) => {
    applyStatus(st)
  })
  ctx.subscriptions.push(sub)

  void plugin
    .request('muninn.getStatus', { force: false })
    .then((st) => applyStatus(st))
    .catch((err) => {
      set(loadingAtom, false)
      set(errorAtom, `初始化失败：${String(err)}`)
    })
}

export default function MuninnPanel() {
  const loading = read(loadingAtom)
  const status = read(statusAtom)
  const refreshing = read(refreshingAtom)
  const err = read(errorAtom)

  if (loading && !status) {
    return (
      <Box padding="md">
        <Stack gap="sm" align="center">
          <Spinner label="正在读取当前 worktree 状态…" />
        </Stack>
      </Box>
    )
  }

  if (err && !status) {
    return (
      <Box padding="md">
        <Stack gap="sm">
          <Callout tone="danger" title="状态读取失败" icon="error">
            {err}
          </Callout>
          <Button icon="refresh" onPress={() => void refreshStatus(true)} disabled={refreshing}>
            重试刷新
          </Button>
        </Stack>
      </Box>
    )
  }

  if (!status || status.cm_missing) {
    return (
      <Box padding="md">
        <Stack gap="sm">
          <Callout tone="warning" title="未检测到 muninn CLI" icon="warning">
            {status?.error ??
              '本机未找到 muninn（或兼容别名 cm）可执行文件。安装后将其放入 ~/.local/bin 或 PATH，点击下方按钮重新检测。'}
          </Callout>
          <Button icon="refresh" onPress={() => void refreshStatus(true)} disabled={refreshing}>
            重新检测
          </Button>
        </Stack>
      </Box>
    )
  }

  if (!status.ok) {
    return (
      <Box padding="md">
        <Stack gap="sm">
          <Callout tone="danger" title="muninn status 执行失败" icon="error">
            {status.error ?? '未知错误'}
          </Callout>
          <Button icon="refresh" onPress={() => void refreshStatus(true)} disabled={refreshing}>
            重试刷新
          </Button>
        </Stack>
      </Box>
    )
  }

  const isClean =
    status.external_changes.length === 0 &&
    status.open_failures.length === 0 &&
    status.recent_denials.length === 0 &&
    status.sibling_worktrees.length === 0 &&
    !status.blackbox_preview

  return (
    <Box padding="sm">
      <Stack gap="sm">
        <Row justify="between" align="center" wrap>
          <Row gap="xs" align="center" wrap>
            <Heading level={3}>雾尼 Muninn</Heading>
            {status.branch ? <Badge tone="accent">{status.branch}</Badge> : null}
            {status.worktree_name ? <Badge tone="neutral">{status.worktree_name}</Badge> : null}
          </Row>
          <Button
            size="xs"
            variant="ghost"
            icon="refresh"
            disabled={refreshing}
            onPress={() => void refreshStatus(true)}
          >
            刷新
          </Button>
        </Row>

        {!status.is_git_repo ? (
          <EmptyState
            icon="folder"
            title="当前目录不是 Git 仓库"
            description="打开任意 Git 仓库或 Orca worktree 后即可查看外部改动与失败记录。"
          />
        ) : isClean ? (
          <EmptyState
            icon="check"
            title="当前 worktree 干净"
            description="无未提交的外部改动、未清除失败命令、改前拦截记录或兄弟 worktree 并行编辑。"
          />
        ) : (
          <Stack gap="sm">
            {status.external_changes.length > 0 ? (
              <Card
                title={`外部改动 (${status.external_changes.length})`}
                description="自上次 AI 写入后由外部修改且尚未提交的文件"
              >
                <List label="外部改动文件">
                  {status.external_changes.map((ext) => (
                    <ListItem
                      key={ext.path}
                      icon="warning"
                      title={`${ext.path} (${ext.ranges.join(', ')})`}
                      description={`${ext.snippet} · 上次 AI：${ext.last_ai_harness}`}
                    />
                  ))}
                </List>
              </Card>
            ) : null}

            {status.open_failures.length > 0 ? (
              <Card
                title={`未清除失败命令 (${status.open_failures.length})`}
                description="24 小时内失败且尚未跑通的命令"
              >
                <List label="未清除失败命令">
                  {status.open_failures.map((f) => (
                    <ListItem
                      key={`${f.command}:${f.at}`}
                      icon="error"
                      title={`${f.command} (exit ${f.exit_code} · ${f.occurrences}x)`}
                      description={f.stderr_tail[f.stderr_tail.length - 1] ?? f.harness}
                    />
                  ))}
                </List>
              </Card>
            ) : null}

            {status.sibling_worktrees.length > 0 ? (
              <Card
                title={`兄弟 worktree 并行编辑 (${status.sibling_worktrees.length})`}
                description="同仓库其他 worktree 有未提交改动，合并时可能冲突"
              >
                <List label="兄弟 worktree 编辑">
                  {status.sibling_worktrees.map((s) => (
                    <ListItem
                      key={`${s.worktree_name}:${s.path}`}
                      icon="warning"
                      title={s.path}
                      description={`worktree ${s.worktree_name} (${s.branch}) · ${s.harness}`}
                    />
                  ))}
                </List>
              </Card>
            ) : null}

            {status.recent_denials.length > 0 ? (
              <Card
                title={`最近改前拦截 (${status.recent_denials.length})`}
                description="防覆盖门禁触发的“拒绝一次”记录"
              >
                <List label="改前拦截记录">
                  {status.recent_denials.map((d) => (
                    <ListItem
                      key={`${d.session_id}:${d.path}:${d.at}`}
                      icon="shield"
                      title={d.path}
                      description={`session ${d.session_id}`}
                    />
                  ))}
                </List>
              </Card>
            ) : null}

            {status.blackbox_preview ? (
              <Collapsible title="新会话黑匣子预览" defaultOpen={false}>
                <Markdown content={`\`\`\`text\n${status.blackbox_preview}\n\`\`\``} />
              </Collapsible>
            ) : null}
          </Stack>
        )}

        <KeyValue
          items={[
            { label: 'CLI 版本', value: status.version || '-' },
            { label: '共同修改对', value: String(status.cochange_stats.tracked_pairs) },
            { label: '共同修改已提醒', value: String(status.cochange_stats.reminded_count) },
            { label: '未提交 AI 写入', value: String(status.uncommitted_ai_writes.length) }
          ]}
        />
        {err ? (
          <Text size="xs" muted>
            {err}
          </Text>
        ) : null}
      </Stack>
    </Box>
  )
}
