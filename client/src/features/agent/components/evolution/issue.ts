/**
 * D57 v5 事项模型（契约 §2~§4）：ProjectIssue → 渲染用 IssueVM。
 * - 三维状态：stage（工作阶段）/ runState（运行状态）/ outcome（工作结果）的中文与配色
 * - 四格流水线：v5 没有 progress 字段，按 stage 映射（v4 的 IssueView 直接用壳给的 progress）
 * - 动作：v4 的 IssueAction（去定夺/采纳并实施/补充一句/不要这个/建议定夺）+
 *   v5 的项目指令（暂停/恢复/关闭/重新打开/停止任务/补充要求）
 * 壳未升级（project_issues 不存在）时全览回落 detail.issues（v4 IssueView），同一个 VM 出口渲染。
 */

import type {
  IssueAction,
  IssuePriority,
  IssueProgress,
  IssueStepState,
  IssueView,
  ProjectIssue,
  ProjectOutcome,
  ProjectPlan,
  ProjectClaim,
  ProjectRequirement,
  ProjectRunState,
  ProjectStage,
  ProjectTask,
} from '../../bridge/evolution';

export const STAGE_META: Record<ProjectStage, { text: string; color: string }> = {
  received: { text: '已收到', color: 'default' },
  investigating: { text: '调查中', color: 'blue' },
  diagnosed: { text: '已定位', color: 'cyan' },
  planning: { text: '方案中', color: 'cyan' },
  reviewing: { text: '评审中', color: 'geekblue' },
  ready: { text: '方案就绪', color: 'purple' },
  implementing: { text: '实施中', color: 'processing' },
  verifying: { text: '验证中', color: 'processing' },
  accepted: { text: '已确认', color: 'green' },
  done: { text: '已完成', color: 'green' },
  cancelled: { text: '已关闭', color: 'default' },
  paused: { text: '已暂停', color: 'gold' },
};

/** 阶段流转六大步（事项抽屉头部 stepper）：把 11 个 stage 归并成一条一眼能看懂的路径 */
export const ISSUE_PHASES: { key: string; label: string; stages: string[] }[] = [
  { key: 'receive', label: '接收', stages: ['received'] },
  { key: 'investigate', label: '调查', stages: ['investigating', 'diagnosed'] },
  { key: 'plan', label: '方案', stages: ['planning', 'reviewing', 'ready'] },
  { key: 'implement', label: '实施', stages: ['implementing'] },
  { key: 'verify', label: '验证', stages: ['verifying'] },
  { key: 'done', label: '完成', stages: ['accepted', 'done'] },
];

/** stage → 所在大步步号（-1=不在主流程上：cancelled / paused / awaiting_user） */
export function phaseIndexOf(stage: string): number {
  return ISSUE_PHASES.findIndex((p) => p.stages.includes(stage));
}

/** 当前卡在等什么 / 下一步会发生什么（事项抽屉顶部一行人话） */
export function nextHint(vm: IssueVM): string {
  // D57 v8 §4.1：正在评估——会话停了但正在看这一轮干了什么，不是活停了
  if (vm.live === 'judging') return '正在评估这一轮的进度与下一步（很快出结论）';
  if (vm.live === 'processing') return '正在处理——点「看过程」能看到它当下在干什么';
  if (vm.stage === 'cancelled') return '已关闭——要接着做就点「重新打开」';
  if (vm.stage === 'done' || vm.stage === 'accepted') return '这件事已经结束了';
  if (vm.runState === 'waiting_decision') return '等你决定——你的定夺会叫醒负责人继续推进';
  if (vm.runState === 'paused') return vm.pauseReason ? `已暂停：${vm.pauseReason}` : '已暂停——点「恢复」让它接着干';
  if (vm.runState === 'running') return '事项会话正在处理——点右上角「打开会话」看它当下在干什么';
  if (vm.runState === 'queued') return '有任务在排队，等执行体领取';
  if (vm.runState === 'blocked') return '受阻——等负责人重新安排';
  if (vm.runState === 'waiting_dependency') return '等前置任务完成';
  if (vm.runState === 'ended') return '这一轮已结束';
  if (vm.nextCheckAt) {
    return `等负责人到点推进（${new Date(vm.nextCheckAt).toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' })} 再看）`;
  }
  return '等负责人安排下一步';
}

export const RUN_STATE_META: Record<ProjectRunState, { text: string; color: string }> = {
  idle: { text: '空闲', color: 'default' },
  queued: { text: '排队中', color: 'default' },
  running: { text: '运行中', color: 'green' },
  waiting_dependency: { text: '等前置', color: 'gold' },
  waiting_decision: { text: '等你决定', color: 'orange' },
  blocked: { text: '受阻', color: 'volcano' },
  paused: { text: '已暂停', color: 'gold' },
  ended: { text: '已结束', color: 'default' },
};

export const OUTCOME_STATE_META: Record<ProjectOutcome, { text: string; color: string }> = {
  none: { text: '', color: 'default' },
  confirmed: { text: '已确认', color: 'blue' },
  not_reproduced: { text: '未复现', color: 'default' },
  no_change_needed: { text: '无需改动', color: 'green' },
  // v5.1：执行方报完成即完成（与「已验证」是说法不同，不是高低之分）
  completed: { text: '已完成', color: 'green' },
  partial: { text: '部分完成', color: 'gold' },
  failed: { text: '失败', color: 'red' },
  verify_failed: { text: '验证未过', color: 'red' },
  verified: { text: '已验证', color: 'green' },
  needs_human: { text: '需你确认', color: 'orange' },
};

/** 终态 stage：不再推进（done/accepted 落「最近成果」，cancelled 落「已结束」） */
export const TERMINAL_STAGES: ReadonlySet<string> = new Set(['done', 'accepted', 'cancelled']);

const STEP_KEYS: (keyof IssueProgress)[] = ['research', 'plan', 'implement', 'verify'];

/**
 * stage → 四格流水线：done = 已走过的格数，current = 当前格（-1 = 没有正在进行的一格）。
 * 还没轮到的格显 todo；cancelled 四格全 none（虚线，不适用）。
 */
const STAGE_PIPELINE: Record<ProjectStage, { done: number; current: number }> = {
  received: { done: 0, current: 0 },
  investigating: { done: 0, current: 0 },
  diagnosed: { done: 1, current: -1 },
  planning: { done: 1, current: 1 },
  reviewing: { done: 1, current: 1 },
  ready: { done: 2, current: -1 },
  implementing: { done: 2, current: 2 },
  verifying: { done: 3, current: 3 },
  accepted: { done: 4, current: -1 },
  done: { done: 4, current: -1 },
  cancelled: { done: 0, current: -1 },
  // paused 不是流程上的一步：四格保持虚线的「不适用」由 pipelineOfStage 单独处理
  paused: { done: 0, current: -1 },
};

export function pipelineOfStage(stage: string): IssueProgress {
  if (stage === 'cancelled' || stage === 'paused') return { research: 'none', plan: 'none', implement: 'none', verify: 'none' };
  const { done, current } = STAGE_PIPELINE[stage as ProjectStage] ?? { done: 0, current: 0 };
  const out: IssueProgress = { research: 'todo', plan: 'todo', implement: 'todo', verify: 'todo' };
  STEP_KEYS.forEach((k, i) => {
    const state: IssueStepState = i < done ? 'done' : i === current ? 'current' : 'todo';
    out[k] = state;
  });
  return out;
}

/** v5 项目指令（壳直写 issues.json，立即生效 + 记一条时间线） */
export type IssueV5Action = 'pause' | 'resume' | 'close' | 'reopen' | 'stop_task' | 'adjust' | 'requirement';

export const V5_ACTION_TEXT: Record<IssueV5Action, string> = {
  pause: '先不做',
  resume: '恢复',
  close: '关闭',
  reopen: '重新打开',
  stop_task: '停止任务',
  adjust: '补充给执行者',
  requirement: '补充要求',
};

/** 批量调整（M5）：三个批量指令 = 对每个选中项各调一次对应的 project_issue_* */
export type BulkAction = 'pause' | 'resume' | 'close';

export interface IssueVM {
  id: string;
  title: string;
  kind: string;
  source: string;
  priority: IssuePriority;
  /** v4 回落的 awaiting_user 也收在这里 */
  stage: ProjectStage | 'awaiting_user';
  stageText: string;
  stageColor: string;
  /** 原始词表（中文文案之外出钮/分区用） */
  runState: ProjectRunState | null;
  outcome: ProjectOutcome | null;
  runStateText: string | null;
  runStateColor: string;
  outcomeText: string | null;
  outcomeColor: string;
  progress: IssueProgress;
  summary: string;
  nextStep: string;
  /** D57 v7：事项会话 id（空=还没派发，不出「看过程」入口） */
  sessionId: string;
  /** D57 v8 §4.1：正在评估（会话已收口等判定 / 判定轮已起）——事项行出「评估中…」 */
  judging: boolean;
  /** 2026-12-31：实时态（与状态标签簇分开显示的那条）：processing=处理中 / judging=评估中 / null */
  live: 'processing' | 'judging' | null;
  refs: {
    opportunityId?: string;
    proposalId?: string;
    decisionId?: string;
    suggestionId?: string;
    branch?: string;
    testsPassed?: number;
  };
  counts: { evidence: number; risks: number; comments: number };
  /** v4 动作（壳按 refs 派） */
  actions: IssueAction[];
  requirements: ProjectRequirement[];
  plan: ProjectPlan | null;
  pauseReason: string;
  /** v6 §3.1：下次该推进的时刻（null=没安排）与自主度 */
  nextCheckAt: number | null;
  autoState: 'free' | 'confirm' | 'hold';
  tasks: ProjectTask[];
  /** claim 运行态（壳合成；v4 回落为空） */
  claims: ProjectClaim[];
  /** 运行中的任务（停止任务用） */
  runningTaskId: string | null;
  /** 补充要求的投递目标：运行中优先，否则最后一个任务 */
  taskId: string | null;
  /** 数据来自 project_issues（v5 壳）；false = 回落 v4 派生视图，v5 指令钮不出 */
  v5: boolean;
  createdAt: number;
  updatedAt: number;
}

/** 实时态文案（2026-12-31：与状态标签簇分开显示的那条） */
export const LIVE_TEXT: Record<'processing' | 'judging', string> = {
  processing: '处理中',
  judging: '评估中',
};

/** 事项实时态：新壳给 live（processing/judging）；旧壳只给 judging；过渡态按 runState=running 当处理中 */
function liveOf(i: ProjectIssue): IssueVM['live'] {
  const v = typeof i.live === 'string' ? i.live : '';
  if (v === 'processing' || v === 'judging') return v;
  if (i.judging === true) return 'judging';
  return i.runState === 'running' ? 'processing' : null;
}

/** 状态标签簇里要不要出「运行态」标：running/idle 已由实时态徽标表达（处理中/没在干），不重复 */
export function runStateTagOf(vm: IssueVM): { text: string; color: string } | null {
  if (!vm.runState || !vm.runStateText) return null;
  if (vm.runState === 'running' || vm.runState === 'idle') return null;
  return { text: vm.runStateText, color: vm.runStateColor };
}

/** 三维状态一行文案：「处理中 · 实施中 · 部分完成」（空项自动省；运行态与徽标去重） */
export function stateLine(vm: IssueVM): string {
  return [vm.live ? LIVE_TEXT[vm.live] : null, vm.stageText, runStateTagOf(vm)?.text ?? null, vm.outcomeText]
    .filter((x) => !!x)
    .join(' · ');
}

function priorityOf(v: unknown): IssuePriority {
  return v === 'high' || v === 'low' ? v : 'normal';
}

function str(v: unknown): string {
  return typeof v === 'string' ? v : '';
}

export function vmFromProjectIssue(i: ProjectIssue): IssueVM {
  const stage = str(i.stage) as ProjectStage;
  const stageMeta = STAGE_META[stage] ?? { text: stage || '未知', color: 'default' };
  const runState = str(i.runState) as ProjectRunState;
  const runMeta = runState ? RUN_STATE_META[runState] : undefined;
  const outcome = str(i.outcome) as ProjectOutcome;
  const outcomeMeta = outcome && outcome !== 'none' ? OUTCOME_STATE_META[outcome] : undefined;
  const tasks = i.tasks ?? [];
  const claims = i.claims ?? [];
  const runningClaim = claims.find((c) => c.state === 'running');
  const taskIds = i.links?.taskIds ?? [];
  const lastTaskId = tasks.length ? tasks[tasks.length - 1].id : taskIds.length ? taskIds[taskIds.length - 1] : null;
  const runningTaskId = runningClaim?.taskId ?? null;
  return {
    id: i.id,
    title: i.title,
    kind: str(i.kind),
    source: str(i.source),
    priority: priorityOf(i.priority),
    stage,
    stageText: stageMeta.text,
    stageColor: stageMeta.color,
    runState: runMeta ? runState : null,
    outcome: outcomeMeta ? outcome : null,
    runStateText: runMeta?.text ?? null,
    runStateColor: runMeta?.color ?? 'default',
    outcomeText: outcomeMeta?.text ?? null,
    outcomeColor: outcomeMeta?.color ?? 'default',
    progress: pipelineOfStage(stage),
    summary: str(i.summary),
    nextStep: str(i.nextStep),
    sessionId: str(i.sessionId),
    judging: i.judging === true,
    // 实时态：新壳给 live；旧壳只给 judging（当评估中）
    live: liveOf(i),
    refs: {
      opportunityId: i.links?.opportunityId ?? undefined,
      proposalId: i.links?.proposalId ?? undefined,
      decisionId: i.links?.decisionIds?.length ? i.links.decisionIds[0] : undefined,
    },
    counts: { evidence: 0, risks: 0, comments: 0 },
    actions: [],
    requirements: i.requirements ?? [],
    plan: i.plan ?? null,
    pauseReason: str(i.pauseReason),
    nextCheckAt: typeof i.nextCheckAt === 'number' && i.nextCheckAt > 0 ? i.nextCheckAt : null,
    autoState: i.autoState === 'confirm' || i.autoState === 'hold' ? i.autoState : 'free',
    tasks,
    claims,
    runningTaskId,
    taskId: runningTaskId ?? lastTaskId,
    v5: true,
    createdAt: i.createdAt ?? 0,
    updatedAt: i.updatedAt ?? 0,
  };
}

export function vmFromIssueView(v: IssueView): IssueVM {
  const stageMeta = { text: v.stageLabel, color: v.stage === 'awaiting_user' ? 'orange' : v.stage === 'cancelled' ? 'default' : v.stage === 'done' ? 'green' : 'blue' };
  return {
    id: v.id,
    title: v.title,
    kind: v.kind,
    source: v.source,
    priority: priorityOf(v.priority),
    // v4 词表（concluded/planned/paused）与 v5 stage 不同名，这里只当展示/分区判据用
    stage: v.stage as IssueVM['stage'],
    stageText: stageMeta.text,
    stageColor: stageMeta.color,
    runState: null,
    outcome: null,
    runStateText: null,
    runStateColor: 'default',
    outcomeText: null,
    outcomeColor: 'default',
    progress: {
      research: v.progress?.research ?? 'todo',
      plan: v.progress?.plan ?? 'todo',
      implement: v.progress?.implement ?? 'todo',
      verify: v.progress?.verify ?? 'todo',
    },
    summary: v.summary,
    nextStep: v.nextAction,
    sessionId: '',
    judging: false,
    live: null,
    refs: {
      opportunityId: v.refs?.opportunityId,
      proposalId: v.refs?.proposalId,
      decisionId: v.refs?.decisionId,
      suggestionId: v.refs?.suggestionId,
      branch: v.refs?.branch,
      testsPassed: v.refs?.testsPassed,
    },
    counts: v.counts ?? { evidence: 0, risks: 0, comments: 0 },
    actions: v.actions ?? [],
    requirements: [],
    plan: null,
    pauseReason: '',
    // 旧视图（v4 回落）没有节拍字段
    nextCheckAt: null,
    autoState: 'free',
    tasks: [],
    claims: [],
    runningTaskId: null,
    taskId: null,
    v5: false,
    createdAt: v.createdAt ?? 0,
    updatedAt: v.updatedAt ?? 0,
  };
}

/** 四区分组（v5：runState 定「等你决定/暂停」，stage 定终态；v4 回落按 stage） */
export function issueZone(vm: IssueVM): 'awaiting' | 'active' | 'done' | 'ended' {
  if (vm.stage === 'cancelled') return 'ended';
  if (vm.stage === 'awaiting_user') return 'awaiting';
  if (vm.outcome === 'needs_human' || vm.runState === 'waiting_decision') return 'awaiting';
  if (vm.stage === 'done' || vm.stage === 'accepted') return 'done';
  return 'active';
}

/** 按状态出指令钮：已关闭只剩「重新打开」；已暂停/等决定出「恢复」；其余出「先不做/关闭/补充要求」 */
export function v5ActionsOf(vm: IssueVM): IssueV5Action[] {
  if (!vm.v5) return [];
  if (vm.stage === 'cancelled') return ['reopen'];
  if (vm.stage === 'done' || vm.stage === 'accepted') return [];
  const out: IssueV5Action[] = [];
  if (vm.runState === 'paused') out.push('resume');
  else out.push('pause');
  out.push('close');
  if (vm.runningTaskId) out.push('stop_task');
  if (vm.runningTaskId) out.push('adjust');
  out.push('requirement');
  return out;
}

/** 任务状态中文（详情抽屉的任务行） */
export const TASK_STATUS_META: Record<string, { text: string; color: string }> = {
  queued: { text: '排队中', color: 'default' },
  done: { text: '已完成', color: 'green' },
  failed: { text: '失败', color: 'red' },
  cancelled: { text: '已取消', color: 'default' },
};

export const CLAIM_STATE_META: Record<string, { text: string; color: string }> = {
  running: { text: '执行中', color: 'green' },
  done: { text: '已完成', color: 'green' },
  failed: { text: '失败', color: 'red' },
  cancelled: { text: '已取消', color: 'default' },
  lost: { text: '已丢失', color: 'orange' },
};
