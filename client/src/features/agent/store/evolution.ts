/**
 * 项目进化 store（D57）：projects 列表 + 当前项目详情 + 当前项目 trace（环形 500）。
 * 数据权威在壳侧 project.json / state.json / rounds.jsonl；前端只持投影，事件驱动刷新：
 * - project_changed → 更新列表对应项；currentId 匹配时节流 500ms 合并刷新 current
 * - round_started / round_finished / decision_changed → 刷新 list + current
 * - agent_spawned / agent_joined → 刷新 current
 * - trace → 仅 projectId===currentId 时追加
 */

import { create } from 'zustand';
import { message } from 'antd';
import type { AttachmentPayload } from '../bridge/types';
import { useAgentStore, selectBlockedCount } from './agent';
import {
  evolutionCancelRound,
  evolutionComment,
  evolutionDecide,
  evolutionDisable,
  evolutionEnable,
  evolutionGet,
  evolutionImplement,
  evolutionList,
  evolutionPause,
  evolutionRejectProposal,
  evolutionRejectOpportunity,
  evolutionResume,
  evolutionSaveDocs,
  evolutionSetProposalStatus,
  evolutionSetWakeup,
  evolutionSuggestDecide,
  evolutionUpdateSettings,
  evolutionWakeNow,
  type DecisionAction,
  type EvolutionDetail,
  type EvolutionEnableInput,
  type EvolutionEvent,
  type EvolutionProjectView,
  type EvolutionSettingsInput,
  type ProposalMeta,
  type RoundRecord,
  type TraceItem,
  onEvolutionEvent,
} from '../bridge/evolution';

const TRACE_LIMIT = 500;
/** callId → 工具名（tool.result 不带工具名，按 callId 回查）；切项目时清空 */
const toolByCall = new Map<string, string>();
const CURRENT_REFRESH_THROTTLE_MS = 500;

export interface EvolutionState {
  projects: EvolutionProjectView[];
  current?: EvolutionDetail;
  currentId?: string;
  /** 当前项目 trace（环形 500；切项目清空） */
  trace: TraceItem[];
  /** v2.2 二级导航角标：Σ pendingDecisions + Σ finalProposals（全部项目；事件驱动刷新列表时重算） */
  pendingAttention: number;
  loading: boolean;
  loadList: () => Promise<void>;
  /** 选中项目并拉详情；传 undefined/null 取消选中 */
  select: (workspaceId?: string | null) => Promise<void>;
  refreshCurrent: () => Promise<void>;
  enable: (workspaceId: string, input: EvolutionEnableInput) => Promise<void>;
  disable: (workspaceId: string) => Promise<void>;
  updateSettings: (workspaceId: string, input: EvolutionSettingsInput) => Promise<void>;
  pause: (workspaceId: string) => Promise<void>;
  resume: (workspaceId: string) => Promise<void>;
  wakeNow: (workspaceId: string) => Promise<void>;
  setWakeup: (workspaceId: string, at: number) => Promise<void>;
  saveDocs: (workspaceId: string, docs: { goals?: string; principles?: string }) => Promise<void>;
  decide: (
    workspaceId: string,
    decisionId: string,
    input: { action: DecisionAction; optionIndex?: number; text?: string; note?: string },
  ) => Promise<void>;
  setProposalStatus: (
    workspaceId: string,
    proposalId: string,
    status: 'accepted' | 'deferred' | 'rejected' | 'final',
  ) => Promise<void>;
  /** v2 共创：提案卡下补一句话（壳追加 UserComment、status 回 shaping） */
  comment: (workspaceId: string, proposalId: string, text: string) => Promise<void>;
  /** v2「方向不对」：rejected + 必填理由 */
  rejectProposal: (workspaceId: string, proposalId: string, reason: string) => Promise<void>;
  chat: (workspaceId: string, text: string, attachments?: AttachmentPayload[]) => Promise<void>;
  cancelRound: (workspaceId: string) => Promise<void>;
  /** v3：final 提案「采纳并实施」→ 实施轮（trigger=implement） */
  implement: (workspaceId: string, proposalId: string) => Promise<RoundRecord | null>;
  /** v3：巡检建议采纳/忽略（就地把 status 换掉；详情随后续事件刷新） */
  suggestDecide: (workspaceId: string, id: string, action: 'adopt' | 'ignore') => Promise<void>;
  /** v3：机会「不要这个」（rejected + 理由） */
  rejectOpportunity: (workspaceId: string, opportunityId: string, reason: string) => Promise<void>;
  handleEvent: (ev: EvolutionEvent) => void;
}

function errMsg(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** 二级导航角标：全部项目的待决策 + 待定夺提案 + 事项等你决定（D62：三项合计——
 *  与左栏「需要决定 N」chip、一级导航 Agent 角标同一口径） */
function attentionOf(projects: EvolutionProjectView[]): number {
  return projects.reduce(
    (sum, p) => sum + (p.attention?.pendingDecisions ?? 0) + (p.attention?.finalProposals ?? 0) + (p.issueStats?.waiting ?? 0),
    0,
  );
}

/** 列表项就地替换（按 workspaceId；不存在则前插） */
function upsertProject(list: EvolutionProjectView[], p: EvolutionProjectView): EvolutionProjectView[] {
  const idx = list.findIndex((x) => x.workspaceId === p.workspaceId);
  if (idx < 0) return [p, ...list];
  const next = list.slice();
  next[idx] = { ...list[idx], ...p };
  return next;
}

/** RT 事件字段取值：wire 外层 camelCase、SubagentTraceItem 内层 snake_case（serde 变体字段不转 camelCase） */
function str(v: unknown): string | null {
  return typeof v === 'string' ? v : null;
}
function num(v: unknown): number | null {
  return typeof v === 'number' ? v : null;
}
function bool(v: unknown): boolean | null {
  return typeof v === 'boolean' ? v : null;
}

/**
 * evolution://event（kind=trace）→ TraceItem 投影。
 * 壳旁路的 RT 事件原样（bbrt-protocol envelope.rs）：
 * - subagent.spawn {sessionId,subId,taskDigest,task,role,kind}
 * - subagent.join {sessionId,results[{subId,ok,summary,...}]}
 * - subagent.trace {sessionId,subId,item{kind:text|reasoning|tool_call|tool_result,…}}
 * - tool.call {sessionId,callId,tool,args(Value),risk} / tool.result {sessionId,callId,ok,summary,durationMs,exitCode}
 * - stream.delta {sessionId,delta,channel}
 * tool.result 不带工具名：按 callId 回查同会话上一次 tool.call。
 */
function traceItemOf(ev: EvolutionEvent, toolByCall: Map<string, string>): TraceItem | null {
  const type = ev.type ?? '';
  const runId = str(ev.subId) ?? str(ev.runId) ?? str(ev.run_id);
  const at = num(ev.at) ?? Date.now();
  const base = { runId, role: str(ev.role), at };
  if (type === 'subagent.spawn') {
    return { kind: 'subagent', sub: 'spawn', text: str(ev.task) ?? str(ev.taskDigest) ?? '', ...base };
  }
  if (type === 'subagent.join') {
    const results = Array.isArray(ev.results) ? (ev.results as Record<string, unknown>[]) : [];
    const first = results[0];
    return {
      kind: 'subagent',
      sub: 'join',
      runId: str(first?.subId) ?? runId,
      ok: bool(first?.ok),
      durationMs: num(first?.durationMs) ?? num(first?.duration_ms),
      text: str(first?.summary) ?? '',
      role: base.role,
      at,
    };
  }
  if (type === 'subagent.trace') {
    const item = (ev.item ?? {}) as Record<string, unknown>;
    const itemType = str(item.kind) ?? '';
    if (itemType === 'tool_call') {
      const callId = str(item.call_id);
      const tool = str(item.tool) ?? '';
      if (callId) toolByCall.set(callId, tool);
      return { kind: 'tool_call', tool, argsMasked: str(item.args_masked) ?? '', callId, ...base };
    }
    if (itemType === 'tool_result') {
      const callId = str(item.call_id);
      return {
        kind: 'tool_result',
        tool: (callId && toolByCall.get(callId)) || '',
        callId,
        ok: bool(item.ok),
        exitCode: num(item.exit_code),
        durationMs: num(item.duration_ms),
        text: str(item.summary) ?? '',
        ...base,
      };
    }
    return { kind: itemType === 'reasoning' ? 'reasoning' : 'text', text: str(item.text) ?? '', ...base };
  }
  if (type === 'tool.call') {
    const callId = str(ev.callId);
    const tool = str(ev.tool) ?? '';
    if (callId) toolByCall.set(callId, tool);
    const raw = ev.args;
    const argsMasked = typeof raw === 'string' ? raw : raw != null ? JSON.stringify(raw) : '';
    return { kind: 'tool_call', tool, argsMasked, callId, ...base };
  }
  if (type === 'tool.result') {
    const callId = str(ev.callId);
    return {
      kind: 'tool_result',
      tool: (callId && toolByCall.get(callId)) || '',
      callId,
      ok: bool(ev.ok),
      exitCode: num(ev.exitCode),
      durationMs: num(ev.durationMs),
      text: str(ev.summary) ?? '',
      ...base,
    };
  }
  if (type === 'stream.delta') {
    return { kind: ev.channel === 'reasoning' ? 'reasoning' : 'text', text: str(ev.delta) ?? '', ...base };
  }
  return null;
}

export const useEvolutionStore = create<EvolutionState>((set, get) => {
  // current 刷新节流（project_changed / round_* 事件合并）：模块级单计时器
  let refreshTimer: ReturnType<typeof setTimeout> | null = null;
  const refreshThrottled = () => {
    if (refreshTimer) return;
    refreshTimer = setTimeout(() => {
      refreshTimer = null;
      void get().refreshCurrent();
    }, CURRENT_REFRESH_THROTTLE_MS);
  };

  /** 写操作回执 → 就地更新列表项；currentId 匹配时刷新详情 */
  const applyProject = (project: EvolutionProjectView) => {
    set((s) => ({ projects: upsertProject(s.projects, project) }));
    if (get().currentId === project.workspaceId) refreshThrottled();
  };

  /** 提案写操作回执就地替换（setProposalStatus / comment / rejectProposal 同口径） */
  const applyProposal = (workspaceId: string, proposal: ProposalMeta) => {
    set((s) => ({
      current:
        s.current && s.currentId === workspaceId
          ? {
              ...s.current,
              state: {
                ...s.current.state,
                proposals: s.current.state.proposals.map((p) => (p.id === proposal.id ? proposal : p)),
              },
            }
          : s.current,
    }));
    refreshThrottled();
  };

  return {
    projects: [],
    current: undefined,
    currentId: undefined,
    trace: [],
    pendingAttention: 0,
    loading: false,

    // 列表刷新静默失败（二级导航角标也会在每页挂载时调用它，toast 会刷屏）；
    // 页面级读详情/写操作的失败才出 toast。角标与列表同源重算（不再单独维护）
    loadList: async () => {
      try {
        const projects = await evolutionList();
        set({ projects, pendingAttention: attentionOf(projects) });
      } catch {
        /* 静默：保留上一次列表 */
      }
    },

    select: async (workspaceId) => {
      if (!workspaceId) {
        toolByCall.clear();
        set({ current: undefined, currentId: undefined, trace: [], loading: false });
        return;
      }
      if (get().currentId === workspaceId) {
        await get().refreshCurrent();
        return;
      }
      toolByCall.clear();
      set({ currentId: workspaceId, current: undefined, trace: [], loading: true });
      try {
        const cur = await evolutionGet(workspaceId);
        if (get().currentId === workspaceId) set({ current: cur });
      } catch (e) {
        // 未开启项目壳侧恒报「项目未开启进化」：正常态（页面走列表视图渲染开启引导卡），不出 toast
        if (!errMsg(e).includes('项目未开启进化')) message.error(`读取项目详情失败：${errMsg(e)}`);
      } finally {
        if (get().currentId === workspaceId) set({ loading: false });
      }
    },

    refreshCurrent: async () => {
      const id = get().currentId;
      if (!id) return;
      try {
        const cur = await evolutionGet(id);
        // 拉取期间用户可能已切项目：只接受仍匹配的详情
        if (get().currentId === id) set({ current: cur });
      } catch (e) {
        message.error(`刷新项目详情失败：${errMsg(e)}`);
      }
    },

    enable: async (workspaceId, input) => {
      applyProject(await evolutionEnable(workspaceId, input));
    },

    disable: async (workspaceId) => {
      applyProject(await evolutionDisable(workspaceId));
    },

    updateSettings: async (workspaceId, input) => {
      applyProject(await evolutionUpdateSettings(workspaceId, input));
    },

    pause: async (workspaceId) => {
      applyProject(await evolutionPause(workspaceId));
    },

    resume: async (workspaceId) => {
      applyProject(await evolutionResume(workspaceId));
    },

    wakeNow: async (workspaceId) => {
      // 壳回 round（非 project）；项目态靠 round_started/project_changed 事件刷新，这里兜底重拉
      await evolutionWakeNow(workspaceId);
      void get().loadList();
      if (get().currentId === workspaceId) refreshThrottled();
    },

    setWakeup: async (workspaceId, at) => {
      applyProject(await evolutionSetWakeup(workspaceId, at));
    },

    saveDocs: async (workspaceId, docs) => {
      const saved = await evolutionSaveDocs(workspaceId, docs);
      set((s) => ({
        current: s.current && s.currentId === workspaceId ? { ...s.current, docs: { ...s.current.docs, ...saved } } : s.current,
      }));
    },

    decide: async (workspaceId, decisionId, input) => {
      const decision = await evolutionDecide(workspaceId, decisionId, input);
      set((s) => ({
        current:
          s.current && s.currentId === workspaceId
            ? {
                ...s.current,
                decisions: s.current.decisions.map((d) => (d.id === decision.id ? decision : d)),
              }
            : s.current,
      }));
      // 决策变化会触发新一轮（trigger=decision）：列表与详情都重拉
      void get().loadList();
      refreshThrottled();
    },

    setProposalStatus: async (workspaceId, proposalId, status) => {
      applyProposal(workspaceId, await evolutionSetProposalStatus(workspaceId, proposalId, status));
    },

    comment: async (workspaceId, proposalId, text) => {
      applyProposal(workspaceId, await evolutionComment(workspaceId, proposalId, text));
    },

    rejectProposal: async (workspaceId, proposalId, reason) => {
      applyProposal(workspaceId, await evolutionRejectProposal(workspaceId, proposalId, reason));
    },

    chat: async (workspaceId, text, attachments) => {
      // 与工作台会话同款发送链路（乐观上屏/受理回写/被拒撤回在 agent store）：目标会话=
      // 当前详情的常驻会话；受理形态由壳定（turn/steer/queued）。失败外抛（调用方提示/还原草稿）
      const d = get().current;
      const sid = d && d.project.workspaceId === workspaceId ? d.project.residentSessionId : undefined;
      try {
        await useAgentStore.getState().sendEvolutionChat(workspaceId, sid, text, attachments);
      } finally {
        // 壳会发 round_started/project_changed，这里只兜底重拉列表
        void get().loadList();
        if (get().currentId === workspaceId) refreshThrottled();
      }
    },

    cancelRound: async (workspaceId) => {
      applyProject(await evolutionCancelRound(workspaceId));
    },

    implement: async (workspaceId, proposalId) => {
      try {
        const round = await evolutionImplement(workspaceId, proposalId);
        void get().loadList();
        if (get().currentId === workspaceId) refreshThrottled();
        return round;
      } catch (e) {
        message.error(`启动实施失败：${errMsg(e)}`);
        return null;
      }
    },

    suggestDecide: async (workspaceId, id, action) => {
      const suggestion = await evolutionSuggestDecide(workspaceId, id, action);
      set((s) => ({
        current:
          s.current && s.currentId === workspaceId && s.current.suggestions
            ? {
                ...s.current,
                suggestions: suggestion
                  ? s.current.suggestions.map((x) => (x.id === suggestion.id ? suggestion : x))
                  : s.current.suggestions.map((x) => (x.id === id ? { ...x, status: action === 'adopt' ? 'adopted' : 'ignored' } : x)),
              }
            : s.current,
      }));
      void get().loadList();
      if (get().currentId === workspaceId) refreshThrottled();
    },

    rejectOpportunity: async (workspaceId, opportunityId, reason) => {
      const opportunity = await evolutionRejectOpportunity(workspaceId, opportunityId, reason);
      set((s) => ({
        current:
          s.current && s.currentId === workspaceId
            ? {
                ...s.current,
                state: {
                  ...s.current.state,
                  opportunities: s.current.state.opportunities.map((o) => (o.id === opportunity.id ? opportunity : o)),
                },
              }
            : s.current,
      }));
      refreshThrottled();
    },

    handleEvent: (ev) => {
      if (!ev || typeof ev !== 'object') return;
      const { currentId } = get();
      if (ev.kind === 'trace') {
        if (ev.projectId !== currentId) return;
        const item = traceItemOf(ev, toolByCall);
        if (!item) return;
        set((s) => {
          const next = s.trace.length >= TRACE_LIMIT ? s.trace.slice(s.trace.length - TRACE_LIMIT + 1) : s.trace.slice();
          next.push(item);
          return { trace: next };
        });
        return;
      }
      if (ev.kind === 'project_changed' && ev.project) {
        set((s) => {
          const projects = upsertProject(s.projects, ev.project!);
          return { projects, pendingAttention: attentionOf(projects) };
        });
        if (ev.projectId === currentId) refreshThrottled();
        return;
      }
      if (ev.kind === 'round_started' || ev.kind === 'round_finished' || ev.kind === 'decision_changed' || ev.kind === 'proposal_changed') {
        void get().loadList();
        if (ev.projectId === currentId) refreshThrottled();
        return;
      }
      if (ev.kind === 'agent_spawned' || ev.kind === 'agent_joined') {
        if (ev.projectId === currentId) refreshThrottled();
      }
    },
  };
});

/** 二级导航角标：Σ 待决策 + Σ 待定夺提案（v2.2 含提案数；随事件实时刷新） */
export function usePendingAttention(): number {
  return useEvolutionStore((s) => s.pendingAttention);
}

/** D62：一级导航 Agent 项红色角标——阻塞会话数（agent store）+ 进化「需要决定」合计
 *  （本 store，与赛博包工头 tab 角标同源）跨 store 相加（用户拍板「合计」）。
 *  放这里是因为本文件已 import agent store（反向放 agent.ts 会成环） */
export function useAgentNavAttention(): number {
  const blocked = useAgentStore(selectBlockedCount);
  const evolutionNeed = usePendingAttention();
  return blocked + evolutionNeed;
}

/**
 * evolution://event 常驻订阅（v2.2）：只订阅能影响角标的种类——project_changed / round_* /
 * decision_changed / proposal_changed → 刷新列表重算 pendingAttention；trace 仍只在进化页内消费
 * （环形 500 条，不该在用户没开进化页时常驻）。
 * 幂等：模块级单订阅；非 Tauri 环境 noop。
 */
let eventSubscription: (() => void) | null = null;
export function ensureEvolutionEventSubscription(): void {
  if (eventSubscription) return;
  eventSubscription = onEvolutionEvent((ev) => {
    const store = useEvolutionStore.getState();
    // 页内订阅（EvolutionPage）负责 current/trace；这里只保证列表与角标不依赖进过页面
    if (ev.kind === 'trace' || ev.kind === 'agent_spawned' || ev.kind === 'agent_joined') return;
    if (ev.kind === 'project_changed') {
      store.handleEvent(ev);
      return;
    }
    void store.loadList();
  });
}
