/**
 * 全览 Tab = Dashboard（D57 v4 契约 §3）：事项视图四区 + 常驻助手会话。
 * - 顶部状态条（常显）：运行中「● {role} · 第 N 步 · {工具}」/ 休眠「○ 下次 X 后 · {原因}」/
 *   等你定夺「⏸ D-xxx」/ 出错红；右侧「立即唤醒 / 暂停」
 * - 巡检建议条：「巡检建议 N 条 ▸」展开，每条「采纳为机会」「忽略」（evolution_suggest_decide）
 * - 四区：需要你决定（awaiting_user）/ 正在推进（其余活动态）/ 最近成果（done，默认折叠前 5 条；
 *   cancelled 折进「已结束」再折一层）/ 助手对话（底部常驻会话流）
 * - 事项卡：priority 小标 + 标题 + 四格流水线（调研·方案·实施·验证）+ nextAction + 一句话 summary
 *   + 按 actions 出钮；点开复用现有机会抽屉 / 提案抽屉 / 决策卡
 * - 数据：detail.issues（壳侧派生，契约 §1）；底部对话流 = residentSessionId 当普通 agent 会话
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Alert, DatePicker, Input, Modal, Space, Tag, Typography, theme } from 'antd';
import type { TextAreaRef } from 'antd/es/input/TextArea';
import { Check, ChevronDown, ChevronRight, Pause, Play, Send, Zap } from 'lucide-react';
import dayjs from 'dayjs';
import { Button } from '../../../../shared/ui/Button';
import { useAgentStore } from '../../store/agent';
import { useEvolutionStore } from '../../store/evolution';
import type {
  EvolutionDetail,
  IssueAction,
  IssueProgress,
  IssueStage,
  IssueView,
  ProposalMeta,
  RoundRecord,
  Suggestion,
  TraceItem,
} from '../../bridge/evolution';
import { AgentStreamView } from '../stream/AgentStreamView';
import { EvolutionOpportunityDrawer } from './EvolutionOpportunityDrawer';
import { EvoCard as Card, ImplementInfo, StatusDot, clip, fmtDuration, fmtRelative, lastRoundText } from './shared';

export type OverviewTab = 'proposals' | 'decisions' | 'knowledge';

/** 进行中轮次：rounds 里最新一条 finished=false */
function activeRoundOf(d: EvolutionDetail): RoundRecord | undefined {
  return d.rounds.find((r) => !r.finished) ?? (d.project.activeRoundId ? d.rounds.find((r) => r.id === d.project.activeRoundId) : undefined);
}

/** v2.2 §5.3 进度：「第 N 步 · {最近工具}」（从 trace 按来源聚合；runId=null 为主负责人） */
function agentProgressOf(trace: TraceItem[], runId: string | null): { steps: number; tool: string | null } {
  let steps = 0;
  let tool: string | null = null;
  for (const t of trace) {
    if (t.runId !== runId || t.kind !== 'tool_call') continue;
    steps += 1;
    if (t.tool) tool = t.tool;
  }
  return { steps, tool };
}

const CHAT_HEIGHT_KEY = 'bbc:evo-chat-height';
const CHAT_HEIGHT_DEFAULT = 280;
function readChatHeight(): number {
  try {
    const v = Number(localStorage.getItem(CHAT_HEIGHT_KEY));
    return v >= 120 ? v : CHAT_HEIGHT_DEFAULT;
  } catch {
    return CHAT_HEIGHT_DEFAULT;
  }
}

// ───────────────────────── 状态条 ─────────────────────────

function StatusBar({ detail, busy, onWake, onPause, onResume, onCancel, onSetWakeup, onOpenTab }: {
  detail: EvolutionDetail;
  busy: boolean;
  onWake: () => void;
  onPause: () => void;
  onResume: () => void;
  onCancel: () => void;
  onSetWakeup: (at: number) => void;
  onOpenTab: (t: OverviewTab) => void;
}) {
  const { token } = theme.useToken();
  const trace = useEvolutionStore((s) => s.trace);
  const p = detail.project;
  const running = p.status === 'running' || p.status === 'initializing';
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => setTick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [running]);
  void tick;

  const activeRound = activeRoundOf(detail);
  const roundNo = detail.rounds.length;
  const pending = detail.decisions.filter((d) => d.status === 'pending');
  const finalCount = detail.state.proposals.filter((x) => x.status === 'final').length;
  const main = agentProgressOf(trace, null);
  const dot = (color: string) => <span style={{ display: 'inline-block', width: 8, height: 8, borderRadius: '50%', background: color, flexShrink: 0 }} />;

  let line: ReactNode;
  let color = token.colorText;
  if (running) {
    color = token.colorSuccess;
    line = p.status === 'initializing'
      ? <span>负责人 · 正在认识项目 · 已运行 {activeRound ? fmtDuration(Date.now() - activeRound.startedAt) : '—'}</span>
      : <span>负责人 · {main.steps ? `第 ${main.steps} 步${main.tool ? ` · ${main.tool}` : ''}` : '思考中'} · 第 {roundNo} 轮 · 已运行 {activeRound ? fmtDuration(Date.now() - activeRound.startedAt) : '—'}</span>;
  } else if (p.status === 'sleeping') {
    color = token.colorTextQuaternary;
    const nw = p.nextWakeup;
    line = nw?.mode === 'on_decision'
      ? <span>下次：等决策后继续</span>
      : <span>下次 {nw?.at ? fmtRelative(nw.at) : '未安排'}{nw?.reason ? ` · ${nw.reason}` : ''}</span>;
  } else if (p.status === 'waiting_event') {
    color = token.colorWarning;
    const first = pending[0];
    line = (
      <span>
        等你定夺
        {first ? (
          <>
            {' '}<a onClick={() => onOpenTab('decisions')} data-testid="evolution-status-decision">{first.id}「{clip(first.title, 30)}」</a>
            {pending.length > 1 ? <Typography.Text type="secondary"> +{pending.length - 1}</Typography.Text> : null}
          </>
        ) : '（没有待定夺的决策，可点「立即唤醒」继续）'}
      </span>
    );
  } else if (p.status === 'paused') {
    color = token.colorWarning;
    line = <span>已暂停 · 负责人不会自动醒来</span>;
  } else if (p.status === 'error') {
    color = token.colorError;
    line = <span style={{ color: token.colorError }}>上一轮出错：{clip(lastRoundText(p.lastRound), 80)}</span>;
  } else {
    line = <span>{p.status}</span>;
  }

  return (
    <div
      data-testid="evolution-status-bar"
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 10, padding: '8px 14px', marginBottom: 10, display: 'flex', alignItems: 'center', gap: 12 }}
    >
      <div style={{ flex: 1, minWidth: 0, fontSize: 13 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {running ? <StatusDot status={p.status} /> : dot(color)}
          <Typography.Text data-testid="evolution-status-line" strong={running || p.status === 'error'} style={{ flex: 1, minWidth: 0 }}>
            {line}
          </Typography.Text>
        </div>
        {running && activeRound?.agents?.length ? (
          <Space direction="vertical" size={2} style={{ marginTop: 4 }}>
            {activeRound.agents.map((a) => {
              const prog = agentProgressOf(trace, a.runId);
              return (
                <Typography.Text key={a.runId} type="secondary" style={{ fontSize: 12 }} data-testid={`evolution-running-agent-${a.runId}`}>
                  ● {a.role || a.kind} · {prog.steps ? `第 ${prog.steps} 步${prog.tool ? ` · ${prog.tool}` : ''}` : '刚派出'}
                </Typography.Text>
              );
            })}
          </Space>
        ) : null}
        {p.status === 'sleeping' ? (
          <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }} data-testid="evolution-status-last">
            上次：{lastRoundText(p.lastRound)}
            {p.nextWakeup?.focus ? ` · 重点：${clip(p.nextWakeup.focus, 40)}` : ''}
          </Typography.Text>
        ) : null}
        <Space size={8} style={{ marginTop: 4 }} wrap>
          {pending.length ? (
            <Tag color="orange" style={{ cursor: 'pointer', marginInlineEnd: 0 }} onClick={() => onOpenTab('decisions')} data-testid="evolution-status-pending">
              待你定夺 {pending.length}
            </Tag>
          ) : null}
          {finalCount ? (
            <Tag color="purple" style={{ cursor: 'pointer', marginInlineEnd: 0 }} onClick={() => onOpenTab('proposals')} data-testid="evolution-status-final">
              待定夺提案 {finalCount}
            </Tag>
          ) : null}
        </Space>
      </div>
      <Space size={4} style={{ flexShrink: 0 }}>
        {p.status === 'sleeping' && p.nextWakeup?.mode !== 'on_decision' ? (
          <DatePicker
            showTime
            size="small"
            value={p.nextWakeup?.at ? dayjs(p.nextWakeup.at) : undefined}
            disabledDate={(d) => d.isBefore(dayjs().startOf('day'))}
            onChange={(v) => {
              const at = v?.valueOf();
              if (at) onSetWakeup(at);
            }}
            placeholder="修改时间"
          />
        ) : null}
        {p.status === 'sleeping' || p.status === 'waiting_event' || p.status === 'error' ? (
          <Button size="small" icon={<Zap size={13} />} disabled={busy} onClick={onWake} data-testid="evolution-wake-now">
            立即唤醒
          </Button>
        ) : null}
        {running ? (
          <Button size="small" variant="secondary" danger disabled={busy} onClick={onCancel} data-testid="evolution-cancel-round">
            停止本轮
          </Button>
        ) : null}
        {p.status === 'paused' ? (
          <Button size="small" icon={<Play size={13} />} disabled={busy} onClick={onResume} data-testid="evolution-resume">
            恢复
          </Button>
        ) : !running ? (
          <Button size="small" variant="secondary" icon={<Pause size={13} />} disabled={busy} onClick={onPause} data-testid="evolution-pause">
            暂停
          </Button>
        ) : null}
      </Space>
    </div>
  );
}

// ───────────────────────── 巡检建议条 ─────────────────────────

function SuggestionBar({ workspaceId, suggestions }: { workspaceId: string; suggestions: Suggestion[] }) {
  const suggestDecide = useEvolutionStore((s) => s.suggestDecide);
  const [open, setOpen] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const fresh = suggestions.filter((x) => x.status === 'new');
  const act = async (s: Suggestion, action: 'adopt' | 'ignore') => {
    setBusyId(s.id);
    setError(null);
    try {
      await suggestDecide(workspaceId, s.id, action);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyId(null);
    }
  };
  return (
    <div data-testid="evolution-suggest-bar" style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 10, padding: '6px 14px', marginBottom: 10 }}>
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 6 }} /> : null}
      <a
        data-testid="evolution-suggest-toggle"
        onClick={() => setOpen((v) => !v)}
        style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 13 }}
      >
        {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
        <Typography.Text strong>巡检建议</Typography.Text>
        <Typography.Text type="secondary">{fresh.length} 条</Typography.Text>
        {fresh.length ? '▸' : '（已处理）'}
      </a>
      {open ? (
        <Space direction="vertical" size={6} style={{ width: '100%', marginTop: 8 }} data-testid="evolution-suggest-list">
          {suggestions.map((s) => {
            const done = s.status !== 'new';
            return (
              <div key={s.id} data-testid={`evolution-suggest-${s.id}`} style={{ display: 'flex', gap: 10, alignItems: 'baseline', opacity: done ? 0.6 : 1, fontSize: 13 }}>
                <div style={{ flex: 1, minWidth: 0 }}>
                  <Typography.Text strong>{s.title}</Typography.Text>
                  <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }}>{s.why}</Typography.Text>
                  {done ? <Tag style={{ marginInlineEnd: 0, marginTop: 4 }}>{s.status === 'adopted' ? '已采纳为机会' : '已忽略'}</Tag> : null}
                </div>
                {!done ? (
                  <Space size={4} style={{ flexShrink: 0 }}>
                    <Button size="small" loading={busyId === s.id} onClick={() => void act(s, 'adopt')} data-testid={`evolution-suggest-adopt-${s.id}`}>
                      采纳为机会
                    </Button>
                    <Button size="small" variant="text" disabled={busyId !== null} onClick={() => void act(s, 'ignore')} data-testid={`evolution-suggest-ignore-${s.id}`}>
                      忽略
                    </Button>
                  </Space>
                ) : null}
              </div>
            );
          })}
        </Space>
      ) : null}
    </div>
  );
}

// ───────────────────────── 左栏：计划（提案卡） ─────────────────────────// ───────────────────────── 事项卡（v4 契约 §1） ─────────────────────────

/** 「正在推进」区（合约 §1.1；paused 也归此，它既未完成也未被取消） */
const ACTIVE_STAGES: ReadonlySet<IssueStage> = new Set<IssueStage>([
  'received',
  'investigating',
  'concluded',
  'planning',
  'reviewing',
  'planned',
  'implementing',
  'verifying',
  'paused',
]);

const PIPELINE_STEPS: { key: keyof IssueProgress; label: string }[] = [
  { key: 'research', label: '调研' },
  { key: 'plan', label: '方案' },
  { key: 'implement', label: '实施' },
  { key: 'verify', label: '验证' },
];

/** 四格流水线：done=绿勾 / current=主色实底 / todo=灰框 / none=灰虚线（不适用） */
function Pipeline({ issue }: { issue: IssueView }) {
  const { token } = theme.useToken();
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 2, marginTop: 6 }} data-testid={`evolution-issue-pipeline-${issue.id}`}>
      {PIPELINE_STEPS.map((s, i) => {
        const state = issue.progress?.[s.key] ?? 'todo';
        const color = state === 'done' ? token.colorSuccess : state === 'current' ? token.colorPrimary : token.colorTextQuaternary;
        return (
          <span key={s.key} style={{ display: 'inline-flex', alignItems: 'center', gap: 2 }}>
            <span
              data-testid={`evolution-issue-step-${issue.id}-${s.key}`}
              data-state={state}
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 3,
                padding: '0 6px',
                height: 18,
                borderRadius: 9,
                fontSize: 11,
                border: `1px ${state === 'none' ? 'dashed' : 'solid'} ${state === 'done' || state === 'current' ? color : token.colorBorder}`,
                color: state === 'done' || state === 'current' ? color : token.colorTextQuaternary,
                background: state === 'current' ? token.colorPrimaryBg : 'transparent',
                fontWeight: state === 'current' ? 600 : 400,
              }}
            >
              {state === 'done' ? <Check size={10} /> : null}
              {s.label}
            </span>
            {i < PIPELINE_STEPS.length - 1 ? <span style={{ color: token.colorTextQuaternary, fontSize: 11 }}>›</span> : null}
          </span>
        );
      })}
    </div>
  );
}

function IssueCard({ issue, busy, proposal, onOpen, onAction }: {
  issue: IssueView;
  busy: boolean;
  /** done 且挂提案时补实施信息（分支/测试数） */
  proposal?: ProposalMeta;
  onOpen: () => void;
  onAction: (a: IssueAction) => void;
}) {
  const { token } = theme.useToken();
  const has = (a: IssueAction) => (issue.actions ?? []).includes(a);
  const openable = !!(issue.refs?.opportunityId || issue.refs?.proposalId || issue.refs?.decisionId);
  const proposalId = issue.refs?.proposalId;
  return (
    <div
      data-testid={`evolution-issue-${issue.id}`}
      role={openable ? 'button' : undefined}
      tabIndex={openable ? 0 : undefined}
      onClick={openable ? onOpen : undefined}
      onKeyDown={
        openable
          ? (e) => {
              if (e.key === 'Enter' || e.key === ' ') onOpen();
            }
          : undefined
      }
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 8, padding: '8px 12px', cursor: openable ? 'pointer' : 'default' }}
    >
      <div style={{ display: 'flex', gap: 8, alignItems: 'baseline' }}>
        {issue.priority === 'high' ? (
          <Tag color="red" style={{ marginInlineEnd: 0, flexShrink: 0 }} data-testid={`evolution-issue-priority-${issue.id}`}>高</Tag>
        ) : null}
        <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, flexShrink: 0 }}>{issue.id}</Typography.Text>
        <Typography.Text strong style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: issue.title }}>
          <a
            onClick={(e) => {
              e.stopPropagation();
              if (openable) onOpen();
            }}
            data-testid={`evolution-issue-open-${issue.id}`}
            style={{ color: 'inherit', cursor: openable ? 'pointer' : 'default' }}
          >
            {issue.title}
          </a>
        </Typography.Text>
        <Tag color={issue.stage === 'awaiting_user' ? 'orange' : 'default'} style={{ marginInlineEnd: 0, flexShrink: 0 }}>
          {issue.stageLabel}
        </Tag>
      </div>
      <Pipeline issue={issue} />
      {issue.summary ? (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 4 }} ellipsis={{ tooltip: issue.summary }} data-testid={`evolution-issue-summary-${issue.id}`}>
          {clip(issue.summary, 160)}
        </Typography.Text>
      ) : null}
      <div style={{ display: 'flex', gap: 8, alignItems: 'baseline', marginTop: 4 }}>
        <Typography.Text style={{ fontSize: 12, color: token.colorTextSecondary, flex: 1, minWidth: 0 }} ellipsis={{ tooltip: issue.nextAction }} data-testid={`evolution-issue-next-${issue.id}`}>
          {issue.nextAction}
        </Typography.Text>
        <Space size={4} wrap style={{ flexShrink: 0 }} onClick={(e) => e.stopPropagation()}>
          {has('decide') ? (
            <Button size="small" disabled={busy} onClick={() => onAction('decide')} data-testid={`evolution-issue-decide-${issue.id}`}>
              去定夺
            </Button>
          ) : null}
          {has('implement') && proposalId ? (
            <Button size="small" loading={busy} onClick={() => onAction('implement')} data-testid={`evolution-implement-${proposalId}`}>
              采纳并实施
            </Button>
          ) : null}
          {has('comment') ? (
            <Button size="small" variant="secondary" disabled={busy} onClick={() => onAction('comment')} data-testid={`evolution-issue-comment-${issue.id}`}>
              补充一句
            </Button>
          ) : null}
          {has('reject') ? (
            <Button size="small" variant="text" danger disabled={busy} onClick={() => onAction('reject')} data-testid={`evolution-issue-reject-${issue.id}`}>
              不要这个
            </Button>
          ) : null}
          {has('suggest_accept') ? (
            <Button size="small" loading={busy} onClick={() => onAction('suggest_accept')} data-testid={`evolution-issue-suggest-accept-${issue.id}`}>
              采纳为机会
            </Button>
          ) : null}
          {has('suggest_dismiss') ? (
            <Button size="small" variant="text" disabled={busy} onClick={() => onAction('suggest_dismiss')} data-testid={`evolution-issue-suggest-dismiss-${issue.id}`}>
              忽略
            </Button>
          ) : null}
        </Space>
      </div>
      {proposal?.implement?.length ? (
        <div style={{ marginTop: 6 }}>
          <ImplementInfo p={proposal} />
        </div>
      ) : null}
    </div>
  );
}

/** 一区：标题带计数 + 事项卡列（空区留一句说明） */
function IssueZone({ title, testId, issues, empty, render }: {
  title: ReactNode;
  testId: string;
  issues: IssueView[];
  empty: string;
  render: (i: IssueView) => ReactNode;
}) {
  return (
    <Card title={title} testId={testId}>
      {issues.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 13 }}>{empty}</Typography.Text>
      ) : (
        <Space direction="vertical" size={8} style={{ width: '100%' }}>
          {issues.map(render)}
        </Space>
      )}
    </Card>
  );
}

// ───────────────────────── 底部：常驻会话对话流 ─────────────────────────

function ResidentStream({ workspaceId, residentSessionId, running, busy, onSend }: {
  workspaceId: string;
  residentSessionId: string | null | undefined;
  running: boolean;
  busy: boolean;
  onSend: (text: string) => Promise<void>;
}) {
  const items = useAgentStore((s) => (residentSessionId ? s.streams[residentSessionId] : undefined)) ?? [];
  const loadHistoryIfEmpty = useAgentStore((s) => s.loadHistoryIfEmpty);
  const [height, setHeight] = useState<number>(() => readChatHeight());
  const [text, setText] = useState('');
  const inputRef = useRef<TextAreaRef>(null);
  void workspaceId;

  // 常驻会话当普通 agent 会话：首次挂载拉 history（之后直播事件由 store/agent.ts 按 sessionId 落 streams）
  useEffect(() => {
    if (residentSessionId) void loadHistoryIfEmpty(residentSessionId);
  }, [residentSessionId, loadHistoryIfEmpty]);

  // 拖高（指针事件；落 localStorage）
  const dragRef = useRef<{ y0: number; h0: number } | null>(null);
  const onHandleDown = useCallback((e: React.PointerEvent) => {
    dragRef.current = { y0: e.clientY, h0: height };
    (e.target as HTMLElement).setPointerCapture?.(e.pointerId);
  }, [height]);
  const onHandleMove = useCallback((e: React.PointerEvent) => {
    if (!dragRef.current) return;
    const next = Math.min(Math.max(dragRef.current.h0 + (dragRef.current.y0 - e.clientY), 120), Math.round(window.innerHeight * 0.7));
    setHeight(next);
  }, []);
  const onHandleUp = useCallback(() => {
    if (!dragRef.current) return;
    dragRef.current = null;
    try {
      localStorage.setItem(CHAT_HEIGHT_KEY, String(height));
    } catch {
      /* ignore */
    }
  }, [height]);

  const send = async () => {
    const t = text.trim();
    if (!t) return;
    setText('');
    await onSend(t);
  };

  return (
    <div data-testid="evolution-resident-stream" style={{ display: 'flex', flexDirection: 'column', marginTop: 4 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 4 }}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>与负责人对话（常驻会话{residentSessionId ? '' : '尚未建立：首次唤醒后出现'}）</Typography.Text>
      </div>
      <div
        data-testid="evolution-resident-stream-body"
        style={{ height, overflow: 'auto', border: '1px solid rgba(127,127,127,0.2)', borderRadius: 10, padding: '8px 12px', background: 'rgba(127,127,127,0.04)' }}
      >
        {residentSessionId ? (
          <AgentStreamView items={items} onRespond={() => undefined} active={running} sessionId={residentSessionId} />
        ) : (
          <Typography.Text type="secondary" style={{ fontSize: 13, display: 'block', padding: 12 }}>还没有对话记录。</Typography.Text>
        )}
      </div>
      <div
        data-testid="evolution-chat-resize"
        onPointerDown={onHandleDown}
        onPointerMove={onHandleMove}
        onPointerUp={onHandleUp}
        onPointerCancel={onHandleUp}
        style={{ height: 8, cursor: 'ns-resize', display: 'flex', alignItems: 'center', justifyContent: 'center', touchAction: 'none' }}
      >
        <span style={{ width: 36, height: 2, borderRadius: 1, background: 'rgba(127,127,127,0.35)' }} />
      </div>
      <div style={{ display: 'flex', gap: 8, alignItems: 'flex-end' }} data-testid="evolution-chat-input">
        <Input.TextArea
          ref={inputRef}
          data-testid="evolution-chat-textarea"
          rows={2}
          autoSize={{ minRows: 1, maxRows: 5 }}
          placeholder={running ? '对负责人说…（运行中：作为补充指令注入本轮）' : '对负责人说…'}
          value={text}
          disabled={busy}
          onChange={(e) => setText(e.target.value)}
          onPressEnter={(e) => {
            if (!e.shiftKey) {
              e.preventDefault();
              void send();
            }
          }}
        />
        <Button variant="primary" icon={<Send size={14} />} loading={busy} disabled={!text.trim()} onClick={() => void send()} data-testid="evolution-chat-send">
          发送
        </Button>
      </div>
    </div>
  );
}

// ───────────────────────── Dashboard ─────────────────────────

export function EvolutionOverview({ detail, onOpenTab, onOpenProposal }: {
  detail: EvolutionDetail;
  onOpenTab: (t: OverviewTab) => void;
  onOpenProposal: (id: string) => void;
}) {
  const chat = useEvolutionStore((s) => s.chat);
  const wakeNow = useEvolutionStore((s) => s.wakeNow);
  const pause = useEvolutionStore((s) => s.pause);
  const resume = useEvolutionStore((s) => s.resume);
  const setWakeup = useEvolutionStore((s) => s.setWakeup);
  const cancelRound = useEvolutionStore((s) => s.cancelRound);
  const rejectProposal = useEvolutionStore((s) => s.rejectProposal);
  const rejectOpportunity = useEvolutionStore((s) => s.rejectOpportunity);
  const suggestDecide = useEvolutionStore((s) => s.suggestDecide);
  const implement = useEvolutionStore((s) => s.implement);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 机会抽屉
  const [oppId, setOppId] = useState<string | null>(null);
  // 「最近成果」默认折叠（只展开前 5 条）；「已结束」（cancelled）再折一层
  const [doneOpen, setDoneOpen] = useState(false);
  const [endedOpen, setEndedOpen] = useState(false);
  // 「不要这个」理由框（提案 / 机会同一个框，按 kind 落不同命令）
  const [rejectFor, setRejectFor] = useState<{ kind: 'proposal' | 'opportunity'; id: string; title: string } | null>(null);
  const [rejectReason, setRejectReason] = useState('');
  const [rejectError, setRejectError] = useState<string | null>(null);

  const p = detail.project;
  const running = p.status === 'running' || p.status === 'initializing';

  const run = (fn: () => Promise<unknown>) => async () => {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const proposals = useMemo(
    () =>
      [...detail.state.proposals].sort((a, b) => {
        const rank = (s: ProposalMeta['status']) => (s === 'final' ? 0 : s === 'implemented' ? 1 : s === 'rejected' ? 3 : 2);
        const ra = rank(a.status);
        const rb = rank(b.status);
        if (ra !== rb) return ra - rb;
        return (b.updatedAt ?? 0) - (a.updatedAt ?? 0);
      }),
    [detail.state.proposals],
  );
  const opps = useMemo(() => detail.state.opportunities, [detail.state.opportunities]);
  const suggestions = detail.suggestions ?? [];
  const opp = oppId ? opps.find((o) => o.id === oppId) ?? null : null;
  const vision = p.vision?.trim();

  // 四区分组（合约 §1.1：壳不返回分区，前端按 stage 归；priority high 先 → updatedAt 降序）
  const issues = useMemo(() => {
    const prio = { high: 0, normal: 1, low: 2 } as const;
    return [...(detail.issues ?? [])].sort((a, b) => (prio[a.priority] ?? 1) - (prio[b.priority] ?? 1) || (b.updatedAt ?? 0) - (a.updatedAt ?? 0));
  }, [detail.issues]);
  const awaiting = issues.filter((i) => i.stage === 'awaiting_user');
  const active = issues.filter((i) => ACTIVE_STAGES.has(i.stage));
  const done = issues.filter((i) => i.stage === 'done');
  const ended = issues.filter((i) => i.stage === 'cancelled');

  /** 点事项卡：机会→抽屉，提案→提案页，决策→决策页（契约 §3） */
  const openIssue = (i: IssueView) => {
    if (i.refs?.opportunityId && opps.some((o) => o.id === i.refs.opportunityId)) setOppId(i.refs.opportunityId);
    else if (i.refs?.proposalId) onOpenProposal(i.refs.proposalId);
    else if (i.refs?.decisionId) onOpenTab('decisions');
    else if (i.refs?.opportunityId) setOppId(i.refs.opportunityId);
  };

  const onIssueAction = (i: IssueView) => (a: IssueAction) => {
    switch (a) {
      case 'decide':
        onOpenTab('decisions');
        return;
      case 'comment':
        openIssue(i);
        return;
      case 'implement':
        if (i.refs?.proposalId) void run(() => implement(p.workspaceId, i.refs.proposalId as string))();
        return;
      case 'reject':
        setRejectReason('');
        setRejectError(null);
        setRejectFor(
          i.refs?.proposalId
            ? { kind: 'proposal', id: i.refs.proposalId, title: i.title }
            : { kind: 'opportunity', id: i.refs?.opportunityId ?? i.id, title: i.title },
        );
        return;
      case 'suggest_accept':
      case 'suggest_dismiss':
        if (i.refs?.suggestionId) void run(() => suggestDecide(p.workspaceId, i.refs.suggestionId as string, a === 'suggest_accept' ? 'adopt' : 'ignore'))();
        return;
    }
  };

  const renderIssue = (i: IssueView) => (
    <IssueCard
      key={i.id}
      issue={i}
      busy={busy}
      proposal={i.refs?.proposalId ? proposals.find((x) => x.id === i.refs.proposalId) : undefined}
      onOpen={() => openIssue(i)}
      onAction={onIssueAction(i)}
    />
  );

  const submitReject = async () => {
    if (!rejectFor) return;
    const reason = rejectReason.trim();
    if (!reason) {
      setRejectError('请写一下理由——它会进「已否决清单」，负责人据此不再提同方向');
      return;
    }
    setBusy(true);
    setRejectError(null);
    try {
      if (rejectFor.kind === 'proposal') await rejectProposal(p.workspaceId, rejectFor.id, reason);
      else await rejectOpportunity(p.workspaceId, rejectFor.id, reason);
      setRejectFor(null);
    } catch (e) {
      setRejectError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div data-testid="evolution-tab-overview">
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 10 }} /> : null}

      <StatusBar
        detail={detail}
        busy={busy}
        onWake={() => void run(() => wakeNow(p.workspaceId))()}
        onPause={() => void run(() => pause(p.workspaceId))()}
        onResume={() => void run(() => resume(p.workspaceId))()}
        onCancel={() => void run(() => cancelRound(p.workspaceId))()}
        onSetWakeup={(at) => void run(() => setWakeup(p.workspaceId, at))()}
        onOpenTab={onOpenTab}
      />

      {vision ? (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 10 }} ellipsis={{ tooltip: vision }} data-testid="evolution-vision">
          愿景：{vision}
          <a style={{ marginLeft: 8 }} onClick={() => onOpenTab('knowledge')}>调整</a>
        </Typography.Text>
      ) : null}

      {suggestions.length ? <SuggestionBar workspaceId={p.workspaceId} suggestions={suggestions} /> : null}

      <div data-testid="evolution-issues">
        <IssueZone
          testId="evolution-zone-awaiting"
          title={`需要你决定（${awaiting.length}）`}
          issues={awaiting}
          empty="没有等你拍板的事。"
          render={renderIssue}
        />
        <IssueZone
          testId="evolution-zone-active"
          title={`正在推进（${active.length}）`}
          issues={active}
          empty="手上没有在推进的事——负责人醒来后会自己找事。"
          render={renderIssue}
        />
        <Card
          testId="evolution-zone-done"
          title={`最近成果（${done.length}）${ended.length ? ` · 已结束 ${ended.length}` : ''}`}
          extra={
            done.length || ended.length ? (
              <a data-testid="evolution-done-toggle" onClick={() => setDoneOpen((v) => !v)} style={{ fontSize: 12 }}>
                {doneOpen ? '收起' : '展开'}
              </a>
            ) : null
          }
        >
          {done.length === 0 && ended.length === 0 ? (
            <Typography.Text type="secondary" style={{ fontSize: 13 }}>还没有已完成的事。</Typography.Text>
          ) : !doneOpen ? (
            <Typography.Text type="secondary" style={{ fontSize: 12 }} data-testid="evolution-done-hint">
              默认折叠（展开看前 5 条成果）
            </Typography.Text>
          ) : (
            <Space direction="vertical" size={8} style={{ width: '100%' }}>
              {done.slice(0, 5).map(renderIssue)}
              {ended.length ? (
                <a data-testid="evolution-ended-toggle" onClick={() => setEndedOpen((v) => !v)} style={{ fontSize: 12 }}>
                  {endedOpen ? '收起已结束' : `已结束（${ended.length}）▸`}
                </a>
              ) : null}
              {endedOpen ? ended.map(renderIssue) : null}
            </Space>
          )}
        </Card>
      </div>

      <ResidentStream
        workspaceId={p.workspaceId}
        residentSessionId={p.residentSessionId}
        running={running}
        busy={busy}
        onSend={async (t) => {
          setBusy(true);
          try {
            await chat(p.workspaceId, t);
          } finally {
            setBusy(false);
          }
        }}
      />

      <EvolutionOpportunityDrawer
        workspaceId={p.workspaceId}
        workspacePath={p.workspacePath}
        opp={opp}
        proposals={proposals}
        onClose={() => setOppId(null)}
        onOpenProposal={(id) => {
          setOppId(null);
          onOpenProposal(id);
        }}
        onChat={(t) => chat(p.workspaceId, t)}
      />

      <Modal
        open={rejectFor !== null}
        title="这个方向不对——告诉负责人为什么"
        okText="确认拒绝"
        okButtonProps={{ danger: true, loading: busy, 'data-testid': 'evolution-plan-reject-ok' }}
        cancelText="再想想"
        onCancel={() => {
          if (!busy) setRejectFor(null);
        }}
        onOk={() => void submitReject()}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
          {rejectFor?.id}「{rejectFor?.title}」——理由会进「已否决清单」，负责人据此不再提同方向的提案。
        </Typography.Paragraph>
        <Input.TextArea
          data-testid="evolution-plan-reject-reason"
          rows={3}
          value={rejectReason}
          disabled={busy}
          onChange={(e) => {
            setRejectReason(e.target.value);
            if (rejectError) setRejectError(null);
          }}
        />
        {rejectError ? <Alert type="error" showIcon message={rejectError} style={{ marginTop: 8 }} /> : null}
      </Modal>
    </div>
  );
}
