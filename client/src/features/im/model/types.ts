/**
 * IM 核心类型（D03 §6.3 子集；正式版与服务端 schema 同源生成，14 篇 §8）。
 */

export type ConvType = 1 | 2 | 3; // 1 单聊 / 2 群聊 / 3 广播群

export type MsgType =
  | 'text'
  | 'image'
  | 'file'
  | 'audio_clip'
  | 'sticker'
  | 'video'
  | 'agent_card'
  | 'merge_forward'
  | 'system';

/** 乐观更新本地态（S1 状态机）。'local'=纯本地消息（2026-11-25）：永不发送——
 *  IM 内嵌 Agent 的提问气泡与过程卡仅本机可见（复用负序置底排序与
 *  replaceMessages 保留分支两份现有保护，天然不入 outbox/本地消息表） */
export type MsgLocalState = 'sending' | 'sent' | 'failed' | 'local';

export interface Mention {
  uid: string;
  all: boolean;
  range: [number, number];
}

/**
 * 文件/图片消息体（D06 阶段一：上传两步流——先 POST /files/upload 得 file_id 随 body 携带；
 * width/height 仅图片，服务端 image.DecodeConfig 解析后回传）
 */
export interface FileMessageBody {
  file_id: string;
  name?: string;
  size?: number;
  ext?: string;
  width?: number;
  height?: number;
  contentType?: string;
  /** 随图说明文字（image 专用，04 篇 §1.2 第 5 类；渲染于缩略图下方） */
  caption?: string;
  /** 语音条时长（audio_clip/video 专用，ms） */
  duration_ms?: number;
  /** 视频封面帧文件（video 专用；端侧截首帧上传） */
  poster_file_id?: string;
}

/* ── 混排内容段（2026-11-30 混排气泡改造）──
 * 文字/内联小图/文件卡片按序混排为一条消息：输入框与气泡共用同一渲染形态
 * （用户拍板「输入框是什么样，发出去的气泡就是什么样」）。body.text=纯文本投影
 * （旧端/会话摘要/搜索兜底），segs=有序内容段（服务端 body 原文透传零改动）。 */
export interface TextSeg {
  t: 'text';
  s: string;
}
/** 内联小图（用户拍板：宽高收小，点击灯箱看详情；加载失败显错误态） */
export interface ImgSeg {
  t: 'img';
  file_id: string;
  name?: string;
  contentType?: string;
  width?: number;
  height?: number;
  /** 本机绝对路径（仅本机提问气泡携带——机器人模式零痕迹，asset 直出渲染；
   *  服务端消息永不携带，转发/收藏不会外泄本机路径） */
  path?: string;
}
/** 内联文件卡片（按扩展名分族换图标：文档/表格/演示/代码/压缩包/音视频…） */
export interface FileSeg {
  t: 'file';
  file_id: string;
  name?: string;
  size?: number;
  ext?: string;
  /** 本机绝对路径（仅本机提问气泡携带，点击 Finder 定位；服务端消息永不携带） */
  path?: string;
}
export type ContentSeg = TextSeg | ImgSeg | FileSeg;

/** 发送计划·内联小件（≤8MB 与文字合成一条；segIdx=在 plan.segs 中占位段的下标） */
export interface RichSendSmall {
  file: File;
  segIdx: number;
  kind: 'img' | 'file';
  ext?: string;
  width?: number;
  height?: number;
  /** 来源本机路径（拖入/对话框选择才有；<input type=file> 与剪贴板粘贴拿不到）。
   *  上传成功后登记 file_id→此路径（本机副本），气泡文件卡据此显示定位而非下载
   *  （2026-12-03）；永不随消息发送到服务端 */
  localPath?: string;
}

/** 发送计划·独立大件（>8MB 拆为独立消息紧随其后，2026-12-01 折中方案） */
export interface RichSendBig {
  file: File;
  ext?: string;
  width?: number;
  height?: number;
  /** 来源本机路径（语义同 RichSendSmall.localPath） */
  localPath?: string;
}

/** 混排发送计划（点击发送即时收集；上传/发送编排全在 store.sendRich） */
export interface RichSendPlan {
  text: string;
  /** 占位段（小件 file_id 置空串，上传完成后由 store 回填；永不随空 id 发送） */
  segs: ContentSeg[];
  smalls: RichSendSmall[];
  bigs: RichSendBig[];
}

/**
 * 乐观消息的附件上传进度段（2026-12-01「先出气泡再传，进度在气泡上」拍板）：
 * 仅本端 sending 期渲染（idx 对应 body.segs 内容段下标；独立单文件恒 0）。
 * previewUrl 为本地 objectURL——所有权归 store：消息转正（ack/msg.new）/移除时
 * revoke。服务端消息与本地持久化行永不携带本字段（转正时剥离）。
 */
export interface UploadSeg {
  idx: number;
  /** 0-100；100=上传完成（等待发送落库） */
  progress: number;
  failed?: boolean;
  /** 图片本地预览（未转正前直显，免票据加载） */
  previewUrl?: string;
  width?: number;
  height?: number;
  name?: string;
  size?: number;
  ext?: string;
  contentType?: string;
}

/** 合并转发消息体（PIM-10/PIM-11，D03 §3.2）：服务端 merge 落库 shape
 * {title,count,items[{sender_id,sender_name,type,digest,origin_conv,origin_seq}]} */
export interface MergeForwardBody {
  title?: string;
  count?: number;
  items?: MergeItem[];
}

/** 消息体（骨架阶段覆盖 text 与附件；system 为 PIM-12 参数集；全集见 D03 §6.3；call_card 随 rtc 域瘦身移除） */
export type MessageBody =
  /** text 消息体；bot=true 为「AI 名义消息」（2026-11-20：agent 结论经「发送到聊天」
   *  发出——服务端 text 校验只解析 text 字段、body 原文透传落库，渲染侧按 bot 标记
   *  走对方样式：左对齐+AI 头像+「{senderName}的BOT」名义+markdown 渲染）；
   *  segs=混排内容段（2026-11-30，文字+内联图+文件卡片一条消息，渲染见 RichContent） */
  | { text: string; bot?: true; segs?: ContentSeg[] }
  | FileMessageBody
  | SystemBody
  | MergeForwardBody
  | Record<string, never>;

/** AI 名义消息判定（type=text 且 body.bot=true）——ChatPage mine 排除与
 *  MessageBubble 渲染分支共用（2026-11-20） */
export function isBotTextMsg(m: Pick<Message, 'type' | 'body'>): boolean {
  return m.type === 'text' && (m.body as { bot?: unknown } | undefined)?.bot === true;
}

/** 引用快照（服务端 ext.reply_digest，D03 §5.2） */
export interface ReplyDigest {
  sender_id: string;
  sender_name?: string;
  type: MsgType | string;
  digest: string;
  seq: number;
}

/** 消息扩展（服务端 ext；reactions 为全量快照 emoji→uid[]） */
export interface MsgExt {
  reactions?: Record<string, string[]>;
  reply_digest?: ReplyDigest;
}

export interface Message {
  msgId: string;
  convId: string;
  /** 会话内服务端全序；sending 本地临时序取负数置底（D03 INT-IM-01） */
  seq: number;
  clientMsgId: string;
  senderId: string;
  /** 冗余发送人名称（正式版经成员表解析） */
  senderName: string;
  type: MsgType;
  body: MessageBody;
  mentions?: Mention[];
  replyToSeq?: number;
  ext?: MsgExt;
  status: 1 | 2 | 3; // 1 normal / 2 recalled / 3 edited
  editedAt?: number;
  editVersion?: number;
  ts: number;
  /** 仅本端消息：sending/sent/failed（乐观更新） */
  localState?: MsgLocalState;
  /** 纯本地消息（localState='local'：机器人提问气泡/Agent 卡）的时间线锚点（2026-12-03
   *  修「机器人消息恒置底，后发的消息全排到它上面」）：落下时流内最大已确认 seq——排序
   *  视作落在它与下一条之间。缺省=升级前落的旧消息（置底，流就绪后按 ts 补锚） */
  localAnchorSeq?: number;
  /** 附件上传进度段（2026-12-01 乐观先行；仅本端 sending 期携带，转正即剥离） */
  uploads?: UploadSeg[];
}

export interface UserConvState {
  pinned: boolean;
  mute: boolean;
  draft: string;
  readSeq: number;
  unreadBadge: number;
  mentionUnread: boolean;
}

/** 我的成员角色：1 owner / 2 admin / 3 member / 4 publisher（04 篇 §4.5.1） */
export type MemberRole = 1 | 2 | 3 | 4;

/** 群设置（group_setting；04 篇 §4.5） */
export interface GroupSetting {
  convId?: string;
  joinMode: 1 | 2 | 3; // 1 直接进 2 需审批 3 仅邀请
  invitePolicy: 1 | 2; // 1 全员可邀 2 仅管理
  mentionAllPolicy: 1 | 2 | 3; // 1 全员 2 仅管理 3 禁用
  muteAllUntil?: number; // ms；0/缺省=未开启
  historyVisible: boolean;
  announcement?: string;
  announcementTs?: number;
}

/** 会话成员行（API-IM-05） */
export interface ConversationMember {
  uid: string;
  displayName: string;
  role: MemberRole;
  status: 1 | 2 | 3; // 1 在群 2 已退 3 被移出（S2 状态机）
  muteUntil?: number; // ms
  joinAt: number;
}

export interface Conversation {
  id: string;
  type: ConvType;
  name: string;
  avatarFileId?: string;
  /** 单聊对端 uid（仅 type=1 下发；在线状态点/资料跳转依据，2026-11-17） */
  peerUid?: string;
  ownerId?: string;
  latestSeq: number;
  /** 最新消息摘要（类型化文案如 [图片]，D03 §3.1） */
  lastMsgDigest?: string;
  lastMsgTs?: number;
  memberCount: number;
  status: 1 | 2; // 1 active / 2 dissolved
  my?: UserConvState;
  /** 群设置快照（详情/conv.updated 推送合并，PIM-05） */
  groupSetting?: GroupSetting;
  /** 我的角色（详情/成员事件维护；权限显隐依据） */
  myRole?: MemberRole;
  /** 我被单人禁言至（ms；输入框禁用条，D03 §3.3） */
  myMuteUntil?: number;
}

/** msg.send 的 ack payload（幂等重试返回原 seq，D03 §5.2） */
export interface SendAck {
  seq: number;
  msgId: string;
  ts: number;
}

/** msg.new 推送 payload（snake 字段，D03 §5.3） */
export interface MsgNewPayload {
  msg_id: string;
  conv_id: string;
  seq: number;
  client_msg_id: string;
  sender_id: string;
  sender_name?: string;
  type: MsgType;
  body: MessageBody;
  mentions?: Mention[];
  reply_to_seq?: number;
  ext?: MsgExt;
  status: 1 | 2 | 3;
  ts: number;
}

/** msg.recall 推送（D03 §5.3；seq 不断裂，端内原地转占位） */
export interface MsgRecallPayload {
  msg_id: string;
  conv_id: string;
  seq: number;
  operator_id: string;
  ts: number;
}

/** msg.updated 推送（编辑全端原地更新） */
export interface MsgUpdatedPayload {
  msg_id: string;
  conv_id: string;
  seq: number;
  /** 编辑后的 body（text 编辑={text}；服务端同一通道） */
  body: MessageBody;
  edited_at: number;
  edit_version: number;
}

/** msg.reaction.new 推送（全量快照，端侧幂等合并） */
export interface MsgReactionNewPayload {
  msg_id: string;
  conv_id: string;
  seq: number;
  reactions: Record<string, string[]>;
}

/** msg.typing 推送（瞬时；TTL 5s 端内过期，D03 INT-IM-11） */
export interface TypingPushPayload {
  conv_id: string;
  user_id: string;
}

/** conv.updated kind=state 推送（本人多端会话态同步，D03 §10-1） */
export interface ConvStatePushPayload {
  conv_id: string;
  kind: 'state';
  state: { pinned?: boolean; mute?: boolean; draft?: string };
  applied: { pinned: boolean; mute: boolean; draft: string };
}

/** 系统消息 body（PIM-12：服务端下发参数集，端内按 kind 套中文模板） */
export interface SystemBody {
  kind: string;
  actor?: string;
  actor_name?: string;
  target?: string;
  target_name?: string;
  group?: string;
  extra?: string; // 申请理由 / 角色方向（admin|member）
  until?: number; // 禁言截止 ms
  join_by_apply?: boolean; // member.joined 申请通过路径
  apply_id?: string; // apply.submitted 审批卡关联
}

/** conv.updated 推送内 conv 快照（meta/member/setting/status/announcement 各 kind 携带） */
export interface ConvSnapshot {
  id: string;
  type: ConvType;
  name: string;
  ownerId?: string;
  latestSeq: number;
  lastMsgTs?: number;
  memberCount: number;
  status: 1 | 2;
  groupSetting?: GroupSetting;
}

/** conv.updated 推送（D03 §5.3；kind=member/setting 携带 members_delta；mute_until ms，0=解除） */
export interface ConvUpdatedPushPayload {
  conv_id: string;
  kind: 'meta' | 'member' | 'setting' | 'status' | 'announcement' | 'state';
  conv?: ConvSnapshot;
  operator_id?: string;
  members_delta?: Array<{ uid: string; role: MemberRole; status: 1 | 2 | 3; mute_until: number }>;
}

/** 会话详情（API-IM-03：conversation 全字段 + group_setting + my + 成员概要） */
export interface ConvDetail extends Conversation {
  groupSetting?: GroupSetting;
  myRole?: MemberRole;
  myMuteUntil?: number;
  members: ConversationMember[];
}

/** 合并转发子条目（merge_forward body.items） */
export interface MergeItem {
  sender_id: string;
  sender_name?: string;
  type: MsgType | string;
  digest: string;
  origin_conv: string;
  origin_seq: number;
}

/** 通知分组（D03 §3.9 PIM-09 五分组；agent_done=Agent 完成；integration=跨系统通知 D54） */
export type NotificationKind = 'mention' | 'reply' | 'apply' | 'agent_done' | 'announcement' | 'integration';

/** 跨系统通知附加信息（kind=integration；服务端 Meta 列 jsonb 原样下发，键为 snake） */
export interface NotificationMeta {
  system?: string;
  event_type?: string;
  severity?: 'low' | 'normal' | 'high' | 'critical' | string;
  /** 聚合/过滤维度：project/object/iid 等（卡片副标题与将来按项目静音用） */
  scope?: Record<string, string>;
  links?: Array<{ label?: string; url: string }>;
  event_id?: string;
  /** 到达后动作（D55）：analyze=通知并自动分析——仅类型配成「自动分析」的通知带，执行器据此起会话 */
  action?: 'analyze';
  /** 通知到达后允许补做自动分析的秒数：>0 离线积压在该窗口内重连后仍补做；0/缺省=只认实时推送 */
  stale_secs?: number;
  /** 来源连接 id（偏好按连接存；0/缺省=系统级） */
  source_id?: number;
  /** 讨论对象标识（D56，落卡 meta 透传；自动分析以推送的 event 块为准） */
  thread_key?: string;
}

/** 通知中心列表项（API-IM-14 REST camel） */
export interface NotificationItem {
  id: string;
  kind: NotificationKind;
  convId?: string;
  msgId?: string;
  /** 会话内定位 seq（mention/reply 点击跳会话闪烁定位依据） */
  seq?: number;
  title: string;
  digest?: string;
  /** 同会话 10s 窗口合并计数（"×N"渲染；1=单条不显示） */
  count: number;
  createdAt: number;
  /** 0/缺省=未读 */
  readAt?: number;
  /** 跨系统通知附加信息（kind=integration 时有值，D54） */
  meta?: NotificationMeta;
}

/** notification.new 推送（D03 §5.3 snake；合并命中时 count 为合并后值，真值经 REST 回读）。
 *  meta 与列表项 NotificationItem.meta 同内容（D55 起随推送下发，客户端据此判动作/时效）；dedup_group=聚合维度 */
export interface NotificationPushPayload {
  id: string;
  kind: NotificationKind;
  conv_id?: string;
  title: string;
  digest?: string;
  count: number;
  ts: number;
  meta?: NotificationMeta;
  dedup_group?: string;
  /** 本次实际到达的事件（D56，仅 kind=integration 带服务端下发的块）。聚合命中时
   *  id/meta/ts 仍是首条事件的（卡只 count+1），自动分析只认这块：event_id 去重、
   *  thread_key 归会话、occurred_at/stale_secs 判时效 */
  event?: NotificationEventRef;
}

/** 推送逐事件块（D56；服务端 NotificationEventRef 同构） */
export interface NotificationEventRef {
  event_id: string;
  source_id: number;
  type: string;
  action?: 'analyze';
  thread_key?: string;
  occurred_at: number;
  stale_secs: number;
}
