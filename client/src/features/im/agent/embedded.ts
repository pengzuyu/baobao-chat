/**
 * IM 内嵌 Agent 卡控制器（D18 §2/§4，非 UI 纯逻辑）：
 * - (user, conv) → sessionId 映射（IndexedDB meta 持久；D01 §12.2-5 禁 localStorage）
 * - 落卡（2026-11-25 本地化拍板）：提问与过程卡仅本机可见——不再 msg.send type=agent_card
 *   /REST PATCH 服务端（对方与群友全程无感知），改落 im store 纯本地消息
 *   （localState='local'）+ IndexedDB meta KV 轮次记录持久化（登出随 localClearAll 清除）
 * - 卡片 body 组装：agent store StreamItems → stages 投影
 */

import { localMetaGet, localMetaSet } from '../../../shared/api/localdb';
import { getAgentBridge } from '../../agent/bridge';
import { isDispatchTool, toolCallCommand, type AgentCardBody, type AgentStage } from '../../../shared/components/AgentProcessCard';
import type { StreamItem } from '../../agent/store/agent';
import { useImStore } from '../store/im';
import type { ContentSeg, Message } from '../model/types';
import { splitQuoteBlock, type QuoteRef } from './quoteContext';
import { modelErrorTitle } from '../../agent/utils/modelError';

const MAP_KEY = 'agent_embedded_map'; // { [convId]: sessionId }

export async function getEmbeddedSessionId(convId: string): Promise<string | null> {
  const map = (await localMetaGet<Record<string, string>>(MAP_KEY)) ?? {};
  return map[convId] ?? null;
}

/** 映射有效性校验+自愈（2026-11-16 幽灵映射事故）：映射可能指向 RT 已不存在的
 *  会话（旧壳/运行库换轨遗留——agent_input 打幽灵 id 被 RT 拒且全部静默）。
 *  权威判据 = session_list；幽灵则清映射返回 null（走重建：丢上下文好过永久静默死）。
 *  校验链路自身异常时保守放行（不阻断发送，失败由错误卡兜底）。 */
export async function validEmbeddedSessionId(convId: string): Promise<string | null> {
  const sid = await getEmbeddedSessionId(convId);
  if (!sid) return null;
  try {
    const known = (await getAgentBridge().listSessions()).some((s) => s.id === sid);
    if (known) return sid;
  } catch {
    return sid;
  }
  await clearEmbeddedSessionId(convId);
  return null;
}

/** 清除会话映射（幽灵自愈用；只删本 conv 行不动其他） */
export async function clearEmbeddedSessionId(convId: string): Promise<void> {
  const map = (await localMetaGet<Record<string, string>>(MAP_KEY)) ?? {};
  if (!map[convId]) return;
  delete map[convId];
  await localMetaSet(MAP_KEY, map);
}

export async function setEmbeddedSessionId(convId: string, sessionId: string): Promise<void> {
  const map = (await localMetaGet<Record<string, string>>(MAP_KEY)) ?? {};
  map[convId] = sessionId;
  await localMetaSet(MAP_KEY, map);
}

/** ── 本地轮次持久化（2026-11-25 拍板）：落流卡退役后，历史提问与过程卡改存本机
 *  IndexedDB meta KV——仅本设备可见，登出随 localClearAll 一并清除 ── */

/** 单轮记录：question 全文（恢复气泡与分享引用）/终态卡 body/轮 token（幂等键） */
export interface AgentRoundRecord {
  /** 轮 token（agentCardRoundToken）——本地卡幂等键（轮内稳定/跨轮唯一） */
  clientMsgId: string;
  /** 本轮提问全文（roundQuestionFullOf 口径，引用块已剥离；纯指令轮为空串） */
  question: string;
  /** 引用来源（2026-12-01 机器人模式引用提问：恢复提问气泡重建引用条用；
   *  发给 Agent 的全文含引用块文本标记，此处存结构化剥离结果） */
  reply?: QuoteRef;
  /** 本轮提问附件（2026-11-26 机器人模式；恢复提问气泡带图——仅本机可见） */
  attachments?: Array<{ path: string; name: string; size: number; kind: 'image' | 'file' }>;
  /** 提问气泡本机 clientMsgId（2026-12-01 修重复恢复）：恢复重建用同一 id，
   *  restoreLocalMessages 按 clientMsgId 幂等去重才命中——旧口径恢复态派生
   *  {token}-q 与活态 local-q-{uuid} 不同键，同运行期内二次进入会话必重出气泡。
   *  WAL 回放/重启后的轮无此值 → 派生 id（彼时活气泡已不在，无误重风险） */
  qId?: string;
  /** 卡 body（落卡时 running 初态，终态 PATCH 回写快照） */
  body: AgentCardBody;
  /** 轮起点 ts（本轮最后一条 user 的 ts） */
  ts: number;
  /** 时间线锚点（2026-12-03）：提问气泡与卡落下时流内最大已确认 seq——恢复重建按
   *  原位落在它与下一条之间（此前本机消息恒置底）。升级前的记录无此值 → 恢复时按 ts 补锚 */
  anchorSeq?: number;
}

const ROUNDS_KEY_PREFIX = 'agent_rounds:';
const MAX_ROUNDS_PER_CONV = 50; // 每会话保留最近 50 轮（KV 截断，防无限膨胀）

export async function loadAgentRounds(convId: string): Promise<AgentRoundRecord[]> {
  return (await localMetaGet<AgentRoundRecord[]>(ROUNDS_KEY_PREFIX + convId)) ?? [];
}

async function saveAgentRounds(convId: string, rounds: AgentRoundRecord[]): Promise<void> {
  await localMetaSet(ROUNDS_KEY_PREFIX + convId, rounds.slice(-MAX_ROUNDS_PER_CONV));
}

/** 轮 token → 提问全文（内存注册表）：分享「发送到聊天」引用式拼装数据源；
 *  落卡时注册、恢复时重建。存量服务端旧卡无本机记录 → 分享回落卡头 question（30 字截断） */
const roundQuestions = new Map<string, string>();

function registerRoundQuestion(clientMsgId: string, question: string): void {
  if (question) roundQuestions.set(clientMsgId, question);
}

/** 分享取提问全文：无本机注册（存量旧卡）返回 undefined */
export function roundQuestionFull(clientMsgId: string): string | undefined {
  return roundQuestions.get(clientMsgId);
}

/** 引用来源注册表（2026-12-01 补链）：分享「发送到聊天」发布消息时挂原消息引用条
 *  ——否则引用提问经 BOT 发布后，对方只看到「问：…」看不到当时引用的是哪条消息 */
const roundReplies = new Map<string, QuoteRef>();

function registerRoundReply(clientMsgId: string, reply: QuoteRef | null | undefined): void {
  if (reply) roundReplies.set(clientMsgId, reply);
}

/** 分享取本轮引用来源：无引用/存量旧卡返回 undefined */
export function roundReplyRef(clientMsgId: string): QuoteRef | undefined {
  return roundReplies.get(clientMsgId);
}

/** 回合起点提问行判定（D49 steer）：带 steer 标记的 user 条目是回合运行中发的补充
 *  指令——回合内条目，不是「本轮提问」。IM 侧所有「最后一条 user」扫描（问题/附件/
 *  本机 id/LLM 调用数/收口判定/当前轮切片）一律排除它，否则补充行会把原提问顶掉、
 *  把当前轮切短、让已收口的卡永远停在 running */
export function isTurnUser(it: StreamItem): it is Extract<StreamItem, { kind: 'user' }> {
  return it.kind === 'user' && !it.steer;
}

/** 最后一条回合起点提问行（排除补充行）；无提问返回 null */
export function lastTurnUser(stream: StreamItem[]): Extract<StreamItem, { kind: 'user' }> | null {
  for (let i = stream.length - 1; i >= 0; i -= 1) {
    const it = stream[i];
    if (isTurnUser(it)) return it;
  }
  return null;
}

/** 最后一条 user 文本 → 引用拆解+指令场景处理（roundQuestion* 系列共用内核）：
 *  ① 引用块剥离（quoteContext 文本标记——发给 Agent 的全文含标记，此处拆出结构化
 *    引用供 KV 记录/恢复气泡引用条用，2026-12-01）；②「在我端继续」指令场景取
 *  【补充说明】后段；纯指令（上下文自读）question=''；无 user 条目返回 null */
function roundQuestionParts(items: StreamItem[]): { question: string; reply: QuoteRef | null } | null {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const it = items[i];
    if (!isTurnUser(it)) continue;
    const { quote, question: stripped } = splitQuoteBlock(it.text.trim());
    let t = stripped;
    const m = t.match(/【补充说明】([\s\S]*)/);
    if (m) t = m[1].trim();
    else if (t.startsWith('【上下文】')) return { question: '', reply: quote };
    return { question: t, reply: quote };
  }
  return null;
}

/** 本轮问题全文提取（引用块已剥离；KV 记录/恢复气泡/分享引用共用）：
 *  「在我端继续」指令场景取【补充说明】后段；纯指令（上下文自读）返回空串 */
export function roundQuestionFullOf(items: StreamItem[]): string {
  return roundQuestionParts(items)?.question ?? '';
}

/** 本轮引用来源（2026-12-01 机器人模式引用提问；null=无引用） */
export function roundReplyOf(items: StreamItem[]): QuoteRef | null {
  return roundQuestionParts(items)?.reply ?? null;
}

/** 本轮问题附件提取（2026-11-26）：最后一条回合起点 user 条目的 attachments（空=undefined） */
export function roundAttachmentsOf(items: StreamItem[]): Array<{ path: string; name: string; size: number; kind: 'image' | 'file' }> | undefined {
  const u = lastTurnUser(items);
  return u?.attachments?.length ? u.attachments : undefined;
}

/** 本轮提问气泡本机 id（2026-12-01 修重复恢复）：最后一条回合起点 user 条目的 localQId */
export function roundLocalQIdOf(items: StreamItem[]): string | undefined {
  return lastTurnUser(items)?.localQId;
}

/** KV 轮次记录 → 本地消息序列（每轮=提问气泡（question 非空时）+ 过程卡）；
 *  seq 置 0 由 restoreLocalMessages 按序重分配负序 */
function roundRecordsToMessages(records: AgentRoundRecord[], convId: string, myUid: string): Message[] {
  const msgs: Message[] = [];
  for (const r of records) {
    if (r.question || (r.attachments ?? []).length > 0) {
      // 恢复气泡与现发同构（2026-12-01 混排统一）：附件重建为携带 path 的 segs——
      // 与普通气泡同款 RichContent 渲染（图片 asset 直出/文件卡定位），不再走独立附件段
      const segs: ContentSeg[] = [];
      if (r.question) segs.push({ t: 'text', s: r.question });
      for (const a of r.attachments ?? []) {
        const dot = a.name.lastIndexOf('.');
        segs.push(
          a.kind === 'image'
            ? { t: 'img', file_id: '', name: a.name, path: a.path }
            : { t: 'file', file_id: '', name: a.name, size: a.size, ext: dot >= 0 ? a.name.slice(dot + 1).toLowerCase() : '', path: a.path },
        );
      }
      msgs.push({
        msgId: '',
        convId,
        seq: 0,
        // 与现发活气泡同键（r.qId）——restoreLocalMessages 幂等去重的命中前提；
        // 旧记录/WAL 轮无 qId 回落派生 id（彼时活气泡已不存在，不产生重复）
        clientMsgId: r.qId ?? `${r.clientMsgId}-q`,
        senderId: myUid,
        senderName: '我',
        type: 'text',
        body: segs.length > 0 ? { text: r.question, segs } : { text: r.question },
        // 引用条重建（2026-12-01 机器人模式引用提问）：KV 记录存结构化 QuoteRef，
        // sender_id 未存（标记只有显示名）——ReplyQuote 渲染取 sender_name 兜底
        ...(r.reply
          ? {
              ext: {
                reply_digest: { sender_id: '', sender_name: r.reply.sender, type: 'text' as const, digest: r.reply.digest, seq: r.reply.seq },
              },
            }
          : {}),
        status: 1,
        ts: r.ts,
        localState: 'local',
        ...(r.anchorSeq !== undefined ? { localAnchorSeq: r.anchorSeq } : {}),
      });
    }
    msgs.push({
      msgId: '',
      convId,
      seq: 0,
      clientMsgId: r.clientMsgId,
      senderId: myUid,
      senderName: '我',
      type: 'agent_card',
      body: r.body,
      status: 1,
      ts: r.ts,
      localState: 'local',
      ...(r.anchorSeq !== undefined ? { localAnchorSeq: r.anchorSeq } : {}),
    });
  }
  return msgs;
}

/** 挂载恢复（ChatPage 会话映射就绪后、EmbeddedAgentSync 挂载前调用）：KV 轮次重建
 *  本地提问气泡与卡灌回消息流 + 问题注册表重建。幂等——已在流内的 token 自动跳过。
 *  进行中轮的 running 卡可被 EmbeddedAgentSync 认领，WAL 回填流投影补终态 */
export async function restoreAgentRounds(convId: string, myUid: string): Promise<void> {
  const records = await loadAgentRounds(convId);
  if (records.length === 0) return;
  for (const r of records) {
    registerRoundQuestion(r.clientMsgId, r.question);
    registerRoundReply(r.clientMsgId, r.reply);
  }
  useImStore.getState().restoreLocalMessages(convId, roundRecordsToMessages(records, convId, myUid));
}

/**
 * 落卡（新回合立即调用——0 阶段 running 也落；2026-11-25 本地化）：不再走 WS
 * msg.send——落 im store 本地消息 + KV 轮次记录。幂等：同 token 重落回原卡。
 * @param clientMsgId 轮 token（agentCardRoundToken：轮内稳定/跨轮唯一）
 * @param question 本轮提问全文（注册表与 KV 记录；纯指令轮传空串）
 * @param qId 本轮提问气泡的本机 id——卡与提问同锚成组落位，锚点随卡入 KV
 */
export async function landAgentCard(
  convId: string,
  clientMsgId: string,
  body: AgentCardBody,
  question: string,
  attachments?: Array<{ path: string; name: string; size: number; kind: 'image' | 'file' }>,
  reply?: QuoteRef | null,
  qId?: string,
): Promise<void> {
  registerRoundQuestion(clientMsgId, question);
  registerRoundReply(clientMsgId, reply);
  const anchorSeq = useImStore.getState().upsertLocalAgentCard(convId, clientMsgId, body, qId);
  const records = await loadAgentRounds(convId);
  if (records.some((r) => r.clientMsgId === clientMsgId)) return;
  await saveAgentRounds(convId, [
    ...records,
    {
      clientMsgId,
      question,
      body,
      ts: body.started_at ?? Date.now(),
      attachments,
      ...(reply ? { reply } : {}),
      ...(qId ? { qId } : {}),
      ...(anchorSeq !== undefined ? { anchorSeq } : {}),
    },
  ]);
}

/** 分阶段更新本地卡（原 REST PATCH /messages/{id}/agent-card 退役）：只更新本机
 *  im store 副本；终态回写 KV 轮次记录，进行中态不写穿（防流式风暴） */
export async function patchAgentCard(convId: string, clientMsgId: string, body: AgentCardBody): Promise<void> {
  useImStore.getState().patchLocalAgentCard(convId, clientMsgId, body);
  if (body.status === 'running') return;
  const records = await loadAgentRounds(convId);
  const idx = records.findIndex((r) => r.clientMsgId === clientMsgId);
  if (idx < 0) return;
  const next = [...records];
  next[idx] = { ...next[idx], body };
  await saveAgentRounds(convId, next);
}

/**
 * 当前轮片段（2026-11-11 修「新卡带上一轮答案」）：最后一条回合起点 user 之后的条目——
 * 落流卡/实时投影只喂本轮（喂全会话流会让新一轮卡在模型响应前顶着上一轮的
 * conclusion；工作台 TurnBubble 经 groupTurns 已按轮切片故无此问题）。补充行（D49
 * steer）留在片段内——它不切轮
 */
export function currentRoundItems(items: StreamItem[]): StreamItem[] {
  let idx = -1;
  for (let i = items.length - 1; i >= 0; i -= 1) {
    if (isTurnUser(items[i])) {
      idx = i;
      break;
    }
  }
  return idx >= 0 ? items.slice(idx + 1) : items;
}

/** Agent 会话运行态集合（与工作台 TURN_ACTIVE_STATUSES 同口径） */
export const AGENT_LIVE_STATUSES = new Set<string>([
  'running',
  'waiting_permission',
  'waiting_clarify',
  'subagent_fanout',
]);

/** 回合是否仍开着（落流卡 live 判定 / IM 停止键显隐共用；2026-12-02 抽出——此前
 *  内联在 MessageBubble）：会话行运行态，或回合权威口径仍开着——最后一条 user 未
 *  收口 turnDoneAt 且已有回答事件（兜底会话行缺失/迟到，重载竞态） */
export function turnOpen(status: string | undefined, stream: StreamItem[] | undefined): boolean {
  if (status !== undefined && AGENT_LIVE_STATUSES.has(status)) return true;
  if (!stream) return false;
  // 补充行（steer）既不是回合起点也不是回答事件：跳过——否则补充落在流尾时
  // lastUser 取到它（永不打 turnDoneAt），已收口的卡永远停在 running
  let lastUser: { turnDoneAt?: number } | null = null;
  let hasReply = false;
  for (const it of stream) {
    if (it.kind === 'user') {
      if (!it.steer) lastUser = it;
    } else hasReply = true;
  }
  return !!lastUser && !lastUser.turnDoneAt && hasReply;
}

/** 本回合 LLM 调用数（2026-12-02 回合统计修正）：最后一个回合起点 user 条目上的权威
 *  计数（直播=本回合 stream.done 累加，回放=assistant.done 行数）。回合无 user 条目/
 *  尚未产生响应 → undefined（统计回退 stages 推算）。落流卡投影与气泡实时投影共用 */
export function roundLlmCalls(items: StreamItem[]): number | undefined {
  return lastTurnUser(items)?.llmCalls;
}

/** 本轮是否被用户「停止」中断（2026-12-02）：回合内带 reason 标记的「已停止」提示行
 *  （直播 stateChanged 与重开回放同构）。落流卡据此按 cancelled 收口——此前中断的
 *  回合一律落 done=「已完成」，与自己停掉的半截回答自相矛盾 */
export function roundInterrupted(items: StreamItem[]): boolean {
  return items.some((it) => it.kind === 'system' && it.reason === 'user-interrupt');
}

/** 落流卡状态（EmbeddedAgentSync 写路径与无人 PATCH 时的读路径兜底同口径）：
 *  会话终态（error/ended）优先 failed；其后本轮被用户「停止」→ cancelled；其余收口
 *  done；未收口 running。历史口径保留：非终态的收口不看流内错误卡（failed 只认
 *  会话终态） */
export function cardStatusFor(input: {
  terminal: boolean;
  failed: boolean;
  roundClosed: boolean;
  interrupted: boolean;
}): 'running' | 'done' | 'failed' | 'cancelled' {
  if (input.terminal) return input.failed ? 'failed' : input.interrupted ? 'cancelled' : 'done';
  if (input.roundClosed) return input.interrupted ? 'cancelled' : 'done';
  return 'running';
}

/**
 * StreamItems → 卡片 stages 投影（工具/子任务统一为 tool 行；
 * permission/user 不进卡——审批在活动卡弹框，用户消息本身在消息流）。
 * **入参须先经 currentRoundItems 切片**（直接喂全会话流=跨轮串内容）。
 */
export function stagesFromStream(items: StreamItem[]): { stages: AgentStage[]; sources: string[]; rounds: number } {
  const stages: AgentStage[] = [];
  const sources: string[] = [];
  let rounds = 0;
  for (const it of items) {
    switch (it.kind) {
      case 'reasoning':
        // streaming 旗标透传（瞬态）：IM 落流卡思考小卡按它精确判定「本段思考是否
        // 已收尾」（收尾即自动折叠）；落流 PATCH 前由 EmbeddedAgentSync 剥除
        stages.push({ t: 'thinking', digest: it.text.slice(0, 2000), streaming: it.streaming, ts: Date.now() });
        break;
      case 'agentText':
        rounds += 1;
        stages.push({ t: 'conclusion', md: it.text, ts: Date.now() });
        break;
      case 'tool': {
        const r = it.result;
        // 派发子 agent 成功不出行（2026-12-26，与工作台同口径）：每个子 agent 各有
        // 「子任务」行；派发失败（参数错/未知类型）照旧出行
        if (isDispatchTool(it.call.tool) && r?.ok !== false) break;
        stages.push({
          t: 'tool',
          name: it.call.tool,
          // 2026-11-12 终端行口径：行内命令（run_command=命令原文/其他=首个字符串
          // 参数）+ 展开用完整结果（≤2000 字，随卡落库历史可见）
          command: toolCallCommand(it.call.tool, it.call.args)?.slice(0, 500),
          status: r ? (r.ok ? 'ok' : r.blocked ? 'blocked' : 'fail') : 'running',
          ms: r?.durationMs,
          summary: r?.summary?.slice(0, 120),
          result: r?.summary?.slice(0, 2000),
          ts: Date.now(),
        });
        break;
      }
      case 'subagent':
        stages.push({
          t: 'tool',
          name: `子任务 ${it.runId}`,
          status: it.status === 'running' ? 'running' : it.status === 'done' ? 'ok' : 'fail',
          summary: it.summary?.slice(0, 120) ?? it.taskDigest.slice(0, 120),
        });
        break;
      case 'error':
        // 错误行（8011 模型错误、8010 上下文超限、8013 未配置供应商）进卡：fail 态工具行
        // 样式，完整消息可展开——随落流卡持久化，IM 历史可见。2026-12-06 模型直连：
        // 行名带上错误类别（与工作台错误卡同一份措辞），聊天里也看得出是密钥错还是限流。
        // 已处置（续跑消隐，2026-12-20）的不进卡——续跑成功后卡上不该留着旧失败
        if (it.dismissed) break;
        stages.push({
          t: 'tool',
          name: it.detail?.reason ? `错误 ${it.code} · ${modelErrorTitle(it.detail.reason)}` : `错误 ${it.code}`,
          status: 'fail',
          summary: it.message.slice(0, 120),
          result: `${it.fatal ? '[fatal] ' : ''}${it.message}`,
        });
        break;
      default:
        break; // user/permission/system 不进卡
    }
  }
  return { stages, sources, rounds: Math.max(1, rounds) };
}

/**
 * 粗粒度阶段边界签名（活动卡落流/更新的 effect 依赖）：
 * 只含阶段数/类型/工具名与状态——**不含结论文本长度**（流式 delta 每个 token
 * 都变，细粒度签名会引发落流风暴，2026-11-10 真机实测事故）。结论 md 只随
 * 终态 patch 全量带出；思考 digest 同理。
 */
export function stagesSignature(stages: AgentStage[]): string {
  return stages.map((s) => `${s.t}:${s.name ?? ''}:${s.status ?? ''}`).join('|');
}

/**
 * 上下文自读指令（D18 §3.5 2026-11-10 修订）：升级/继续不搬运卡片内容——
 * agent 拿 conv_id 调 im_history 自读会话记录（含此前 agent_card 结论）。
 */
export function contextInstruction(convId: string, convName?: string): string {
  return `【上下文】请先调用工具 im_history（参数 conv_id=${convId}, limit=50）读取本会话${convName ? `「${convName}」` : ''}的最近消息（其中【Agent】开头的行是此前 AI 的回答），了解讨论上下文后，再继续处理我接下来的请求。图片/文件行带一次性下载链接（120s 内有效），需要文件本体时立即下载保存到工作空间再读取。`;
}

/** 轮次键前缀（agc-{sessionId}-r{轮序}；2026-11-10 口径：一轮问答一张卡）。
 *  ⚠ 不再直接作 client_msg_id 使用——轮序取内存流 user 条数，壳重启后计数归零，
 *  新轮复用历史键会被服务端 client_msg_id 幂等去重回旧轮卡（seq 靠顶），回答气泡
 *  跑到用户最新消息上方（2026-11-11 真机事故）。落流一律走 agentCardRoundToken */
export function agentCardClientMsgId(sessionId: string, round: number): string {
  return `agc-${sessionId}-r${round}`;
}

/** 轮次落流 token（2026-11-20 修重复落卡写放大）：前缀+本轮 user 时间戳盐。
 *  盐绑**轮身份**而非调用时刻——旧 Date.now() 盐让同一轮每次重落都是新键，服务端
 *  client_msg_id 幂等永不命中，「重进聊天页重落旧轮」每次 INSERT 一行 agent_card
 *  （刷新 N 次历史多 N 张重复结果卡）。现口径：轮内稳定（重试/重复落流同键 → 幂等
 *  回原卡，只 PATCH 不写新行）、跨轮唯一（user ts 必不同）、跨重启 WAL 回填 ts 与
 *  内存 ts 有毫秒差则不同键（不撞 2026-11-11 事故的历史旧轮号） */
export function agentCardRoundToken(sessionId: string, round: number, userTs: number): string {
  return `${agentCardClientMsgId(sessionId, round)}-u${userTs.toString(36)}`;
}

/** embedded 会话初始标题（2026-11-11）：以来源会话命名——单聊「与xxx的对话」、
 * 群聊「xxx · 群聊」。convName 为服务端算好的显示名（单聊=对方名）。 */
export function embeddedTitle(convName: string, convType: number): string {
  const name = convName.trim();
  if (!name) return '聊天 Agent 会话';
  return convType === 1 ? `与${name}的对话` : `${name} · 群聊`;
}

/** 本轮问题提取（2026-11-11 落流卡卡头标识）：取流内最后一条 user 文本；
 * 「在我端继续」指令场景取【补充说明】后段；纯指令（上下文自读）返回 null 不标识 */
export function roundQuestionOf(items: StreamItem[]): string | undefined {
  const t = roundQuestionParts(items)?.question;
  if (!t) return undefined;
  const chars = [...t];
  return chars.length > 30 ? `${chars.slice(0, 30).join('')}…` : t;
}

/** embedded 映射反查（工作台「回到聊天」按钮数据源）：sessionId → convId */
export async function convIdOfSession(sessionId: string): Promise<string | null> {
  const map = (await localMetaGet<Record<string, string>>(MAP_KEY)) ?? {};
  return Object.entries(map).find(([, sid]) => sid === sessionId)?.[0] ?? null;
}

/** 被回退轮清理（2026-12-03 工作台消息编辑重发）：删除轮起点 ts >= fromTs 的
 *  本机轮次记录与对应 local 消息（提问气泡 qId + 过程卡 clientMsgId）——
 *  工作台回退某条用户消息及其后全部回答时，IM 侧旧问答随之消失（记录 ts=
 *  卡片 started_at，恒晚于提问发出，fromTs=被回退消息 ts 即可全数覆盖） */
export async function removeAgentRoundsFrom(convId: string, fromTs: number): Promise<void> {
  const records = await loadAgentRounds(convId);
  const drop = records.filter((r) => r.ts >= fromTs);
  if (drop.length === 0) return;
  const im = useImStore.getState();
  for (const r of drop) {
    if (r.qId) im.removeLocalMessage(convId, r.qId);
    im.removeLocalMessage(convId, r.clientMsgId);
  }
  await saveAgentRounds(convId, records.filter((r) => r.ts < fromTs));
}

/** 本机轮次记录匹配（2026-12-03 重落判据）：目标消息附近是否存在提问全文一致的
 *  轮——历史回放条目丢 origin 后判定「该轮原本来自 IM」的兜底依据（纯工作台轮
 *  KV 无记录不命中）。窗口 [ts-1s, ts+60s]：记录 ts=卡片 started_at（晚于提问
 *  发出数十毫秒级）；question 为空串（纯指令轮）时只按时间窗判定 */
export async function hasAgentRoundAt(convId: string, ts: number, question: string): Promise<boolean> {
  const records = await loadAgentRounds(convId);
  return records.some(
    (r) => r.ts >= ts - 1000 && r.ts <= ts + 60_000 && (question === '' || r.question === question),
  );
}

/** 全部 embedded sessionId 集合（工作台日常区 💬 来源徽标用；挂载时读一次） */
export async function embeddedSessionIds(): Promise<Set<string>> {
  const map = (await localMetaGet<Record<string, string>>(MAP_KEY)) ?? {};
  return new Set(Object.values(map));
}
