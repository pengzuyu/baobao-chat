/**
 * 全览 Tab = Dashboard（D57 v5 契约 §9；v8 2026-12-30 排版重做）：
 * 页面三栏（左项目卡栏见 EvolutionProjectList / 中与助手对话 / 右项目状态+事项），本组件是
 * 「中 + 右」两栏（中间的分界条可拖：右栏默认 440px，向左拖变宽）:
 * - 中栏：与助手对话（flex 吃左栏与右栏之间的剩余宽，满高；消息流 = 工作台同款
 *   AgentStreamView + 门控 GateDock + Composer）。
 * - 右栏（宽度可拖，默认 440px；顶部往下）：
 *   ① 项目状态卡（evo-status-bar）：运行/休眠/等你定夺/暂停 一句话 + 运行中子 agent 进度 +
 *      「立即唤醒 / 暂停 / 恢复 / 停止本轮 / 修改下次时间」+ 待你定夺 / 待定夺提案计数 +
 *      愿景（可去项目知识里改）+ 巡检建议
 *   ② 需要你决定（waiting_decision / needs_human）
 *   ③ 正在推进 + 最近成果 合成一张卡：正在推进常显，最近成果折在同卡底部（默认收起，
 *      展开看前 5 条；cancelled 的「已结束」再折一层）
 * - 事项行（IssueRow）：只留「优先级 · 状态 · 进度」——复选框 + 优先级（高/中/低）+ 事项号 +
 *   标题 + 三维状态（阶段/运行态/结果）+ 四格流水线 + 悬停高亮的「看过程」入口；
 *   一句话现状 / 下一步 / 最近进展 / 指令钮 / 补充要求全在详情抽屉（点标题打开），
 *   「最近成果」行补一行实施信息（分支 + 测试数）
 * - 批量调整（M5）：行首 checkbox 多选（已终态 done/accepted/cancelled 不可选）→ 右栏顶部
 *   「已选 N 项」工具条（暂停 / 恢复 / 关闭 / 取消选择）→ 逐个调已有的 project_issue_* 指令
 * - 数据：事项全量由页面经 useProjectIssues 统一持有（与「全部事项」页同一份，project_issues，
 *   命令不存在时回落 evolution_get 的 issues），本组件只渲染
 * - 中栏对话流 = residentSessionId 当普通 agent 会话
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Alert, Checkbox, DatePicker, Input, Modal, Space, Tag, Typography, message, theme } from 'antd';
import { Check, ChevronDown, ChevronRight, MonitorPlay, Pause, Play, Power, Zap } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import dayjs from 'dayjs';
import { Button } from '../../../../shared/ui/Button';
import { SplitHandle, useSplitWidth } from '../../../../shared/ui/Splitter';
import { composerDisabledFor, draftKeyForSession, useAgentStore, type StreamItem } from '../../store/agent';
import type { AttachmentPayload } from '../../bridge/types';
import { useEvolutionStore } from '../../store/evolution';
import {
  projectIssueClose,
  projectIssuePause,
  projectIssuePriority,
  projectIssueReopen,
  projectIssueRequirement,
  projectIssueResume,
  projectTaskAdjust,
  projectTaskStop,
  type EvolutionDetail,
  type IssueAction,
  type IssuePriority,
  type IssueProgress,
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
import { DecisionCard } from './EvolutionDecisions';
import {
  TERMINAL_STAGES,
  V5_ACTION_TEXT,
  issueZone,
  runStateTagOf,
  stateLine,
  type BulkAction,
  type IssueVM,
  type IssueV5Action,
} from './issue';
import { EvoCard as Card, EvolutionModelSelect, ImplementInfo, IssueRunChip, LiveBadge, StatusDot, clip, fmtDuration, fmtRelative, lastRoundText, projectStopped, stripLeadTemplate } from './shared';
import { DEFAULT_MODEL_KEY } from '../../utils/modelPref';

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

// ───────────────────────── 巡检建议（状态卡内一行） ─────────────────────────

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
    <div data-testid="evolution-suggest-bar" style={{ marginTop: 8, paddingTop: 8, borderTop: '1px solid rgba(127,127,127,0.15)' }}>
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

// ───────────────────────── 右栏顶部：项目状态卡 ─────────────────────────
// 项目整体情况一张卡说完：现在在干什么（/下次什么时候醒）/ 上次结论 / 待你定夺与待定夺提案 /
// 愿景 / 巡检建议，右上角是全局操作（改下次时间 / 立即唤醒 / 暂停 / 恢复 / 停止本轮）

function ProjectStatusCard({ detail, busy, suggestions, onWake, onPause, onResume, onCancel, onSetWakeup, onOpenTab }: {
  detail: EvolutionDetail;
  busy: boolean;
  suggestions: Suggestion[];
  onWake: () => void;
  onPause: () => void;
  onResume: () => void;
  onCancel: () => void;
  onSetWakeup: (at: number) => void;
  onOpenTab: (t: OverviewTab) => void;
}) {
  const { token } = theme.useToken();
  const trace = useEvolutionStore((s) => s.trace);
  const updateSettings = useEvolutionStore((s) => s.updateSettings);
  const [modelBusy, setModelBusy] = useState(false);
  const [modelError, setModelError] = useState<string | null>(null);
  const p = detail.project;
  // 模型 chip（2026-12-31）：与设置页同一个下拉，选完即存（不用进设置页）
  const modelKey = p.model && p.model.trim() ? p.model.trim() : DEFAULT_MODEL_KEY;
  const switchModel = async (v: string) => {
    setModelBusy(true);
    setModelError(null);
    try {
      await updateSettings(p.workspaceId, { model: v === DEFAULT_MODEL_KEY ? null : v });
    } catch (e) {
      setModelError(e instanceof Error ? e.message : String(e));
    } finally {
      setModelBusy(false);
    }
  };
  const running = p.status === 'running' || p.status === 'initializing';
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => setTick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [running]);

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
  } else if (p.status === 'disabled') {
    // D62：已停止（关闭进化过）与未开启分判——右栏状态卡主要给开启中的项目用，
    // 这里兜住「关闭中仍打开全览」的窗口
    color = token.colorTextQuaternary;
    line = <span>{projectStopped(p) ? '已停止 · 关闭进化后事项不再自动推进，点「立即唤醒」可重新开启' : '未开启'}</span>;
  } else {
    line = <span>{p.status}</span>;
  }
  const vision = p.vision?.trim();

  return (
    <div
      data-testid="evolution-status-bar"
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 12, padding: '10px 14px', marginBottom: 12 }}
    >
      <div style={{ display: 'flex', alignItems: 'flex-start', gap: 12, flexWrap: 'wrap' }}>
        {/* flex-basis 200：右栏拖窄时操作区换行到下一行，不把状态文字挤成竖排 */}
        <div style={{ flex: '1 1 200px', minWidth: 0, fontSize: 13 }}>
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
          <Space size={8} style={{ marginTop: 6 }} wrap>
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
            {/* D62：事项运行（处理中+评估中）可与任何主状态并存——全览保留分列（用户口径） */}
            <IssueRunChip p={p} testId="evolution-status-issuerun" />
          </Space>
        </div>
        <Space size={4} wrap style={{ flexShrink: 0, marginLeft: 'auto' }}>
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

      {vision ? (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 8 }} ellipsis={{ tooltip: vision }} data-testid="evolution-vision">
          愿景：{vision}
          <a style={{ marginLeft: 8 }} onClick={() => onOpenTab('knowledge')}>调整</a>
        </Typography.Text>
      ) : null}

      {/* 2026-12-31：整体模型 chip——点选即存（项目助手与执行任务统一用这个模型） */}
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, marginTop: 8, flexWrap: 'wrap' }} data-testid="evolution-model-row">
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>模型</Typography.Text>
        <EvolutionModelSelect
          size="small"
          value={modelKey}
          onChange={(v) => void switchModel(v)}
          disabled={busy || modelBusy}
          style={{ minWidth: 190, maxWidth: 300 }}
          testId="evolution-model-chip"
        />
        {modelError ? <Typography.Text type="danger" style={{ fontSize: 11 }}>{modelError}</Typography.Text> : null}
      </div>

      {suggestions.length ? <SuggestionBar workspaceId={p.workspaceId} suggestions={suggestions} /> : null}

    </div>
  );
}

// ───────────────────────── 事项紧凑行（v8） ─────────────────────────
// 列表行只说三件事：优先级 · 状态 · 进度。其余（现状/下一步/最近进展/指令钮）在详情抽屉里。

const PIPELINE_STEPS: { key: keyof IssueProgress; label: string }[] = [
  { key: 'research', label: '调研' },
  { key: 'plan', label: '方案' },
  { key: 'implement', label: '实施' },
  { key: 'verify', label: '验证' },
];

const PRIORITY_META: Record<IssuePriority, { text: string; color?: string }> = {
  high: { text: '高', color: 'red' },
  normal: { text: '中', color: 'blue' },
  low: { text: '低' },
};

const STEP_STATE_TEXT: Record<string, string> = { done: '已完成', current: '进行中', todo: '未开始', none: '不适用' };

/** 四格流水线：done=绿勾 / current=主色实底 / todo=灰框 / none=灰虚线（不适用） */
function Pipeline({ id, progress }: { id: string; progress: IssueProgress }) {
  const { token } = theme.useToken();
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 2 }} data-testid={`evolution-issue-pipeline-${id}`}>
      {PIPELINE_STEPS.map((s, i) => {
        const state = progress?.[s.key] ?? 'todo';
        const color = state === 'done' ? token.colorSuccess : state === 'current' ? token.colorPrimary : token.colorTextTertiary;
        return (
          <span key={s.key} style={{ display: 'inline-flex', alignItems: 'center', gap: 2 }}>
            <span
              data-testid={`evolution-issue-step-${id}-${s.key}`}
              data-state={state}
              title={`${s.label} · ${STEP_STATE_TEXT[state] ?? state}`}
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 3,
                padding: '0 5px',
                height: 17,
                borderRadius: 9,
                fontSize: 11,
                border: `1px ${state === 'none' ? 'dashed' : 'solid'} ${state === 'done' || state === 'current' ? color : token.colorBorder}`,
                color: state === 'done' || state === 'current' ? color : token.colorTextTertiary,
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

/** 静态状态标签簇（阶段 / 运行态 / 结果 / 自主度 / 到点）：只放卡的语义状态。
 *  实时态（处理中 / 评估中）不在簇里——由 LiveBadge 单独显在标题行（2026-12-31） */
function StateCluster({ vm }: { vm: IssueVM }) {
  const run = runStateTagOf(vm);
  return (
    <Space size={4} wrap data-testid={`evolution-issue-state-${vm.id}`} title={stateLine(vm)}>
      <Tag color={vm.stageColor} style={{ marginInlineEnd: 0 }} data-testid={`evolution-issue-stage-${vm.id}`}>
        {vm.stageText}
      </Tag>
      {run ? (
        <Tag color={run.color} style={{ marginInlineEnd: 0, fontSize: 11 }} data-testid={`evolution-issue-run-${vm.id}`}>
          {run.text}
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
        <Typography.Text type="secondary" style={{ fontSize: 11 }} data-testid={`evolution-issue-next-check-${vm.id}`}>
          {new Date(vm.nextCheckAt).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' })} 再看
        </Typography.Text>
      ) : null}
    </Space>
  );
}

function IssueRow({ vm, selectable, selected, onToggleSelect, proposal, onOpen }: {
  vm: IssueVM;
  /** 可选：v5 且未到终态（done/accepted/cancelled）；否则 checkbox 置灰 */
  selectable: boolean;
  selected: boolean;
  onToggleSelect: () => void;
  /** done 且挂提案时补实施信息（分支/测试数） */
  proposal?: ProposalMeta;
  onOpen: () => void;
}) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const prio = PRIORITY_META[vm.priority] ?? PRIORITY_META.normal;
  return (
    <div
      data-testid={`evolution-issue-${vm.id}`}
      className="evo-issue-row"
      onClick={onOpen}
      style={{
        border: `1px solid ${selected ? token.colorPrimaryBorder : 'rgba(127,127,127,0.18)'}`,
        borderRadius: 8,
        padding: '6px 10px',
        cursor: 'pointer',
        background: selected ? token.colorPrimaryBg : undefined,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
        <div
          style={{ flexShrink: 0 }}
          title={selectable ? '加入批量调整' : '已结束的事不能批量调整'}
          onClick={(e) => e.stopPropagation()}
        >
          <Checkbox
            checked={selected}
            disabled={!selectable}
            onChange={onToggleSelect}
            data-testid={`evolution-bulk-check-${vm.id}`}
          />
        </div>
        <Tag
          color={prio.color}
          style={{ marginInlineEnd: 0, flexShrink: 0, fontSize: 11, lineHeight: '16px', padding: '0 5px' }}
          data-testid={`evolution-issue-priority-${vm.id}`}
        >
          {prio.text}
        </Tag>
        <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, flexShrink: 0 }}>{vm.id}</Typography.Text>
        <Typography.Text strong style={{ flex: 1, minWidth: 0, fontSize: 13 }} ellipsis={{ tooltip: vm.title }}>
          <a data-testid={`evolution-issue-open-${vm.id}`} style={{ color: 'inherit', cursor: 'pointer' }}>
            {vm.title}
          </a>
        </Typography.Text>
        {/* 2026-12-31：实时态单独一条（呼吸点 + 处理中/评估中），不跟状态标签挤在同一处 */}
        <LiveBadge live={vm.live} testId={`evolution-issue-live-${vm.id}`} />
        {/* D57 v7：事项会话不进左栏（origin=project-issue）——行内给一个直达入口；详情仍走抽屉 */}
        {vm.sessionId ? (
          <Button
            size="small"
            variant="secondary"
            data-testid={`evolution-issue-process-${vm.id}`}
            onClick={(e) => {
              e.stopPropagation();
              navigate(`/agent/s/${vm.sessionId}`);
            }}
            title="看过程（事项会话）"
          >
            <MonitorPlay size={13} />
          </Button>
        ) : null}
      </div>
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap', marginTop: 4, paddingLeft: 24 }}>
        <StateCluster vm={vm} />
        <Pipeline id={vm.id} progress={vm.progress} />
      </div>
      {/* 2026-12-28：等你决定的行必须把「要你决定什么」写在行上——
          没有决策卡时这行是唯一的入口（另见 EvolutionOverview 的「需要你决定」区） */}
      {vm.runState === 'waiting_decision' && vm.nextStep.trim() ? (
        <div data-testid={`evolution-issue-decide-${vm.id}`} style={{ marginTop: 4, paddingLeft: 24 }}>
          <Typography.Paragraph
            ellipsis={{ rows: 2, tooltip: vm.nextStep }}
            style={{ marginBottom: 0, fontSize: 12, color: token.colorWarning }}
          >
            要你决定：{vm.nextStep}
          </Typography.Paragraph>
        </div>
      ) : null}
      {proposal?.implement?.length ? (
        <div style={{ marginTop: 4, paddingLeft: 24 }}>
          <ImplementInfo p={proposal} />
        </div>
      ) : null}
    </div>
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
      style={{ border: '1px solid rgba(127,127,127,0.25)', borderRadius: 10, padding: '6px 14px', marginBottom: 12, display: 'flex', alignItems: 'center', gap: 8 }}
    >
      <Typography.Text strong data-testid="evolution-bulk-count">已选 {count} 项</Typography.Text>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>指令逐项发给负责人</Typography.Text>
      <div style={{ flex: 1 }} />
      <Space size={4} wrap>
        <Button size="small" variant="secondary" icon={<Pause size={13} />} disabled={busy} onClick={() => onAct('pause')} data-testid="evolution-bulk-pause">
          先不做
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

// ───────────────────────── 正在推进 + 最近成果（合一张卡） ─────────────────────────
// 用户口径（2026-12-30）：两张卡合在一起，「最近成果」默认折叠在同卡底部；展开看前 5 条，
// cancelled 的「已结束」再折一层。空态各留一句说明。

function WorkBoard({ active, done, ended, doneOpen, endedOpen, onToggleDone, onToggleEnded, renderIssue }: {
  active: IssueVM[];
  done: IssueVM[];
  ended: IssueVM[];
  doneOpen: boolean;
  endedOpen: boolean;
  onToggleDone: () => void;
  onToggleEnded: () => void;
  renderIssue: (i: IssueVM) => ReactNode;
}) {
  return (
    <div
      data-testid="evolution-work-board"
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 10, padding: '12px 16px', marginBottom: 12 }}
    >
      <div style={{ display: 'flex', alignItems: 'baseline', gap: 8, marginBottom: 8 }}>
        <Typography.Text strong>正在推进</Typography.Text>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>{active.length}</Typography.Text>
        <div style={{ flex: 1 }} />
        {active.length ? (
          <Typography.Text type="secondary" style={{ fontSize: 11 }}>点标题看详情</Typography.Text>
        ) : null}
      </div>
      <div data-testid="evolution-zone-active">
        {active.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>手上没有在推进的事——负责人醒来后会自己找事。</Typography.Text>
        ) : (
          <Space direction="vertical" size={6} style={{ width: '100%' }}>
            {active.map(renderIssue)}
          </Space>
        )}
      </div>

      <div
        data-testid="evolution-zone-done"
        style={{ marginTop: 10, paddingTop: 8, borderTop: '1px dashed rgba(127,127,127,0.25)' }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            最近成果（{done.length}）{ended.length ? ` · 已结束 ${ended.length}` : ''}
          </Typography.Text>
          <div style={{ flex: 1 }} />
          {done.length || ended.length ? (
            <a data-testid="evolution-done-toggle" onClick={onToggleDone} style={{ fontSize: 12 }}>
              {doneOpen ? '收起' : '展开'}
            </a>
          ) : null}
        </div>
        {done.length === 0 && ended.length === 0 ? (
          <Typography.Text type="secondary" style={{ display: 'block', fontSize: 13, marginTop: 4 }}>还没有已完成的事。</Typography.Text>
        ) : !doneOpen ? (
          <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 4 }} data-testid="evolution-done-hint">
            默认折叠（展开看前 5 条成果）
          </Typography.Text>
        ) : (
          <Space direction="vertical" size={6} style={{ width: '100%', marginTop: 6 }}>
            {done.slice(0, 5).map(renderIssue)}
            {ended.length ? (
              <a data-testid="evolution-ended-toggle" onClick={onToggleEnded} style={{ fontSize: 12 }}>
                {endedOpen ? '收起已结束' : `已结束（${ended.length}）▸`}
              </a>
            ) : null}
            {endedOpen ? ended.map(renderIssue) : null}
          </Space>
        )}
      </div>
    </div>
  );
}

// ───────────────────────── 中栏：与助手对话（满高窄栏） ─────────────────────────
// 用户口径（2026-12-30）：「助手也就跟现在 agent 工作台这里的会话一样的样式和结果」——
// 消息流 = 工作台同款 AgentStreamView + 门控 GateDock（未决审批/提问占位；门控期间不渲染
// 输入区，停止入口在对话框标题栏）；输入区 = 工作台 Composer（附件/粘贴/拖拽、草稿按会话
// 键、斜杠命令、停止、IME 守卫）。v8 起它是一整列（定宽、满高、自己滚），不再钉在页面
// 底部拖高。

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

  return (
    <div data-testid="evolution-resident-stream" style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '10px 12px 8px', flexShrink: 0 }}>
        <Typography.Text strong style={{ fontSize: 13 }}>与助手对话</Typography.Text>
        <Typography.Text type="secondary" ellipsis style={{ flex: 1, minWidth: 0, fontSize: 11 }} data-testid="evolution-chat-hint">
          {residentSessionId ? '常驻会话' : '首次唤醒后建立'}
        </Typography.Text>
      </div>
      {/* 消息区 + 门控对话框：flex 占满剩余高度（container-type:size 给 GateDock 的 cqh 限高
          当参照，与工作台同口径）；流在上、门控占位在下 */}
      <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', containerType: 'size', overflow: 'hidden' }}>
        <div data-testid="evolution-resident-stream-body" ref={bodyRef} onScroll={onBodyScroll} style={{ flex: 1, minHeight: 0, overflow: 'auto', padding: '0 12px 8px' }}>
          {residentSessionId ? (
            <AgentStreamView items={items} onRespond={handleRespond} active={turnActive} sessionId={residentSessionId} />
          ) : (
            <Typography.Text type="secondary" style={{ fontSize: 13, display: 'block', padding: 12 }}>还没有对话记录。</Typography.Text>
          )}
        </div>
        <GateDock items={pendingGates} onRespond={handleRespond} onClarify={handleClarify} onStop={onStop} />
      </div>
      <div data-testid="evolution-chat-input" style={{ flexShrink: 0 }}>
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

  // 四区分组（v5：runState/stage 判定；旧壳回落 v4 派生 IssueView，同一个 VM 出口）
  const awaiting = issues.filter((i) => issueZone(i) === 'awaiting');
  // D57 v7 §问人：负责人用 project_decision_request 建的决策卡（落盘 decisions/*.json，
  // 重启后仍在）直接放进「需要你决定」——用户在这里就能选选项定夺
  const pendingDecisions = useMemo(
    () => detail.decisions.filter((d) => d.status === 'pending'),
    [detail.decisions],
  );
  // 已挂待定夺决策卡的事项不再重复出事项行：选项在决策卡上，而事项行的 nextStep 只写
  // 「等你定夺 D-xxx」、行上没有任何可点的选项——两行一起出同一件事显两遍、计数也翻倍
  const cardIssueIds = new Set(pendingDecisions.map((d) => d.issueId ?? '').filter((x) => x !== ''));
  const awaitingRows = awaiting.filter((i) => !cardIssueIds.has(i.id));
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

  /** 改优先级（壳直写 issues.json，立即生效 + 记一条时间线） */
  const setIssuePriority = async (i: IssueVM, priority: 'high' | 'normal' | 'low') => {
    setBusy(true);
    setError(null);
    try {
      await projectIssuePriority(p.workspaceId, i.id, priority);
      message.success(`已把 ${i.id} 的优先级改为${priority === 'high' ? '高' : priority === 'low' ? '低' : '中'}`);
      await onReloadIssues();
    } catch (e) {
      message.error(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 补充要求（写进要求列表 + 送进事项会话）；失败往上抛给抽屉弹框展示 */
  const addIssueRequirement = async (i: IssueVM, text: string) => {
    setBusy(true);
    setError(null);
    try {
      await projectIssueRequirement(p.workspaceId, i.id, text);
      message.success(`已给 ${i.id} 补上要求`);
      await onReloadIssues();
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
    <IssueRow
      key={i.id}
      vm={i}
      selectable={selectableOf(i)}
      selected={picked.includes(i.id)}
      onToggleSelect={() => togglePick(i.id)}
      proposal={i.refs.proposalId ? proposals.find((x) => x.id === i.refs.proposalId) : undefined}
      onOpen={() => setDetailId(i.id)}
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

  // 右栏宽度：默认 440（原 flex:1 占满剩余 ≈ 一半），可拖分界条调宽（bbc:split:evolution-right）
  const rightSplit = useSplitWidth('evolution-right', 440, 300, 760, 'right');

  return (
    <div data-testid="evolution-tab-overview" style={{ display: 'flex', height: '100%', minHeight: 0, minWidth: 0 }}>
      {/* 中栏：与助手对话（占左栏与右栏之间的全部宽度）；右侧分界条可拖调右栏宽 */}
      <div
        data-testid="evolution-chat-col"
        style={{
          flex: 1,
          minWidth: 0,
          minHeight: 0,
          display: 'flex',
          flexDirection: 'column',
          background: 'rgba(127,127,127,0.03)',
        }}
      >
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
      </div>

      {/* 中栏与右栏之间的分界条：拖动调右栏宽（向右拖=变窄，同工作台右坞口径） */}
      <SplitHandle bind={rightSplit.bind} />

      {/* 右栏：项目状态卡 + 需要你决定 + 正在推进/最近成果（自己滚；宽度可拖） */}
      <div
        data-testid="evolution-right-col"
        ref={rightSplit.paneRef}
        style={{
          width: rightSplit.width,
          flexShrink: 0,
          minHeight: 0,
          overflow: 'auto',
          padding: '12px 16px 20px',
          borderLeft: '1px solid rgba(127,127,127,0.2)',
        }}
      >
        {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 10 }} /> : null}

        <ProjectStatusCard
          detail={detail}
          busy={busy}
          suggestions={suggestions}
          onWake={() => void run(() => wakeNow(p.workspaceId))()}
          onPause={() => void run(() => pause(p.workspaceId))()}
          onResume={() => void run(() => resume(p.workspaceId))()}
          onCancel={() => void run(() => cancelRound(p.workspaceId))()}
          onSetWakeup={(at) => void run(() => setWakeup(p.workspaceId, at))()}
          onOpenTab={onOpenTab}
        />

        {pickedVms.length ? (
          <BulkBar count={pickedVms.length} busy={busy} onAct={(a) => void runBulk(a)} onClear={() => setPicked([])} />
        ) : null}

        <Card testId="evolution-zone-awaiting" title={`需要你决定（${awaitingRows.length + pendingDecisions.length}）`}>
          {awaitingRows.length === 0 && pendingDecisions.length === 0 ? (
            <Typography.Text type="secondary" style={{ fontSize: 13 }}>没有等你拍板的事。</Typography.Text>
          ) : (
            <Space direction="vertical" size={6} style={{ width: '100%' }}>
              {pendingDecisions.map((d) => (
                <DecisionCard key={d.id} workspaceId={p.workspaceId} d={d} />
              ))}
              {awaitingRows.map(renderIssue)}
            </Space>
          )}
        </Card>

        <WorkBoard
          active={active}
          done={done}
          ended={ended}
          doneOpen={doneOpen}
          endedOpen={endedOpen}
          onToggleDone={() => setDoneOpen((v) => !v)}
          onToggleEnded={() => setEndedOpen((v) => !v)}
          renderIssue={renderIssue}
        />
      </div>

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
        onPriority={(pr) => (detailVM ? setIssuePriority(detailVM, pr) : undefined)}
        onRequirement={(text) => (detailVM ? addIssueRequirement(detailVM, text) : Promise.resolve())}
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
