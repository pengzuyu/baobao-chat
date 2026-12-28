/**
 * 事项详情抽屉（D57；2026-12-31 重做：事件流转 + 阶段流转 + 下一步一张卡）。
 *
 * 分区（从上到下）：
 *   ① 现在 / 下一步卡：三维状态 + 优先级（可改）+ 下一步 + 「现在卡在哪」（nextHint）+ 暂停原因 + 现状
 *   ② 阶段流转 stepper：接收 → 调查 → 方案 → 实施 → 验证 → 完成（当前步高亮）
 *   ③ 事件流转：project_issue_timeline（RT 的 timeline.jsonl + 壳 events.jsonl + 判定进展），
 *      按时间升序一条一条列出来——用户能看清这张事项发生了哪些关键流转
 *   ④ 执行进展：project_worker_recent 最近 5 条（同一 latest 任务的过程细节）
 *   ⑤ 用户要求 / 解决计划 / 任务 / 关联
 * 底部动作条与事项卡同源（IssueActionBar）；补充要求弹框在本组件内。
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { Alert, Drawer, Input, Modal, Segmented, Space, Spin, Tag, Typography, theme } from 'antd';
import {
  AlertTriangle,
  ArrowRight,
  Ban,
  Check,
  CheckCircle2,
  CircleDashed,
  Flag,
  GitMerge,
  HelpCircle,
  ListPlus,
  MessageSquarePlus,
  MonitorPlay,
  Pause,
  Play,
  PlusCircle,
  Power,
  RefreshCw,
  RotateCcw,
  Sparkles,
  Square,
  CheckSquare,
  XCircle,
} from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { Button } from '../../../../shared/ui/Button';
import {
  projectIssueTimeline,
  projectWorkerRecent,
  type IssueAction,
  type IssueTimelineEvent,
  type ProjectProgressLine,
} from '../../bridge/evolution';
import { IssueActionBar } from './IssueActionBar';
import {
  CLAIM_STATE_META,
  ISSUE_PHASES,
  TASK_STATUS_META,
  nextHint,
  phaseIndexOf,
  stateLine,
  type IssueVM,
  type IssueV5Action,
} from './issue';
import { LiveBadge, fmtTime } from './shared';

function Section({ title, testId, extra, children }: { title: string; testId: string; extra?: ReactNode; children: ReactNode }) {
  return (
    <div data-testid={testId} style={{ marginBottom: 14 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>{title}</Typography.Text>
        <div style={{ flex: 1 }} />
        {extra}
      </div>
      <div style={{ marginTop: 4 }}>{children}</div>
    </div>
  );
}

function PlanStepIcon({ status }: { status: string }) {
  if (status === 'done') return <CheckSquare size={14} color="#52c41a" />;
  if (status === 'doing') return <CircleDashed size={14} color="#1677ff" />;
  return <Square size={14} color="rgba(127,127,127,0.6)" />;
}

/** 阶段流转 stepper：六个大步，当前步高亮、走过的绿勾 */
function PhaseStepper({ vm }: { vm: IssueVM }) {
  const { token } = theme.useToken();
  if (!vm.v5) return null;
  if (vm.stage === 'cancelled') {
    return (
      <div data-testid="evolution-issue-phases" data-stage="cancelled" style={{ marginBottom: 14, fontSize: 12 }}>
        <Tag style={{ marginInlineEnd: 6 }}>已关闭</Tag>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          已关闭的事不走主流程——「重新打开」会回到「接收」重新开始
        </Typography.Text>
      </div>
    );
  }
  const idx = phaseIndexOf(vm.stage);
  const last = ISSUE_PHASES.length - 1;
  return (
    <div data-testid="evolution-issue-phases" data-stage={vm.stage} style={{ display: 'flex', alignItems: 'flex-start', marginBottom: 16 }}>
      {ISSUE_PHASES.map((p, i) => {
        const done = idx >= 0 && i < idx;
        const current = i === idx;
        const color = done ? token.colorSuccess : current ? token.colorPrimary : token.colorTextTertiary;
        return (
          <div key={p.key} style={{ display: 'flex', alignItems: 'flex-start', flex: i < last ? 1 : undefined }}>
            <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 4, width: 44, flexShrink: 0 }}>
              <span
                data-testid={`evolution-issue-phase-${p.key}`}
                data-state={done ? 'done' : current ? 'current' : 'todo'}
                style={{
                  width: 20,
                  height: 20,
                  borderRadius: '50%',
                  display: 'inline-flex',
                  alignItems: 'center',
                  justifyContent: 'center',
                  fontSize: 11,
                  fontWeight: current ? 700 : 500,
                  border: `1px ${current ? 'solid' : 'solid'} ${done || current ? color : token.colorBorder}`,
                  background: current ? token.colorPrimaryBg : done ? token.colorSuccessBg : 'transparent',
                  color: done || current ? color : token.colorTextTertiary,
                }}
              >
                {done ? <Check size={12} /> : i + 1}
              </span>
              <span style={{ fontSize: 11, color: current ? token.colorPrimary : token.colorTextSecondary, fontWeight: current ? 600 : 400 }}>
                {p.label}
              </span>
            </div>
            {i < last ? (
              <div
                style={{
                  flex: 1,
                  height: 2,
                  marginTop: 9,
                  borderRadius: 1,
                  background: i < idx ? token.colorSuccess : token.colorBorder,
                }}
              />
            ) : null}
          </div>
        );
      })}
    </div>
  );
}

/** 时间线条目样式表：每种 kind 一个中文标签 + 颜色 + 图标 */
const TIMELINE_META: Record<string, { label: string; color: string; icon: ReactNode }> = {
  'issue.created': { label: '创建', color: 'blue', icon: <PlusCircle size={12} /> },
  'issue.updated': { label: '流转', color: 'blue', icon: <ArrowRight size={12} /> },
  'requirement.added': { label: '要求', color: 'gold', icon: <MessageSquarePlus size={12} /> },
  'task.created': { label: '派任务', color: 'cyan', icon: <ListPlus size={12} /> },
  'task.leased': { label: '领任务', color: 'blue', icon: <Play size={12} /> },
  'task.done': { label: '任务完成', color: 'green', icon: <CheckCircle2 size={12} /> },
  'task.failed': { label: '任务失败', color: 'red', icon: <XCircle size={12} /> },
  'task.lost': { label: '任务丢失', color: 'orange', icon: <AlertTriangle size={12} /> },
  'task.cancelled': { label: '任务取消', color: 'default', icon: <Ban size={12} /> },
  'issue.dispatched': { label: '派发会话', color: 'purple', icon: <MonitorPlay size={12} /> },
  'issue.paused': { label: '先不做', color: 'gold', icon: <Pause size={12} /> },
  'issue.resumed': { label: '恢复', color: 'green', icon: <Play size={12} /> },
  'issue.closed': { label: '关闭', color: 'default', icon: <Power size={12} /> },
  'issue.reopened': { label: '重开', color: 'blue', icon: <RotateCcw size={12} /> },
  'issue.priority': { label: '优先级', color: 'orange', icon: <Flag size={12} /> },
  'decision.requested': { label: '等你决定', color: 'orange', icon: <HelpCircle size={12} /> },
  'issue.merged': { label: '合并', color: 'purple', icon: <GitMerge size={12} /> },
  'issue.split': { label: '拆分', color: 'purple', icon: <Sparkles size={12} /> },
  judge: { label: '判定', color: 'geekblue', icon: <Sparkles size={12} /> },
};

const TIMELINE_DEFAULT = { label: '事件', color: 'default', icon: <ArrowRight size={12} /> };

/** 时间线时间列：同年只显 MM-DD HH:mm */
function fmtTimelineTime(ms: number): string {
  if (!ms) return '—';
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, '0');
  const sameYear = d.getFullYear() === new Date().getFullYear();
  const md = `${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  const hm = `${p(d.getHours())}:${p(d.getMinutes())}`;
  return sameYear ? `${md} ${hm}` : `${d.getFullYear()}-${md} ${hm}`;
}

function TimelineList({ events }: { events: IssueTimelineEvent[] }) {
  const { token } = theme.useToken();
  return (
    <div data-testid="evolution-issue-timeline">
      {events.map((e, i) => {
        const meta = TIMELINE_META[e.kind] ?? TIMELINE_DEFAULT;
        return (
          <div
            key={`${e.at}-${i}`}
            data-testid={`evolution-issue-timeline-item-${i}`}
            data-kind={e.kind}
            style={{ display: 'flex', gap: 8, alignItems: 'stretch' }}
          >
            <div style={{ width: 86, flexShrink: 0, paddingTop: 4 }}>
              <Typography.Text type="secondary" style={{ fontSize: 11, fontVariantNumeric: 'tabular-nums' }}>
                {fmtTimelineTime(e.at)}
              </Typography.Text>
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', width: 10, flexShrink: 0 }}>
              <span
                style={{
                  width: 8,
                  height: 8,
                  borderRadius: '50%',
                  marginTop: 7,
                  background: e.kind.startsWith('task.failed') || e.kind === 'task.lost' ? token.colorError : token.colorPrimary,
                }}
              />
              {i < events.length - 1 ? (
                <span style={{ width: 1, flex: 1, background: token.colorBorderSecondary, minHeight: 8 }} />
              ) : null}
            </div>
            <div style={{ flex: 1, minWidth: 0, paddingBottom: 10 }}>
              <Tag
                color={meta.color}
                icon={meta.icon}
                style={{ marginInlineEnd: 6, fontSize: 11, lineHeight: '16px', paddingInline: 4, verticalAlign: 'baseline' }}
              >
                {meta.label}
              </Tag>
              <span style={{ fontSize: 12, whiteSpace: 'pre-wrap', wordBreak: 'break-word' }} data-testid={`evolution-issue-timeline-text-${i}`}>
                {e.text}
              </span>
            </div>
          </div>
        );
      })}
    </div>
  );
}

export function EvolutionIssueDrawer({ workspaceId, issue, busy, onClose, onAction, onV5, onPriority, onRequirement, onOpenOpportunity, onOpenProposal, onOpenTab }: {
  workspaceId: string;
  issue: IssueVM | null;
  busy: boolean;
  onClose: () => void;
  onAction: (a: IssueAction) => void;
  onV5: (a: IssueV5Action) => void;
  onPriority: (priority: 'high' | 'normal' | 'low') => void | Promise<void>;
  onRequirement: (text: string) => void | Promise<void>;
  onOpenOpportunity: (opportunityId: string) => void;
  onOpenProposal: (proposalId: string) => void;
  onOpenTab: () => void;
}) {
  const navigate = useNavigate();
  const { token } = theme.useToken();
  const [lines, setLines] = useState<ProjectProgressLine[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [timeline, setTimeline] = useState<IssueTimelineEvent[]>([]);
  const [tlLoading, setTlLoading] = useState(false);
  const [tlError, setTlError] = useState<string | null>(null);
  const [reqOpen, setReqOpen] = useState(false);
  const [reqText, setReqText] = useState('');
  const [reqError, setReqError] = useState<string | null>(null);
  const [reqSaving, setReqSaving] = useState(false);
  const issueId = issue?.id ?? null;
  const taskId = issue?.taskId ?? null;
  const updatedAt = issue?.updatedAt ?? 0;

  const load = useCallback(
    async (tid: string) => {
      setLoading(true);
      setError(null);
      try {
        setLines(await projectWorkerRecent(workspaceId, tid, 5));
      } catch (e) {
        setLines([]);
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setLoading(false);
      }
    },
    [workspaceId],
  );

  // 打开事项时拉一次最近进展（契约 §9：project_worker_recent 默认 5 条）
  useEffect(() => {
    if (taskId) void load(taskId);
    else setLines([]);
  }, [issueId, taskId, load]);

  // 事件流转：事项打开 / 事项有更新（updatedAt 变）时重拉
  useEffect(() => {
    if (!issueId) {
      setTimeline([]);
      return;
    }
    let cancelled = false;
    setTlLoading(true);
    setTlError(null);
    void projectIssueTimeline(workspaceId, issueId, 200)
      .then((evs) => {
        if (!cancelled) setTimeline(evs);
      })
      .catch((e) => {
        if (!cancelled) {
          setTimeline([]);
          setTlError(e instanceof Error ? e.message : String(e));
        }
      })
      .finally(() => {
        if (!cancelled) setTlLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [workspaceId, issueId, updatedAt]);

  // 切事项时收起上一张的要求弹框
  useEffect(() => {
    setReqOpen(false);
    setReqText('');
    setReqError(null);
  }, [issueId]);

  const submitRequirement = async () => {
    const t = reqText.trim();
    if (!t) {
      setReqError('写一句要补充的要求');
      return;
    }
    setReqSaving(true);
    setReqError(null);
    try {
      await onRequirement(t);
      setReqOpen(false);
      setReqText('');
    } catch (e) {
      setReqError(e instanceof Error ? e.message : String(e));
    } finally {
      setReqSaving(false);
    }
  };

  const reqs = issue?.requirements ?? [];
  const steps = issue?.plan?.steps ?? [];
  const tasks = issue?.tasks ?? [];

  const onV5WithModal = (a: IssueV5Action) => {
    if (a === 'requirement') {
      setReqText('');
      setReqError(null);
      setReqOpen(true);
      return;
    }
    onV5(a);
  };

  return (
    <Drawer
      open={issue !== null}
      width={680}
      title={
        issue ? (
          <Space size={8} wrap>
            <span>{issue.title}</span>
            <Tag style={{ marginInlineEnd: 0 }}>{issue.id}</Tag>
            {/* 2026-12-31：实时态单独一条（处理中/评估中） */}
            <LiveBadge live={issue.live} testId={`evolution-issue-drawer-live-${issue.id}`} />
            <Tag color={issue.stageColor} style={{ marginInlineEnd: 0 }}>{issue.stageText}</Tag>
            {/* D57：事项会话是该事项唯一的对话；左栏也能看到它了，这里给一个直达入口 */}
            {issue.sessionId ? (
              <Button
                size="small"
                variant="secondary"
                data-testid={`evolution-issue-process-${issue.id}`}
                onClick={() => navigate(`/agent/s/${issue.sessionId}`)}
              >
                <MonitorPlay size={13} style={{ marginRight: 4 }} />
                打开会话
              </Button>
            ) : null}
          </Space>
        ) : ''
      }
      onClose={onClose}
      destroyOnClose
      footer={issue ? <IssueActionBar vm={issue} busy={busy} onAction={onAction} onV5={onV5WithModal} /> : null}
    >
      {issue ? (
        <div data-testid="evolution-issue-drawer">
          {/* ① 现在 / 下一步：状态 + 优先级 + 下一步 + 卡在哪 */}
          <div
            data-testid="evolution-issue-drawer-state"
            style={{
              border: `1px solid ${token.colorBorderSecondary}`,
              borderRadius: 10,
              padding: '10px 12px',
              marginBottom: 14,
              background: token.colorFillQuaternary,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
              <Typography.Text strong data-testid="evolution-issue-drawer-state-line">{stateLine(issue)}</Typography.Text>
              <div style={{ flex: 1 }} />
              <Space size={6}>
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>优先级</Typography.Text>
                <span data-testid={`evolution-issue-priority-pick-${issue.id}`} style={{ display: 'inline-flex' }}>
                  <Segmented
                    size="small"
                    value={issue.priority}
                    disabled={busy || !issue.v5}
                    options={[
                      { value: 'high', label: '高' },
                      { value: 'normal', label: '中' },
                      { value: 'low', label: '低' },
                    ]}
                    onChange={(v) => {
                      if (v !== issue.priority) void onPriority(v as 'high' | 'normal' | 'low');
                    }}
                  />
                </span>
              </Space>
            </div>
            <div style={{ marginTop: 8, fontSize: 13 }} data-testid="evolution-issue-drawer-next">
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>下一步：</Typography.Text>
              <Typography.Text strong>{issue.nextStep || '（未安排）'}</Typography.Text>
            </div>
            <div style={{ marginTop: 4, fontSize: 12, color: token.colorTextSecondary }} data-testid="evolution-issue-drawer-hint">
              {nextHint(issue)}
            </div>
            <Space size={6} style={{ marginTop: 8 }} wrap>
              {issue.kind ? <Tag style={{ marginInlineEnd: 0 }}>{issue.kind}</Tag> : null}
              {issue.source ? <Tag style={{ marginInlineEnd: 0 }}>来自 {issue.source}</Tag> : null}
              {issue.autoState !== 'free' ? (
                <Tag color="purple" style={{ marginInlineEnd: 0 }}>
                  {issue.autoState === 'confirm' ? '走关键节点要先问你' : '先不做（已停手）'}
                </Tag>
              ) : null}
              {issue.updatedAt ? (
                <Typography.Text type="secondary" style={{ fontSize: 11 }}>更新于 {fmtTime(issue.updatedAt)}</Typography.Text>
              ) : null}
            </Space>
            {issue.pauseReason ? (
              <div style={{ marginTop: 6, fontSize: 13 }} data-testid="evolution-issue-drawer-pause-reason">
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>暂停原因：</Typography.Text>
                {issue.pauseReason}
              </div>
            ) : null}
            {issue.summary ? (
              <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginTop: 6, marginBottom: 0 }}>
                {issue.summary}
              </Typography.Paragraph>
            ) : null}
          </div>

          {/* ② 阶段流转 stepper */}
          <PhaseStepper vm={issue} />

          {/* ③ 事件流转（关键事件时间线） */}
          <Section
            title={`事件流转（${timeline.length}）`}
            testId="evolution-issue-drawer-timeline"
            extra={
              <Button
                size="small"
                variant="text"
                icon={<RefreshCw size={12} />}
                loading={tlLoading}
                onClick={() => {
                  if (issueId) void projectIssueTimeline(workspaceId, issueId, 200).then(setTimeline).catch((e) => setTlError(e instanceof Error ? e.message : String(e)));
                }}
                data-testid="evolution-issue-timeline-refresh"
                title="重新读取事件流转"
              >
                刷新
              </Button>
            }
          >
            {tlError ? <Alert type="error" showIcon message={tlError} style={{ marginBottom: 6 }} /> : null}
            {tlLoading && timeline.length === 0 ? (
              <Spin size="small" />
            ) : timeline.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }} data-testid="evolution-issue-timeline-empty">
                还没有事件记录——事项被处理时（建任务 / 流转阶段 / 补充要求 / 用户指令 / 决策卡）这里会一条条记下来。
              </Typography.Text>
            ) : (
              <TimelineList events={timeline} />
            )}
          </Section>

          {/* ④ 执行进展：project_worker_recent 最近 5 条 */}
          <Section
            title="执行进展"
            testId="evolution-issue-drawer-progress"
            extra={
              <Button
                size="small"
                variant="text"
                icon={<RefreshCw size={12} />}
                loading={loading}
                disabled={!taskId}
                onClick={() => taskId && void load(taskId)}
                data-testid="evolution-issue-progress-refresh"
                title="重新读取最近进展"
              >
                刷新
              </Button>
            }
          >
            {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 6 }} /> : null}
            {!taskId ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>还没有任务在跑。</Typography.Text>
            ) : loading && lines.length === 0 ? (
              <Spin size="small" />
            ) : lines.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>（暂无进展记录）</Typography.Text>
            ) : (
              <Space direction="vertical" size={2} style={{ width: '100%' }}>
                {lines.map((l, i) => (
                  <div key={`${l.at}-${i}`} data-testid={`evolution-issue-progress-line-${i}`} style={{ display: 'flex', gap: 8, fontSize: 12 }}>
                    <Typography.Text type="secondary" style={{ flexShrink: 0 }}>{fmtTime(l.at)}</Typography.Text>
                    <Tag style={{ marginInlineEnd: 0, flexShrink: 0 }}>{l.kind}</Tag>
                    <span style={{ flex: 1, minWidth: 0, whiteSpace: 'pre-wrap' }}>{l.text}</span>
                  </div>
                ))}
              </Space>
            )}
          </Section>

          {/* 用户要求（追加式；consumed=已被计划消化） */}
          <Section
            title={`用户要求（${reqs.length}）`}
            testId="evolution-issue-drawer-requirements"
            extra={
              issue.v5 && issue.stage !== 'cancelled' ? (
                <Button
                  size="small"
                  variant="text"
                  icon={<MessageSquarePlus size={12} />}
                  disabled={busy}
                  onClick={() => {
                    setReqText('');
                    setReqError(null);
                    setReqOpen(true);
                  }}
                  data-testid={`evolution-issue-add-req-inline-${issue.id}`}
                >
                  补一条
                </Button>
              ) : null
            }
          >
            {reqs.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>还没有补充要求。</Typography.Text>
            ) : (
              <Space direction="vertical" size={4} style={{ width: '100%' }}>
                {reqs.map((r, i) => (
                  <div key={`${r.at}-${i}`} data-testid={`evolution-issue-requirement-${i}`} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 13 }}>
                    <Tag color={r.consumed ? 'green' : 'gold'} style={{ marginInlineEnd: 0, flexShrink: 0 }} data-testid={`evolution-issue-requirement-${i}-flag`}>
                      {r.consumed ? '已消化' : '待消化'}
                    </Tag>
                    <span style={{ flex: 1, minWidth: 0 }}>{r.text}</span>
                    <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0 }}>{fmtTime(r.at)}</Typography.Text>
                  </div>
                ))}
              </Space>
            )}
          </Section>

          {/* 解决计划：勾选态（done=绿勾 / doing=进行中 / todo=空框） */}
          <Section title={`解决计划（${steps.length} 步）`} testId="evolution-issue-drawer-plan">
            {steps.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>负责人还没给出解决计划。</Typography.Text>
            ) : (
              <Space direction="vertical" size={4} style={{ width: '100%' }}>
                {steps.map((s) => (
                  <div key={s.id} data-testid={`evolution-issue-plan-step-${s.id}`} data-status={s.status} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 13 }}>
                    <PlanStepIcon status={s.status} />
                    <span style={{ flex: 1, minWidth: 0, textDecoration: s.status === 'done' ? 'line-through' : undefined, opacity: s.status === 'done' ? 0.65 : 1 }}>
                      {s.title}
                    </span>
                  </div>
                ))}
              </Space>
            )}
          </Section>

          {/* 任务（queue 定义层 + claim 运行态） */}
          {tasks.length ? (
            <Section title={`任务（${tasks.length}）`} testId="evolution-issue-drawer-tasks">
              <Space direction="vertical" size={4} style={{ width: '100%' }}>
                {tasks.map((t) => {
                  const claim = issue.claims.find((c) => c.taskId === t.id);
                  const st = TASK_STATUS_META[t.status] ?? { text: t.status, color: 'default' };
                  const cs = claim ? CLAIM_STATE_META[claim.state] : null;
                  return (
                    <div key={t.id} data-testid={`evolution-issue-task-${t.id}`} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 12 }}>
                      <Typography.Text type="secondary" style={{ fontFamily: 'monospace', flexShrink: 0 }}>{t.id}</Typography.Text>
                      <Tag color={st.color} style={{ marginInlineEnd: 0 }}>{st.text}</Tag>
                      {cs ? <Tag color={cs.color} style={{ marginInlineEnd: 0 }} data-testid={`evolution-issue-task-claim-${t.id}`}>{cs.text}</Tag> : null}
                      <span style={{ flex: 1, minWidth: 0 }}>{t.goal || t.kind}</span>
                    </div>
                  );
                })}
              </Space>
            </Section>
          ) : null}

          {/* 关联：v4 的对象继续可挂 */}
          {issue.refs.opportunityId || issue.refs.proposalId || issue.refs.decisionId ? (
            <Section title="关联" testId="evolution-issue-drawer-links">
              <Space size={6} wrap>
                {issue.refs.opportunityId ? (
                  <Button size="small" variant="secondary" onClick={() => onOpenOpportunity(issue.refs.opportunityId as string)} data-testid="evolution-issue-link-opportunity">
                    机会 {issue.refs.opportunityId}
                  </Button>
                ) : null}
                {issue.refs.proposalId ? (
                  <Button size="small" variant="secondary" onClick={() => onOpenProposal(issue.refs.proposalId as string)} data-testid="evolution-issue-link-proposal">
                    提案 {issue.refs.proposalId}
                  </Button>
                ) : null}
                {issue.refs.decisionId ? (
                  <Button size="small" variant="secondary" onClick={onOpenTab} data-testid="evolution-issue-link-decision">
                    决策 {issue.refs.decisionId}
                  </Button>
                ) : null}
              </Space>
            </Section>
          ) : null}
        </div>
      ) : null}

      {/* 补充要求：加到事项的要求列表并送进它的事项会话 */}
      <Modal
        open={reqOpen}
        title={`补充要求：${issue?.id ?? ''}「${issue?.title ?? ''}」`}
        okText="提交"
        okButtonProps={{ loading: reqSaving, 'data-testid': 'evolution-issue-req-ok' }}
        cancelText="取消"
        onCancel={() => {
          if (!reqSaving) setReqOpen(false);
        }}
        onOk={() => void submitRequirement()}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
          补充的要求会写进这张事项的要求列表，并直接送进它的事项会话——负责人和会话下一轮都能看到。
        </Typography.Paragraph>
        <Input.TextArea
          data-testid="evolution-issue-req-input"
          rows={3}
          autoSize={{ minRows: 2, maxRows: 6 }}
          placeholder="例如：超时时间改成可配置，默认 5 秒"
          value={reqText}
          disabled={reqSaving}
          onChange={(e) => {
            setReqText(e.target.value);
            if (reqError) setReqError(null);
          }}
        />
        {reqError ? <Alert type="error" showIcon message={reqError} style={{ marginTop: 8 }} /> : null}
      </Modal>
    </Drawer>
  );
}
