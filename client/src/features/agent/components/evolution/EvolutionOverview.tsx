/**
 * 全览 Tab = Dashboard（D57 v5 契约 §9）：事项视图四区 + 常驻助手会话。
 * - 顶部状态条（常显）：运行中「● {role} · 第 N 步 · {工具}」/ 休眠「○ 下次 X 后 · {原因}」/
 *   等你定夺「⏸ D-xxx」/ 出错红；右侧「立即唤醒 / 暂停」
 * - 巡检建议条：「巡检建议 N 条 ▸」展开，每条「采纳为机会」「忽略」（evolution_suggest_decide）
 * - 四区：需要你决定（waiting_decision / needs_human）/ 正在推进 / 最近成果（done·accepted，默认折叠前 5 条；
 *   cancelled 折进「已结束」再折一层）/ 助手对话（底部常驻会话流）
 * - 事项卡：priority 小标 + 标题 + 三维状态（stage · runState · outcome）+ 四格流水线（调研·方案·实施·验证）
 *   + 一句话 summary + nextStep + 最近进展（运行中任务取最近 5 条）+ 动作条；点标题进事项详情抽屉
 * - 批量调整（M5）：事项卡左上 checkbox 多选（已终态 done/accepted/cancelled 不可选）→ 顶部「已选 N 项」
 *   工具条（暂停 / 恢复 / 关闭 / 取消选择）→ 逐个调已有的 project_issue_* 指令，完成后重拉事项
 * - 数据：事项全量由页面经 useProjectIssues 统一持有（与「全部事项」页同一份，project_issues，
 *   命令不存在时回落 evolution_get 的 issues），本组件只渲染
 * - 底部对话流 = residentSessionId 当普通 agent 会话
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Alert, Checkbox, DatePicker, Input, Modal, Space, Tag, Typography, message, theme } from 'antd';
import { Check, ChevronDown, ChevronRight, MonitorPlay, Pause, Play, Power, Zap } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import dayjs from 'dayjs';
import { Button } from '../../../../shared/ui/Button';
import { composerDisabledFor, draftKeyForSession, useAgentStore, type StreamItem } from '../../store/agent';
import type { AttachmentPayload } from '../../bridge/types';
import { useEvolutionStore } from '../../store/evolution';
import {
  projectIssueClose,
  projectIssuePause,
  projectIssueReopen,
  projectIssueResume,
  projectTaskAdjust,
  projectTaskStop,
  projectWorkerRecent,
  type EvolutionDetail,
  type IssueAction,
  type IssueProgress,
  type ProjectProgressLine,
  type ProposalMeta,
  type RoundRecord,
  type Suggestion,
  type TraceItem,
} from '../../bridge/evolution';
import { AgentStreamView } from '../stream/AgentStreamView';
import { Composer } from '../Composer';
import { GateDock, type GateItem } from '../GateDock';
import type { PermissionDecision } from '../PermissionCard';
import type { ClarifySubmit } from '../ClarifyCard';
import { EvolutionIssueDrawer } from './EvolutionIssueDrawer';
import { EvolutionOpportunityDrawer } from './EvolutionOpportunityDrawer';
import { IssueActionBar } from './IssueActionBar';
import {
  TERMINAL_STAGES,
  V5_ACTION_TEXT,
  issueZone,
  stateLine,
  type BulkAction,
  type IssueVM,
  type IssueV5Action,
} from './issue';
import { EvoCard as Card, ImplementInfo, StatusDot, clip, fmtDuration, fmtRelative, lastRoundText, stripLeadTemplate } from './shared';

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

// ───────────────────────── 事项卡（D57 v5 契约 §2/§9） ─────────────────────────

const PIPELINE_STEPS: { key: keyof IssueProgress; label: string }[] = [
  { key: 'research', label: '调研' },
  { key: 'plan', label: '方案' },
  { key: 'implement', label: '实施' },
  { key: 'verify', label: '验证' },
];

/** 四格流水线：done=绿勾 / current=主色实底 / todo=灰框 / none=灰虚线（不适用） */
function Pipeline({ id, progress }: { id: string; progress: IssueProgress }) {
  const { token } = theme.useToken();
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 2, marginTop: 6 }} data-testid={`evolution-issue-pipeline-${id}`}>
      {PIPELINE_STEPS.map((s, i) => {
        const state = progress?.[s.key] ?? 'todo';
        const color = state === 'done' ? token.colorSuccess : state === 'current' ? token.colorPrimary : token.colorTextQuaternary;
        return (
          <span key={s.key} style={{ display: 'inline-flex', alignItems: 'center', gap: 2 }}>
            <span
              data-testid={`evolution-issue-step-${id}-${s.key}`}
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

/** 三维状态小标：「实施中 · 运行中 · 部分完成」（stage 主标 + runState/outcome 小标） */
function StateCluster({ vm }: { vm: IssueVM }) {
  return (
    <Space size={4} wrap data-testid={`evolution-issue-state-${vm.id}`} title={stateLine(vm)}>
      <Tag color={vm.stageColor} style={{ marginInlineEnd: 0 }} data-testid={`evolution-issue-stage-${vm.id}`}>
        {vm.stageText}
      </Tag>
      {vm.runStateText ? (
        <Tag color={vm.runStateColor} style={{ marginInlineEnd: 0, fontSize: 11 }} data-testid={`evolution-issue-run-${vm.id}`}>
          {vm.runStateText}
        </Tag>
      ) : null}
      {vm.outcomeText ? (
        <Tag color={vm.outcomeColor} style={{ marginInlineEnd: 0, fontSize: 11 }} data-testid={`evolution-issue-outcome-${vm.id}`}>
          {vm.outcomeText}
        </Tag>
      ) : null}
      {/* v6 §3.5：自主度与到点（灰字小标，不是提醒 chip） */}
      {vm.autoState !== 'free' ? (
        <Tag style={{ marginInlineEnd: 0, fontSize: 11 }} data-testid={`evolution-issue-auto-${vm.id}`}>
          {vm.autoState === 'confirm' ? '需确认' : '已暂停'}
        </Tag>
      ) : null}
      {vm.nextCheckAt ? (
        <Typography.Text type="secondary" style={{ fontSize: 11 }} data-testid={`evolution-issue-next-${vm.id}`}>
          {new Date(vm.nextCheckAt).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' })} 再看
        </Typography.Text>
      ) : null}
    </Space>
  );
}

/** 最近进展（运行中任务：project_worker_recent 最近 5 条；卡片与抽屉各拉一次） */
function useRecentProgress(workspaceId: string, taskId: string | null): ProjectProgressLine[] {
  const [lines, setLines] = useState<ProjectProgressLine[]>([]);
  useEffect(() => {
    if (!taskId) {
      setLines([]);
      return;
    }
    let disposed = false;
    void projectWorkerRecent(workspaceId, taskId, 5)
      .then((l) => {
        if (!disposed) setLines(l);
      })
      .catch(() => {
        if (!disposed) setLines([]);
      });
    return () => {
      disposed = true;
    };
  }, [workspaceId, taskId]);
  return lines;
}

function IssueCard({ workspaceId, vm, busy, selectable, selected, onToggleSelect, proposal, onOpen, onAction, onV5 }: {
  workspaceId: string;
  vm: IssueVM;
  busy: boolean;
  /** 可选：v5 且未到终态（done/accepted/cancelled）；否则 checkbox 置灰 */
  selectable: boolean;
  selected: boolean;
  onToggleSelect: () => void;
  /** done 且挂提案时补实施信息（分支/测试数） */
  proposal?: ProposalMeta;
  onOpen: () => void;
  onAction: (a: IssueAction) => void;
  onV5: (a: IssueV5Action) => void;
}) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const lines = useRecentProgress(workspaceId, vm.runningTaskId);
  return (
    <div
      data-testid={`evolution-issue-${vm.id}`}
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 8, padding: '8px 12px' }}
    >
      <div style={{ display: 'flex', gap: 8, alignItems: 'baseline' }}>
        <div style={{ flexShrink: 0, alignSelf: 'center' }} title={selectable ? '加入批量调整' : '已结束的事不能批量调整'}>
          <Checkbox
            checked={selected}
            disabled={!selectable}
            onChange={onToggleSelect}
            data-testid={`evolution-bulk-check-${vm.id}`}
          />
        </div>
        {vm.priority === 'high' ? (
          <Tag color="red" style={{ marginInlineEnd: 0, flexShrink: 0 }} data-testid={`evolution-issue-priority-${vm.id}`}>高</Tag>
        ) : null}
        <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, flexShrink: 0 }}>{vm.id}</Typography.Text>
        <Typography.Text strong style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: vm.title }}>
          <a onClick={onOpen} data-testid={`evolution-issue-open-${vm.id}`} style={{ color: 'inherit', cursor: 'pointer' }}>
            {vm.title}
          </a>
        </Typography.Text>
        <div style={{ flexShrink: 0 }}>
          <StateCluster vm={vm} />
        </div>
      </div>
      <Pipeline id={vm.id} progress={vm.progress} />
      {vm.summary ? (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 4 }} ellipsis={{ tooltip: vm.summary }} data-testid={`evolution-issue-summary-${vm.id}`}>
          {clip(vm.summary, 160)}
        </Typography.Text>
      ) : null}
      <div style={{ display: 'flex', gap: 8, alignItems: 'baseline', marginTop: 4 }}>
        <Typography.Text style={{ fontSize: 12, color: token.colorTextSecondary, flex: 1, minWidth: 0 }} ellipsis={{ tooltip: vm.nextStep }} data-testid={`evolution-issue-next-${vm.id}`}>
          {vm.nextStep || '—'}
        </Typography.Text>
        <div style={{ flexShrink: 0, display: 'flex', gap: 4, alignItems: 'center' }}>
          {/* D57 v7：事项会话不进左栏（origin=project-issue），这是它的唯一入口 */}
          {vm.sessionId ? (
            <Button
              size="small"
              variant="secondary"
              data-testid={`evolution-issue-process-${vm.id}`}
              onClick={() => navigate(`/agent/s/${vm.sessionId}`)}
            >
              <MonitorPlay size={13} style={{ marginRight: 4 }} />
              看过程
            </Button>
          ) : null}
          <IssueActionBar vm={vm} busy={busy} onAction={onAction} onV5={onV5} />
        </div>
      </div>
      {lines.length ? (
        <div data-testid={`evolution-issue-progress-${vm.id}`} style={{ marginTop: 6, paddingLeft: 2 }}>
          {lines.map((l, i) => (
            <div key={`${l.at}-${i}`} data-testid={`evolution-issue-progress-${vm.id}-${i}`} style={{ display: 'flex', gap: 6, fontSize: 12, color: token.colorTextSecondary }}>
              <span style={{ flexShrink: 0, opacity: 0.7 }}>{l.kind}</span>
              <span style={{ flex: 1, minWidth: 0 }}>{clip(l.text, 120)}</span>
              <span style={{ flexShrink: 0, opacity: 0.6 }}>{fmtRelative(l.at)}</span>
            </div>
          ))}
        </div>
      ) : null}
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
  issues: IssueVM[];
  empty: string;
  render: (i: IssueVM) => ReactNode;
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

/** 批量调整工具条（M5）：选中后出现，三个批量指令 + 取消选择 */
function BulkBar({ count, busy, onAct, onClear }: {
  count: number;
  busy: boolean;
  onAct: (a: BulkAction) => void;
  onClear: () => void;
}) {
  return (
    <div
      data-testid="evolution-bulk-bar"
      style={{ border: '1px solid rgba(127,127,127,0.25)', borderRadius: 10, padding: '6px 14px', marginBottom: 10, display: 'flex', alignItems: 'center', gap: 8 }}
    >
      <Typography.Text strong data-testid="evolution-bulk-count">已选 {count} 项</Typography.Text>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>指令逐项发给负责人</Typography.Text>
      <div style={{ flex: 1 }} />
      <Space size={4} wrap>
        <Button size="small" variant="secondary" icon={<Pause size={13} />} disabled={busy} onClick={() => onAct('pause')} data-testid="evolution-bulk-pause">
          暂停
        </Button>
        <Button size="small" variant="secondary" icon={<Play size={13} />} disabled={busy} onClick={() => onAct('resume')} data-testid="evolution-bulk-resume">
          恢复
        </Button>
        <Button size="small" variant="secondary" danger icon={<Power size={13} />} disabled={busy} onClick={() => onAct('close')} data-testid="evolution-bulk-close">
          关闭
        </Button>
        <Button size="small" variant="text" disabled={busy} onClick={onClear} data-testid="evolution-bulk-clear">
          取消选择
        </Button>
      </Space>
    </div>
  );
}

// D57 v6 §3.5：助手动态——后台轮（巡检/到期/回报/汇报/补跑）不进对话流，只在这里
// 占一行；点开才看（用户「quiet 就不要弄到会话中去」）
const BG_TRIGGERS = new Set(['patrol', 'checkback', 'subagent_report', 'followup', 'catchup', 'scheduled', 'manual', 'decision', 'goal', 'init']);

function BackgroundActivity({ rounds }: { rounds: RoundRecord[] }) {
  const [open, setOpen] = useState(false);
  const bg = rounds.filter((r) => BG_TRIGGERS.has(r.trigger) && r.finished).slice(-12).reverse();
  if (!bg.length) return null;
  const label = (r: RoundRecord) => {
    const t = r.trigger === 'patrol' ? '巡检'
      : r.trigger === 'checkback' ? '到期'
      : r.trigger === 'subagent_report' ? '任务回报'
      : r.trigger === 'followup' ? '定时汇报'
      : r.trigger === 'catchup' ? '接续'
      : '自主轮';
    const outcome = r.outcome === 'patrol' ? '无事'
      : r.outcome === 'report' ? '汇报'
      : r.outcome === 'skipped' ? '跳过'
      : r.outcome === 'failed' ? '失败'
      : r.visibleOutcome ? '有推进' : '无进展';
    const at = new Date(r.finishedAt ?? r.startedAt).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
    return `${at} · ${t} · ${outcome}${r.sleepCut ? ' · 合盖中断' : ''}`;
  };
  return (
    <div data-testid="evolution-bg-activity" style={{ marginTop: 6 }}>
      <a onClick={() => setOpen((v) => !v)} style={{ fontSize: 12 }}>
        助手动态 {bg.length} 条{open ? ' ▾' : ' ▸'}
      </a>
      {open ? (
        <div style={{ marginTop: 4, paddingLeft: 8, fontSize: 12, opacity: 0.75 }}>
          {bg.map((r) => (
            <div key={r.id}>{label(r)}</div>
          ))}
        </div>
      ) : null}
    </div>
  );
}

// ───────────────────────── 底部：常驻会话对话流 ─────────────────────────
// 用户口径（2026-12-30）：「助手也就跟现在 agent 工作台这里的会话一样的样式和结果」——
// 消息流 = 工作台同款 AgentStreamView + 门控 GateDock（未决审批/提问占位；门控期间不渲染
// 输入区，停止入口在对话框标题栏）；输入区 = 工作台 Composer（附件/粘贴/拖拽、草稿按会话
// 键、斜杠命令、停止、IME 守卫）。

/** 无流时的稳定空引用（AgentStreamView memo 不因新数组重渲） */
const EMPTY_STREAM: StreamItem[] = [];

/** 回合活跃态（与工作台 AgentWorkbenchPage.TURN_ACTIVE_STATUSES 同口径） */
const RESIDENT_ACTIVE_STATUSES = new Set<string>(['running', 'waiting_permission', 'waiting_clarify', 'subagent_fanout']);

function ResidentStream({ workspaceId, residentSessionId, running, onSend, onStop }: {
  workspaceId: string;
  residentSessionId: string | null | undefined;
  running: boolean;
  onSend: (text: string, attachments: AttachmentPayload[]) => Promise<boolean>;
  onStop: () => void;
}) {
  const rawItems = useAgentStore((s) => (residentSessionId ? s.streams[residentSessionId] : undefined)) ?? EMPTY_STREAM;
  const loadHistoryIfEmpty = useAgentStore((s) => s.loadHistoryIfEmpty);
  const liveStatus = useAgentStore((s) => (residentSessionId ? s.sessions.find((x) => x.id === residentSessionId)?.status : undefined));
  const [height, setHeight] = useState<number>(() => readChatHeight());

  // 旧版对话轮首条消息套过一层模板（见 stripLeadTemplate）——历史回放显示用户真正说的话
  const items = useMemo(
    () =>
      rawItems.some((it) => it.kind === 'user' && it.text.startsWith('【用户对项目负责人说】'))
        ? rawItems.map((it) => (it.kind === 'user' ? { ...it, text: stripLeadTemplate(it.text) } : it))
        : rawItems,
    [rawItems],
  );
  // 会话状态：事件驱动的直播态优先，没有就按项目详情兜底（running 时作补充指令形态）
  const status = liveStatus ?? (running ? 'running' : 'idle');
  const turnActive = RESIDENT_ACTIVE_STATUSES.has(status);
  const composerState = composerDisabledFor(status);
  const pendingGates = useMemo<GateItem[]>(
    () => items.filter((it): it is GateItem => (it.kind === 'permission' && it.outcome === null) || (it.kind === 'clarify' && it.answer === null)),
    [items],
  );
  const gatesPending = pendingGates.length > 0;
  const handleRespond = useCallback((d: PermissionDecision) => {
    useAgentStore.getState().respondPermission(d.requestId, d.decision, d.scope, d.editedArgs);
  }, []);
  const handleClarify = useCallback((questionId: string, s: ClarifySubmit) => {
    useAgentStore.getState().respondClarify(questionId, s.answers, s.freeText || undefined);
  }, []);
  // 常驻会话尚未建立时没有会话键：草稿键用项目兜底
  const draftKey = draftKeyForSession(residentSessionId ?? `evolution:${workspaceId}`);

  // 常驻会话当普通 agent 会话：首次挂载拉 history（之后直播事件由 store/agent.ts 按 sessionId 落 streams）
  useEffect(() => {
    if (residentSessionId) void loadHistoryIfEmpty(residentSessionId);
  }, [residentSessionId, loadHistoryIfEmpty]);

  // 吸底跟随（工作台同款口径）：本就在底部才跟新输出走；上滚看历史时不被拉回
  const bodyRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);
  const onBodyScroll = useCallback(() => {
    const el = bodyRef.current;
    if (el) stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  }, []);
  useEffect(() => {
    const el = bodyRef.current;
    if (el && stickRef.current) el.scrollTop = el.scrollHeight;
  }, [items]);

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

  return (
    <div data-testid="evolution-resident-stream" style={{ display: 'flex', flexDirection: 'column', marginTop: 4 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 4 }}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>与负责人对话（常驻会话{residentSessionId ? '' : '尚未建立：首次唤醒后出现'}）</Typography.Text>
      </div>
      {/* 消息区 + 门控对话框：定高盒（container-type:size 给 GateDock 的 cqh 限高当参照，
          与工作台同口径）；流在上、门控占位在下 */}
      <div
        style={{
          height,
          display: 'flex',
          flexDirection: 'column',
          border: '1px solid rgba(127,127,127,0.2)',
          borderRadius: 10,
          background: 'rgba(127,127,127,0.04)',
          containerType: 'size',
          overflow: 'hidden',
        }}
      >
        <div data-testid="evolution-resident-stream-body" ref={bodyRef} onScroll={onBodyScroll} style={{ flex: 1, minHeight: 0, overflow: 'auto', padding: '8px 12px' }}>
          {residentSessionId ? (
            <AgentStreamView items={items} onRespond={handleRespond} active={turnActive} sessionId={residentSessionId} />
          ) : (
            <Typography.Text type="secondary" style={{ fontSize: 13, display: 'block', padding: 12 }}>还没有对话记录。</Typography.Text>
          )}
        </div>
        <GateDock items={pendingGates} onRespond={handleRespond} onClarify={handleClarify} onStop={onStop} />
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
      <div data-testid="evolution-chat-input">
        {/* 门控期间输入区整条不渲染（工作台同款：高度让给对话框，停止入口在标题栏） */}
        {gatesPending ? null : (
          <Composer
            draftKey={draftKey}
            disabled={composerState.disabled}
            disabledHint={composerState.hint}
            canStop={turnActive}
            steer={composerState.steer}
            onSend={(text, attachments) => {
              // 发送即强制吸底（工作台口径：新消息一定拉到最底）
              stickRef.current = true;
              return onSend(text, attachments);
            }}
            onStop={onStop}
          />
        )}
      </div>
    </div>
  );
}

// ───────────────────────── Dashboard ─────────────────────────

export function EvolutionOverview({ detail, issues, onReloadIssues, onOpenTab, onOpenProposal }: {
  detail: EvolutionDetail;
  /** 事项全量：与「全部事项」页共用同一份（useProjectIssues） */
  issues: IssueVM[];
  onReloadIssues: () => Promise<void>;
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
  // v5：详情抽屉 + 补充要求框（事项全量由页面经 useProjectIssues 统一持有）
  const [detailId, setDetailId] = useState<string | null>(null);
  const [adjustFor, setAdjustFor] = useState<{ issue: IssueVM; taskId: string } | null>(null);
  const [adjustText, setAdjustText] = useState('');
  const [adjustError, setAdjustError] = useState<string | null>(null);
  // M5 批量调整：选中事项的 id（只存 id，事项消失/进终态时自动落选）
  const [picked, setPicked] = useState<string[]>([]);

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

  // 四区分组（v5：runState/stage 判定；旧壳回落 v4 派生 IssueView，同一个 VM 出口）
  const awaiting = issues.filter((i) => issueZone(i) === 'awaiting');
  const active = issues.filter((i) => issueZone(i) === 'active');
  const done = issues.filter((i) => issueZone(i) === 'done');
  const ended = issues.filter((i) => issueZone(i) === 'ended');
  const detailVM = detailId ? issues.find((i) => i.id === detailId) ?? null : null;
  const selectableOf = (i: IssueVM) => i.v5 && !TERMINAL_STAGES.has(i.stage);
  const pickedVms = useMemo(() => issues.filter((i) => picked.includes(i.id) && selectableOf(i)), [issues, picked]);

  // 选中项绣在 project_issues 上：重拉后消失或进终态的就自动落选
  useEffect(() => {
    setPicked((prev) => {
      const next = prev.filter((id) => issues.some((i) => i.id === id && selectableOf(i)));
      return next.length === prev.length ? prev : next;
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [issues]);

  const togglePick = (id: string) => setPicked((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));

  /** 关联下钻（v4 对象）：机会→抽屉，提案→提案页，决策→决策页 */
  const openLinked = (i: IssueVM) => {
    if (i.refs.opportunityId && opps.some((o) => o.id === i.refs.opportunityId)) setOppId(i.refs.opportunityId);
    else if (i.refs.proposalId) onOpenProposal(i.refs.proposalId);
    else if (i.refs.decisionId) onOpenTab('decisions');
    else if (i.refs.opportunityId) setOppId(i.refs.opportunityId);
  };

  const onIssueAction = (i: IssueVM) => (a: IssueAction) => {
    switch (a) {
      case 'decide':
        onOpenTab('decisions');
        return;
      case 'comment':
        openLinked(i);
        return;
      case 'implement':
        if (i.refs.proposalId) void run(() => implement(p.workspaceId, i.refs.proposalId as string))();
        return;
      case 'reject':
        setRejectReason('');
        setRejectError(null);
        setRejectFor(
          i.refs.proposalId
            ? { kind: 'proposal', id: i.refs.proposalId, title: i.title }
            : { kind: 'opportunity', id: i.refs.opportunityId ?? i.id, title: i.title },
        );
        return;
      case 'suggest_accept':
      case 'suggest_dismiss':
        if (i.refs.suggestionId) void run(() => suggestDecide(p.workspaceId, i.refs.suggestionId as string, a === 'suggest_accept' ? 'adopt' : 'ignore'))();
        return;
    }
  };

  /** v5 指令：暂停/恢复/关闭/重开/停止任务（壳只发 directive 给 lead 会话），补充要求弹框 */
  const onV5Action = (i: IssueVM) => async (a: IssueV5Action) => {
    if (a === 'adjust') {
      if (!i.taskId) return;
      setAdjustText('');
      setAdjustError(null);
      setAdjustFor({ issue: i, taskId: i.taskId });
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (a === 'pause') await projectIssuePause(p.workspaceId, i.id);
      else if (a === 'resume') await projectIssueResume(p.workspaceId, i.id);
      else if (a === 'close') await projectIssueClose(p.workspaceId, i.id);
      else if (a === 'reopen') await projectIssueReopen(p.workspaceId, i.id);
      else if (a === 'stop_task' && i.runningTaskId) await projectTaskStop(p.workspaceId, i.runningTaskId);
      message.success(`已发送指令：${V5_ACTION_TEXT[a]} ${i.id}`);
      await onReloadIssues();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  /** M5 批量调整：逐个调已有的 project_issue_* 指令（不新增命令），失败逐项提示，完成后清选并重拉 */
  const runBulk = async (a: BulkAction) => {
    const ids = pickedVms.map((i) => i.id);
    if (!ids.length) return;
    const send = a === 'pause' ? projectIssuePause : a === 'resume' ? projectIssueResume : projectIssueClose;
    setBusy(true);
    setError(null);
    let ok = 0;
    for (const id of ids) {
      try {
        await send(p.workspaceId, id);
        ok += 1;
      } catch (e) {
        message.error(`${id} ${V5_ACTION_TEXT[a]}失败：${e instanceof Error ? e.message : String(e)}`);
      }
    }
    setBusy(false);
    setPicked([]);
    if (ok) message.success(`已发送 ${ok} 条指令`);
    await onReloadIssues();
  };

  const submitAdjust = async () => {
    if (!adjustFor) return;
    const t = adjustText.trim();
    if (!t) {
      setAdjustError('写一句要补充的要求（会直接投递给正在干活的 worker）');
      return;
    }
    setBusy(true);
    setAdjustError(null);
    try {
      await projectTaskAdjust(p.workspaceId, adjustFor.taskId, t);
      message.success(`已把补充要求投递给 ${adjustFor.taskId}`);
      setAdjustFor(null);
      await onReloadIssues();
    } catch (e) {
      setAdjustError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const renderIssue = (i: IssueVM) => (
    <IssueCard
      key={i.id}
      workspaceId={p.workspaceId}
      vm={i}
      busy={busy}
      selectable={selectableOf(i)}
      selected={picked.includes(i.id)}
      onToggleSelect={() => togglePick(i.id)}
      proposal={i.refs.proposalId ? proposals.find((x) => x.id === i.refs.proposalId) : undefined}
      onOpen={() => setDetailId(i.id)}
      onAction={onIssueAction(i)}
      onV5={(a) => void onV5Action(i)(a)}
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

      {pickedVms.length ? (
        <BulkBar count={pickedVms.length} busy={busy} onAct={(a) => void runBulk(a)} onClear={() => setPicked([])} />
      ) : null}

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

      <BackgroundActivity rounds={detail.rounds} />

      <ResidentStream
        workspaceId={p.workspaceId}
        residentSessionId={p.residentSessionId}
        running={running}
        onSend={async (t, attachments) => {
          try {
            await chat(p.workspaceId, t, attachments);
            return true;
          } catch (e) {
            message.error(`发送失败：${e instanceof Error ? e.message : String(e)}`);
            return false;
          }
        }}
        onStop={() => void run(() => cancelRound(p.workspaceId))()}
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

      {/* v5 事项详情：三维状态 / 用户要求 / 解决计划 / 执行进展（契约 §9） */}
      <EvolutionIssueDrawer
        workspaceId={p.workspaceId}
        issue={detailVM}
        busy={busy}
        onClose={() => setDetailId(null)}
        onAction={(a) => (detailVM ? onIssueAction(detailVM)(a) : undefined)}
        onV5={(a) => (detailVM ? void onV5Action(detailVM)(a) : undefined)}
        onOpenOpportunity={(id) => {
          setDetailId(null);
          setOppId(id);
        }}
        onOpenProposal={(id) => {
          setDetailId(null);
          onOpenProposal(id);
        }}
        onOpenTab={() => {
          setDetailId(null);
          onOpenTab('decisions');
        }}
      />

      {/* v5 补充要求：投递给正在干活的 worker（project_task_adjust） */}
      <Modal
        open={adjustFor !== null}
        title={`补充要求：${adjustFor?.issue.id ?? ''}「${adjustFor?.issue.title ?? ''}」`}
        okText="投递"
        okButtonProps={{ loading: busy, 'data-testid': 'evolution-issue-adjust-ok' }}
        cancelText="取消"
        onCancel={() => {
          if (!busy) setAdjustFor(null);
        }}
        onOk={() => void submitAdjust()}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
          补充要求会直接给正在干的 worker（{adjustFor?.taskId}）：它还在跑就作为运行中的补充指令，已结束则记一条待办指令。
        </Typography.Paragraph>
        <Input.TextArea
          data-testid="evolution-issue-adjust-input"
          rows={3}
          autoSize={{ minRows: 2, maxRows: 6 }}
          placeholder="例如：只在重新打开历史会话时出现，不要动正常流程"
          value={adjustText}
          disabled={busy}
          onChange={(e) => {
            setAdjustText(e.target.value);
            if (adjustError) setAdjustError(null);
          }}
        />
        {adjustError ? <Alert type="error" showIcon message={adjustError} style={{ marginTop: 8 }} /> : null}
      </Modal>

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
