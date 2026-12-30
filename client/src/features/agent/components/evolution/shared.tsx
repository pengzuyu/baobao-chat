/**
 * 项目进化页面共用小件：状态色/文案、Tag 映射、时间格式化。
 */

import { useMemo } from 'react';
import { Select, Tag, Typography, theme } from 'antd';
import { DEFAULT_MODEL_KEY, buildModelGroups, modelLabelOf, modelRefListed } from '../../utils/modelPref';
import { useAgentStore } from '../../store/agent';
import type { CSSProperties, ReactNode } from 'react';
import type {
  Decision,
  EvolutionMode,
  EvolutionProjectView,
  EvolutionStatus,
  LastRound,
  NextWakeup,
  OpportunityStatus,
  ProposalMeta,
  ProposalStatus,
  RoundOutcome,
  RoundTrigger,
} from '../../bridge/evolution';

export const STATUS_META: Record<EvolutionStatus, { color: string; text: string }> = {
  running: { color: 'green', text: '运行中' },
  initializing: { color: 'blue', text: '初始化中' },
  sleeping: { color: 'default', text: '休眠' },
  waiting_event: { color: 'orange', text: '等待决策' },
  paused: { color: 'gold', text: '已暂停' },
  error: { color: 'red', text: '出错' },
  disabled: { color: 'default', text: '未开启' },
};

export const OUTCOME_META: Record<RoundOutcome, { color: string; text: string }> = {
  no_action: { color: 'default', text: '无进展' },
  discovered: { color: 'blue', text: '发现机会' },
  researched: { color: 'cyan', text: '完成研究' },
  progressed: { color: 'green', text: '有进展' },
  need_decision: { color: 'orange', text: '需要决策' },
  proposed: { color: 'purple', text: '产出提案' },
  rejected: { color: 'default', text: '方案被否' },
  waiting_decision: { color: 'orange', text: '等待决策' },
  blocked: { color: 'volcano', text: '被中断' },
  failed: { color: 'red', text: '失败' },
  skipped: { color: 'default', text: '跳过' },
  // v3 轻回合 / 实施轮
  report: { color: 'cyan', text: '后台回报' },
  patrol: { color: 'default', text: '巡检' },
  implemented: { color: 'geekblue', text: '已实施' },
};

export const PROPOSAL_META: Record<ProposalStatus, { color: string; text: string }> = {
  draft: { color: 'default', text: '草稿' },
  shaping: { color: 'blue', text: '成形中' },
  reviewing: { color: 'cyan', text: '审阅中' },
  final: { color: 'purple', text: '待你定夺' },
  accepted: { color: 'green', text: '已采纳' },
  deferred: { color: 'gold', text: '暂缓' },
  rejected: { color: 'default', text: '已拒绝' },
  implemented: { color: 'geekblue', text: '已实施' },
};

/** 机会状态（RT 词表）：按阶段着色；rejected/archived/superseded 终态灰 */
export const OPPORTUNITY_META: Record<OpportunityStatus, { color: string; text: string }> = {
  investigating: { color: 'blue', text: '调查中' },
  evidence: { color: 'blue', text: '收集证据' },
  evaluating: { color: 'cyan', text: '评估中' },
  shaping: { color: 'cyan', text: '成形中' },
  reviewing: { color: 'cyan', text: '审阅中' },
  watching: { color: 'gold', text: '观察中' },
  waiting_decision: { color: 'orange', text: '等你决策' },
  proposed: { color: 'purple', text: '已成提案' },
  rejected: { color: 'default', text: '已否决' },
  archived: { color: 'default', text: '已归档' },
  superseded: { color: 'default', text: '已取代' },
};

/** 机会终态（不再推进，列表里灰色、不计「正在推进」） */
export const OPPORTUNITY_TERMINAL: ReadonlySet<string> = new Set(['rejected', 'archived', 'superseded']);

/** 页面内卡片容器（全览/各 Tab 共用；antd Card 的轻量替代，与 SchedulesPage 布局同风格） */
export function EvoCard({ title, extra, children, testId }: { title: ReactNode; extra?: ReactNode; children: ReactNode; testId?: string }) {
  return (
    <div
      data-testid={testId}
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 10, padding: '12px 16px', marginBottom: 12 }}
    >
      <div style={{ display: 'flex', alignItems: 'center', marginBottom: 8 }}>
        <Typography.Text strong>{title}</Typography.Text>
        <div style={{ flex: 1 }} />
        {extra}
      </div>
      {children}
    </div>
  );
}

export const OPPORTUNITY_KIND_LABELS: Record<string, string> = {
  bug: '缺陷',
  feature: '功能',
  improvement: '改进',
  performance: '性能',
  experience: '体验',
  innovation: '创新',
  research: '研究',
};

export function OpportunityKindTag({ kind }: { kind?: string | null }) {
  if (!kind) return null;
  return <Tag>{OPPORTUNITY_KIND_LABELS[kind] ?? kind}</Tag>;
}

export const TRIGGER_TEXT: Record<RoundTrigger, string> = {
  scheduled: '定时',
  manual: '手动',
  decision: '决策后',
  goal: '目标变更',
  chat: '对话',
  init: '初始化',
  precheck: '预检',
  subagent_report: '后台回报',
  implement: '实施',
  patrol: '巡检',
  followup: '定时汇报',
  checkback: '到期推进',
  catchup: '重启接续',
};

export const DECISION_STATUS_META: Record<Decision['status'], { color: string; text: string }> = {
  pending: { color: 'orange', text: '待定夺' },
  resolved: { color: 'green', text: '已定夺' },
  deferred: { color: 'gold', text: '暂缓' },
  obsolete: { color: 'default', text: '已失效' },
};

export const TENDENCY_LABELS: Record<number, string> = {
  1: '稳定维护',
  2: '谨慎改进',
  3: '平衡发展',
  4: '积极探索',
  5: '大胆创新',
};

export const MODE_LABELS: Record<EvolutionMode, string> = {
  ask: '按需审批',
  'auto-edit': '自动编辑',
  'full-auto': '完全控制',
};

export function StatusTag({ status }: { status: EvolutionStatus }) {
  const m = STATUS_META[status] ?? { color: 'default', text: status };
  return <Tag color={m.color}>{m.text}</Tag>;
}

/** D62：项目「需要决定」合计 = 待定夺 + 提案 + 事项等你决定（三项合并一个橙 chip，
 *  悬停 title 列明细——用户拍板「合并吧」） */
export function projectNeedCount(p: EvolutionProjectView): number {
  return (p.attention?.pendingDecisions ?? 0) + (p.attention?.finalProposals ?? 0) + (p.issueStats?.waiting ?? 0);
}

/** D62：项目「事项运行」合计 = 处理中 + 评估中（事项会话跑着一轮 / 执行体在跑 / 判定中） */
export function projectIssueRun(p: EvolutionProjectView): number {
  return (p.issueStats?.processing ?? 0) + (p.issueStats?.judging ?? 0);
}

/** D62：已停止 = 关闭进化过（disabled 且初始化过）；未开启 = 从未开启（合成项目）。
 *  两者同为 status=disabled，靠 initializedAt 分判——悬停/文案不同、已停止出灰点 */
export function projectStopped(p: EvolutionProjectView): boolean {
  return p.status === 'disabled' && !!p.initializedAt;
}

/** D62：左栏项目卡「事项运行 N」chip——蓝底 + 呼吸点（与事项行 LiveBadge 同族），
 *  悬停列处理中/评估中明细 */
export function IssueRunChip({ p, testId }: { p: EvolutionProjectView; testId?: string }) {
  const { token } = theme.useToken();
  const n = projectIssueRun(p);
  if (!n) return null;
  const processing = p.issueStats?.processing ?? 0;
  const judging = p.issueStats?.judging ?? 0;
  return (
    <Tag
      data-testid={testId}
      title={`处理中 ${processing} · 评估中 ${judging}——点开项目看事项行「看过程」`}
      color="processing"
      style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '16px', padding: '0 5px', display: 'inline-flex', alignItems: 'center', gap: 4 }}
    >
      <span
        style={{
          width: 5,
          height: 5,
          borderRadius: '50%',
          background: token.colorPrimary,
          flexShrink: 0,
          animation: 'agc-pulse 0.9s steps(2) infinite',
        }}
      />
      事项运行 {n}
    </Tag>
  );
}

export function OutcomeTag({ outcome }: { outcome: RoundOutcome | null | undefined }) {
  if (!outcome) return <Tag>进行中</Tag>;
  const m = OUTCOME_META[outcome] ?? { color: 'default', text: outcome };
  return <Tag color={m.color}>{m.text}</Tag>;
}

export function ProposalTag({ status }: { status: ProposalStatus | string }) {
  const m = PROPOSAL_META[status as ProposalStatus] ?? { color: 'default', text: status };
  return <Tag color={m.color}>{m.text}</Tag>;
}

/** v3 实施态：最后一次实施记录（分支名 + 测试数 + 提交数）；「合入由你定」=实施轮不合入不 push */
export function ImplementInfo({ p }: { p: ProposalMeta }) {
  const last = p.implement?.[p.implement.length - 1];
  if (!last) return <Typography.Text type="secondary" style={{ fontSize: 12 }}>已实施</Typography.Text>;
  return (
    <div data-testid="evolution-implement-info" style={{ fontSize: 12, display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'baseline' }}>
      <Typography.Text type="secondary">已实施 · 合入由你定</Typography.Text>
      <Typography.Text style={{ fontFamily: 'monospace' }} title={last.branch}>{last.branch}</Typography.Text>
      <Typography.Text type="secondary">测试 {last.testsPassed}/{last.testsRun}</Typography.Text>
      {last.commits?.length ? <Typography.Text type="secondary">{last.commits.length} 提交</Typography.Text> : null}
    </div>
  );
}

/** 实时态徽标（2026-12-31）：与静态状态标签簇**分开**显示的那条——呼吸点 + 处理中 / 评估中…
 *  不再是 Tag，不跟阶段/结果/自主度挤在一起（用户口径：实时状态和状态标签不要显示在一个地方） */
export function LiveBadge({ live, testId, style }: {
  live: 'processing' | 'judging' | null;
  testId?: string;
  style?: CSSProperties;
}) {
  const { token } = theme.useToken();
  if (!live) return null;
  const text = live === 'processing' ? '处理中' : '评估中…';
  const title = live === 'processing'
    ? '事项会话正在跑这一轮（点「看过程」看当下进展）'
    : '事项会话已收口，正在评估这一轮与下一步';
  return (
    <span
      data-testid={testId}
      data-live={live}
      title={title}
      style={{ display: 'inline-flex', alignItems: 'center', gap: 5, fontSize: 11, color: token.colorPrimary, whiteSpace: 'nowrap', flexShrink: 0, ...style }}
    >
      <span
        style={{
          width: 6,
          height: 6,
          borderRadius: '50%',
          background: token.colorPrimary,
          flexShrink: 0,
          animation: 'agc-pulse 0.9s steps(2) infinite',
        }}
      />
      {text}
    </span>
  );
}

/** 状态点（左栏行首）：running 绿脉动 / sleeping 灰 / waiting_event 橙 / paused 黄 / error 红 /
 *  disabled 不显示（已停止=灰点，D62） */
export function StatusDot({ status, stopped }: { status: EvolutionStatus; stopped?: boolean }) {
  if (status === 'disabled') {
    if (!stopped) return <span style={{ display: 'inline-block', width: 8, height: 8 }} />;
    return <span data-dot="stopped" style={{ display: 'inline-block', width: 8, height: 8, borderRadius: '50%', background: '#bfbfbf', flexShrink: 0 }} />;
  }
  const color =
    status === 'running' || status === 'initializing'
      ? '#52c41a'
      : status === 'waiting_event'
        ? '#fa8c16'
        : status === 'paused'
          ? '#faad14'
          : status === 'error'
            ? '#ff4d4f'
            : '#bfbfbf';
  return (
    <span
      data-dot={status}
      style={{
        display: 'inline-block',
        width: 8,
        height: 8,
        borderRadius: '50%',
        background: color,
        flexShrink: 0,
        animation: status === 'running' || status === 'initializing' ? 'agc-pulse 1.6s ease-in-out infinite' : undefined,
      }}
    />
  );
}

export function fmtTime(ms: number | null | undefined): string {
  if (!ms) return '—';
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

export function fmtDuration(ms: number | null | undefined): string {
  if (ms == null) return '—';
  const sec = Math.max(0, Math.round(ms / 1000));
  if (sec < 60) return `${sec}s`;
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min}m${sec % 60}s`;
  const h = Math.floor(min / 60);
  return `${h}h${min % 60}m`;
}

/** 相对时间：3h 后 / 2d 后 / 5m 前 / 刚刚 */
export function fmtRelative(ms: number | null | undefined, now = Date.now()): string {
  if (!ms) return '—';
  const diff = ms - now;
  const abs = Math.abs(diff);
  const p = (n: number) => String(n).padStart(2, '0');
  if (abs < 60_000) return diff >= 0 ? '即将' : '刚刚';
  if (abs < 3_600_000) return `${Math.round(abs / 60_000)}m${diff >= 0 ? '后' : '前'}`;
  if (abs < 86_400_000) return `${Math.round(abs / 3_600_000)}h${diff >= 0 ? '后' : '前'}`;
  if (abs < 7 * 86_400_000) return `${Math.round(abs / 86_400_000)}d${diff >= 0 ? '后' : '前'}`;
  const d = new Date(ms);
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

export function fmtAfterSeconds(sec: number | null | undefined): string {
  if (!sec) return '';
  if (sec % 86_400 === 0) return `${sec / 86_400} 天`;
  if (sec % 3_600 === 0) return `${sec / 3_600} 小时`;
  if (sec % 60 === 0) return `${sec / 60} 分钟`;
  return `${sec} 秒`;
}

/** 项目进化的「模型」下拉（2026-12-31）：与对话 / 定时任务同一份清单（默认 + 我的供应商），
 *  当前值已失效时追加「已失效」组。设置页表单与全览状态卡 chip 共用。 */
export function EvolutionModelSelect({ value, onChange, disabled, size, style, testId }: {
  /** 'default'=跟随全局主模型 / 'p:<供应商ID>:<模型>'=直达引用 */
  value: string;
  onChange: (v: string) => void;
  disabled?: boolean;
  size?: 'small' | 'middle';
  style?: CSSProperties;
  testId?: string;
}) {
  const providers = useAgentStore((s) => s.providers);
  const defaultModel = useAgentStore((s) => s.defaultModel);
  const options = useMemo(() => {
    const [def, ...rest] = buildModelGroups(providers ?? [], defaultModel);
    const groups = [
      {
        label: def.label,
        options: def.options.map((o) => ({ value: o.value, label: o.sub ? `${o.label}（${o.sub}）` : o.label })),
      },
      ...rest.map((g) => ({
        label: g.label,
        options: g.options.map((o) => ({ value: o.value, label: o.label, title: o.sub })),
      })),
    ];
    if (value !== DEFAULT_MODEL_KEY && providers && !modelRefListed(value, providers)) {
      groups.push({
        label: '已失效',
        options: [{ value, label: `${modelLabelOf(value)}（供应商已不存在）` }],
      });
    }
    return groups;
  }, [providers, defaultModel, value]);
  return (
    <Select
      value={value}
      onChange={onChange}
      options={options}
      loading={!providers}
      size={size}
      disabled={disabled}
      style={style}
      popupMatchSelectWidth={false}
      data-testid={testId}
    />
  );
}

/** 左栏副行的「下次」短语：休眠=相对时间 / 等待决策=等决策 / 暂停=已暂停 / 未开启 / 已停止（D62 分判） */
export function nextText(p: EvolutionProjectView, now = Date.now()): string {
  if (p.status === 'disabled') return projectStopped(p) ? '已停止' : '未开启';
  if (p.status === 'running' || p.status === 'initializing') return '本轮进行中';
  if (p.status === 'waiting_event') return '等你决策后继续';
  if (p.status === 'paused') return '已暂停';
  if (p.status === 'error') return '上次出错';
  if (p.nextWakeup?.at) return `下次 ${fmtRelative(p.nextWakeup.at, now)}`;
  return '未安排唤醒';
}

/** 下次唤醒完整描述（全览状态卡）：绝对 + 相对 + 原始意图 */
export function wakeupText(nw: NextWakeup | null): ReactNode {
  if (!nw) return <Typography.Text type="secondary">无计划</Typography.Text>;
  if (nw.mode === 'on_decision') {
    const ids = nw.decisionIds?.length ? `（${nw.decisionIds.join('、')}）` : '';
    return (
      <Typography.Text type="secondary">
        等待决策后继续{ids}
      </Typography.Text>
    );
  }
  if (!nw.at) return <Typography.Text type="secondary">无计划</Typography.Text>;
  const after = fmtAfterSeconds(nw.afterSeconds);
  const suffix = after && nw.mode === 'after' ? `（每 ${after}）` : '';
  return (
    <>
      <Typography.Text strong>{fmtTime(nw.at)}</Typography.Text>
      <Typography.Text type="secondary" style={{ marginLeft: 6 }}>
        {fmtRelative(nw.at)}{suffix}
      </Typography.Text>
    </>
  );
}

/** 上次结论一句话（左栏/状态卡用） */
export function lastRoundText(lr: LastRound | null): string {
  if (!lr) return '尚未运行过';
  return lr.summary?.trim() ? lr.summary.trim() : OUTCOME_META[lr.outcome]?.text ?? lr.outcome;
}

/** 摘要截断（列表行） */
export function clip(text: string | null | undefined, max = 120): string {
  if (!text) return '';
  const t = text.trim();
  return t.length > max ? `${t.slice(0, max)}…` : t;
}

/** token 数展示：12345 → 1.2 万；0 → 0 */
export function fmtTokens(n: number | null | undefined): string {
  if (!n) return '0';
  if (n < 10_000) return String(n);
  const w = n / 10_000;
  return `${w >= 100 ? Math.round(w) : w.toFixed(1)} 万`;
}

/** 旧版用户对话轮首条消息的模板包裹：壳曾把用户原文包成
 *  「【用户对项目负责人说】{原文}\n\n先 project_snapshot …本轮 ≤N 分钟；待决策 ≥M 时…」。
 *  2026-12-30 起首条消息直接送用户原文（纪律在 lead 场景段），历史回放把旧包裹剥掉，
 *  只显示用户当时真正说的话 */
const LEAD_WRAP_HEAD = '【用户对项目负责人说】';
const LEAD_WRAP_TAIL = '\n\n先 project_snapshot 对齐现状再行动';
export function stripLeadTemplate(text: string): string {
  if (!text.startsWith(LEAD_WRAP_HEAD)) return text;
  const rest = text.slice(LEAD_WRAP_HEAD.length);
  const at = rest.indexOf(LEAD_WRAP_TAIL);
  return (at >= 0 ? rest.slice(0, at) : rest).trim();
}
