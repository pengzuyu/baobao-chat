/**
 * IM feature store（模块 UI 态，D01 §12.2-5）：
 * - 会话列表/消息流的端内投影（服务端态主缓存仍在 Query，成功后写入此处）
 * - 发送乐观更新：先上屏 sending（临时负序置底），ack 后置 sent，失败置 failed（D01 §7.7 / D03 S1）
 * - 草稿 / 选中会话 / 我的 uid（app 层注入，避免 feature 横向依赖 auth）
 */

import { create } from 'zustand';
import { emit } from '../../../shared/bus';
import { wsClient } from '../../../shared/api/ws';
import { ApiError } from '../../../shared/api/http';
import { sendTextMessage, updateConvState as apiUpdateConvState } from '../api/im';
import { playVoice } from '../../../shared/voice/playVoice';
import { uploadFileSmart, type UploadResult } from '../api/files';
import { rememberLocalCopy } from '../utils/fileDownload';
import { sendKindOf, sendStandaloneMessage } from '../utils/sendAttachment';
import { systemMessageText } from '../pages/systemMessageRegistry';
// 本地持久化（写穿/outbox）——与 ../api/local 互引为运行时环（函数体引用，模块初始化无环序依赖）
import { outboxBumpRetry, outboxEnqueue, outboxSettle, persistMessage, persistReadSeq, persistUpdatedLocal } from '../api/local';
import type {
  ContentSeg,
  Conversation,
  ConvUpdatedPushPayload,
  Mention,
  Message,
  MessageBody,
  MsgExt,
  RichSendPlan,
  ReplyDigest,
  SendAck,
  SystemBody,
  UploadSeg,
} from '../model/types';
import '../events'; // 装载 bus 事件类型声明（im:unread-changed 等）

interface ImState {
  /** 当前用户 uid（app 层由 auth store 注入） */
  myUid: string;
  setMyUid: (uid: string) => void;

  convs: Conversation[];
  setConvs: (convs: Conversation[]) => void;

  activeConvId: string | null;
  setActiveConv: (convId: string | null) => void;

  /** 消息流端内投影：convId → 升序消息（含本端 sending/failed 与纯本地 'local'） */
  messagesByConv: Record<string, Message[] | undefined>;
  /** 首屏页（服务端最新 N 条）写入：同 seq 以服务端为真值覆盖本地过期态；已上翻加载的
   *  更早区间保留（此前替换式——重连/切回会话重拉即把上翻的页截掉）；本地缓存占位
   *  随页到达让位。resetWindow=窗口作废只留最新页（增量同步缺口兜底） */
  replaceMessages: (convId: string, items: Message[], opts?: { resetWindow?: boolean }) => void;
  /** 上翻加载更早：prepend（INT-IM-13；去重按 seq） */
  prependMessages: (convId: string, items: Message[]) => void;
  /** 上翻已加载区间的下界（convId → 最小 seq；无=只加载过首屏页）：replaceMessages
   *  据此区分「服务端分页确认过的更早页」与「本地缓存灌入的占位」（2026-12-03） */
  olderFloor: Record<string, number | undefined>;

  /** 对方已读游标：convId → peer read_seq（msg.receipt 推送维护，✓✓ 渲染依据） */
  peerReadSeq: Record<string, number>;
  /** msg.receipt 推送入 store（只进不退） */
  applyReceipt: (convId: string, userId: string, readSeq: number) => void;
  /** 已读上报（INT-IM-12：进会话/当前会话新消息两时机，1s 节流 trailing；服务端只进不退，失败静默） */
  markRead: (convId: string, upToSeq: number) => void;
  /** 清零本地未读徽标（进会话/已读上报后；服务端真值由 convs 刷新对齐） */
  clearUnread: (convId: string) => void;

  /** 草稿（INT-IM-10，2026-12-18 口径收紧：只做「切走后回来续写」，不做实时多端同步——
   *  输入即写服务端+列表摘要实时换成草稿，被用户否掉）。本地全量存（回填用）；
   *  上报只发生在「打开中的会话收到 conv.updated(kind=state)」——离开会话时上报链
   *  已断（CloseActive/关闭页面），刷新/换端场景由打开会话时的回填承担 */
  drafts: Record<string, string>;
  setDraft: (convId: string, text: string) => void;
  /** 离开/关闭会话时按当前草稿补一次上报（flush；空串=清除草稿） */
  flushDraft: (convId: string) => void;
  /** 打开会话时：服务端有草稿而端内无 → 回填；端内有草稿 → 以上报为准（防回填跳字） */
  seedDraft: (convId: string, serverDraft: string) => void;

  /** 撤回重编原文（2026-12-02 用户拍板「撤回之后应该支持重新编辑」）：本人撤回的
   *  纯文本消息在原地转占位前捕获原文，占位条据此显「重新编辑」（会话级——服务端
   *  不存撤回内容，重启后自然无入口；键=msgId） */
  recallReedit: Record<string, string>;

  /** msg.new 推送入流 */
  appendIncoming: (msg: Message) => void;

  /** msg.recall 推送：原地转撤回占位（seq 不断裂，INT-IM-03）；本人纯文本捕获原文供重编 */
  applyRecall: (convId: string, msgId: string, operatorId: string) => void;
  /** msg.updated 推送：编辑原地更新（INT-IM-02；body 泛化） */
  applyUpdated: (convId: string, msgId: string, body: MessageBody, editedAt: number, editVersion: number) => void;
  /** msg.reaction.new 推送：全量快照幂等合并（INT-IM-23） */
  applyReactions: (convId: string, msgId: string, reactions: Record<string, string[]>) => void;

  /** 正在输入：convId → uid（TTL 5s 由 applyTyping 的时间戳判定，INT-IM-11） */
  typing: Record<string, { uid: string; at: number } | undefined>;
  applyTyping: (convId: string, uid: string) => void;

  /** 在线状态：uid → status（presence.changed 维护，D03 §5.3；offline 含 invisible 投影） */
  presence: Record<string, string | undefined>;
  applyPresence: (uid: string, status: string) => void;
  /** 快照整体替换（GET /presences 登录/重连种子；推送增量走 applyPresence） */
  applyPresences: (map: Record<string, string>) => void;

  /** conv.updated 推送入 store（D03 §5.3：kind=meta/member/setting/status/announcement 分发） */
  applyConvUpdated: (payload: ConvUpdatedPushPayload) => void;

  /** 审批卡终态：applyId → 'approved' | 'rejected'（PIM-06 卡内按钮结果回显） */
  handledApplies: Record<string, 'approved' | 'rejected'>;
  markApplyHandled: (applyId: string, result: 'approved' | 'rejected') => void;

  /** 会话详情合并（PIM-05 打开侧栏时拉取；含 group_setting/myRole/myMuteUntil） */
  mergeConvDetail: (convId: string, patch: Partial<Conversation>) => void;

  /** 会话态（置顶/免打扰）：乐观更新 + PATCH（INT-IM-07） */
  /** 置顶切换：3023 上限拒绝回滚并返回 false（OQ-B06 提示）；网络错误保持乐观本地态 */
  togglePin: (convId: string) => Promise<boolean>;
  toggleMute: (convId: string) => void;

  /** 发送文本（乐观更新；replyToSeq 携带引用；mentions 含 @全体；bodyExtra 随 body
   *  透传——segs 混排内容段 2026-11-30，进乐观 body 且重发路径保留） */
  sendText: (convId: string, text: string, replyToSeq?: number, mentions?: Mention[], bodyExtra?: Record<string, unknown>) => Promise<void>;
  /** 失败重试：复用原 client_msg_id（幂等回原 seq，INT-IM-01a） */
  retrySend: (convId: string, clientMsgId: string) => Promise<void>;
  /** 混排/附件发送（2026-12-01「气泡先行」）：点击发送即时上屏乐观气泡（混排一条+
   *  独立大件各一条，附件进度在气泡上），上传与发送编排全在本模块完成 */
  sendRich: (convId: string, plan: RichSendPlan & { replyToSeq?: number; mentions?: Mention[] }) => void;
  /** 气泡失败段重传（乐观上传失败后气泡上「重试」入口） */
  retryUploadSeg: (convId: string, clientMsgId: string, idx: number) => void;
  /** 移除混排气泡中的失败段（重排 segs/进度段下标；全空且无文字则整条回收） */
  removeUploadSeg: (convId: string, clientMsgId: string, idx: number) => void;
  /** 整条回收未转正的乐观消息（独立大件失败「移除」；已 sent 不动） */
  removeLocalMessage: (convId: string, clientMsgId: string) => void;
  /** 本地恢复：outbox 行重建端内 sending 消息（hydrateLocal 用） */
  enqueueOutbox: (clientMsgId: string, convId: string, text: string) => void;
  /** 本地恢复后的重放（重连/启动 resendOutbox 用） */
  replayOutbox: (clientMsgId: string, convId: string, text: string) => Promise<void>;

  /** 纯本地消息（'local'，永不发送，2026-11-25）：IM 内嵌 Agent 提问气泡与过程卡
   *  仅本机可见——不走 outbox/本地消息表/会话摘要，对方与群友全程无感知 */
  /** 提问气泡（2026-11-26）：attachments=机器人模式附件（仅本机气泡渲染，不发送） */
  /** 返回本机提问气泡 clientMsgId（2026-12-01 修重复恢复：随回合交落卡链回写 KV
   *  轮次记录 qId，恢复重建同键幂等） */
  appendLocalQuestion: (convId: string, text: string, segs?: ContentSeg[], reply?: ReplyDigest) => string;
  /** 回收本地提问气泡（Agent 受理失败）：按文本匹配移除最近的本地 text 消息 */
  dropLocalQuestion: (convId: string, text: string) => void;
  /** 本地 Agent 卡落卡。qId=本轮提问气泡 id——卡与提问同锚成组落位（中间不被后来的
   *  消息插开），无提问气泡（纯指令轮）取流尾。返回卡的时间线锚点（随卡入 KV 轮次
   *  记录，重启恢复按原位落；旧卡无锚点返回 undefined） */
  upsertLocalAgentCard: (convId: string, clientMsgId: string, body: MessageBody, qId?: string) => number | undefined;
  patchLocalAgentCard: (convId: string, clientMsgId: string, body: MessageBody) => void;
  /** EmbeddedAgentSync 挂载恢复：KV 轮次记录重建为本地消息灌回（幂等） */
  restoreLocalMessages: (convId: string, msgs: Message[]) => void;

  /** 收藏标记（msgId → true，PIM-08）：气泡/收藏页操作即时回显；
   * 收藏列表主缓存在 Query（['im','favorites']），此处仅端内标记投影 */
  favoriteIds: Record<string, boolean>;
  applyFavorite: (msgId: string, on: boolean) => void;

  /** 跨页待定位（PIM-07/PIM-08 点击跳转）：ChatPage 消费后滚动锚点 + 闪烁 2s */
  pendingLocate: { convId: string; seq: number } | null;
  setPendingLocate: (target: { convId: string; seq: number } | null) => void;

  /** 多选模式（INT-IM-14/PIM-10）：isActive + 选中 msgId 集。
   * 选择集独立于消息流渲染窗口（滚动/上翻加载不丢选择）；切换会话由 ChatPage 主动退出 */
  multiSelect: { isActive: boolean; selectedIds: Set<string> };
  /** 进入多选（右键/悬浮菜单「多选」）；initialMsgId=触发消息直接预选（飞书同款） */
  enterMultiSelect: (initialMsgId?: string) => void;
  /** 退出多选并清空选择（Esc/点空白/取消按钮） */
  exitMultiSelect: () => void;
  /** 勾选/取消单条（幂等切换） */
  toggleMultiSelectItem: (msgId: string) => void;
}

// ---- msg.read 上报节流（1s trailing，D03 INT-IM-12）----
const READ_THROTTLE_MS = 1000;
const readLastSent = new Map<string, number>(); // convId → 上次发送时刻
const readLatestSeq = new Map<string, number>(); // convId → 待上报的最新 seq
const readTimers = new Map<string, ReturnType<typeof setTimeout>>();

// ---- 草稿同步（INT-IM-10）----
/** 各会话已推送到服务端的草稿基线（seedDraft 登记服务端值、pushDraft 成功后更新；
 *  与 convs.my.draft 解耦——不依赖 conv.updated 回声到达与否） */
const draftPushed = new Map<string, string>();

/** 会话草稿上报（PATCH state）：以端内草稿为真值覆盖服务端 */
function pushDraft(convId: string, draft: string): void {
  void apiUpdateConvState(convId, { draft })
    .then(() => draftPushed.set(convId, draft))
    .catch(() => undefined);
}

/** 停止 typing 展示的过期阈值（TTL 5s，D03 INT-IM-11） */
export const TYPING_TTL_MS = 5000;

function flushRead(convId: string): void {
  const seq = readLatestSeq.get(convId);
  if (seq === undefined) return;
  readLastSent.set(convId, Date.now());
  readLatestSeq.delete(convId);
  // fire-and-forget：服务端只进不退 + 重连补投，失败无需重试
  void wsClient.request('msg.read', { conv_id: convId, read_seq: seq }).catch(() => undefined);
}

/** sending 消息临时序：-1 起递减，不与服务端 seq 冲突（真实置底由 sortMessages 的未决规则保证） */
let localSeq = 0;
function nextLocalSeq(): number {
  localSeq -= 1;
  return localSeq;
}

/** 会话内消息排序（D03 INT-IM-01"临时负序置底"；2026-12-03 改三类键）：
 * - 已确认消息按 seq 升序（上旧下新；负临时序在纯升序下会排到最顶，须压底）
 * - 纯本地消息（localState='local'：机器人提问气泡/Agent 卡）按时间线锚点定位——落在
 *   anchorSeq 与 anchorSeq+1 之间。此前并入「未决置底」，后发的消息 seq 再大也排到它上面
 * - 本端未决（sending/failed）恒在已确认之后（置底）
 * - 同键的本地消息之间后发的更靠下（临时序越负越新） */
function sortKey(m: Message): number {
  if (m.seq > 0) return m.seq;
  if (m.localState === 'local') return m.localAnchorSeq === undefined ? Number.MAX_SAFE_INTEGER : m.localAnchorSeq + 0.5;
  return Number.POSITIVE_INFINITY;
}

function sortMessages(list: Message[]): Message[] {
  return [...list].sort((a, b) => {
    const ka = sortKey(a);
    const kb = sortKey(b);
    if (ka !== kb) return ka - kb;
    return b.seq - a.seq;
  });
}

/** 流内最大已确认 seq（无=0）：纯本地消息落下时的时间线锚点 */
function tailConfirmedSeq(list: Message[]): number {
  let mx = 0;
  for (const m of list) if (m.seq > mx) mx = m.seq;
  return mx;
}

/** 升级前落的本机消息（无时间线锚点）补锚（幂等；流内已有已确认消息才有参照）：
 *  取 ts 不晚于它的最后一条已确认消息为锚；早于全部已加载消息则挂在最早已加载消息
 *  之前（上翻加载后自然归位）。参照缺位（流尚未加载）保持置底，待首屏页到达再补 */
function anchorLegacyLocal(list: Message[]): Message[] {
  if (!list.some((m) => m.localState === 'local' && m.localAnchorSeq === undefined)) return list;
  const confirmed = list.filter((m) => m.seq > 0).sort((a, b) => a.seq - b.seq);
  if (confirmed.length === 0) return list;
  const floor = Math.max(confirmed[0].seq - 1, 0);
  return list.map((m) => {
    if (m.localState !== 'local' || m.localAnchorSeq !== undefined) return m;
    let anchor = 0;
    for (const c of confirmed) if (c.ts <= m.ts) anchor = c.seq;
    return { ...m, localAnchorSeq: Math.max(anchor, floor) };
  });
}

/** 更新会话的 lastMsg 摘要（列表即时反馈） */
function touchConv(convs: Conversation[], convId: string, digest: string, ts: number): Conversation[] {
  return convs.map((c) => (c.id === convId ? { ...c, lastMsgDigest: digest, lastMsgTs: ts } : c));
}

/* ── 混排/附件乐观发送编排（2026-12-01「先出气泡再传，进度在气泡上」）──
 * File/上传任务/闸门均为模块级状态：不进 React 状态、不落持久化（重启即弃，
 * 与旧「文件驻留输入框」同等生命周期）。预览 objectURL 所有权归 store——消息
 * 转正（ack/msg.new 回流）或整条回收时 revoke。发送按会话串行链保序：混排先、
 * 独立大件按 DOM 序（上传并发、发送串行，12-01 折中方案口径不变）。 */

interface UploadTask {
  file: File;
  convId: string;
  clientMsgId: string;
  /** 混排=segs 下标；独立大件恒 0 */
  idx: number;
  standalone: boolean;
  width?: number;
  height?: number;
  /** 来源本机路径（拖入/对话框选择才有）：上传成功即登记本机副本 */
  localPath?: string;
}
const uploadTasks = new Map<string, UploadTask>();
const taskKey = (cMid: string, idx: number) => `${cMid}:${idx}`;

/** 发送闸门：上传全部就绪才放行串行链上的实际发送（mixed=`${cMid}:mixed`、standalone=`${cMid}:0`） */
interface SendGate {
  promise: Promise<boolean>;
  resolve: (send: boolean) => void;
}
function makeGate(): SendGate {
  let resolve!: (send: boolean) => void;
  const promise = new Promise<boolean>((r) => (resolve = r));
  return { promise, resolve };
}
const sendGates = new Map<string, SendGate>();

/** 会话级发送串行链：保 seq/DOM 顺序（前序失败不阻塞后序） */
const sendChains = new Map<string, Promise<void>>();
function chainSend(convId: string, run: () => Promise<void>): void {
  const prev = sendChains.get(convId) ?? Promise.resolve();
  const next = prev.then(run, run);
  sendChains.set(convId, next.catch(() => undefined));
}

/** 释放乐观消息持有的预览 objectURL（转正/移除时恰一次） */
function revokeUploads(m: Message): void {
  for (const u of m.uploads ?? []) {
    if (u.previewUrl) URL.revokeObjectURL(u.previewUrl);
  }
}

function dropClientTasks(cMid: string): void {
  for (const [k, t] of Array.from(uploadTasks.entries())) {
    if (t.clientMsgId === cMid) uploadTasks.delete(k);
  }
  const mixed = sendGates.get(`${cMid}:mixed`);
  const standalone = sendGates.get(taskKey(cMid, 0));
  mixed?.resolve(false);
  standalone?.resolve(false);
  sendGates.delete(`${cMid}:mixed`);
  sendGates.delete(taskKey(cMid, 0));
}

/** 按未读总数广播给 app 壳（导航徽标 + 托盘角标同源，D03 §8） */
function broadcastUnread(convs: Conversation[]): void {
  const total = convs.reduce((sum, c) => sum + (c.my?.unreadBadge ?? 0), 0);
  const mention = convs.reduce((sum, c) => sum + (c.my?.mentionUnread ? 1 : 0), 0);
  emit('im:unread-changed', { total, mention });
}

export const useImStore = create<ImState>((set, get) => ({
  myUid: '',
  setMyUid: (uid) => set({ myUid: uid }),

  convs: [],
  setConvs: (convs) => {
    const s = get();
    // 列表接口不含群设置（API-IM-02 无该字段）——保留端内已合并的
    // groupSetting/myRole/myMuteUntil（详情/conv.updated 推送写入），防刷新丢失
    const merged = convs.map((c) => {
      const prev = s.convs.find((p) => p.id === c.id);
      if (!prev) return c;
      return {
        ...c,
        groupSetting: c.groupSetting ?? prev.groupSetting,
        myRole: c.myRole ?? prev.myRole,
        myMuteUntil: c.myMuteUntil ?? prev.myMuteUntil,
      };
    });
    set({ convs: merged });
    broadcastUnread(merged);
  },

  activeConvId: null,
  setActiveConv: (convId) => set({ activeConvId: convId }),

  messagesByConv: {},
  olderFloor: {},
  replaceMessages: (convId, items, opts) =>
    set((s) => {
      const page = items.filter((m) => m.seq > 0);
      // 首屏页下界；页外更早的消息只留「服务端分页确认过的区间」[olderFloor, 下界)——
      // 本地缓存灌入的占位（未经过上翻加载）一律让位，防过期快照（离线期间的撤回态）残留
      const floor = page.length > 0 ? Math.min(...page.map((m) => m.seq)) : Number.MAX_SAFE_INTEGER;
      const olderFrom = opts?.resetWindow ? undefined : s.olderFloor[convId];
      const cur = s.messagesByConv[convId] ?? [];
      const keep = cur.filter(
        (m) =>
          (m.seq > 0 && m.seq < floor && olderFrom !== undefined && m.seq >= olderFrom) ||
          (!!m.localState && m.localState !== 'sent'),
      );
      return {
        // 先补锚再排序：旧记录补上锚点前被视作置底，排完再补会留在底部直到下次重排
        messagesByConv: { ...s.messagesByConv, [convId]: sortMessages(anchorLegacyLocal([...page, ...keep])) },
        ...(opts?.resetWindow ? { olderFloor: { ...s.olderFloor, [convId]: undefined } } : null),
      };
    }),

  prependMessages: (convId, items) =>
    set((s) => {
      const cur = s.messagesByConv[convId] ?? [];
      const known = new Set(cur.map((m) => m.seq));
      const fresh = items.filter((m) => m.seq > 0 && !known.has(m.seq));
      if (fresh.length === 0) return s;
      return {
        messagesByConv: { ...s.messagesByConv, [convId]: sortMessages([...cur, ...fresh]) },
        olderFloor: {
          ...s.olderFloor,
          [convId]: Math.min(s.olderFloor[convId] ?? Infinity, ...fresh.map((m) => m.seq)),
        },
      };
    }),

  drafts: {},
  recallReedit: {},
  setDraft: (convId, text) => {
    set((s) => ({ drafts: { ...s.drafts, [convId]: text } }));
    // 清空=终态动作（发送成功/手动删空/斜杠清屏共用），立即同步服务端防「死草稿」——
    // 打字路径（非空）只写端内，零 PATCH（2026-12-18 口径）
    if (text === '') {
      const baseline = draftPushed.get(convId) ?? '';
      if (baseline !== '') pushDraft(convId, '');
    }
  },
  flushDraft: (convId) => {
    // 只在端内草稿与已推基线不同才上报（改了才有 delta；未改动/已清空不发）
    const local = get().drafts[convId];
    if (local === undefined) return;
    const baseline = draftPushed.get(convId) ?? '';
    if (local === baseline) return;
    pushDraft(convId, local);
  },
  seedDraft: (convId, serverDraft) =>
    set((s) => {
      // 端内已有草稿（本端切走再回来）→ 保持不动，基线也不动——本端 flush 的 pushDraft
      // 才是服务端真值，列表 my.draft 可能还没跟上（回声未到/无回声），拿它回刷基线
      // 会把「已推送」抹成旧值，后续清空误判无 delta。端内没有才回填+登记基线（换端/清缓存）
      if (s.drafts[convId] !== undefined) return s;
      draftPushed.set(convId, serverDraft);
      return { drafts: { ...s.drafts, [convId]: serverDraft } };
    }),

  peerReadSeq: {},
  applyReceipt: (convId, _userId, readSeq) =>
    set((s) => {
      const cur = s.peerReadSeq[convId] ?? 0;
      // 只进不退：回执游标与已读上报同一不变量（04 篇 §4.2）
      if (readSeq <= cur) return s;
      return { peerReadSeq: { ...s.peerReadSeq, [convId]: readSeq } };
    }),

  markRead: (convId, upToSeq) => {
    // 仅激活会话上报（可见性判定；窗口聚焦时机由 app 层后续接入）
    if (get().activeConvId !== convId) return;
    readLatestSeq.set(convId, Math.max(readLatestSeq.get(convId) ?? 0, upToSeq));
    const last = readLastSent.get(convId) ?? 0;
    const since = Date.now() - last;
    if (since >= READ_THROTTLE_MS) {
      flushRead(convId);
      void persistReadSeq(convId, readLatestSeq.get(convId) ?? upToSeq);
      get().clearUnread(convId);
      return;
    }
    // trailing：窗口末补发窗口内最新游标
    if (!readTimers.has(convId)) {
      readTimers.set(
        convId,
        setTimeout(() => {
          readTimers.delete(convId);
          flushRead(convId);
          void persistReadSeq(convId, readLatestSeq.get(convId) ?? 0);
          useImStore.getState().clearUnread(convId);
        }, READ_THROTTLE_MS - since),
      );
    }
  },

  clearUnread: (convId) =>
    set((s) => {
      const conv = s.convs.find((c) => c.id === convId);
      if (!conv?.my || (conv.my.unreadBadge === 0 && !conv.my.mentionUnread)) return s;
      const convs = s.convs.map((c) =>
        c.id === convId && c.my ? { ...c, my: { ...c.my, unreadBadge: 0, mentionUnread: false, readSeq: c.latestSeq } } : c,
      );
      broadcastUnread(convs);
      return { convs };
    }),

  appendIncoming: (msg) => {
    // 写穿本地库（服务端态消息；幂等 put）
    void persistMessage(msg);
    set((s) => {
      const list = s.messagesByConv[msg.convId] ?? [];
      // 幂等：重连补投与实时推送可能重复（client_msg_id 去重）。
      // 注意竞态：msg.new 可能先于 ack 到达（同毫秒推送），本地副本仍 sending——
      // 仍须去重，且用推送的真值就地"提前 ack"（回填 seq/msgId/ts），settle 的 ack 再写一次幂等。
      const hitIdx = list.findIndex((m) => m.clientMsgId === msg.clientMsgId);
      if (hitIdx >= 0) {
        const next = [...list];
        // 本端发送副本命中推送：ext 以服务端真值覆盖（引用快照/回应权威源；本地预填兜底）；
        // 上传进度段转正剥离（预览 objectURL 一并释放——气泡切换票据渲染）
        revokeUploads(next[hitIdx]);
        next[hitIdx] = {
          ...next[hitIdx],
          localState: 'sent',
          seq: msg.seq,
          msgId: msg.msgId,
          ts: msg.ts,
          ext: msg.ext ?? next[hitIdx].ext,
          uploads: undefined,
        };
        // 服务端真值到达即自愈：清 outbox 行 + 落本地库（settle 的 ack 写幂等兜底）；
        // 回填真 seq 后重排归位（乐观副本可能仍在顶部/中部，负序占位槽位可能偏移）
        void outboxSettle(msg.clientMsgId, true, next[hitIdx]);
        return { messagesByConv: { ...s.messagesByConv, [msg.convId]: sortMessages(next) } };
      }
      const convs = s.convs.map((c) => {
        if (c.id !== msg.convId) return c;
        // 非当前会话新消息 → 未读 +1（当前会话应触发 msg.read 上报，TODO INT-IM-12）
        const inActive = c.id === s.activeConvId;
        // 语音提醒：别人发的消息进非当前会话才响（自己的消息/当前会话静默）
        if (!inActive && msg.senderId !== s.myUid) playVoice('message');
        return {
          ...c,
          latestSeq: Math.max(c.latestSeq, msg.seq),
          lastMsgDigest: msg.senderId === s.myUid ? `我: ${digestOf(msg)}` : digestOf(msg),
          lastMsgTs: msg.ts,
          my: c.my ? { ...c.my, unreadBadge: inActive ? c.my.unreadBadge : c.my.unreadBadge + 1 } : c.my,
        };
      });
      broadcastUnread(convs);
      return { convs, messagesByConv: { ...s.messagesByConv, [msg.convId]: sortMessages([...list, msg]) } };
    });
  },

  applyRecall: (convId, msgId, operatorId) => {
    set((s) => {
      const list = s.messagesByConv[convId];
      if (!list) return s;
      let hit = false;
      let reeditText: string | undefined;
      const next = list.map((m) => {
        if (m.msgId !== msgId || m.status === 2) return m;
        hit = true;
        // 撤回重编（2026-12-02 用户拍板）：本人撤回纯文本 → 捕获原文供「重新编辑」
        // （混排/文件/图片不支持——重编仅回填草稿文本）
        if (
          operatorId === s.myUid &&
          m.type === 'text' &&
          !('segs' in m.body) &&
          'text' in m.body
        ) {
          reeditText = m.body.text;
        }
        // 占位转 system 形态渲染（seq 保留不断裂）；文案区分本人/他人（INT-IM-03）
        return {
          ...m,
          status: 2 as const,
          type: 'system' as const,
          body: { text: operatorId === s.myUid ? '你撤回了一条消息' : '对方撤回了一条消息' },
          ext: undefined,
        };
      });
      if (!hit) return s;
      return {
        messagesByConv: { ...s.messagesByConv, [convId]: next },
        ...(reeditText !== undefined ? { recallReedit: { ...s.recallReedit, [msgId]: reeditText } } : null),
      };
    });
    void persistUpdatedLocal(convId, msgId);
  },


  applyUpdated: (convId, msgId, body, editedAt, editVersion) => {

    set((s) => {
      const list = s.messagesByConv[convId];
      if (!list) return s;
      const next = list.map((m) =>
        m.msgId === msgId ? { ...m, body, status: 3 as const, editedAt, editVersion } : m,
      );
      return { messagesByConv: { ...s.messagesByConv, [convId]: next } };
    });
      void persistUpdatedLocal(convId, msgId);
    },


  applyReactions: (convId, msgId, reactions) => {

    set((s) => {
      const list = s.messagesByConv[convId];
      if (!list) return s;
      const next = list.map((m) => {
        if (m.msgId !== msgId) return m;
        const ext: MsgExt = { ...m.ext, reactions };
        return { ...m, ext };
      });
      return { messagesByConv: { ...s.messagesByConv, [convId]: next } };
    });
      void persistUpdatedLocal(convId, msgId);
    },


  typing: {},
  applyTyping: (convId, uid) => set((s) => ({ typing: { ...s.typing, [convId]: { uid, at: Date.now() } } })),

  presence: {},
  applyPresence: (uid, status) =>
    set((s) => {
      // 离线清理 typing 态（对方断线即失效，防悬挂动画）
      const typing = Object.fromEntries(
        Object.entries(s.typing).filter(([, v]) => v?.uid !== uid),
      );
      return { presence: { ...s.presence, [uid]: status }, typing };
    }),
  applyPresences: (map) => set({ presence: map }),

  applyConvUpdated: (payload) =>
    set((s) => {
      const snap = payload.conv;
      let touched = false;
      const convs = s.convs.map((c) => {
        if (c.id !== payload.conv_id) return c;
        touched = true;
        let next: Conversation = { ...c };
        // 快照字段合并（各 kind 均携带变更后 conv 快照）
        if (snap) {
          next = {
            ...next,
            name: snap.name,
            type: snap.type,
            ownerId: snap.ownerId,
            memberCount: snap.memberCount,
            status: snap.status,
            latestSeq: Math.max(next.latestSeq, snap.latestSeq),
            groupSetting: snap.groupSetting ?? next.groupSetting,
          };
        }
        // kind=member：members_delta 合并——我的角色/禁言随 delta 更新；离群成员数已由快照纠正
        if (payload.members_delta && s.myUid) {
          for (const d of payload.members_delta) {
            if (d.uid === s.myUid) {
              next = { ...next, myRole: d.role, myMuteUntil: d.mute_until > 0 ? d.mute_until : undefined };
            }
          }
        }
        // kind=setting：全员禁言即时反馈（输入框禁用条依据）
        if (payload.kind === 'setting' && snap?.groupSetting) {
          next = { ...next, groupSetting: snap.groupSetting };
        }
        // kind=status：解散置灰只读（D03 INT-IM-19）
        if (payload.kind === 'status' && snap) {
          next = { ...next, status: snap.status };
        }
        return next;
      });
      if (!touched) return s;
      return { convs };
    }),

  handledApplies: {},
  markApplyHandled: (applyId, result) =>
    set((s) => ({ handledApplies: { ...s.handledApplies, [applyId]: result } })),

  mergeConvDetail: (convId, patch) =>
    set((s) => ({
      convs: s.convs.map((c) => (c.id === convId ? { ...c, ...patch } : c)),
    })),

  togglePin: async (convId) => {
    const cur = get().convs.find((c) => c.id === convId);
    const prev = !!cur?.my?.pinned;
    const next = !prev;
    set((s) => ({
      convs: s.convs.map((c) => (c.id === convId ? { ...c, my: { ...c.my!, pinned: next } } : c)),
    }));
    try {
      await apiUpdateConvState(convId, { pinned: next });
      return true;
    } catch (err) {
      // 3023 置顶上限（OQ-B06）：服务端明确拒绝——回滚乐观翻转并提示；
      // 其他错误（网络/离线）保持本地态，下次列表拉取自然对齐
      if (err instanceof ApiError && err.code === 3023) {
        set((s) => ({
          convs: s.convs.map((c) => (c.id === convId ? { ...c, my: { ...c.my!, pinned: prev } } : c)),
        }));
        return false;
      }
      return true;
    }
  },

  toggleMute: (convId) => {
    const cur = get().convs.find((c) => c.id === convId);
    const next = !cur?.my?.mute;
    set((s) => ({
      convs: s.convs.map((c) => (c.id === convId ? { ...c, my: { ...c.my!, mute: next } } : c)),
    }));
    void apiUpdateConvState(convId, { mute: next }).catch(() => undefined);
  },

  sendText: async (convId, text, replyToSeq, mentions, bodyExtra) => {
    const { myUid } = get();
    const clientMsgId = crypto.randomUUID(); // 发送幂等键（14 篇 §4.1）
    // 引用快照预填（INT-IM-04）：本端乐观消息即带 reply_digest，引用条即时渲染；
    // 服务端 msg.new/历史真值随后覆盖（appendIncoming 去重分支合并 ext）
    const replyTarget = replyToSeq
      ? (get().messagesByConv[convId] ?? []).find((m) => m.seq === replyToSeq)
      : undefined;
    const ext = replyTarget
      ? {
          reply_digest: {
            sender_id: replyTarget.senderId,
            sender_name: replyTarget.senderName,
            type: replyTarget.type,
            digest: digestOf(replyTarget).slice(0, 60), // 摘要 60 字截断（D03 §3.2）
            seq: replyTarget.seq,
          },
        }
      : undefined;
    // 乐观更新：先上屏 sending（灰钟），临时负序置底；bodyExtra（segs 混排内容段）
    // 进乐观 body——settle 从 body 提取透传，重试路径天然保留
    const optimistic: Message = {
      msgId: '',
      convId,
      seq: nextLocalSeq(),
      clientMsgId,
      senderId: myUid,
      senderName: '我',
      type: 'text',
      body: { text, ...bodyExtra },
      replyToSeq,
      mentions,
      ext,
      status: 1,
      ts: Date.now(),
      localState: 'sending',
    };
    set((s) => ({
      messagesByConv: { ...s.messagesByConv, [convId]: sortMessages([...(s.messagesByConv[convId] ?? []), optimistic]) },
      convs: touchConv(s.convs, convId, `我: ${text}`, optimistic.ts),
    }));
    // outbox 入队（弱网重发源，跨刷新存活，D03 §1.2）
    void outboxEnqueue(clientMsgId, convId, text);
    await settle(set, get, convId, clientMsgId, replyToSeq, mentions);
  },

  retrySend: async (convId, clientMsgId) => {
    // failed → sending，复用原 client_msg_id 重发（服务端幂等返回原 seq）
    set((s) => ({
      messagesByConv: {
        ...s.messagesByConv,
        [convId]: (s.messagesByConv[convId] ?? []).map((m) =>
          m.clientMsgId === clientMsgId && m.localState === 'failed' ? { ...m, localState: 'sending' as const } : m,
        ),
      },
    }));
    await settle(set, get, convId, clientMsgId);
  },

  /** ── 混排/附件乐观发送（2026-12-01「先出气泡再传」拍板）──
   * 点击发送即时上屏：文字+内联小件=一条混排气泡（占位 segs），独立大件=各一条
   * 附件气泡；上传并发跑、进度直接 patch 到气泡，上传编排见模块级 runUpload。
   * 发送经会话串行链保序（混排先、大件按 DOM 序），就绪闸门控制实际发送时机 */
  sendRich: (convId, plan) => {
    const { myUid } = get();
    const ts = Date.now();
    const replyTarget = plan.replyToSeq
      ? (get().messagesByConv[convId] ?? []).find((m) => m.seq === plan.replyToSeq)
      : undefined;
    const replyExt = replyTarget
      ? {
          reply_digest: {
            sender_id: replyTarget.senderId,
            sender_name: replyTarget.senderName,
            type: replyTarget.type,
            digest: digestOf(replyTarget).slice(0, 60),
            seq: replyTarget.seq,
          },
        }
      : undefined;
    const append = (optimistic: Message, digest: string) =>
      set((s) => ({
        messagesByConv: { ...s.messagesByConv, [convId]: sortMessages([...(s.messagesByConv[convId] ?? []), optimistic]) },
        convs: touchConv(s.convs, convId, digest, optimistic.ts),
      }));

    // ① 混排气泡（文字+内联小件占位段；引用条乐观预填同 sendText 口径）
    if (plan.text.trim() || plan.smalls.length > 0) {
      const cMid = crypto.randomUUID();
      const uploads: UploadSeg[] = plan.smalls.map((s) => ({
        idx: s.segIdx,
        progress: 0,
        ...(s.kind === 'img' ? { previewUrl: URL.createObjectURL(s.file) } : {}),
        ...(s.width ? { width: s.width } : {}),
        ...(s.height ? { height: s.height } : {}),
        name: s.file.name,
        size: s.file.size,
        ext: s.ext,
        contentType: s.file.type || undefined,
      }));
      const optimistic: Message = {
        msgId: '',
        convId,
        seq: nextLocalSeq(),
        clientMsgId: cMid,
        senderId: myUid,
        senderName: '我',
        type: 'text',
        body: { text: plan.text, segs: plan.segs },
        ...(replyExt ? { ext: replyExt } : {}),
        uploads,
        status: 1,
        ts,
        localState: 'sending',
      };
      append(optimistic, `我: ${digestOf(optimistic)}`);
      const gate = makeGate();
      sendGates.set(`${cMid}:mixed`, gate);
      // 纯文本无上传方：闸门只由 runUpload 完成时开启（runUpload 失败则滞留等重试/移除），
      // smalls 为空时无人开闸 → settle 永不执行，气泡恒「发送中」且不进 outbox
      // （2026-12-01 交付站真机事故：所有纯文本消息都不发出），立即放行
      if (plan.smalls.length === 0) gate.resolve(true);
      for (const s of plan.smalls) {
        uploadTasks.set(taskKey(cMid, s.segIdx), {
          file: s.file,
          convId,
          clientMsgId: cMid,
          idx: s.segIdx,
          standalone: false,
          width: s.width,
          height: s.height,
          ...(s.localPath ? { localPath: s.localPath } : {}),
        });
      }
      // 串行链先占位（混排先于大件发送），闸门就绪才真正发送；outbox 在发送时刻入队
      // （上传中重启即弃——文件本就只在内存，旧「驻留输入框」同等生命周期）
      chainSend(convId, async () => {
        if (!(await gate.promise)) return;
        const still = (get().messagesByConv[convId] ?? []).find((m) => m.clientMsgId === cMid && m.localState === 'sending');
        if (!still) return; // 已被整条回收
        void outboxEnqueue(cMid, convId, plan.text);
        await settle(set, get, convId, cMid, plan.replyToSeq, plan.mentions);
      });
      for (const s of plan.smalls) void runUpload(set, get, uploadTasks.get(taskKey(cMid, s.segIdx))!);
    }

    // ② 独立大件：每件一条乐观附件气泡（type 按 sendKindOf；上传完经串行链发送）
    for (const b of plan.bigs) {
      const cMid = crypto.randomUUID();
      const kind = sendKindOf(b.file);
      const isImg = kind === 'image';
      const optimistic: Message = {
        msgId: '',
        convId,
        seq: nextLocalSeq(),
        clientMsgId: cMid,
        senderId: myUid,
        senderName: '我',
        type: kind,
        body: {
          file_id: '',
          name: b.file.name,
          size: b.file.size,
          ext: b.ext,
          contentType: b.file.type || undefined,
          ...(isImg && b.width ? { width: b.width } : {}),
          ...(isImg && b.height ? { height: b.height } : {}),
        },
        uploads: [
          {
            idx: 0,
            progress: 0,
            ...(isImg ? { previewUrl: URL.createObjectURL(b.file) } : {}),
            ...(b.width ? { width: b.width } : {}),
            ...(b.height ? { height: b.height } : {}),
            name: b.file.name,
            size: b.file.size,
            ext: b.ext,
            contentType: b.file.type || undefined,
          },
        ],
        status: 1,
        ts,
        localState: 'sending',
      };
      append(optimistic, `我: ${digestOf(optimistic)}`);
      const task: UploadTask = {
        file: b.file,
        convId,
        clientMsgId: cMid,
        idx: 0,
        standalone: true,
        width: b.width,
        height: b.height,
        ...(b.localPath ? { localPath: b.localPath } : {}),
      };
      uploadTasks.set(taskKey(cMid, 0), task);
      const gate = makeGate();
      sendGates.set(taskKey(cMid, 0), gate);
      chainSend(convId, async () => {
        if (!(await gate.promise)) return;
        const m = (get().messagesByConv[convId] ?? []).find((x) => x.clientMsgId === cMid);
        if (!m || m.localState !== 'sending' || !('file_id' in m.body) || !m.body.file_id) return;
        const uploaded: UploadResult = {
          id: m.body.file_id,
          name: m.body.name ?? b.file.name,
          size: m.body.size ?? b.file.size,
          contentType: m.body.contentType ?? '',
        };
        try {
          const ack = await sendStandaloneMessage(convId, b.file, uploaded, cMid);
          // ack 即转正（不依赖 msg.new 回流——回流丢失也能落定）；persist 随 ack 写穿
          flipStandaloneSent(set, get, convId, cMid, ack);
        } catch {
          // 发送失败（上传已成功）：段标红走重试（重传命中秒传，代价低）
          patchUploadSeg(set, get, convId, cMid, 0, { failed: true });
        }
      });
      void runUpload(set, get, task);
    }
  },

  /** 气泡失败段重传：独立件重传后走新串行链项发送（原链项的闸门已消费） */
  retryUploadSeg: (convId, clientMsgId, idx) => {
    const task = uploadTasks.get(taskKey(clientMsgId, idx));
    if (!task) return;
    patchUploadSeg(set, get, convId, clientMsgId, idx, { failed: false, progress: 0 });
    if (task.standalone) {
      void runUpload(set, get, task).then(() => {
        const m = (get().messagesByConv[convId] ?? []).find((x) => x.clientMsgId === clientMsgId);
        if (!m || m.localState !== 'sending' || !('file_id' in m.body) || !m.body.file_id) return; // 上传仍失败
        chainSend(convId, async () => {
          const m2 = (get().messagesByConv[convId] ?? []).find((x) => x.clientMsgId === clientMsgId);
          if (!m2 || m2.localState !== 'sending' || !('file_id' in m2.body) || !m2.body.file_id) return;
          const uploaded: UploadResult = {
            id: m2.body.file_id,
            name: m2.body.name ?? task.file.name,
            size: m2.body.size ?? task.file.size,
            contentType: m2.body.contentType ?? '',
          };
          try {
            const ack = await sendStandaloneMessage(convId, task.file, uploaded, clientMsgId);
            flipStandaloneSent(set, get, convId, clientMsgId, ack);
          } catch {
            patchUploadSeg(set, get, convId, clientMsgId, idx, { failed: true });
          }
        });
      });
      return;
    }
    void runUpload(set, get, task); // 混排段：闸门仍待就绪，回填后由 runUpload 检查放行
  },

  /** 移除混排气泡中的失败段：segs/进度段同步重排下标（uploadTasks 键随迁）；
   *  剩余段全部就绪则放行发送，全空且无文字则整条回收 */
  removeUploadSeg: (convId, clientMsgId, idx) => {
    uploadTasks.delete(taskKey(clientMsgId, idx));
    for (const [k, t] of Array.from(uploadTasks.entries())) {
      if (t.clientMsgId === clientMsgId && !t.standalone && t.idx > idx) {
        uploadTasks.delete(k);
        uploadTasks.set(taskKey(clientMsgId, t.idx - 1), { ...t, idx: t.idx - 1 });
      }
    }
    let remainingText = '';
    let unfinished = 0;
    let empty = false;
    set((s) => {
      const list = s.messagesByConv[convId] ?? [];
      return {
        messagesByConv: {
          ...s.messagesByConv,
          [convId]: list.map((m) => {
            if (m.clientMsgId !== clientMsgId || m.localState !== 'sending') return m;
            // 混排仅 text 消息承载 segs（独立附件消息不走本动作）
            if (!('text' in m.body) || !m.body.segs) return m;
            const segs = m.body.segs.filter((_, i) => i !== idx);
            revokeUploads(m); // 被移除段的本地预览不再被引用
            const ups = (m.uploads ?? []).filter((u) => u.idx !== idx).map((u) => (u.idx > idx ? { ...u, idx: u.idx - 1 } : u));
            const body: MessageBody = { text: m.body.text, segs };
            remainingText = m.body.text;
            unfinished = ups.filter((u) => !u.failed && u.progress < 100).length;
            empty = !remainingText.trim() && segs.length === 0;
            return { ...m, body, uploads: ups };
          }),
        },
      };
    });
    if (empty) {
      removeLocalMessage(set, get, convId, clientMsgId); // 内部会 resolve(false) 防链卡死
      return;
    }
    if (unfinished === 0) sendGates.get(`${clientMsgId}:mixed`)?.resolve(true);
  },

  /** 整条回收未转正的乐观消息（独立大件失败「移除」；已 sent 不动防误删真消息） */
  removeLocalMessage: (convId, clientMsgId) => {
    removeLocalMessage(set, get, convId, clientMsgId);
  },

  /** 本地恢复：把 outbox 行重建为端内 sending 消息（hydrateLocal 用；已存在则跳过） */
  enqueueOutbox: (clientMsgId, convId, text) => {
    const { myUid, messagesByConv } = get();
    if ((messagesByConv[convId] ?? []).some((m) => m.clientMsgId === clientMsgId)) return;
    const optimistic: Message = {
      msgId: '',
      convId,
      seq: nextLocalSeq(),
      clientMsgId,
      senderId: myUid,
      senderName: '我',
      type: 'text',
      body: { text },
      status: 1,
      ts: Date.now(),
      localState: 'sending',
    };
    set((s) => ({
      messagesByConv: { ...s.messagesByConv, [convId]: sortMessages([...(s.messagesByConv[convId] ?? []), optimistic]) },
    }));
  },

  /** 本地恢复后的重放（重连/启动 resendOutbox 用）：复用幂等键走 settle */
  replayOutbox: async (clientMsgId, convId, text) => {
    const { myUid, messagesByConv } = get();
    if (!(messagesByConv[convId] ?? []).some((m) => m.clientMsgId === clientMsgId)) {
      get().enqueueOutbox(clientMsgId, convId, text);
    }
    void myUid;
    await settle(set, get, convId, clientMsgId);
  },

  /** ── 纯本地消息（localState='local'，2026-11-25）：IM 内嵌 Agent 提问气泡与
   *  过程卡仅本机可见，永不发送——不走 outbox/本地消息表/会话摘要（对方/群友
   *  无感知），复用负序临时键与 replaceMessages 保留分支两份现有保护 ── */

  /** 提问气泡：普通本人消息样式上屏（不落服务端）。segs=携带 path 的混排段
   *  （2026-12-01 机器人模式与普通对话同款图文混排渲染；纯文字不带 segs 走旧形态）；
   *  reply=引用来源（2026-12-01：机器人模式引用提问保持引用条，点击定位原消息——
   *  ext.reply_digest 复用服务端回复快照渲染链路） */
  appendLocalQuestion: (convId, text, segs, reply) => {
    const { myUid, messagesByConv } = get();
    const optimistic: Message = {
      msgId: '',
      convId,
      seq: nextLocalSeq(),
      clientMsgId: `local-q-${crypto.randomUUID()}`,
      senderId: myUid,
      senderName: '我',
      type: 'text',
      body: segs && segs.length > 0 ? { text, segs } : { text },
      ...(reply ? { ext: { reply_digest: reply } } : {}),
      status: 1,
      ts: Date.now(),
      localState: 'local',
      // 锚在提问时刻的流尾（之后到达的消息排在它下面，不再恒置底）
      localAnchorSeq: tailConfirmedSeq(messagesByConv[convId] ?? []),
    };
    set((s) => ({
      // 不 touchConv：会话列表摘要不出现 agent 交互内容（列表预览只反映双方共同可见的消息）
      messagesByConv: { ...s.messagesByConv, [convId]: sortMessages([...(s.messagesByConv[convId] ?? []), optimistic]) },
    }));
    return optimistic.clientMsgId;
  },

  dropLocalQuestion: (convId, text) => {
    set((s) => {
      const list = s.messagesByConv[convId] ?? [];
      // 从尾向找最近一条匹配文本的本地提问气泡移除（幂等：不存在即无操作）
      const idx = [...list].reverse().findIndex((m) => m.localState === 'local' && m.type === 'text' && (m.body as { text?: string }).text === text);
      if (idx < 0) return {};
      const real = list.length - 1 - idx;
      return {
        messagesByConv: { ...s.messagesByConv, [convId]: [...list.slice(0, real), ...list.slice(real + 1)] },
      };
    });
  },

  /** 本地 agent 卡落卡：按 clientMsgId 幂等（轮内重落回原卡，跨轮唯一） */
  upsertLocalAgentCard: (convId, clientMsgId, body, qId) => {
    const seq = nextLocalSeq();
    const ts = Date.now();
    let anchor: number | undefined;
    set((s) => {
      const list = s.messagesByConv[convId] ?? [];
      const hit = list.find((m) => m.clientMsgId === clientMsgId);
      if (hit) {
        anchor = hit.localAnchorSeq;
        return s;
      }
      const q = qId ? list.find((m) => m.clientMsgId === qId) : undefined;
      anchor = q?.localAnchorSeq ?? tailConfirmedSeq(list);
      const card: Message = {
        msgId: '',
        convId,
        seq,
        clientMsgId,
        senderId: s.myUid,
        senderName: '我',
        type: 'agent_card',
        body,
        status: 1,
        ts,
        localState: 'local',
        localAnchorSeq: anchor,
      };
      return { messagesByConv: { ...s.messagesByConv, [convId]: sortMessages([...list, card]) } };
    });
    return anchor;
  },

  /** 本地 agent 卡就地更新 body（不重排——body 变化不影响排序不变量） */
  patchLocalAgentCard: (convId, clientMsgId, body) => {
    set((s) => {
      const list = s.messagesByConv[convId];
      if (!list) return s;
      let hit = false;
      const next = list.map((m) => {
        if (m.clientMsgId !== clientMsgId || m.localState !== 'local') return m;
        hit = true;
        return { ...m, body };
      });
      if (!hit) return s;
      return { messagesByConv: { ...s.messagesByConv, [convId]: next } };
    });
  },

  /** 恢复本地 agent 轮次（EmbeddedAgentSync 挂载时灌回）：已存在的 clientMsgId
   *  跳过（幂等）；其余按传入顺序重新分配负序——越后越负=越靠下，保证恢复段
   *  内部时序正确。时间线锚点随记录透传（记录带锚=按原位落；升级前的旧记录无锚
   *  → 流内已有已确认消息则按 ts 补锚，否则暂置底待首屏页到达再补） */
  restoreLocalMessages: (convId, msgs) => {
    const list = get().messagesByConv[convId] ?? [];
    const known = new Set(list.map((m) => m.clientMsgId));
    const fresh = msgs.filter((m) => !known.has(m.clientMsgId)).map((m) => ({ ...m, seq: nextLocalSeq() }));
    if (fresh.length === 0) return;
    set((s) => ({
      messagesByConv: {
        ...s.messagesByConv,
        [convId]: sortMessages(anchorLegacyLocal([...(s.messagesByConv[convId] ?? []), ...fresh])),
      },
    }));
  },

  favoriteIds: {},
  applyFavorite: (msgId, on) =>
    set((s) => ({ favoriteIds: { ...s.favoriteIds, [msgId]: on } })),

  pendingLocate: null,
  setPendingLocate: (target) => set({ pendingLocate: target }),

  multiSelect: { isActive: false, selectedIds: new Set<string>() },
  enterMultiSelect: (initialMsgId) =>
    set({
      multiSelect: {
        isActive: true,
        selectedIds: initialMsgId ? new Set([initialMsgId]) : new Set<string>(),
      },
    }),
  exitMultiSelect: () => set({ multiSelect: { isActive: false, selectedIds: new Set<string>() } }),
  toggleMultiSelectItem: (msgId) =>
    set((s) => {
      if (!s.multiSelect.isActive) return s;
      const next = new Set(s.multiSelect.selectedIds);
      if (next.has(msgId)) next.delete(msgId);
      else next.add(msgId);
      return { multiSelect: { isActive: true, selectedIds: next } };
    }),
}));

/** 统一收尾：ack → sent（回填 seq/msgId/ts）；异常 → 自动重试≤3 后 failed（红叹号+重试入口） */
async function settle(
  set: (partial: Partial<ImState> | ((s: ImState) => Partial<ImState>)) => void,
  get: () => ImState,
  convId: string,
  clientMsgId: string,
  replyToSeq?: number,
  mentions?: Mention[],
  attempt = 0,
): Promise<void> {
  const pending = (get().messagesByConv[convId] ?? []).find((m) => m.clientMsgId === clientMsgId);
  const text = pending && 'text' in pending.body ? pending.body.text : '';
  // body 附加字段（segs 混排内容段等）随重发保留：从乐观 body 提取透传
  let bodyExtra: Record<string, unknown> | undefined;
  if (pending && 'text' in pending.body) {
    const { text: _t, ...rest } = pending.body;
    if (Object.keys(rest).length > 0) bodyExtra = rest;
  }
  try {
    const ack = await sendTextMessage(convId, clientMsgId, text, replyToSeq, mentions, bodyExtra);
    set((s) => ({
      messagesByConv: {
        ...s.messagesByConv,
        // 回填真 seq 后重排归位（乐观期按未决置底，此处转入 seq 序；D03 INT-IM-01 置底不变量）；
        // 上传进度段转正剥离（预览 objectURL 释放，气泡切换票据渲染）
        [convId]: sortMessages(
          (s.messagesByConv[convId] ?? []).map((m) => {
            if (m.clientMsgId !== clientMsgId) return m;
            revokeUploads(m);
            return { ...m, localState: 'sent' as const, seq: ack.seq, msgId: ack.msgId, ts: ack.ts, uploads: undefined };
          }),
        ),
      },
    }));
    // outbox 出队 + 服务端态消息落库（pending 必在：乐观上屏先行）
    if (pending) {
      const sent: Message = { ...pending, localState: 'sent', seq: ack.seq, msgId: ack.msgId, ts: ack.ts, uploads: undefined };
      void outboxSettle(clientMsgId, true, sent);
    } else {
      void outboxSettle(clientMsgId, true);
    }
  } catch {
    // 自动重试 3 次指数退避（14 §2.2）；重试期间保持 sending 灰钟
    const retries = await outboxBumpRetry(clientMsgId).catch(() => attempt + 1);
    if (retries <= 3) {
      const backoff = Math.min(1000 * 2 ** (retries - 1), 8000);
      setTimeout(() => void settle(set, get, convId, clientMsgId, replyToSeq, mentions, retries), backoff);
      return;
    }
    set((s) => ({
      messagesByConv: {
        ...s.messagesByConv,
        [convId]: sortMessages(
          (s.messagesByConv[convId] ?? []).map((m) =>
            m.clientMsgId === clientMsgId ? { ...m, localState: 'failed' as const } : m,
          ),
        ),
      },
    }));
    void outboxSettle(clientMsgId, false);
  }
}

/* ── 乐观发送编排的模块级实现（sendRich/retryUploadSeg/removeUploadSeg 共用；
 *  与 settle 同款签名风格：显式接收 set/get，规避 create 闭包外泄）── */

type SetFn = (partial: Partial<ImState> | ((s: ImState) => Partial<ImState>)) => void;
type GetFn = () => ImState;

/** 就地 patch 一条乐观消息的上传进度段（进度/失败态；气泡渲染直接消费） */
function patchUploadSeg(set: SetFn, _get: GetFn, convId: string, clientMsgId: string, idx: number, patch: Partial<UploadSeg>): void {
  set((s) => ({
    messagesByConv: {
      ...s.messagesByConv,
      [convId]: (s.messagesByConv[convId] ?? []).map((m) =>
        m.clientMsgId !== clientMsgId || !m.uploads
          ? m
          : { ...m, uploads: m.uploads.map((u) => (u.idx === idx ? { ...u, ...patch } : u)) },
      ),
    },
  }));
}

/** 混排占位段回填真 file_id（上传完成；图片段顺带以服务端宽高纠正探测值） */
function fillSegFileId(set: SetFn, get: GetFn, convId: string, clientMsgId: string, idx: number, up: UploadResult): void {
  set((s) => ({
    messagesByConv: {
      ...s.messagesByConv,
      [convId]: (s.messagesByConv[convId] ?? []).map((m) => {
        if (m.clientMsgId !== clientMsgId || !('text' in m.body) || !m.body.segs) return m;
        const segs = m.body.segs.map((sg, i): ContentSeg => {
          if (i !== idx || sg.t === 'text') return sg;
          return sg.t === 'img'
            ? { ...sg, file_id: up.id, ...(up.width ? { width: up.width } : {}), ...(up.height ? { height: up.height } : {}) }
            : { ...sg, file_id: up.id };
        });
        const body: MessageBody = { text: m.body.text, segs };
        return { ...m, body };
      }),
    },
  }));
  void get;
}

/** 独立大件 body 回填真 file_id（气泡仍 compose 渲染至转正） */
function fillBodyFileId(set: SetFn, get: GetFn, convId: string, clientMsgId: string, up: UploadResult): void {
  set((s) => ({
    messagesByConv: {
      ...s.messagesByConv,
      [convId]: (s.messagesByConv[convId] ?? []).map((m) => {
        if (m.clientMsgId !== clientMsgId || m.type === 'text' || !('file_id' in m.body)) return m;
        const isImg = m.type === 'image';
        return {
          ...m,
          body: {
            ...m.body,
            file_id: up.id,
            ...(isImg && up.width ? { width: up.width } : {}),
            ...(isImg && up.height ? { height: up.height } : {}),
          },
        };
      }),
    },
  }));
  void get;
}

/** 独立大件发送 ack → 转正（revoke 预览、剥离 uploads、写穿本地库；standalone 无 outbox 行） */
function flipStandaloneSent(set: SetFn, get: GetFn, convId: string, clientMsgId: string, ack: SendAck): void {
  let sentRow: Message | undefined;
  set((s) => ({
    messagesByConv: {
      ...s.messagesByConv,
      [convId]: sortMessages(
        (s.messagesByConv[convId] ?? []).map((m) => {
          if (m.clientMsgId !== clientMsgId || m.localState === 'sent') return m;
          revokeUploads(m);
          sentRow = { ...m, localState: 'sent', seq: ack.seq, msgId: ack.msgId, ts: ack.ts, uploads: undefined };
          return sentRow;
        }),
      ),
    },
  }));
  if (sentRow) persistMessage(sentRow);
  void get;
}

/** 整条回收未转正乐观消息：释放预览/任务/闸门（resolve(false) 防串行链卡死） */
function removeLocalMessage(set: SetFn, get: GetFn, convId: string, clientMsgId: string): void {
  const hit = (get().messagesByConv[convId] ?? []).find((m) => m.clientMsgId === clientMsgId);
  if (!hit || hit.localState === 'sent') return; // 已转正不动（防误删真消息）
  revokeUploads(hit);
  dropClientTasks(clientMsgId);
  set((s) => ({
    messagesByConv: {
      ...s.messagesByConv,
      [convId]: (s.messagesByConv[convId] ?? []).filter((m) => m.clientMsgId !== clientMsgId),
    },
  }));
}

/** 单个附件上传任务（sendRich 派发 / retryUploadSeg 重跑共用；永不 reject——
 *  失败段标红等重试，不阻塞其它段；混排段就绪后检查放行闸门） */
async function runUpload(set: SetFn, get: GetFn, task: UploadTask): Promise<void> {
  const patch = (p: Partial<UploadSeg>) => patchUploadSeg(set, get, task.convId, task.clientMsgId, task.idx, p);
  patch({ failed: false, progress: 0 });
  try {
    const up = await uploadFileSmart(task.file, task.convId, (pct) => patch({ progress: pct }));
    // 来源是本机文件（拖入/对话框选择）：登记 file_id→原路径，气泡文件卡显示定位而非下载
    // （2026-12-03；秒传命中同一 file_id 也成立——同内容本就有副本）
    rememberLocalCopy(up.id, task.localPath);
    if (task.standalone) {
      fillBodyFileId(set, get, task.convId, task.clientMsgId, up);
      sendGates.get(taskKey(task.clientMsgId, 0))?.resolve(true);
    } else {
      fillSegFileId(set, get, task.convId, task.clientMsgId, task.idx, up);
      // 全部占位段就绪（无失败且均有 file_id）→ 放行混排闸门
      const m = (get().messagesByConv[task.convId] ?? []).find((x) => x.clientMsgId === task.clientMsgId);
      const segs = m && 'segs' in m.body ? m.body.segs : undefined;
      if (segs && segs.every((sg) => sg.t === 'text' || !!sg.file_id)) {
        sendGates.get(`${task.clientMsgId}:mixed`)?.resolve(true);
      }
    }
  } catch {
    patch({ failed: true, progress: 0 }); // 闸门不开：气泡滞留 sending，等「重试」或「移除」
  }
}

/** 类型化摘要（D03 §3.1：[图片][文件][语音]…；system 取文案） */
export function digestOf(msg: Message): string {
  switch (msg.type) {
    case 'text': {
      if (!('text' in msg.body)) return '';
      // 混排消息（2026-11-30 segs）：按内容段投影摘要，内联图/文件卡以占位符保留
      // 在摘要里（否则会话列表/引用预览只看到文字，附件像不存在）
      if (msg.body.segs?.length) {
        return msg.body.segs
          .map((s) => (s.t === 'text' ? s.s : s.t === 'img' ? '[图片]' : `[文件]${s.name ?? ''}`))
          .join('')
          .slice(0, 60);
      }
      return msg.body.text;
    }
    case 'image':
      // caption 随图说明（04 §1.2）：会话摘要优先显示附言
      return ('caption' in msg.body && msg.body.caption) || '[图片]';
    case 'file':
      return '[文件]';
    case 'audio_clip':
      return '[语音]';
    case 'sticker':
      return '[表情]';
    case 'video':
      return '[视频]';
    case 'agent_card': {
      // D18：摘要取结论首行（无结论回退通用占位）
      const stages = 'stages' in msg.body ? (msg.body.stages as Array<{ t: string; md?: string }>) : [];
      const md = [...stages].reverse().find((st) => st.t === 'conclusion')?.md ?? '';
      const first = md.split('\n').map((l) => l.trim()).find((l) => l && !l.startsWith('#'));
      return first ? first.slice(0, 60) : '[Agent 卡片]';
    }
    case 'merge_forward':
      return '[合并转发]';
    case 'system':
      // PIM-12：系统消息摘要直接取模板文案（如"张三 邀请 李四 加入群聊"）
      return 'kind' in msg.body && msg.body.kind ? systemMessageText(msg.body as SystemBody) : '群通知';
  }
}
