/**
 * TauriAgentBridge：真实宿主桥接（@tauri-apps/api invoke + listen）。
 *
 * ## Rust 侧待接命令清单（client/src-tauri 内实现；本文件只做前端封装，不改 Rust）
 * 事件名统一 `agent://event`，payload = D08 §5.2 表（stdio 协议镜像）的 snake_case JSON，
 * 由本类的 normalizeEvent() 转 camelCase AgentEvent。
 *
 * | 前端调用 | Tauri 命令 | 参数 → 返回（D08 §5.1） |
 * |---|---|---|
 * | listSessions() | `session_list` | `{ cursor?: string }` → `{ items: SessionRow[], next_cursor }`（agent_session 表读，updated_at 倒序） |
 * | startSession() | `agent_start_session` | `{ workspace_id?: string, form: 'workbench', mode: PermissionMode, model?: string, title?, origin?, convId?, convType? }` → `{ session_id }` |
 * | sendMessage() | `agent_input` | `{ session_id, text, attachments?: [] }` → `{ ok: true, mode: 'turn'\|'steer', seq? }`（mode=steer：回合活跃期按补充指令受理，D49） |
 * | interrupt() | `agent_interrupt` | `{ session_id }` → `{ ok }`（2026-11-11 取代旧 pause/resume：中断当前轮，收口 idle） |
 * | resume() | `agent_resume` | `{ session_id }` → `{ ok }`（2026-12-02 回合续跑：上一回合中断后原样重发；已正常结束回 8002） |
 * | renameSession() | `agent_rename` | `{ session_id, title }` → `{ ok, title }`（标题落库+宿主缓存同步） |
 * | endSession() | `agent_stop` | `{ session_id, reason: 'user' }` → `{ ok }` |
 * | emergencyStop() | `agent_emergency_stop` | `{}` → `{ killed_pids: number[], cancelled_requests: string[] }` |
 * | respondPermission(allow) | `agent_approve` | `{ request_id, scope: 'once'\|'session'\|'permanent', edited_args? }` → `{ ok }` |
 * | respondPermission(deny) | `agent_reject` | `{ request_id, reason? }` → `{ ok }` |
 * | setMode() | `agent_set_mode` | `{ session_id, mode }` → `{ ok, effective }` |
 * （memory_list/memory_delete/memory_forget 壳命令仍在——记忆浏览面已退役，前端桥不再封装；
 *  report_list/report_get 已随日报整域退役一并删除） |
 *
 * 事件 payload 字段（宿主透传 stdio 协议镜像 + 宿主补充）：
 * - `stream.delta` { session_id, delta, seq, channel } / `stream.done` { session_id, finish_reason, usage{in,out,cached_tokens?,model?} }
 * - `stream.retry` { session_id, attempt, max_attempts, reason, reset } / `compaction.event` { session_id, phase, freed_tokens, degraded }
 * - `session.state` { session_id, state, reason } / `session.ended` { session_id, summary }
 * - `tool.call` { session_id, call_id, tool, args, risk, parallel, source }
 * - `tool.result` { session_id, call_id, ok, summary, truncated, exit_code, duration_ms, blocked }
 * - `permission.request` { session_id, request_id, tool, risk, reason, preview, options, expires_at }
 * - `permission.response` { session_id, request_id, decision, scope }
 * - `model.switched` { session_id, from, to, reason }
 * - `steer.event` { session_id, state: injected|dropped, seqs }（D49 运行中补充指令注入/丢弃）
 * - `memory.saved` { session_id, name, title, type, updated }（D15 §2.4）
 */

import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { parseErrorDetail, parseToolArgs } from './types';
import type {AgentBridge,
  AgentEvent,
  AgentSessionMeta,
  AgentWorkspaceInfo,
  AttachmentPayload,
  ClarifyOptionDTO,
  GrantScope,
  HistoryItem,
  HistoryLoadResult,
  MemoryType,
  PermissionMode,
  PermissionPreview,
  RiskLevel,
  RunInfo,
  SessionStatus,
  TurnUsage, TurnEndInfo, UsageTotals, RollbackUsage, SendResult,
  SessionStorageItem, SessionCleanupResult} from './types';

/** wire usage（snake_case）→ TurnUsage（D36：cached_tokens/model 可选，缺省=未知） */
function mapTurnUsage(raw: { in?: number; out?: number; cached_tokens?: number; model?: string } | undefined): TurnUsage | undefined {
  if (!raw) return undefined;
  const usage: TurnUsage = { in: num(raw.in), out: num(raw.out) };
  if (typeof raw.cached_tokens === 'number') usage.cached = raw.cached_tokens;
  if (typeof raw.model === 'string' && raw.model) usage.model = raw.model;
  return usage;
}

/** wire usageTotals → UsageTotals（2026-12-03：会话累计用量，「缓存」会话平均口径；
 *  字段缺省按 0 计——旧行为兼容） */
function mapUsageTotals(raw: { in?: number; cached?: number; cachedIn?: number; calls?: number; cachedCalls?: number; model?: string } | undefined): UsageTotals | undefined {
  if (!raw) return undefined;
  const totals: UsageTotals = {
    in: num(raw.in),
    cached: num(raw.cached),
    cachedIn: num(raw.cachedIn),
    calls: num(raw.calls),
    cachedCalls: num(raw.cachedCalls),
  };
  if (typeof raw.model === 'string' && raw.model) totals.model = raw.model;
  return totals;
}

/** Tauri WebView 注入标记：存在才启用真实桥（否则 getAgentBridge() 回落 mock） */
export function isTauriAvailable(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

// ---- 宿主返回的 snake_case 行类型（局部映射，不外泄）----

interface SessionRow {
  id: string;
  title: string;
  workspace: string;
  mode: PermissionMode;
  /** 0023 模型直达引用（agent_session.model_override）；缺省=默认模型
   *  （2026-11-26 单档化：档位列已退役，会话行里不再有该键） */
  model_override?: string;
  /** 场景形态（2026-12-01 贯通；老壳/老协议行可缺——mapSession 归一 undefined 走映射兜底） */
  form?: string;
  /** embedded 来源聊天 ID（snake_case：持久行经壳 camel_to_snake 归一，缓存行原样） */
  conv_id?: string;
  /** 原始 IPC 字段（壳缓存瞬态可含 starting 等）：mapSession 归一为 SessionStatus */
  status: string;
  created_at: number;
  updated_at: number;
  ended_at?: number;
  summary?: string;
  /** D57 v7：会话来源（project-lead / project-issue / project-evolution）
   *  —— project-lead/project-evolution 隐形（不进工作台列表、不弹通知）；
   *  project-issue=事项会话，带 issue_id/parent_workspace 进工作台（归到所属项目） */
  origin?: string | null;
  /** D57：事项会话对应的项目号（I-001）与所属项目目录 */
  issue_id?: string | null;
  parent_workspace?: string | null;
}

/** 宿主推送的原始事件（snake_case；type 为点号协议名） */
interface RawAgentEvent {
  type: string;
  [k: string]: unknown;
}

function num(v: unknown, fallback = 0): number {
  return typeof v === 'number' ? v : fallback;
}

function str(v: unknown, fallback = ''): string {
  return typeof v === 'string' ? v : fallback;
}

/** D19 workspace.list/register 行（协议 camelCase 直出） */
interface WorkspaceRow {
  id: string;
  path: string;
  name: string;
  isRepo: boolean;
  trusted: boolean;
  lastOpenedAt: number;
  createdAt: number;
}

function mapWorkspace(row: WorkspaceRow): AgentWorkspaceInfo {
  return {
    id: row.id,
    path: row.path,
    name: row.name,
    isRepo: row.isRepo,
    trusted: row.trusted,
    lastOpenedAt: row.lastOpenedAt,
    createdAt: row.createdAt,
  };
}

function mapSession(row: SessionRow): AgentSessionMeta {
  return {
    id: row.id,
    title: row.title,
    workspace: row.workspace,
    mode: row.mode,
    modelOverride: row.model_override,
    // 场景形态（2026-12-01）：严格两态归一，缺/异常=undefined（左栏回退映射兜底）
    form: row.form === 'embedded' || row.form === 'workbench' ? row.form : undefined,
    convId: row.conv_id,
    // starting=壳侧建会话 REQ 在途的瞬态（并发 list 的极小窗口）：前端枚举已无此态，归一 idle
    status: (row.status === 'starting' ? 'idle' : row.status) as SessionStatus,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
    endedAt: row.ended_at,
    summary: row.summary,
    // 必须带上：漏了它前端的 origin 过滤 / 通知抑制全部失效（事项会话会漏进列表）
    origin: row.origin ?? undefined,
    // D57：事项会话归到所属项目（issue_id / parent_workspace 由壳 session_list 富化）
    issueId: row.issue_id ?? undefined,
    parentWorkspace: row.parent_workspace ?? undefined,
  };
}

export class TauriAgentBridge implements AgentBridge {
  readonly kind = 'tauri' as const;

  constructor() {
    // 运行时探测：非 Tauri WebView（纯浏览器 dev/preview）直接抛错，由 getAgentBridge() 回落 mock
    if (!isTauriAvailable()) {
      throw new Error('TauriAgentBridge 仅能在 Tauri WebView 中使用（window.__TAURI_INTERNALS__ 缺失）');
    }
  }

  onEvent(cb: (event: AgentEvent) => void): () => void {
    // listen 返回 UnlistenFn（Promise）；包装成同步取消函数
    let unlisten: (() => void) | null = null;
    let disposed = false;
    void listen<RawAgentEvent>('agent://event', (e) => {
      const mapped = normalizeEvent(e.payload);
      if (mapped) cb(mapped);
    }).then((off) => {
      if (disposed) off();
      else unlisten = off;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }

  async listSessions(): Promise<AgentSessionMeta[]> {
    const data = await invoke<{ items: SessionRow[] }>('session_list', {});
    return data.items.map(mapSession).sort((a, b) => b.updatedAt - a.updatedAt);
  }

  async startSession(workspace: string, mode: PermissionMode, model?: string, title?: string, origin?: import('./types').SessionOriginInfo): Promise<AgentSessionMeta> {
    const ack = await invoke<{ session_id: string }>('agent_start_session', {
      workspaceId: workspace,
      form: 'workbench',
      mode,
      // 0023 模型直达引用（p:<id>:<model>）；缺省=默认模型（宿主命令透传 Runtime session.start）。
      // 2026-11-26 单档化：不再下发档位键
      model: model ?? null,
      title: title ?? null,
      // 场景来源（2026-11-23）：embedded 会话带 IM 来源，runtime 注入场景段
      origin: origin?.kind ?? null,
      convId: origin?.convId ?? null,
      convType: origin?.convType ?? null,
      // 无人值守（D55 通知自动分析）：壳侧缺省 false，仅在 true 时下发
    });
    // 起始元信息由 session.state 事件补全；先给最小可用投影。
    // status 直接 idle：agent_start_session 同步等完 session.start→session.ready
    // 回执才返回，回执到时 RT 会话已就绪——不再经过 starting（新建即「空闲」可输入）
    // form/convId 同步投影（2026-12-01）：与壳缓存行同口径（origin=embedded=日常对话）
    return {
      id: ack.session_id,
      title: title?.trim() || '新会话',
      workspace,
      mode,
      modelOverride: model,
      form: origin?.kind === 'embedded' ? 'embedded' : 'workbench',
      convId: origin?.convId,
      status: 'idle',
      createdAt: Date.now(),
      updatedAt: Date.now(),
    };
  }

  async sendMessage(
    sessionId: string,
    text: string,
    thinking?: 'low' | 'medium' | 'high',
    attachments?: AttachmentPayload[],
    source?: 'external',
  ): Promise<SendResult> {
    // 壳侧 agent_input 已把 RT 回执分流（D49）：steer.accepted → {ok, mode:'steer', seq}；
    // 新回合回执 → {ok, mode:'turn'}；error（8001/8014）invoke 抛错
    const rep = await invoke<{ ok: boolean; mode: 'turn' | 'steer'; seq?: number }>('agent_input', {
      sessionId,
      text,
      thinking: thinking ?? null,
      attachments: attachments ?? null,
      source: source ?? null,
    });
    return rep.mode === 'steer' ? { ok: true, mode: 'steer', seq: rep.seq ?? -1 } : { ok: true, mode: 'turn' };
  }

  async switchModel(sessionId: string, model?: string): Promise<void> {
    // 回执经 agent://event 的 model.switched 镜像事件（model 缺省=回默认模型）
    await invoke('agent_switch_model', { sessionId, model: model ?? null });
  }

  async setModelContextWindow(sessionId: string, model: string, contextWindow: number, source: 'ref' | 'upstream'): Promise<void> {
    await invoke('agent_model_context_window', { sessionId, model, contextWindow, source });
  }

  async resume(sessionId: string): Promise<void> {
    await invoke('agent_resume', { sessionId });
  }

  async interrupt(sessionId: string): Promise<void> {
    await invoke('agent_interrupt', { sessionId });
  }

  async renameSession(sessionId: string, title: string): Promise<string> {
    const rep = await invoke<{ ok: boolean; title: string }>('agent_rename', { sessionId, title });
    return rep.title;
  }

  async deleteSession(sessionId: string): Promise<void> {
    await invoke('agent_delete_session', { sessionId });
  }

  async sessionStorage(): Promise<SessionStorageItem[]> {
    const rep = await invoke<{ items: SessionStorageItem[] }>('session_storage', {});
    return rep.items ?? [];
  }

  async cleanupSessions(sessionIds: string[]): Promise<SessionCleanupResult> {
    return await invoke<SessionCleanupResult>('session_cleanup_delete', { sessionIds });
  }

  async endSession(sessionId: string): Promise<void> {
    await invoke('agent_stop', { sessionId, reason: 'user' });
  }

  async loadHistory(sessionId: string): Promise<HistoryLoadResult> {
    // RT session.history.result 原样透传（camelCase；items 缺省 []）；
    // D36：lastUsage=WAL 最后一条 assistant.done 用量（重启后状态条恢复）；
    // 2026-12-03：sessionUsage=会话累计用量（「缓存」会话平均重启恢复）
    const rep = await invoke<{
      items?: HistoryItem[];
      lastUsage?: { in?: number; out?: number; cached_tokens?: number; model?: string };
      sessionUsage?: { in?: number; cached?: number; cachedIn?: number; calls?: number; cachedCalls?: number; model?: string };
    }>('session_history', { sessionId });
    return { items: rep.items ?? [], usage: mapTurnUsage(rep.lastUsage), totals: mapUsageTotals(rep.sessionUsage) };
  }

  async loadRunHistory(runId: string): Promise<HistoryItem[]> {
    // D33：RT run.history.result 原样透传（子 agent 侧栏过程回放）
    const rep = await invoke<{ items?: HistoryItem[] }>('run_history', { runId });
    return rep.items ?? [];
  }

  async rollbackMessage(sessionId: string, userIndex: number, expectText: string): Promise<RollbackUsage | undefined> {
    // RT session.rollback 回执透传（session.rollback.result；错误码 8002/8003/8001
    // 由壳 request 通道 reject）。2026-12-03 增：回执带剩余用量，调用方覆盖本地用量表
    const rep = await invoke<{
      lastUsage?: { in?: number; out?: number; cached_tokens?: number; model?: string };
      sessionUsage?: { in?: number; cached?: number; cachedIn?: number; calls?: number; cachedCalls?: number; model?: string };
    }>('session_rollback', { sessionId, userIndex, expectText });
    return { usage: mapTurnUsage(rep.lastUsage), totals: mapUsageTotals(rep.sessionUsage) };
  }

  async emergencyStop(): Promise<void> {
    await invoke('agent_emergency_stop');
  }

  async respondPermission(
    requestId: string,
    decision: 'allow' | 'deny',
    scope?: GrantScope,
    editedArgs?: Record<string, unknown>,
  ): Promise<void> {
    if (decision === 'allow') {
      await invoke('agent_approve', { requestId, scope: scope ?? 'once', editedArgs });
      return;
    }
    await invoke('agent_reject', { requestId });
  }

  async respondClarify(questionId: string, answers: string[], freeText?: string): Promise<void> {
    await invoke('agent_clarify_respond', { questionId, answers, freeText });
  }

  async setMode(sessionId: string, mode: PermissionMode): Promise<void> {
    await invoke('agent_set_mode', { sessionId, mode });
  }

  async cancelRun(runId: string): Promise<void> {
    await invoke('agent_run_cancel', { runId });
  }

  async registerWorkspace(path: string, name?: string): Promise<AgentWorkspaceInfo> {
    const item = await invoke<WorkspaceRow>('workspace_register', { path, name: name ?? null });
    return mapWorkspace(item);
  }

  async listWorkspaces(): Promise<AgentWorkspaceInfo[]> {
    const data = await invoke<{ items: WorkspaceRow[] }>('workspace_list', {});
    return data.items.map(mapWorkspace);
  }

  async forgetWorkspace(id: string): Promise<void> {
    await invoke('workspace_forget', { id });
  }

  async listRuns(sessionId?: string): Promise<RunInfo[]> {
    const data = await invoke<{ items: RunInfo[] }>('agent_runs_list', { sessionId: sessionId ?? null });
    return data.items;
  }

}

/** snake_case 原始事件 → camelCase AgentEvent（未知 type 忽略，前向兼容 D11 编解码规则） */
export function normalizeEvent(raw: RawAgentEvent): AgentEvent | null {
  const sid = str(raw.session_id);
  switch (raw.type) {
    case 'stream.delta':
      return {
        type: 'streamDelta',
        sessionId: sid,
        seq: num(raw.seq),
        delta: str(raw.delta),
        channel: raw.channel === 'reasoning' ? 'reasoning' : 'text',
      };
    case 'stream.done': {
      // D36：usage 可带 cached_tokens/model（上游实际模型；缺省=未知）
      const usage = mapTurnUsage(
        raw.usage as { in?: number; out?: number; cached_tokens?: number; model?: string } | undefined,
      );
      return {
        type: 'streamDone',
        sessionId: sid,
        finishReason: str(raw.finish_reason, 'stop'),
        usage: usage ?? { in: 0, out: 0 },
      };
    }
    case 'session.state':
      return {
        type: 'stateChanged',
        sessionId: sid,
        state: str(raw.state) as SessionStatus,
        reason: str(raw.reason) || undefined,
      };
    // D57 v6 §2.2：后台回合标记（巡检/到期/回报轮）——前端整轮不渲染
    case 'session.turn.scope':
      return { type: 'turnScope', sessionId: sid, bg: raw.bg === true };
    // D49 运行中补充指令注入/丢弃（steer.event）：壳已把 sessionId/seqs 归一为
    // snake_case；state 只认 injected/dropped，其它值按 injected（前向兼容不丢通知）
    case 'steer.event':
      return {
        type: 'steerEvent',
        sessionId: sid,
        state: raw.state === 'dropped' ? 'dropped' : 'injected',
        seqs: Array.isArray(raw.seqs) ? raw.seqs.map((v) => num(v)) : [],
      };
    // D50 hooks：过程区「hooks」组一行（finished）/配置跳过（skipped）/
    // systemMessage 顶部提示（notice）
    case 'hook.event': {
      const phase = raw.phase === 'skipped' || raw.phase === 'notice' ? raw.phase : 'finished';
      const decision = typeof raw.decision === 'string'
        && ['allow', 'deny', 'ask', 'block', 'context', 'rewrite', 'error'].includes(raw.decision)
        ? (raw.decision as 'allow' | 'deny' | 'ask' | 'block' | 'context' | 'rewrite' | 'error')
        : undefined;
      return {
        type: 'hookEvent',
        sessionId: sid,
        event: str(raw.event, 'Unknown'),
        hookId: str(raw.hook_id),
        source: str(raw.source),
        phase,
        decision,
        exit: typeof raw.exit === 'number' ? raw.exit : undefined,
        durationMs: typeof raw.duration_ms === 'number' ? raw.duration_ms : undefined,
        timedOut: raw.timed_out === true,
        message: typeof raw.message === 'string' ? raw.message : undefined,
      };
    }
    // RT 建会话只发 session.ready（内部即 Idle，无 starting→idle 迁移事件）；
    // 映射为 stateChanged idle（建会话投影已直接 idle，此处幂等兜底）
    case 'session.ready':
      return { type: 'stateChanged', sessionId: sid, state: 'idle' };
    case 'session.ended':
      return { type: 'sessionEnded', sessionId: sid, summary: str(raw.summary) };
    // 协议级错误（8011 模型错误、8010 上下文超限、8013 未配置供应商；session_id 可空=全局错误）
    // 回合内自动重试（2026-12-02）：前端丢弃半截流式段并出「正在重试」提示
    case 'stream.retry':
      return {
        type: 'streamRetry',
        sessionId: sid,
        attempt: num(raw.attempt),
        maxAttempts: num(raw.max_attempts),
        reason: str(raw.reason),
        reset: raw.reset === true,
      };
    // 上下文压缩过程（2026-12-03）：压缩是步间同步调用（25-85s 静默），直播期间
    // 让用户看见「正在压缩」——此前该事件无 case 被静默丢弃，界面完全静止。
    // 2026-12-06：cancelled 不能落进「非 done 即 start」——那会插出一条永远收不掉的
    // 「正在压缩」；degraded 此前没取（运行时发了、桥层读不到），降级提示直播时永远
    // 显示不出
    case 'compaction.event':
      return {
        type: 'compactionEvent',
        sessionId: sid,
        phase: raw.phase === 'done' || raw.phase === 'cancelled' ? raw.phase : 'start',
        mode: raw.mode === 'prune' || raw.mode === 'summarize' ? raw.mode : undefined,
        freedTokens: num(raw.freed_tokens),
        keptRounds: typeof raw.kept_rounds === 'number' ? raw.kept_rounds : undefined,
        degraded: raw.degraded === true,
        summary: typeof raw.summary === 'string' && raw.summary ? raw.summary : undefined,
        // 摘要失败的原因（2026-12-06 透出：此前 degraded 落到壳就被丢，前端只看到「压缩失败」）
        degradedReason: typeof raw.degraded_reason === 'string' && raw.degraded_reason ? raw.degraded_reason : undefined,
      };
    case 'error': {
      const t = raw.turn as Partial<TurnEndInfo> | undefined;
      const turn =
        t && typeof t.reason === 'string'
          ? { reason: t.reason, steps: Number(t.steps ?? 0), attempts: Number(t.attempts ?? 0), resumable: t.resumable === true }
          : undefined;
      // 模型错误的结构化详情（2026-12-06）：壳已递归转 snake_case，parseErrorDetail 两种键名都认
      return {
        type: 'error',
        sessionId: sid,
        code: num(raw.code),
        message: str(raw.message),
        fatal: raw.fatal === true,
        turn,
        detail: parseErrorDetail(raw.detail),
      };
    }
    case 'tool.call':
      return {
        type: 'toolCall',
        sessionId: sid,
        callId: str(raw.call_id),
        tool: str(raw.tool),
        // D33：args 归一（JSON 字符串 → 统一对象；修真机终端卡头部命令
      // 显示不出的存量坑）
      args: parseToolArgs(raw.args),
      risk: (str(raw.risk) as RiskLevel) || 'low',
      parallel: raw.parallel === true,
      source: 'self',
      };
    case 'tool.result': {
      const blocked = raw.blocked as { rule?: string; kind?: string; code?: number } | undefined;
      return {
        type: 'toolResult',
        sessionId: sid,
        callId: str(raw.call_id),
        ok: raw.ok === true,
        summary: str(raw.summary),
        truncated: raw.truncated === true,
        exitCode: typeof raw.exit_code === 'number' ? raw.exit_code : undefined,
        durationMs: typeof raw.duration_ms === 'number' ? raw.duration_ms : undefined,
        blocked:
          blocked && typeof blocked.code === 'number'
            ? {
                rule: str(blocked.rule),
                kind: (str(blocked.kind) as 'rule') || 'rule',
                code: blocked.code,
              }
            : undefined,
      };
    }
    case 'permission.request': {
      // 审批不超时（2026-11-25 拍板）：事件不再携带审批窗口，等用户处理或中断
      return {
        type: 'permissionRequest',
        sessionId: sid,
        requestId: str(raw.request_id),
        tool: str(raw.tool),
        risk: (str(raw.risk) as RiskLevel) || 'mid',
        reason: str(raw.reason),
        preview: (raw.preview as PermissionPreview | undefined) ?? { kind: 'command', command: '', cwd: '', dangerFlags: [] },
        options: (raw.options as GrantScope[] | undefined) ?? ['once'],
      };
    }
    case 'permission.response':
      return {
        type: 'permissionResponse',
        sessionId: sid,
        requestId: str(raw.request_id),
        decision: raw.decision === 'allow' ? 'allow' : raw.decision === 'cancelled' ? 'cancelled' : 'deny',
        scope: raw.scope as GrantScope | undefined,
      };
    case 'clarify.request':
      return {
        type: 'clarifyRequest',
        sessionId: sid,
        questionId: str(raw.question_id),
        question: str(raw.question),
        header: str(raw.header) || undefined,
        options: (raw.options as ClarifyOptionDTO[] | undefined) ?? [],
        multiSelect: raw.multi_select === true,
      };
    case 'clarify.response':
      return {
        type: 'clarifyResponse',
        sessionId: sid,
        questionId: str(raw.question_id),
        decision: raw.decision === 'answered' ? 'answered' : 'cancelled',
        answers: str(raw.answers),
      };
    case 'model.switched':
      return {
        type: 'modelSwitched',
        sessionId: sid,
        // 单档化：壳→RT 的 model.switched 不再带档位 from/to；model 缺席=默认模型
        // （reason=stale：原模型已不在清单，运行时自愈回默认——2026-12-06）
        modelOverride: raw.model ? str(raw.model) : undefined,
        reason: str(raw.reason),
      };
    case 'memory.saved':
      return {
        type: 'memorySaved',
        sessionId: sid,
        name: str(raw.name),
        title: str(raw.title),
        memoryType: (str(raw.type) as MemoryType) || 'project',
        updated: raw.updated === true,
        // D19 作用域（协议 optional；缺省 user）
        scope: raw.scope === 'project' ? 'project' : 'user',
        workspaceName: typeof raw.workspaceName === 'string' ? raw.workspaceName : undefined,
      };
    case 'subagent.spawn':
      return {
        type: 'subagentSpawn',
        sessionId: sid,
        runId: str(raw.sub_id),
        taskDigest: str(raw.task_digest),
        task: str(raw.task) || str(raw.task_digest),
        toolSubset: (raw.tool_subset as string[] | undefined) ?? [],
        kind: str(raw.kind) || undefined,
      };
    case 'subagent.event':
      return {
        type: 'subagentEvent',
        sessionId: sid,
        runId: str(raw.sub_id),
        phase: (['spawn', 'delta', 'done', 'fail'].includes(str(raw.phase)) ? str(raw.phase) : 'delta') as 'spawn' | 'delta' | 'done' | 'fail',
        summary: raw.summary ? str(raw.summary) : undefined,
      };
    case 'subagent.join':
      return {
        type: 'subagentJoin',
        sessionId: sid,
        results: ((raw.results as Array<{ sub_id?: string; ok?: boolean; summary?: string }> | undefined) ?? []).map((r) => ({
          runId: str(r.sub_id),
          ok: r.ok === true,
          summary: str(r.summary),
        })),
      };
    // D33 §3.2：probe 过程明细（item tag=kind；risk medium→mid 与 tool.call 同口径）
    case 'subagent.trace': {
      const item = (raw.item as Record<string, unknown> | undefined) ?? {};
      const kind = str(item.kind);
      const runId = str(raw.sub_id);
      if (kind === 'text') {
        return { type: 'subagentTrace', sessionId: sid, runId, item: { kind: 'text', text: str(item.text) } };
      }
      if (kind === 'reasoning') {
        return {
          type: 'subagentTrace',
          sessionId: sid,
          runId,
          item: { kind: 'reasoning', text: str(item.text), delta: item.delta === true },
        };
      }
      if (kind === 'tool_call') {
        const r = str(item.risk);
        return {
          type: 'subagentTrace',
          sessionId: sid,
          runId,
          item: {
            kind: 'tool_call',
            callId: str(item.callId),
            tool: str(item.tool),
            argsMasked: str(item.argsMasked),
            risk: (r === 'low' || r === 'high' ? r : r === 'medium' ? 'mid' : 'low') as RiskLevel,
          },
        };
      }
      if (kind === 'tool_result') {
        return {
          type: 'subagentTrace',
          sessionId: sid,
          runId,
          item: {
            kind: 'tool_result',
            callId: str(item.callId),
            ok: item.ok === true,
            summary: str(item.summary),
            durationMs: num(item.durationMs),
            exitCode: typeof item.exitCode === 'number' ? item.exitCode : undefined,
            truncated: item.truncated === true,
            blockedCode: typeof item.blockedCode === 'number' ? item.blockedCode : undefined,
          },
        };
      }
      return null; // 未知 item kind 前向兼容忽略
    }
    default:
      return null; // 未知事件忽略 + 上层计数（前向兼容）
  }
}
