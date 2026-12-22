/**
 * 全览 Tab（D57）：目标卡 / 状态卡 / 需要你的决策 / 正在推进 / 最近进展 / 底部输入框（evolution_chat）。
 */

import { useEffect, useMemo, useRef, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Alert, DatePicker, Input, Space, Spin, Tag, Typography, theme } from 'antd';
import type { TextAreaRef } from 'antd/es/input/TextArea';
import { Send, Zap } from 'lucide-react';
import dayjs from 'dayjs';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import type { EvolutionDetail, RoundRecord, TraceItem } from '../../bridge/evolution';
import {
  OPPORTUNITY_META,
  OPPORTUNITY_TERMINAL,
  OpportunityKindTag,
  OutcomeTag,
  PROPOSAL_META,
  EvoCard as Card,
  clip,
  fmtDuration,
  fmtTime,
  lastRoundText,
  wakeupText,
} from './shared';

/** 进行中轮次：rounds 里最新一条 finished=false */
function activeRoundOf(d: EvolutionDetail): RoundRecord | undefined {
  return d.rounds.find((r) => !r.finished) ?? (d.project.activeRoundId ? d.rounds.find((r) => r.id === d.project.activeRoundId) : undefined);
}

export type OverviewTab = 'proposals' | 'decisions';

/** 点阵最多画几个对象（多于则末位以 +N 示意） */
const FUNNEL_DOTS = 10;

/** v2.2 §5.2 提案全景漏斗：四列数字 + 状态点阵；数据从 detail 算（不用 list 行的 funnel 粗算） */
function Funnel({ detail, onOpenTab }: { detail: EvolutionDetail; onOpenTab: (t: OverviewTab) => void }) {
  const { token } = theme.useToken();
  const cols = useMemo(() => {
    const active = detail.state.opportunities.filter((o) => !OPPORTUNITY_TERMINAL.has(o.status));
    const props = detail.state.proposals;
    const inFlight = props.filter((x) => x.status === 'draft' || x.status === 'shaping' || x.status === 'reviewing');
    const pendingDec = detail.decisions.filter((d) => d.status === 'pending');
    const decided = props.filter((x) => x.status === 'accepted' || x.status === 'rejected');
    // 点阵颜色：对象状态色（default 灰的颜色表项退回边框灰）
    const c = (meta: { color: string }, fallback: string) => (meta.color === 'default' ? fallback : token.colorPrimary);
    return [
      { key: 'opportunities', label: '机会', items: active.map((o) => c(OPPORTUNITY_META[o.status], token.colorInfoBorder)), tab: 'proposals' as const },
      { key: 'proposals', label: '提案', items: inFlight.map((x) => c(PROPOSAL_META[x.status], token.colorInfoBorder)), tab: 'proposals' as const },
      { key: 'decisions', label: '决策', items: pendingDec.map(() => token.colorWarning), tab: 'decisions' as const },
      { key: 'decided', label: '已定', items: decided.map((x) => (x.status === 'accepted' ? token.colorSuccess : token.colorTextQuaternary)), tab: 'decisions' as const },
    ];
  }, [detail, token]);
  return (
    <div data-testid="evolution-funnel" style={{ display: 'flex', alignItems: 'flex-start', gap: 4 }}>
      {cols.map((col, i) => (
        <div key={col.key} style={{ display: 'flex', alignItems: 'flex-start', gap: 4, flex: 1, minWidth: 0 }}>
          <div
            role="button"
            data-testid={`evolution-funnel-${col.key}`}
            title={`打开「${col.tab === 'proposals' ? '提案' : '决策'}」页签`}
            onClick={() => onOpenTab(col.tab)}
            style={{ flex: 1, minWidth: 0, cursor: 'pointer', borderRadius: 8, padding: '4px 8px', transition: 'background 0.15s' }}
            onMouseEnter={(e) => (e.currentTarget.style.background = token.colorFillTertiary)}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
          >
            <Space size={6}>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>{col.label}</Typography.Text>
              <Typography.Text strong data-testid={`evolution-funnel-${col.key}-count`}>{col.items.length}</Typography.Text>
            </Space>
            <div data-testid={`evolution-funnel-${col.key}-dots`} style={{ marginTop: 4, height: 10, display: 'flex', gap: 3, flexWrap: 'wrap' }}>
              {col.items.slice(0, FUNNEL_DOTS).map((color, j) => (
                <span key={j} style={{ width: 7, height: 7, borderRadius: '50%', background: color, display: 'inline-block' }} />
              ))}
              {col.items.length > FUNNEL_DOTS ? (
                <Typography.Text type="secondary" style={{ fontSize: 10, lineHeight: '10px' }}>+{col.items.length - FUNNEL_DOTS}</Typography.Text>
              ) : null}
              {col.items.length === 0 ? <Typography.Text type="secondary" style={{ fontSize: 10, lineHeight: '10px' }}>—</Typography.Text> : null}
            </div>
          </div>
          {i < cols.length - 1 ? <Typography.Text type="secondary" style={{ marginTop: 2 }}>→</Typography.Text> : null}
        </div>
      ))}
    </div>
  );
}

/** v2.2 §5.3 运行中子 agent 进度行：「{role} · 第 N 步 · {最近工具}」（从 trace 按 sub_id 聚合） */
function agentProgressOf(trace: TraceItem[], runId: string): { steps: number; tool: string | null } {
  let steps = 0;
  let tool: string | null = null;
  for (const t of trace) {
    if (t.runId !== runId || t.kind !== 'tool_call') continue;
    steps += 1;
    if (t.tool) tool = t.tool;
  }
  return { steps, tool };
}

export function EvolutionOverview({ detail, onOpenDecisions, onOpenProposal, onOpenTab }: {
  detail: EvolutionDetail;
  onOpenDecisions: () => void;
  onOpenProposal: (id: string) => void;
  onOpenTab: (t: OverviewTab) => void;
}) {
  const navigate = useNavigate();
  const chat = useEvolutionStore((s) => s.chat);
  const wakeNow = useEvolutionStore((s) => s.wakeNow);
  const pause = useEvolutionStore((s) => s.pause);
  const resume = useEvolutionStore((s) => s.resume);
  const setWakeup = useEvolutionStore((s) => s.setWakeup);
  const cancelRound = useEvolutionStore((s) => s.cancelRound);
  const trace = useEvolutionStore((s) => s.trace);
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const inputRef = useRef<TextAreaRef>(null);

  const p = detail.project;
  // 运行中已运行秒数每秒刷新
  useEffect(() => {
    if (p.status !== 'running' && p.status !== 'initializing') return;
    const t = setInterval(() => setTick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [p.status]);
  void tick;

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

  const activeRound = activeRoundOf(detail);
  const roundNo = detail.rounds.length;
  const pending = useMemo(() => detail.decisions.filter((d) => d.status === 'pending'), [detail.decisions]);
  const activeOpps = useMemo(
    () => detail.state.opportunities.filter((o) => !OPPORTUNITY_TERMINAL.has(o.status)).slice(0, 5),
    [detail.state.opportunities],
  );
  const finalProposals = useMemo(
    () => detail.state.proposals.filter((x) => x.status === 'final').slice(0, 5),
    [detail.state.proposals],
  );
  const recent = useMemo(() => [...detail.rounds].reverse().slice(0, 5), [detail.rounds]);
  const goals = detail.docs.goals?.trim();

  const send = async () => {
    const t = text.trim();
    if (!t) return;
    setText('');
    await run(() => chat(p.workspaceId, t))();
  };

  // 「继续讨论」（提案抽屉）→ 预填到底部输入框并聚焦
  useEffect(() => {
    const onPrefill = (e: Event) => {
      const v = (e as CustomEvent<string>).detail;
      if (typeof v === 'string' && v) setText((cur) => (cur.trim() ? `${cur.trim()}\n${v}` : v));
    };
    window.addEventListener('evolution:prefill', onPrefill);
    return () => window.removeEventListener('evolution:prefill', onPrefill);
  }, []);
  useEffect(() => {
    if (text) inputRef.current?.focus();
  }, [text]);

  return (
    <div data-testid="evolution-tab-overview" style={{ maxWidth: 860 }}>
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 12 }} /> : null}

      <Card title="提案全景" testId="evolution-funnel-card">
        <Funnel detail={detail} onOpenTab={onOpenTab} />
      </Card>

      <Card
        title="当前目标"
        extra={
          <Button variant="text" size="small" onClick={() => navigate(`/agent/evolution/${p.workspaceId}?tab=knowledge`)}>
            调整
          </Button>
        }
        testId="evolution-goals-card"
      >
        <Typography.Paragraph style={{ marginBottom: goals ? 8 : 0 }}>
          {p.vision?.trim() ? p.vision : <Typography.Text type="secondary">还没有愿景——去「项目知识」写一句话，负责人会用它判断方向。</Typography.Text>}
        </Typography.Paragraph>
        {goals ? (
          <Typography.Paragraph type="secondary" style={{ fontSize: 13, marginBottom: 0, whiteSpace: 'pre-wrap' }}>
            {goals.length > 400 ? `${goals.slice(0, 400)}…` : goals}
          </Typography.Paragraph>
        ) : null}
      </Card>

      <Card
        title="状态"
        extra={
          <Space size={4}>
            {p.status === 'sleeping' || p.status === 'waiting_event' ? (
              <Button variant="text" size="small" icon={<Zap size={13} />} disabled={busy} onClick={() => void run(() => wakeNow(p.workspaceId))()}>
                立即唤醒
              </Button>
            ) : null}
            {p.status === 'sleeping' && p.nextWakeup?.mode !== 'on_decision' ? (
              <DatePicker
                showTime
                size="small"
                value={p.nextWakeup?.at ? dayjs(p.nextWakeup.at) : undefined}
                disabledDate={(d) => d.isBefore(dayjs().startOf('day'))}
                onChange={(v) => {
                  const at = v?.valueOf();
                  if (at) void run(() => setWakeup(p.workspaceId, at));
                }}
                placeholder="修改时间"
              />
            ) : null}
            {p.status === 'running' || p.status === 'initializing' ? (
              <Button variant="text" size="small" danger disabled={busy} onClick={() => void run(() => cancelRound(p.workspaceId))}>
                停止本轮
              </Button>
            ) : null}
            {p.status !== 'paused' && p.status !== 'running' && p.status !== 'initializing' ? (
              <Button variant="text" size="small" disabled={busy} onClick={() => void run(() => pause(p.workspaceId))}>
                暂停
              </Button>
            ) : null}
          </Space>
        }
        testId="evolution-status-card"
      >
        {p.status === 'running' || p.status === 'initializing' ? (
          <Space direction="vertical" size={4} style={{ width: '100%' }}>
            <Space>
              <Spin size="small" />
              <Typography.Text>
                第 {roundNo} 轮 · 已运行 {activeRound ? fmtDuration(Date.now() - activeRound.startedAt) : '—'}
              </Typography.Text>
            </Space>
            {activeRound?.agents?.length ? (
              <Space direction="vertical" size={2} style={{ width: '100%' }} data-testid="evolution-running-agents">
                {activeRound.agents.map((a) => {
                  const prog = agentProgressOf(trace, a.runId);
                  return (
                    <Typography.Text key={a.runId} type="secondary" style={{ fontSize: 12 }} data-testid={`evolution-running-agent-${a.runId}`}>
                      {a.role || a.kind} · {prog.steps ? `第 ${prog.steps} 步${prog.tool ? ` · ${prog.tool}` : ''}` : '刚派出'}
                    </Typography.Text>
                  );
                })}
              </Space>
            ) : null}
          </Space>
        ) : null}
        {p.status === 'sleeping' ? (
          <Space direction="vertical" size={4} style={{ width: '100%' }}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>上次结论</Typography.Text>
            <Space align="start" wrap>
              {p.lastRound ? <OutcomeTag outcome={p.lastRound.outcome} /> : null}
              <Typography.Text style={{ fontSize: 13 }}>{lastRoundText(p.lastRound)}</Typography.Text>
            </Space>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              下次唤醒：{wakeupText(p.nextWakeup)}
            </Typography.Text>
            {p.nextWakeup?.reason ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                原因：{p.nextWakeup.reason}
              </Typography.Text>
            ) : null}
            {p.nextWakeup?.focus ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                重点：{p.nextWakeup.focus}
              </Typography.Text>
            ) : null}
          </Space>
        ) : null}
        {p.status === 'waiting_event' ? (
          <Space direction="vertical" size={4} style={{ width: '100%' }}>
            <Typography.Text>负责人在等你定夺后继续：</Typography.Text>
            {pending.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                没有待定夺的决策（可能已被处理），可点「立即唤醒」继续。
              </Typography.Text>
            ) : (
              pending.map((d) => (
                <div key={d.id} role="button" style={{ cursor: 'pointer', fontSize: 13 }} onClick={onOpenDecisions}>
                  <Tag color="orange">{d.id}</Tag>
                  {d.title}
                </div>
              ))
            )}
          </Space>
        ) : null}
        {p.status === 'paused' ? (
          <Space>
            <Typography.Text type="secondary">已暂停：负责人不会自动醒来。</Typography.Text>
            <Button variant="primary" size="small" loading={busy} onClick={() => void run(() => resume(p.workspaceId))}>
              恢复
            </Button>
          </Space>
        ) : null}
        {p.status === 'error' ? (
          <Space direction="vertical" size={4}>
            <Typography.Text type="danger">上一轮出错。</Typography.Text>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {lastRoundText(p.lastRound)}
            </Typography.Text>
            <Button variant="secondary" size="small" loading={busy} onClick={() => void run(() => wakeNow(p.workspaceId))}>
              再试一次
            </Button>
          </Space>
        ) : null}
      </Card>

      {pending.length ? (
        <Card
          title={`需要你的决策（${pending.length}）`}
          extra={
            <Button variant="text" size="small" onClick={onOpenDecisions}>
              全部
            </Button>
          }
          testId="evolution-decisions-card"
        >
          <Space direction="vertical" size={6} style={{ width: '100%' }}>
            {pending.slice(0, 3).map((d) => (
              <div key={d.id} role="button" style={{ cursor: 'pointer' }} onClick={onOpenDecisions}>
                <Typography.Text style={{ fontSize: 13 }}>{d.title}</Typography.Text>
                <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 8 }}>
                  {clip(d.whyUser, 60)}
                </Typography.Text>
              </div>
            ))}
            {finalProposals.length ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                另有 {finalProposals.length} 份提案等你定夺（见「提案」）
              </Typography.Text>
            ) : null}
          </Space>
        </Card>
      ) : null}

      {activeOpps.length ? (
        <Card title="正在推进" testId="evolution-opportunities-card">
          <Space direction="vertical" size={4} style={{ width: '100%' }}>
            {activeOpps.map((o) => {
              const linked = detail.state.proposals.find((x) => x.opportunityId === o.id);
              return (
                <div key={o.id} style={{ fontSize: 13 }}>
                  <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, marginRight: 6 }}>{o.id}</Typography.Text>
                  {o.title}
                  <Tag color={(OPPORTUNITY_META[o.status] ?? { color: 'default' }).color} style={{ marginLeft: 8 }}>
                    {(OPPORTUNITY_META[o.status] ?? { text: o.status }).text}
                  </Tag>
                  <OpportunityKindTag kind={o.kind} />
                  {linked ? (
                    <Tag color={PROPOSAL_META[linked.status].color} style={{ cursor: 'pointer' }} onClick={() => onOpenProposal(linked.id)}>
                      {linked.id} · {PROPOSAL_META[linked.status].text}
                    </Tag>
                  ) : null}
                </div>
              );
            })}
          </Space>
        </Card>
      ) : null}

      <Card title="最近进展" testId="evolution-recent-card">
        {recent.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            还没有运行记录
          </Typography.Text>
        ) : (
          <Space direction="vertical" size={6} style={{ width: '100%' }}>
            {recent.map((r: RoundRecord) => (
              <div key={r.id} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 13 }}>
                <Typography.Text type="secondary" style={{ fontSize: 12, flexShrink: 0 }}>
                  {fmtTime(r.finishedAt ?? r.startedAt)}
                </Typography.Text>
                <OutcomeTag outcome={r.outcome} />
                <Typography.Text style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: r.summary }} type={r.outcome === 'no_action' ? 'secondary' : undefined}>
                  {r.summary || (r.finished ? '（无摘要）' : '进行中…')}
                </Typography.Text>
              </div>
            ))}
          </Space>
        )}
      </Card>

      <div style={{ display: 'flex', gap: 8, alignItems: 'flex-end', marginTop: 4 }} data-testid="evolution-chat-input">
        <Input.TextArea
          ref={inputRef}
          rows={2}
          autoSize={{ minRows: 1, maxRows: 5 }}
          placeholder={p.status === 'running' || p.status === 'initializing' ? '对负责人说…（运行中：作为补充指令注入本轮）' : '对负责人说…（将起一轮新对话）'}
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
        <Button variant="primary" icon={<Send size={14} />} loading={busy} disabled={!text.trim()} onClick={() => void send()}>
          发送
        </Button>
      </div>
    </div>
  );
}
