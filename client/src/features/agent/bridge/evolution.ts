/**
 * 项目进化 IPC 封装（D57 /agent/evolution）：壳侧命令前缀 evolution_*，事件 evolution://event。
 * 数据权威在壳（{userDir}/evolution/projects/<ws-id>/project.json 等），前端只持投影。
 * 非 Tauri（浏览器 dev/preview）返回空数据/不可用标记，页面显示提示。
 * 契约：out/d57-contract.md §3 命令表 / §4 EvolutionProjectView / §5 rounds·nextWakeup 语义。
 */

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { isTauriAvailable } from './tauri';
import type { AttachmentPayload } from './types';

export type EvolutionStatus =
  | 'disabled'
  | 'initializing'
  | 'running'
  | 'sleeping'
  | 'waiting_event'
  | 'paused'
  | 'error';
export type EvolutionMode = 'ask' | 'auto-edit' | 'full-auto';
export type ProposalStatus =
  | 'draft'
  | 'shaping'
  | 'reviewing'
  | 'final'
  | 'accepted'
  | 'deferred'
  | 'rejected'
  /** v3：实施轮完成（隔离分支已产出 diff+门禁证据，未合入） */
  | 'implemented';
/** RT evolution_opportunity 的状态词表（builtin/evolution.rs OPPORTUNITY_STATUSES）；
 * rejected/archived/superseded 为终态 */
export type OpportunityStatus =
  | 'investigating'
  | 'evidence'
  | 'evaluating'
  | 'shaping'
  | 'reviewing'
  | 'watching'
  | 'waiting_decision'
  | 'proposed'
  | 'rejected'
  | 'archived'
  | 'superseded';
export type DecisionStatus = 'pending' | 'resolved' | 'deferred' | 'obsolete';
export type DecisionAction = 'resolve' | 'defer';
export type RoundOutcome =
  | 'no_action'
  | 'discovered'
  | 'researched'
  | 'progressed'
  | 'need_decision'
  | 'proposed'
  | 'rejected'
  | 'waiting_decision'
  | 'blocked'
  | 'failed'
  | 'skipped'
  /** v3 轻回合 / 实施轮（契约 §1）：后台回报 / 巡检 / 已实施 */
  | 'report'
  | 'patrol'
  | 'implemented';
export type RoundTrigger = 'scheduled' | 'manual' | 'decision' | 'goal' | 'chat' | 'init' | 'precheck' | 'subagent_report' | 'implement' | 'patrol' | 'followup' | 'checkback' | 'catchup';

export interface NextWakeup {
  /** after=相对间隔落成的绝对时间 / at=指定时刻 / on_decision=等决策 */
  mode: 'after' | 'at' | 'on_decision';
  /** after/at 落成的绝对 epoch ms；on_decision 为 null */
  at: number | null;
  /** 原始意图（展示用，秒） */
  afterSeconds?: number | null;
  reason?: string | null;
  focus?: string | null;
  decisionIds?: string[] | null;
}

export interface LastRound {
  at: number;
  outcome: RoundOutcome;
  summary: string;
  sessionId: string | null;
}

/** 壳拥有的项目摘要（evolution_list / project_changed 事件同形） */
export interface EvolutionProjectView {
  workspaceId: string;
  workspacePath: string;
  name: string;
  vision: string;
  tendency: 1 | 2 | 3 | 4 | 5;
  mode: EvolutionMode;
  /** null=默认；'p:<provider>:<model>' 直达引用 */
  model: string | null;
  scope: { externalResearch: boolean; sessionHistory: boolean };
  status: EvolutionStatus;
  enabled: boolean;
  initializedAt: number | null;
  nextWakeup: NextWakeup | null;
  lastRound: LastRound | null;
  noActionStreak: number;
  activeRoundId: string | null;
  activeSessionId: string | null;
  /** v3 常驻助手会话（跨轮复用；dashboard 底部对话流投影它）；关闭/暂停/换用户/出错时为 null */
  residentSessionId?: string | null;
  attention: { pendingDecisions: number; finalProposals: number };
  /** D62：事项聚合（与 project_issues 的 live/runState 同口径，只数数）——
   *  左栏项目卡「需要决定 N」（waiting 并入合计）与「事项运行 N」（processing+judging）chips 用；
   *  旧壳缺省按 0 处理 */
  issueStats?: { processing: number; judging: number; waiting: number };
  /** v3 巡检间隔（分钟；缺省 240） */
  patrolEveryMinutes?: number;
  /** v2.2 近 7 天成本（壳侧从 rounds.jsonl 累加；列表行粗算，可缺） */
  cost7d?: { rounds: number; tokensIn: number; tokensOut: number; queuedMs: number };
  /** v2.2 提案全景漏斗（列表行粗算，可缺；全览页用 detail 重算） */
  funnel?: { opportunities: number; confirmed: number; proposals: number; final: number; decided: number };
  /** 保护参数（壳 project.json 透传；可缺） */
  budget?: { maxMinutesPerRound: number; maxPendingDecisions: number };
  /** 以下三项来自 workspace.list（列表用，可缺） */
  sessionCount?: number;
  lastOpenedAt?: number;
  isRepo?: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface RoundAgent {
  runId: string;
  role: string;
  kind: string;
  /** 派出时=任务摘要，归队后=结果摘要 */
  summary: string;
  /** 壳侧 bool：派出时先记 true，归队按子任务结果回填——「进行中」要看所在 round.finished */
  ok: boolean;
  durationMs: number;
}

export interface RoundRecord {
  id: string;
  projectId: string;
  trigger: RoundTrigger;
  startedAt: number;
  finishedAt: number | null;
  outcome: RoundOutcome | null;
  summary: string;
  reason: string;
  sessionId: string | null;
  finished: boolean;
  nextWakeup: NextWakeup | null;
  agents: RoundAgent[];
  /** v2：本轮是否有可见成果（壳 settle 时算，不信任模型自报） */
  visibleOutcome?: boolean;
  /** v2：本轮新建机会数（预算用） */
  newOpportunities?: number;
  tokensIn?: number;
  tokensOut?: number;
  /** v2：因全局并发上限排队等待的时长 */
  queuedMs?: number;
  /** v6：本轮被合盖截断（不算失败，醒后补跑） */
  sleepCut?: boolean;
}

export interface Opportunity {
  id: string;
  title: string;
  kind: string;
  source?: string;
  status: OpportunityStatus;
  goal?: string;
  problem?: string;
  evidence?: string[];
  expectedValue?: string;
  alternatives?: string[];
  risks?: string[];
  unknowns?: string[];
  /** rejected/archived/superseded 时必填 */
  reason?: string;
  createdAt?: number;
  updatedAt?: number;
}

/** v2：用户在提案卡下的一句话补充（只追加；壳 evolution_comment 写入，负责人消化后置 consumedRound） */
export interface UserComment {
  at: number;
  text: string;
  /** null=待消化；有值=已在那一轮被负责人消化进四段式 */
  consumedRound?: string | null;
}

/** v2：反方评审记录（负责人 evolution_proposal(action=review) 写入；verified=false 为壳对账发现 run 不属本轮评审） */
export interface Review {
  at: number;
  runId: string;
  roundId?: string;
  verdict: 'approve' | 'revise' | 'reject';
  objections: string[];
  addressed: string[];
  verified?: boolean | null;
}

export interface ProposalMeta {
  id: string;
  title: string;
  status: ProposalStatus;
  opportunityId: string;
  note?: string;
  rev: number;
  /** v2 四段式（各 ≤200 字）；V1 提案无这些字段，正文仍在 proposal.md */
  scenario?: string;
  current?: string;
  approach?: string;
  cost?: string;
  /** v2 技术附件引用（research/<O-id>.md）；缺省按 opportunityId 读 */
  researchRef?: string;
  /** v2 是否改变用户可见行为（true 时进 reviewing 前须方向决策卡 resolved） */
  userVisible?: boolean;
  userComments?: UserComment[];
  directionDecisionId?: string | null;
  reviews?: Review[];
  /** v3 实施记录（实施轮 evolution_finish_implement 追加；最后一条为最新） */
  implement?: ImplementRecord[];
  createdAt?: number;
  updatedAt?: number;
}

/** v3 实施轮产出（契约 §5 implement.json 的一条历史） */
export interface ImplementRecord {
  at: number;
  outcome: 'implemented' | 'partial' | 'failed' | 'aborted';
  summary?: string;
  branch: string;
  commits: string[];
  testsRun: number;
  testsPassed: number;
  gateTail: string;
}

export interface DecisionOption {
  label: string;
  description: string;
  tradeoff: string;
}

export interface DecisionResolution {
  optionIndex: number | null;
  text: string | null;
  note: string | null;
  at: number;
}

export interface Decision {
  id: string;
  title: string;
  whyUser: string;
  options: DecisionOption[];
  recommendation: number | null;
  note: string | null;
  opportunityId: string | null;
  proposalId: string | null;
  /** D57 v7：决策属于哪个事项（负责人用 project_decision_request 建的卡才有） */
  issueId?: string | null;
  /** 2026-12-29 授权门：点选选项后放行的范围（implement / push / external） */
  grants?: string[] | null;
  status: DecisionStatus;
  resolution: DecisionResolution | null;
  createdAt: number;
  resolvedAt: number | null;
}

/** v4 事项阶段（契约 §1；壳侧派生，不改磁盘格式） */
export type IssueStage =
  | 'received'
  | 'investigating'
  | 'concluded'
  | 'planning'
  | 'reviewing'
  | 'planned'
  | 'implementing'
  | 'verifying'
  | 'done'
  | 'paused'
  | 'cancelled'
  | 'awaiting_user';

export type IssueKind = 'defect' | 'improvement' | 'idea' | 'decision' | 'research';
export type IssueSource = 'user' | 'agent' | 'patrol' | 'repo';
export type IssuePriority = 'high' | 'normal' | 'low';
/** 四阶段流水线单格：none=不适用（画灰虚线） */
export type IssueStepState = 'done' | 'current' | 'todo' | 'none';
export type IssueAction = 'comment' | 'implement' | 'reject' | 'decide' | 'suggest_accept' | 'suggest_dismiss';

export interface IssueProgress {
  research: IssueStepState;
  plan: IssueStepState;
  implement: IssueStepState;
  verify: IssueStepState;
}

/** 事项视图（v4 契约 §1）：全览四区按 stage 分组渲染，点开复用机会抽屉/提案/决策卡 */
export interface IssueView {
  /** 机会 O-xxx / 建议 S-xxx / 决策 D-xxx */
  id: string;
  kind: IssueKind;
  source: IssueSource;
  title: string;
  stage: IssueStage;
  /** 中文阶段名（壳给，前端只展示） */
  stageLabel: string;
  priority: IssuePriority;
  /** 一句话现状（壳侧已截到 160 字内） */
  summary: string;
  /** 当前动作或下一步 */
  nextAction: string;
  progress: IssueProgress;
  refs: {
    opportunityId?: string;
    proposalId?: string;
    decisionId?: string;
    suggestionId?: string;
    branch?: string;
    testsPassed?: number;
  };
  counts: { evidence: number; risks: number; comments: number };
  actions: IssueAction[];
  createdAt: number;
  updatedAt: number;
}

/** evolution_get 返回的 RT 拥有态（state.json 投影） */
export interface EvolutionState {
  version?: number;
  updatedAt?: number;
  counters?: { opportunity?: number; proposal?: number; decision?: number };
  opportunities: Opportunity[];
  proposals: ProposalMeta[];
  roundEnd?: {
    at: number;
    outcome: RoundOutcome;
    summary: string;
    reason?: string | null;
    nextWakeup?: NextWakeup | null;
  } | null;
}

export interface EvolutionDocs {
  goals: string;
  principles: string;
  overview: string;
  capabilities: string;
  roadmap: string;
}

/** v3 巡检建议（evolution_get 透传壳 suggestions.json） */
export interface Suggestion {
  id: string;
  at: number;
  title: string;
  why: string;
  ask: string;
  status: 'new' | 'adopted' | 'ignored';
}

export interface EvolutionBudget {
  maxMinutesPerRound: number;
  maxPendingDecisions: number;
  maxNewOpportunitiesPerRound: number;
  /** v2.2：true=用户已覆盖 maxNewOpportunitiesPerRound */
  customized: boolean;
  maxSubagentsPerRound: number;
  curiosityQuota: number;
}

export interface EvolutionDetail {
  project: EvolutionProjectView;
  state: EvolutionState;
  decisions: Decision[];
  rounds: RoundRecord[];
  docs: EvolutionDocs;
  /** v2.2 预算视图（倾向推导值 + 用户覆盖标记；旧壳可缺） */
  budget?: EvolutionBudget;
  /** v3 巡检建议（旧壳可缺） */
  suggestions?: Suggestion[];
  /** v4 事项视图（契约 §1；旧壳缺省 → 全览四区为空） */
  issues?: IssueView[];
}

export type EvolutionEventKind =
  | 'project_changed'
  | 'round_started'
  | 'round_finished'
  | 'decision_changed'
  | 'proposal_changed'
  | 'agent_spawned'
  | 'agent_joined'
  | 'trace';

/** evolution://event 载荷；trace 行字段原样 snake_case 附 sessionId */
export interface EvolutionEvent {
  kind: EvolutionEventKind;
  projectId: string;
  project?: EvolutionProjectView;
  round?: RoundRecord;
  decision?: Decision;
  sessionId?: string | null;
  /** trace 专用：RT 的 subagent.trace / tool.call / tool.result / stream.delta 原样 */
  type?: string;
  [k: string]: unknown;
}

/** trace 行（只对当前打开的项目渲染；环形 500 条） */
export interface TraceItem {
  kind: 'text' | 'reasoning' | 'tool_call' | 'tool_result' | 'subagent';
  /** 来源：主负责人或子 agent runId */
  runId: string | null;
  /** subagent 行：spawn/join/trace */
  sub?: 'spawn' | 'join' | 'trace' | null;
  role?: string | null;
  text?: string;
  tool?: string;
  args?: string;
  argsMasked?: string;
  callId?: string | null;
  ok?: boolean | null;
  exitCode?: number | null;
  durationMs?: number | null;
  at: number;
}

export function evolutionAvailable(): boolean {
  return isTauriAvailable();
}

export async function evolutionList(): Promise<EvolutionProjectView[]> {
  if (!isTauriAvailable()) return [];
  const res = await invoke<{ projects: EvolutionProjectView[] }>('evolution_list');
  return res.projects;
}

export async function evolutionGet(workspaceId: string): Promise<EvolutionDetail> {
  const res = await invoke<EvolutionDetail>('evolution_get', { workspaceId });
  return res;
}

/** v4 事项列表（契约 §1）：全览推荐直接用 evolution_get 里的 issues（省一次往返） */
export async function evolutionIssues(workspaceId: string): Promise<IssueView[]> {
  if (!isTauriAvailable()) return [];
  const res = await invoke<{ issues: IssueView[] }>('evolution_issues', { workspaceId });
  return res.issues ?? [];
}

export interface EvolutionEnableInput {
  vision?: string;
  tendency?: number;
  mode?: EvolutionMode;
  externalResearch?: boolean;
  sessionHistory?: boolean;
}

/** 嵌套 input 的壳命令：只带用户给了值的键（未给=不发，壳侧 Option 字段落 None=不改） */
function compactInput(workspaceId: string, input: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = { workspaceId };
  for (const [k, v] of Object.entries(input)) {
    if (v !== undefined) out[k] = v;
  }
  return out;
}

// 壳侧 evolution_enable 收 input:{workspaceId,…}（非顶层散参）
export async function evolutionEnable(
  workspaceId: string,
  input: EvolutionEnableInput,
): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_enable', {
    input: compactInput(workspaceId, { ...input }),
  });
  return res.project;
}

export async function evolutionDisable(workspaceId: string): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_disable', { workspaceId });
  return res.project;
}

export interface EvolutionSettingsInput {
  vision?: string;
  tendency?: number;
  mode?: EvolutionMode;
  model?: string | null;
  externalResearch?: boolean;
  sessionHistory?: boolean;
  /** v2.2：数字=覆盖每轮新建机会上限 / null=恢复按倾向推导 / 不传=不动 */
  maxNewOpportunitiesPerRound?: number | null;
  /** v3：巡检间隔（分钟）；不传=不动 */
  patrolEveryMinutes?: number;
}

// 壳侧 evolution_update_settings 收 input:{workspaceId,…}；model 传 null=恢复默认模型
export async function evolutionUpdateSettings(
  workspaceId: string,
  input: EvolutionSettingsInput,
): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_update_settings', {
    input: compactInput(workspaceId, { ...input }),
  });
  return res.project;
}

export async function evolutionPause(workspaceId: string): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_pause', { workspaceId });
  return res.project;
}

export async function evolutionResume(workspaceId: string): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_resume', { workspaceId });
  return res.project;
}

/** 壳回 {round}（契约写 {project}；以壳为准）；项目态随 round_started/project_changed 事件刷新 */
export async function evolutionWakeNow(workspaceId: string): Promise<RoundRecord> {
  const res = await invoke<{ round: RoundRecord }>('evolution_wake_now', { workspaceId });
  return res.round;
}

export async function evolutionSetWakeup(workspaceId: string, at: number): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_set_wakeup', {
    workspaceId,
    at,
  });
  return res.project;
}

export async function evolutionSaveDocs(
  workspaceId: string,
  docs: { goals?: string; principles?: string },
): Promise<EvolutionDocs> {
  const res = await invoke<{ docs: EvolutionDocs }>('evolution_save_docs', {
    workspaceId,
    goals: docs.goals ?? null,
    principles: docs.principles ?? null,
  });
  return res.docs;
}

export type EvolutionDocName =
  | 'goals'
  | 'principles'
  | 'overview'
  | 'capabilities'
  | 'roadmap'
  | 'proposal'
  /** 机会研究笔记 research/<id>.md（proposalId 位传机会 id） */
  | 'research';

export async function evolutionReadDoc(
  workspaceId: string,
  name: EvolutionDocName,
  proposalId?: string,
): Promise<string> {
  const res = await invoke<{ content: string }>('evolution_read_doc', {
    workspaceId,
    name,
    proposalId: proposalId ?? null,
  });
  return res.content;
}

export async function evolutionDecide(
  workspaceId: string,
  decisionId: string,
  input: { action: DecisionAction; optionIndex?: number; text?: string; note?: string },
): Promise<Decision> {
  const res = await invoke<{ decision: Decision }>('evolution_decide', {
    workspaceId,
    decisionId,
    action: input.action,
    optionIndex: input.optionIndex ?? null,
    text: input.text ?? null,
    note: input.note ?? null,
  });
  return res.decision;
}

export async function evolutionSetProposalStatus(
  workspaceId: string,
  proposalId: string,
  status: 'accepted' | 'deferred' | 'rejected' | 'final',
): Promise<ProposalMeta> {
  const res = await invoke<{ proposal: ProposalMeta }>('evolution_set_proposal_status', {
    workspaceId,
    proposalId,
    status,
  });
  return res.proposal;
}

/** v2 共创：用户在提案卡下补一句话；壳追加 UserComment、status 回 shaping，回新 proposal */
export async function evolutionComment(workspaceId: string, proposalId: string, text: string): Promise<ProposalMeta> {
  const res = await invoke<{ proposal: ProposalMeta }>('evolution_comment', { workspaceId, proposalId, text });
  return res.proposal;
}

/** v2「方向不对」：rejected + 必填理由（壳写进 note 并入已否决清单），回新 proposal */
export async function evolutionRejectProposal(workspaceId: string, proposalId: string, reason: string): Promise<ProposalMeta> {
  const res = await invoke<{ proposal: ProposalMeta }>('evolution_reject_proposal', { workspaceId, proposalId, reason });
  return res.proposal;
}

/** v3「采纳并实施」：final 提案 → 壳 wake("implement")（隔离分支实施轮），回 {round} */
export async function evolutionImplement(workspaceId: string, proposalId: string): Promise<RoundRecord> {
  const res = await invoke<{ round: RoundRecord }>('evolution_implement', { workspaceId, proposalId });
  return res.round;
}

/** 用户对话受理结果：turn=起了新 chat 轮；steer=注入运行中的 chat 轮（不打断）；
 *  queued=后台轮运行中，排队等它收口后起 chat 轮（对话流里后台轮整轮不显示） */
export interface EvolutionChatResult {
  mode: 'turn' | 'steer' | 'queued';
  round: RoundRecord | null;
}

export async function evolutionChat(
  workspaceId: string,
  text: string,
  attachments?: AttachmentPayload[],
): Promise<EvolutionChatResult> {
  const res = await invoke<{ round: RoundRecord | null; steered?: boolean; queued?: boolean }>('evolution_chat', {
    workspaceId,
    text,
    attachments: attachments && attachments.length ? attachments : null,
  });
  const mode = res.queued ? 'queued' : res.steered ? 'steer' : 'turn';
  return { mode, round: res.round ?? null };
}

/** v3 巡检建议定夺：adopt=壳代发 chat「先做建议：{title}」并标 adopted；ignore 标 ignored。回执形状以壳为准，缺省靠刷新 */
export async function evolutionSuggestDecide(workspaceId: string, id: string, action: 'adopt' | 'ignore'): Promise<Suggestion | null> {
  const res = await invoke<{ suggestion?: Suggestion | null }>('evolution_suggest_decide', { workspaceId, id, action });
  return res.suggestion ?? null;
}

/** v3 机会「不要这个」：rejected + 必填理由（契约 §4；壳侧命令待主线提供） */
export async function evolutionRejectOpportunity(workspaceId: string, opportunityId: string, reason: string): Promise<Opportunity> {
  const res = await invoke<{ opportunity: Opportunity }>('evolution_reject_opportunity', { workspaceId, opportunityId, reason });
  return res.opportunity;
}

export async function evolutionCancelRound(workspaceId: string): Promise<EvolutionProjectView> {
  const res = await invoke<{ project: EvolutionProjectView }>('evolution_cancel_round', { workspaceId });
  return res.project;
}

// ───────────── v5 项目助手（契约 §2~§5）：事项三维状态 / 任务 / 领取 / 进展 ─────────────

/** 事项种类（契约 §2 kind） */
export type ProjectIssueKind = 'defect' | 'improvement' | 'research' | 'maintenance' | 'question';
export type ProjectIssueSource = 'user' | 'agent' | 'patrol';
/** 工作阶段（契约 §2.1；cancelled 为终态） */
export type ProjectStage =
  | 'received'
  | 'investigating'
  | 'diagnosed'
  | 'planning'
  | 'reviewing'
  | 'ready'
  | 'implementing'
  | 'verifying'
  | 'accepted'
  | 'done'
  | 'cancelled'
  | 'paused';
/** 运行状态（契约 §2.2） */
export type ProjectRunState =
  | 'idle'
  | 'queued'
  | 'running'
  | 'waiting_dependency'
  | 'waiting_decision'
  | 'blocked'
  | 'paused'
  | 'ended';
/** 工作结果（契约 §2.3；只有 verified/no_change_needed 允许 stage 推到 done） */
export type ProjectOutcome =
  | 'none'
  | 'confirmed'
  | 'not_reproduced'
  | 'no_change_needed'
  | 'completed'
  | 'partial'
  | 'failed'
  | 'verify_failed'
  | 'verified'
  | 'needs_human';

/** 用户/助手补充要求（追加不改写；consumed=已被计划消化） */
export interface ProjectRequirement {
  at: number;
  text: string;
  source?: ProjectIssueSource | string;
  consumed?: boolean;
}

export interface ProjectPlanStep {
  id: string;
  title: string;
  status: 'todo' | 'doing' | 'done' | string;
}

export interface ProjectPlan {
  steps: ProjectPlanStep[];
  updatedAt?: number;
}

export interface ProjectIssueLinks {
  opportunityId?: string | null;
  proposalId?: string | null;
  decisionIds?: string[];
  taskIds?: string[];
}

export interface ProjectTask {
  id: string;
  issueId: string;
  /** investigate|design|implement|verify|review|research（契约 §3） */
  kind: string;
  goal?: string;
  scope?: 'readonly' | 'workspace' | 'isolated-worktree' | string;
  acceptance?: string;
  priority?: string;
  dependsOn?: string[];
  /** 派发时的 requirementVersion 快照 */
  rev?: number;
  status: 'queued' | 'done' | 'failed' | 'cancelled' | string;
  maxMinutes?: number;
  createdAt?: number;
}

/** 领取记录（壳写，契约 §4） */
export interface ProjectClaim {
  taskId: string;
  runId: string;
  sessionId?: string;
  worker?: string;
  attempt?: number;
  leasedAt?: number;
  heartbeatAt?: number;
  state: 'running' | 'done' | 'failed' | 'cancelled' | 'lost' | string;
  endedAt?: number | null;
  error?: string;
}

/** 工作进展行（契约 §5；壳展示默认取最近 5 条） */
export interface ProjectProgressLine {
  at: number;
  kind: 'note' | 'tool' | 'phase' | string;
  text: string;
}

/** 事项（契约 §2；tasks/claims 是壳侧合成，旧壳可缺） */
export interface ProjectIssue {
  id: string;
  title: string;
  kind?: ProjectIssueKind | string;
  source?: ProjectIssueSource | string;
  priority?: IssuePriority | string;
  stage: ProjectStage | string;
  runState?: ProjectRunState | string;
  outcome?: ProjectOutcome | string;
  requirements?: ProjectRequirement[];
  requirementVersion?: number;
  plan?: ProjectPlan | null;
  links?: ProjectIssueLinks | null;
  nextStep?: string;
  pauseReason?: string;
  /** v6 §3.1：下次该推进的时刻（epoch ms）与自主度 */
  nextCheckAt?: number | null;
  autoState?: 'free' | 'confirm' | 'hold' | string;
  /** 2026-12-29 授权门：用户已批准的范围（implement / push / external） */
  grants?: string[] | null;
  summary?: string;
  createdAt?: number;
  updatedAt?: number;
  tasks?: ProjectTask[];
  claims?: ProjectClaim[];
  /** D57 v7 §5.2：事项会话 id（null=还没派发）——「看过程」入口用 */
  sessionId?: string | null;
  /** D57 v8 §4.1：正在评估（会话已收口等判定 / 判定轮已起）——事项行出「评估中…」 */
  judging?: boolean;
  /** 2026-12-31：实时态（与静态状态标签分开的那条）：
   *  processing=正在干活（事项会话跑着一轮/执行体在跑） · judging=评估中 · 空=没在干 */
  live?: 'processing' | 'judging' | '' | string;
}

/** 精简快照（契约 §8/§9：前端轮询/刷新用） */
export interface ProjectSnapshot {
  issues: ProjectIssue[];
  tasks: ProjectTask[];
  claims: ProjectClaim[];
  /** 待决策与最近项目事件，壳侧形状未定，前端只透传展示 */
  decisions?: unknown[];
  events?: unknown[];
  [k: string]: unknown;
}

export type ProjectIssueDirective = 'pause' | 'resume' | 'close' | 'reopen';

/** v5 事项全量视图（含 §2 字段 + claims 运行态合成）；旧壳没有该命令 → 抛错，调用方回落 detail.issues */
export async function projectIssues(workspaceId: string): Promise<ProjectIssue[]> {
  if (!isTauriAvailable()) return [];
  const res = await invoke<{ issues?: ProjectIssue[] } | ProjectIssue[]>('project_issues', { workspaceId });
  return Array.isArray(res) ? res : res?.issues ?? [];
}

export async function projectSnapshot(workspaceId: string): Promise<ProjectSnapshot> {
  const empty: ProjectSnapshot = { issues: [], tasks: [], claims: [] };
  if (!isTauriAvailable()) return empty;
  const res = await invoke<Partial<ProjectSnapshot>>('project_snapshot', { workspaceId });
  return { ...empty, ...(res ?? {}) };
}

/** 立刻中断 worker 会话并把 claim 置 cancelled */
export async function projectTaskStop(workspaceId: string, taskId: string): Promise<void> {
  if (!isTauriAvailable()) return;
  await invoke('project_task_stop', { workspaceId, taskId });
}

/** 把补充投递给运行中的 worker（steer）；已结束则壳记一条 directive */
export async function projectTaskAdjust(workspaceId: string, taskId: string, text: string): Promise<void> {
  if (!isTauriAvailable()) return;
  await invoke('project_task_adjust', { workspaceId, taskId, text });
}

/** 读 progress/<runId>.jsonl 最近 N 行（默认 5） */
export async function projectWorkerRecent(
  workspaceId: string,
  taskId: string,
  limit = 5,
): Promise<ProjectProgressLine[]> {
  if (!isTauriAvailable()) return [];
  const res = await invoke<{ lines?: ProjectProgressLine[] } | ProjectProgressLine[]>('project_worker_recent', {
    workspaceId,
    taskId,
    limit,
  });
  return Array.isArray(res) ? res : res?.lines ?? [];
}

/** 暂停/恢复/关闭/重新打开：壳不写 issues.json，只发指令给 lead 会话（契约 §9） */
async function projectIssueDirective(
  workspaceId: string,
  issueId: string,
  action: ProjectIssueDirective,
  note?: string,
): Promise<void> {
  if (!isTauriAvailable()) return;
  await invoke(`project_issue_${action}`, { workspaceId, issueId, note: note ?? null });
}

export const projectIssuePause = (workspaceId: string, issueId: string, note?: string) =>
  projectIssueDirective(workspaceId, issueId, 'pause', note);
export const projectIssueResume = (workspaceId: string, issueId: string, note?: string) =>
  projectIssueDirective(workspaceId, issueId, 'resume', note);
export const projectIssueClose = (workspaceId: string, issueId: string, note?: string) =>
  projectIssueDirective(workspaceId, issueId, 'close', note);
export const projectIssueReopen = (workspaceId: string, issueId: string, note?: string) =>
  projectIssueDirective(workspaceId, issueId, 'reopen', note);

/** 改优先级（壳直写 issues.json，立即生效 + 记一条时间线） */
export async function projectIssuePriority(
  workspaceId: string,
  issueId: string,
  priority: 'high' | 'normal' | 'low',
): Promise<void> {
  if (!isTauriAvailable()) return;
  await invoke('project_issue_priority', { workspaceId, issueId, priority });
}

/** 给事项补一条要求（壳直写 issues.json + 送进事项会话） */
export async function projectIssueRequirement(workspaceId: string, issueId: string, text: string): Promise<void> {
  if (!isTauriAvailable()) return;
  await invoke('project_issue_requirement', { workspaceId, issueId, text });
}

/** 事项时间线条目（壳 project_issue_timeline 合并 RT 时间线 + 壳事件 + 判定进展） */
export interface IssueTimelineEvent {
  at: number;
  /** issue.created / issue.updated / requirement.added / task.created / task.leased /
   *  task.done / task.failed / task.lost / task.cancelled / issue.dispatched /
   *  issue.paused / issue.resumed / issue.closed / issue.reopened / issue.priority /
   *  decision.requested / issue.merged / issue.split / judge */
  kind: string;
  text: string;
  taskId?: string | null;
  runId?: string | null;
}

/** 读一个事项的事件流转（升序，最多 limit 条；壳侧已截断正文） */
export async function projectIssueTimeline(
  workspaceId: string,
  issueId: string,
  limit = 200,
): Promise<IssueTimelineEvent[]> {
  if (!isTauriAvailable()) return [];
  const res = await invoke<{ events?: IssueTimelineEvent[] }>('project_issue_timeline', {
    workspaceId,
    issueId,
    limit,
  });
  return res?.events ?? [];
}

/** evolution://event 订阅；非 Tauri 返回 noop 取消函数 */
export function onEvolutionEvent(cb: (ev: EvolutionEvent) => void): () => void {
  if (!isTauriAvailable()) return () => {};
  let unlisten: (() => void) | null = null;
  let disposed = false;
  void listen<EvolutionEvent>('evolution://event', (e) => {
    if (e.payload) cb(e.payload);
  }).then((off) => {
    if (disposed) off();
    else unlisten = off;
  });
  return () => {
    disposed = true;
    unlisten?.();
  };
}
