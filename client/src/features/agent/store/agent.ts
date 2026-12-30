/**
 * Agent feature store（模块 UI 态，D01 §12.2-5 / D08 §8）：
 * - 会话列表 / 当前会话事件流（按序追加的端内投影）/ 状态机投影（session.state 驱动）
 * - 未决审批（requestId → 倒计时/结果；120s 到点置灰=拒绝）
 * - 记忆回执（memorySaved 静默消费不出 UI——模型调用走工具块、自动轨静默落库；记忆/日报浏览面均已退役）
 * - handleEvent() 为唯一事件入口（reducer 式分发；数据源 = bridge.onEvent）
 */

import { create } from 'zustand';
import { message } from 'antd';
import { getAgentBridge } from '../bridge';
import { evolutionChat } from '../bridge/evolution';
import { sendEventNotification, workbenchVisible } from '../bridge/notify';
import { playVoice } from '../../../shared/voice/playVoice';
import type {
  AgentEvent,
  AgentSessionMeta,
  AgentWorkspaceInfo,
  CompactionMode,
  HistoryItem,
  HistoryLoadResult,
  RunInfo,
  GrantScope,
  MemoryType,
  PermissionMode,
  SessionStatus,
  TurnUsage,
} from '../bridge/types';
import { DEFAULT_PERMISSION_MODE, isBlockedStatus, isRunningStatus, parseErrorDetail, parseToolArgs } from '../bridge/types';
import type { AttachmentPayload, ErrorDetail, TurnEndInfo, UsageTotals, RollbackUsage, SendResult, SessionCleanupResult } from '../bridge/types';
import { splitQuoteBlock } from '../../im/agent/quoteContext';
import { convIdOfSession, hasAgentRoundAt, removeAgentRoundsFrom } from '../../im/agent/embedded';
import { DEFAULT_MODEL_KEY, isModelPrefStale, readModelPref, resolveRememberedModel, writeModelPref, modelLabelOfRef } from '../utils/modelPref';
import { fetchModelProviders, type ModelProvider, type ModelProviderRegistry } from '../api/modelProviders';
import type { StripItem } from '../../../shared/attachments/components';
import { directRefModel, resolveContextWindow, upstreamModel } from '../../../shared/utils/modelContext';
import { userScopedKey } from '../../../shared/utils/userStorage';

/** 会话流条目（UI 投影模型；stream.delta 增量拼进 agentText/reasoning 尾项） */
export type StreamItem =
    | {
      kind: 'user';
      key: string;
      text: string;
      ts: number;
      /** 本回合收口时刻（2026-11-11 回合气泡用时/IM 落流卡收口判定）：仅终态
       *  stateChanged 打点（idle/error/ended/paused，含 interrupt）——回合结束
       *  必有终态收口；新 user 条目天然重置 */
      turnDoneAt?: number;
      /** 本轮附件（2026-11-26：路径引用——气泡附件段渲染；历史回放从 WAL 同构） */
      attachments?: AttachmentPayload[];
      /** 本回合 LLM 调用数（2026-12-02 回合统计修正：此前按 stages 的文本/工具交替
       *  反推，模型无正文直调工具时每个工具行被各算一次，显示值≈工具数）。权威口径=
       *  本回合完成的模型响应次数：直播每次 stream.done 累加，回放取 WAL 行内
       *  assistant.done 条数（与 stream.done 在运行时同处先后发出）；新 user 条目
       *  天然归零。回合尚未产生响应/外部驱动回合补行前的调用不挂账 */
      llmCalls?: number;
      /** 本轮提问气泡的本机 clientMsgId（2026-12-01 修重复恢复）：IM 落卡回写 KV
       *  轮次记录，恢复重建用同一 id 保证幂等去重命中；WAL 回放轮不带 */
      localQId?: string;
      /** 回合发起方（2026-11-20 修「工作台回合泄漏进 IM」）：im=聊天页发送
       *  （sendTextTo，落流卡覆盖）；workbench=工作台发送（sendText，不落卡）。
       *  历史回填/子 agent 流不带＝未知，EmbeddedAgentSync 按「非 im 不落」保守处理 */
      origin?: 'im' | 'workbench';
      /** 运行中补充指令（D49 steer）：回合活跃期发送的消息按补充受理——不打断在跑
       *  回合、步界注入。带此标记的 user 条目不开新回合（groupTurns 归入当前回合
       *  过程区按序渲染），也不参与回合打点（turnDoneAt/llmCalls 打最后一个非补充
       *  user）。seq=RT 受理序号（受理回执前 -1）；state=注入/丢弃通知到达后回填 */
      steer?: { seq: number; state?: 'injected' | 'dropped' };
      /** 2026-12-28（D57）：项目进化对话的「已收到、排队中」标记——后台轮运行中发到
       *  evolution_chat 的消息由壳排队（等本轮收口后起 chat 轮），壳回执 queued；
       *  会话转入 running 时清掉（气泡上「排队中」pill 随之消失） */
      queued?: boolean;
      /** 消息来源（2026-12-30 D61 v2）：external=系统/外部注入（进化事项通知、D56
       *  外部事件），非用户发言——渲染为系统通知行而非用户气泡 */
      source?: string;
    }
  | { kind: 'agentText'; key: string; text: string; streaming: boolean }
  | { kind: 'reasoning'; key: string; text: string; streaming: boolean }
  | {
      kind: 'tool';
      key: string;
      call: Extract<AgentEvent, { type: 'toolCall' }>;
      result?: Extract<AgentEvent, { type: 'toolResult' }>;
    }
  | {
      kind: 'permission';
      key: string;
      request: Extract<AgentEvent, { type: 'permissionRequest' }>;
      /** null=等待中（不超时，2026-11-25 拍板：审批不会发生过期）；对象=已决策。
       *  editedArgs=允许时用户改过的命令（本地随决策落——镜像回执不带，
       *  供终态「原命令 → 实际执行」对比回看） */
      outcome:
        | null
        | { decision: 'allow' | 'deny' | 'cancelled'; scope?: GrantScope; at: number; editedArgs?: Record<string, unknown> };
    }
  /** 澄清提问卡（D20 ask_user；不超时——等回答或「停止」中断收口） */
  | {
      kind: 'clarify';
      key: string;
      request: Extract<AgentEvent, { type: 'clarifyRequest' }>;
      /** null=等待回答；对象=已回答/中断（answers=所选 label 串） */
      answer: null | { decision: 'answered' | 'cancelled'; answers: string; at: number };
    }
  /** 子 Agent 卡（D16 类型 1；runId=任务 id（agent-/terminal- 前缀+32hex），状态由 subagent.event 驱动）。
   *  sessionId=发起它的主会话（2026-11-19：右栏内容坞按此归属/隔离） */
  | {
      kind: 'subagent';
      key: string;
      sessionId: string;
      runId: string;
      taskDigest: string;
      /** 派发类型（来自 subagent.spawn 事件；旧事件缺省 → 卡片回落 runs.list 的类型） */
      kindName?: string;
      status: 'running' | 'done' | 'failed';
      summary?: string;
    }
  /** 系统提示行。reason=回合收口原因标记（2026-12-02）：user-interrupt=用户点了
   *  「停止」——TurnBlock 据此把收口折叠行的绿勾换成停止图标（中断的回合不是
   *  完成，打勾与「已停止」提示自相矛盾）。summary=上下文压缩的摘要正文
   *  （2026-12-06：灰条上可展开「查看摘要」） */
  | { kind: 'system'; key: string; text: string; reason?: 'user-interrupt'; summary?: string }
  /** 记账回执（D42 §4.6，2026-12-02）：自动轨的记忆写入（用户说「记住」直存 / 同错
   *  教训 / 收尾蒸馏）——不出独立卡，只在回合末「记录 N 条」归并行里计数并列出
   *  标题。模型主动调 memory_save / progress_update 走工具条目；两路来源不相交
   *  （主动路径不发 memory.saved），不会重复计数 */
  | {
      kind: 'record';
      key: string;
      title: string;
      memoryType: MemoryType;
      updated: boolean;
      scope?: 'user' | 'project';
    }
  /** 错误卡（error NTF 投影：8011 模型不可用/流中断、8010 超限等；2026-11-23 起
   *  随 turn.error WAL 行持久化——重开会话回放保留，用户能看到 agent 为何没回复；
   *  旧 WAL 行无此类型，历史错误轮照旧只剩用户消息）。dismissed=已处置（2026-12-20
   *  用户报修「重试了错误卡还挂在那」）：点「重试/换模型并重试」续跑即置位，界面
   *  隐藏整卡；重开回放侧由 wal_history 按续跑起点行（turn.start{resumed}）丢弃 */
  | {
      kind: 'error';
      key: string;
      code: number;
      message: string;
      fatal: boolean;
      turn?: TurnEndInfo;
      /** 模型错误的结构化详情（2026-12-06 模型直连；错误卡据此出类别标题与建议动作。
       *  旧 WAL 行与旧运行时没有） */
      detail?: ErrorDetail;
      /** 已处置（续跑后消隐，2026-12-20）；回放条目不携带 */
      dismissed?: boolean;
    };

/**
 * 右栏内容坞 tab（D33 2026-11-19 修订：右栏通用化为可扩展内容区）——按类型两种：
 * - `subagent`：子 agent 过程。**sessionId=归属主会话**——只渲染在它的会话下，切会话整条
 *   tab 条切换（子 agent 必须能追溯到调用它的会话，绝不跨会话共用）
 * - `plugin`（D45 §5.3）：插件视图。**工作台级、不属于任何会话**，每个会话的 tab 条里都有、
 *   切会话保留；内部路由记在 tab 上（重挂时经 initialPath 还原），标题可被视图经桥改写
 * 取 tab 的规则：有 sessionId 的按当前会话取，没有的恒取；删会话的清理只动带 sessionId 的。
 */
export type DockTab =
  | {
      type: 'subagent';
      /** 跨类型唯一 key（subagent:<runId>） */
      key: string;
      /** 归属主会话 */
      sessionId: string;
      runId: string;
      /** tab 文案（子任务 digest；tooltip 另带所属会话标题） */
      title: string;
    }
  | {
      type: 'plugin';
      /** plugin:{pluginId}:{viewId} */
      key: string;
      pluginId: string;
      viewId: string;
      title: string;
      /** 视图内部路由（视图经 bbc/navigate 报上来的路径段） */
      path: string;
    };

/** 某个会话的 tab 条里是否包含这条 tab（插件 tab 恒包含） */
export const dockTabInSession = (t: DockTab, sessionId: string): boolean =>
  t.type === 'plugin' || t.sessionId === sessionId;

/**
 * 输入区草稿（2026-12-02 用户报修「新建会话已输入/已选模式，切到其它页面或会话就
 * 消失了」）：按上下文键存 store 而非组件局部 state——此前草稿跟着 Composer 实例走，
 * 新建页一卸载（切会话/切页面）文字/附件/模式全丢；已有会话之间切换时实例却被复用，
 * A 会话的半句话串到 B 会话。
 * - 键见 draftKeyForNew / draftKeyForSession；同一上下文内居中/底部两种 Composer 形态共用
 * - 模型不入草稿：新建页模型走本地常用模型（选择即记住），重挂初值即用户所选
 * - 空草稿不占条目（发送成功/删到空即摘除）；仅进程内保留，重启不恢复
 */
export interface ComposerDraft {
  text: string;
  /** 附件待发区（📎/拖拽/粘贴汇合） */
  attachments: StripItem[];
  /** 新建页专属：权限模式草稿（已有会话的模式由会话行驱动，不入草稿）。
   *  缺省=默认档自主；随首条消息建会话生效 */
  mode?: PermissionMode;
}

/** 新建页草稿键（workspace='' 任务新建 / 绝对路径=该项目新建） */
export const draftKeyForNew = (workspace: string): string => `new:${workspace}`;
/** 已有会话草稿键 */
export const draftKeyForSession = (sessionId: string): string => `session:${sessionId}`;

const EMPTY_DRAFT: ComposerDraft = { text: '', attachments: [] };

/** 空草稿判定：无文字无附件、模式为缺省或默认档 */
function isEmptyDraft(d: ComposerDraft): boolean {
  return d.text === '' && d.attachments.length === 0 && (d.mode === undefined || d.mode === DEFAULT_PERMISSION_MODE);
}

/** 附件待发区是否没变：同引用，或逐项同引用（filter 总返回新数组——删不存在的
 *  附件不能被判成变化） */
function sameAttachments(a: StripItem[], b: StripItem[]): boolean {
  return a === b || (a.length === b.length && a.every((x, i) => x === b[i]));
}

interface AgentState {
  /** 桥类型（mock=本地剧本 / tauri=真实宿主） */
  bridgeKind: 'mock' | 'tauri';
  /** init 已完成（事件订阅 + 首屏数据拉取） */
  ready: boolean;

  sessions: AgentSessionMeta[];
  sessionsLoading: boolean;
  sessionsError: string | null;
  /** 新建会话失败提示（bbrt 缺失/超时/超限；下次成功即清） */
  createError: string | null;
  activeSessionId: string | null;
  /** 用户此刻正在工作台看的会话（2026-12-02 未读判定输入）：页面挂载期间=activeSessionId，
   *  卸载置 null——activeSessionId 离开工作台后仍保留上次选中值，不能单独当「在看」用
   *  （切到 IM 页后后台回合收口，若按 activeSessionId 判会漏标）。由 AgentWorkbenchPage 维护 */
  viewingSessionId: string | null;
  /** sessionId → 未读时刻（2026-12-02）：回合在非 viewing 会话收口即登记；selectSession
   *  清除；localStorage 持久化（见 UNREAD_KEY）。左栏 idle 态会话据此把状态点换为主题内第二强调色 */
  unreadBySession: Record<string, number>;

  /** sessionId → 事件流（按序追加） */
  streams: Record<string, StreamItem[]>;
  /** sessionId → 历史已回填完毕（新建会话即置；loadHistoryIfEmpty 结束置，成败都置）。
   *  区分「真空会话」与「历史还没加载完」——工作台据此决定输入框居中（空）还是沉底 */
  historyLoadedBySession: Record<string, boolean>;
  /** sessionId → 当前模型选择（model.switched 维护）：DEFAULT_MODEL_KEY=默认模型 /
   *  'p:<id>:<model>'=直达引用（2026-11-26 对话档位单档化：快/强档位退役） */
  modelBySession: Record<string, string>;
  /** sessionId → 最近一轮 LLM 用量（stream.done；D36 增 cached/model——输入框状态条） */
  usageBySession: Record<string, TurnUsage>;
  /** sessionId → 会话累计模型用量（2026-12-03：stream.done 逐步累加，重开从
   *  session.history.sessionUsage 起底，编辑回退用 rollback 回执覆盖——「缓存」
   *  会话平均命中率的数据源；与 WAL assistant.done 行同源同数） */
  usageTotalsBySession: Record<string, UsageTotals>;
  /** sessionId → run 记录（D16 §3.1 runs.list；子任务生命周期事件触发刷新） */
  runsBySession: Record<string, RunInfo[]>;
  /** D33 §3.2/§3.3：runId → 子 agent 过程流（subagentSpawn 播种 user 条目 +
   *  subagentTrace 直播投影 + run.history 回放回填；右栏内容坞数据源。
   *  不进主时间线——probe 过程只在内容坞可见） */
  sideStreams: Record<string, StreamItem[]>;
  /** 右栏内容坞 tab（全局登记；渲染按当前会话过滤——会话归属/隔离） */
  dockTabs: DockTab[];
  /** sessionId → 当前激活 tab key（每会话独立记忆；null=无） */
  dockActiveBySession: Record<string, string | null>;
  /** 右栏收起态（localStorage 持久化；无 tab 时坞整体不显示） */
  dockCollapsed: boolean;
  /** 「添加视图」空态面板是否展开（D45 §5.3：没有 tab 时从工作台头部按钮点开） */
  dockPickerOpen: boolean;

  /** 上下文键 → 输入区草稿（见 ComposerDraft；键前缀 new:/session: 不相交） */
  drafts: Record<string, ComposerDraft>;
  /** 局部更新草稿（浅合并；支持函数式读前值；合并后为空即摘除条目，无变化不通知） */
  patchDraft: (key: string, patch: Partial<ComposerDraft> | ((prev: ComposerDraft) => Partial<ComposerDraft>)) => void;
  /** 整份摘除（发送成功=草稿已消费；删除会话连带清理） */
  clearDraft: (key: string) => void;

  /** 消息编辑态（2026-12-03 工作台消息编辑重发）：被编辑用户条目定位 + 原文校验
   *  （提交时经 RT session.rollback 回退该条及其后全部回答再按新文本重发）。
   *  null=非编辑态；切会话保留（提示条只在匹配会话渲染） */
  editTarget: { sessionId: string; userKey: string; text: string } | null;
  /** 进入编辑态：消息文本+附件整份回填输入框（原草稿清空后填充） */
  startEditMessage: (sessionId: string, item: { key: string; text: string; attachments?: AttachmentPayload[] }) => void;
  /** 取消编辑态（提示条「取消」；编辑发送成功同样清场） */
  cancelEditMessage: () => void;
  /** 编辑重发：RT 回退目标消息及其后全部（物理删 WAL+重建内存历史，回执即刷新
   *  信号）→ 本地流同步截断 → embedded 会话清理 IM 侧被回退轮的旧气泡/旧卡 →
   *  按原来源重发（原为 IM 提问走 sendTextTo 重落气泡/卡，否则 sendText）。
   *  返回 false=回退失败（编辑态已清，草稿由 Composer 快照还原） */
  submitEdit: (sessionId: string, text: string, attachments: AttachmentPayload[]) => Promise<boolean>;

  /** 思考强度档位（2026-11-11 zcode 同款三档；全局用户选择，随每条消息下发）。
   *  2026-11-26 起本地持久化——选择即记住，重开沿用 */
  thinkLevel: 'low' | 'medium' | 'high';
  setThinkLevel: (level: 'low' | 'medium' | 'high') => void;
  /** 本地常用模型（2026-11-26：选择即记住，localStorage 持久化，不落服务端；新建会话
   *  未显式指定模型时沿用）。取值同 modelBySession；失效自愈见 utils/modelPref */
  modelPref: string;
  setModelPref: (model: string) => void;

  /** 本机模型供应商清单与本地默认模型（2026-12-06 模型直连；ai_provider_list 壳命令）。
   *  单源——模型选择器、建会话页、定时任务、错误卡都从这里取，供应商页增删改后
   *  loadProviders 刷新（取代此前各页各自请求 + 模块级缓存）。
   *  undefined = 尚未加载或拉取失败（未登录/非壳环境）；[]= 已加载但没有供应商 */
  providers: ModelProvider[] | undefined;
  defaultModel: string | null;
  /** 拉取清单；顺带做常用模型失效自愈（记住的直达引用已不在清单 → 回退默认）。
   *  失败静默保持未加载态，不武断改写偏好 */
  loadProviders: () => Promise<void>;
  /** 指定会话切模型（错误卡「换模型」；model 缺省=回默认模型）。与 switchModel 的区别：
   *  不依赖 activeSessionId，且返回 Promise——切换失败要能被调用方知道 */
  switchModelFor: (sessionId: string, model?: string) => Promise<void>;

  /** D36：模型上下文上限本机覆盖（键=小写模型 ID；仅本机 localStorage，不落服务端）。
   *  与内置预设共同服务输入框状态条占比；设置 · Agent 可编辑 */
  modelContextOverrides: Record<string, number>;
  /** 覆盖/删除（tokens<=0 或 null=删除；键归一为小写） */
  setModelContextOverride: (modelId: string, tokens: number | null) => void;

  /** D19 项目登记表（workspace.list；顺序=壳侧 last_opened_at 倒序，仅作加载初序——
   *  左栏项目区排序由 utils/projectOrder 决定：加入顺序 + 用户拖动序，不随时序换位） */
  workspaces: AgentWorkspaceInfo[];
  workspacesLoading: boolean;


  // ---- 动作 ----
  init: () => Promise<void>;
  selectSession: (sessionId: string | null) => void;
  /** 登记「正在看的会话」（工作台页面挂载 effect 调；卸载传 null） */
  setViewingSession: (sessionId: string | null) => void;
  /** 打开会话加载历史（session.history 直读 WAL）：本进程尚无流时拉取回填
   *  （重启后/列表切回；IM embedded 会话在工作台打开即见全程聊天记录） */
  loadHistoryIfEmpty: (sessionId: string) => Promise<void>;
  startSession: (mode: PermissionMode, model?: string) => Promise<void>;
  /** 显式建会话并返回 meta（D18 内嵌卡：不切换 activeSessionId 之外还供 im 侧直接持有引用；
   *  title 可选初始标题——IM embedded 来源名「与xxx的对话」/「xxx · 群聊」；
   *  origin 场景来源（2026-11-23）：embedded 专用，runtime 注入场景段；
   *  model 三态（2026-11-26 单档化）：缺省=跟随本地常用模型（含失效自愈）/
   *  null=显式默认模型 / 字符串=直达引用 p:<id>:<model>；
   *  （值守不再在这里设：D56 起按回合——外部事件/定时任务的消息带 source=external，RT 侧
   *  那一回合一律无人值守；用户在同一会话里发言则是有人值守） */
  createSession: (opts?: { workspace?: string; mode?: PermissionMode; model?: string | null; title?: string; origin?: import('../bridge/types').SessionOriginInfo }) => Promise<import('../bridge/types').AgentSessionMeta>;
  /** 手动重命名（2026-11-24 行内编辑提交；RT 落库回最终标题——显式名不受
   *  首条消息占位派生覆盖） */
  renameSessionTitle: (sessionId: string, title: string) => Promise<void>;
  /** 删除会话（2026-11-24 agent_delete_session）：RT 整体清除 + 本地会话行/
   *  流/模型表/右坞 tab 全清；activeSessionId 命中删除对象置 null（页面导航离开） */
  deleteSession: (sessionId: string) => Promise<void>;
  /** 会话清理（2026-12-28「会话清理」推荐）：批量删除 + 回收磁盘（bridge.cleanupSessions
   *  → 壳 session_cleanup_delete：RT 逐个 session.delete + VACUUM）。删成功的项按
   *  deleteSession 同口径清本地状态；失败项（回合进行中）原样返回给调用方展示 */
  cleanupSessions: (sessionIds: string[]) => Promise<SessionCleanupResult>;
  /** 定向发送（D18：embedded 会话由 im 侧显式指定 sessionId，不依赖 activeSessionId；
   *  首条用户消息自动派生标题（占位判定 + renameSession 落库））。
   *  返回受理形态（D49 steer）：steer=回合活跃期按补充指令受理（IM 本地提问气泡
   *  据此带角标）；turn=新回合；undefined=空消息未发 */
  sendTextTo: (sessionId: string, text: string, attachments?: AttachmentPayload[], localQId?: string) => Promise<'turn' | 'steer' | undefined>;
  /** 工作台发送；返回受理形态同 sendTextTo（D49） */
  sendText: (text: string, attachments?: AttachmentPayload[]) => Promise<'turn' | 'steer' | undefined>;
  /** 项目进化对话发送（D57）：走壳 evolution_chat（空闲起 chat 轮 / chat 轮运行中 steer /
   *  后台轮运行中排队）。与工作台 sendText 同款乐观上屏 + 受理回写 + 被拒撤回；
   *  sid 为空（常驻会话尚未建立）不乐观上屏，回合起来后由历史回填显示 */
  sendEvolutionChat: (
    workspaceId: string,
    sessionId: string | null | undefined,
    text: string,
    attachments?: AttachmentPayload[],
  ) => Promise<'turn' | 'steer' | 'queued' | undefined>;
  /** 外部系统事件投递（D56 通知自动分析）：source=external——RT 侧回合无人值守、运行中
   *  以外部事件前缀注入。**不乐观上屏用户气泡**（外部事件不是用户发言，由 RT 的
   *  user.steer/回合投影渲染）。返回完整受理结果（steer 带 seq，通知卡按它追踪状态） */
  sendExternalEvent: (sessionId: string, text: string) => Promise<SendResult>;
  /** 最近一次 steer 注入/丢弃事件（D56）：通知自动分析按 seq 回填卡状态用；订阅方按引用判新 */
  lastSteerEvent?: { sessionId: string; state: 'injected' | 'dropped'; seqs: number[]; at: number };
  respondPermission: (requestId: string, decision: 'allow' | 'deny', scope?: GrantScope, editedArgs?: Record<string, unknown>) => void;
  /** D20 澄清回答（全流按 questionId 扫描置终态 + bridge 下发） */
  respondClarify: (questionId: string, answers: string[], freeText?: string) => void;
  /** 运行中子任务取消（探查/专家/终端后台命令通用） */
  cancelRun: (runId: string) => void;
  /** 中断指定会话的当前轮（2026-12-02 IM 聊天页停止入口：embedded 会话往往不是
   *  activeSessionId，不能只认工作台当前会话）——收口 idle，会话保留可继续追问 */
  stopSession: (sessionId: string) => void;
  /** 中断当前会话的轮（2026-11-11：取代旧暂停/恢复——收口 idle，会话保留可继续追问） */
  stopActive: () => void;
  /** 回合续跑（2026-12-02）：上一回合因模型错误失败中断后原样重发（不追加用户消息，
   *  历史完整）。被拒（上一回合已正常结束/会话不存在）落系统提示行 */
  resumeTurn: (sessionId: string) => void;
  /** 首条消息派生标题（占位判定 + renameSession 落库；embedded 显式标题不覆盖） */
  deriveTitleIfPlaceholder: (sessionId: string, text: string) => Promise<void>;
  endActive: () => void;
  emergencyStop: () => void;
  setMode: (mode: PermissionMode) => void;
  /** 会话内切换模型（model=直达引用 p:<id>:<model>；缺省=回默认模型；回执
   *  modelSwitched 事件驱动 UI，并同步本地常用模型） */
  switchModel: (model?: string) => void;
  /** D19 拉取项目登记表 */
  loadWorkspaces: () => Promise<void>;
  /** D19 登记项目（workspace.register：realpath upsert；返回登记行） */
  registerProject: (path: string, name?: string) => Promise<AgentWorkspaceInfo>;
  /** D19 移除项目登记（只删登记，不动会话/记忆分区） */
  forgetProject: (id: string) => Promise<void>;
  /** 拉取会话 run 记录（D16 §3.1：子 agent 生命周期刷新 + 右栏历史子任务入口） */
  loadRuns: (sessionId: string) => void;
  /** 打开子 agent 过程 tab（点击才开：登记+激活+展开坞+按需回放 run.history） */
  openRunTab: (sessionId: string, runId: string, title: string) => void;
  /** 关闭内容坞 tab（激活项回落同会话最后一个；同会话无 tab 则 null） */
  closeDockTab: (key: string) => void;
  /** 切当前会话的激活 tab */
  setDockActive: (sessionId: string, key: string) => void;
  /** 右栏完全收起/展开（localStorage 持久化） */
  setDockCollapsed: (collapsed: boolean) => void;
  /** 打开插件视图的右坞 tab（D45 §5.3：工作台级，不属于任何会话；已开着=聚焦+展开坞） */
  openPluginDockTab: (pluginId: string, viewId: string, title: string) => void;
  /** 插件视图经桥报上来的内部路由 / 标题（重挂时路由还原） */
  setPluginDockTab: (key: string, patch: { path?: string; title?: string }) => void;
  /**
   * 与视图注册表对齐（D45 §5.3）：视图没了（停用 / 卸载）→ tab 与打开记录一并清；
   * 没有打开记录的视图按清单 defaultVisible 记一笔，要开的补 tab。只在本机清单确实取到时调
   */
  syncPluginDockTabs: (views: { key: string; pluginId: string; viewId: string; title: string; defaultVisible: boolean }[]) => void;
  setDockPickerOpen: (open: boolean) => void;
  /** D33：run 历史回放（subagentTrace 未直播到的场景：重启/切回后打开） */
  loadRunHistory: (runId: string) => Promise<void>;
  /** 事件唯一入口（reducer 式分发；包一层便于桥接入） */
  handleEvent: (event: AgentEvent) => void;
}

// ---- 模块级：桥实例 / 订阅守卫 / 审批超时计时器 / 流水 key 计数 ----
const bridge = getAgentBridge();
let subscribed = false;

/**
 * agent://event 订阅装配（幂等）。2026-11-11 真机根因修复：此前只在 init()（懒——
 * 发 agent 消息/进工作台才触发）里注册监听；HMR/整页重载会洗掉旧监听，重载后
 * 若无人再调 init，壳泵照发但 webview 无人听——表现为审批弹框永不出现/流式中途
 * 静默断流（8/8 timeout 与 19:53 卡流同根）。App 挂载即调本函数，任何重载后恒有宿主。
 */
export function ensureAgentEventSubscribed(): void {
  if (subscribed) return;
  subscribed = true;
  bridge.onEvent((event) => {
    if (import.meta.env.DEV) {
      // eslint-disable-next-line no-console
      console.debug('[agent-evt]', event.type);
    }
    useAgentStore.getState().handleEvent(event);
  });
}

/** 右栏内容坞收起态持久化 key（无 tab 时坞整体不渲染，收起态只记用户偏好） */
const DOCK_COLLAPSED_KEY = 'bbc:agent-dock:collapsed';

function readDockCollapsed(): boolean {
  try {
    return localStorage.getItem(DOCK_COLLAPSED_KEY) === '1';
  } catch {
    return false;
  }
}

function persistDockCollapsed(collapsed: boolean): void {
  try {
    localStorage.setItem(DOCK_COLLAPSED_KEY, collapsed ? '1' : '0');
  } catch {
    /* localStorage 不可用静默——仅本次会话生效 */
  }
}

/**
 * 插件视图在右坞的打开状态（D45 §5.3）：视图键 → 是否打开。按用户隔离、跨重启保留；
 * 没记录 = 取清单的 defaultVisible；视图不在了（卸载 / 停用）记录随之清除，重装即重置
 */
const DOCK_VIEWS_KEY = 'bbc:dockViews';

function readDockViewPrefs(): Record<string, boolean> {
  try {
    const raw = localStorage.getItem(userScopedKey(DOCK_VIEWS_KEY));
    const parsed = raw ? (JSON.parse(raw) as unknown) : null;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, boolean> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) if (typeof v === 'boolean') out[k] = v;
    return out;
  } catch {
    return {};
  }
}

function writeDockViewPrefs(next: Record<string, boolean>): void {
  try {
    localStorage.setItem(userScopedKey(DOCK_VIEWS_KEY), JSON.stringify(next));
  } catch {
    /* localStorage 不可用静默——仅本次会话生效 */
  }
}

/** 插件 tab 的 key ↔ 视图键 */
const pluginTabKey = (pluginId: string, viewId: string): string => `plugin:${pluginId}:${viewId}`;
const tabViewKey = (t: Extract<DockTab, { type: 'plugin' }>): string => `${t.pluginId}:${t.viewId}`;

/** 本地常用模型 + 思考强度（同一存储键 bbc:agent:model-pref，见 utils/modelPref）：
 *  进程启动读一次作初值，之后任一变化整键回写 */
const initialModelPref = readModelPref();

function persistModelPref(model: string, think: 'low' | 'medium' | 'high'): void {
  writeModelPref({ model, think });
}

/** D36：模型上下文上限本机覆盖（bbc:agent:model-context = {模型ID: tokens}） */
const MODEL_CONTEXT_KEY = 'bbc:agent:model-context';

function readModelContextOverrides(): Record<string, number> {
  try {
    const raw = localStorage.getItem(MODEL_CONTEXT_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, number> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      const n = typeof v === 'number' ? v : Number(v);
      const key = k.trim().toLowerCase();
      if (key && Number.isFinite(n) && n > 0) out[key] = Math.round(n);
    }
    return out;
  } catch {
    return {};
  }
}

function persistModelContextOverrides(overrides: Record<string, number>): void {
  try {
    localStorage.setItem(MODEL_CONTEXT_KEY, JSON.stringify(overrides));
  } catch {
    /* 持久化失败静默——仅本次会话生效 */
  }
}

/** 已通报 runtime 的窗口（session → source:model@tokens）：同一值不重复发 */
const contextWindowSent = new Map<string, string>();

/**
 * 会话模型上下文窗口通报 runtime（2026-12-05）：压缩阈值按模型真实窗口走，窗口值
 * 与用量条同源（桌面端上下文注册表：本机覆盖 > 内置预设）。
 * - 会话当前模型是直达引用 → 按引用里的模型名解析（source=ref，对之后的请求恒成立）；
 * - 否则只能用上游回报过的实际模型名（source=upstream）。该回报名是否出自当前模型
 *   由 runtime 裁决：回合中不能切模型，stream.done 当下必是；读历史拿到的可能属于
 *   切模型之前的上一个模型，runtime 不采。
 * 同一会话同一值只发一次；本机覆盖变更时整表作废（见 setModelContextOverride）
 */
function syncContextWindow(sid: string, input: { modelOverride?: string; upstreamModel?: string }): void {
  const refModel = directRefModel(input.modelOverride);
  const model = refModel ?? upstreamModel(input.upstreamModel);
  if (!model) return;
  const source: 'ref' | 'upstream' = refModel ? 'ref' : 'upstream';
  const resolved = resolveContextWindow(model, useAgentStore.getState().modelContextOverrides);
  if (!resolved) return;
  const key = `${source}:${model}@${resolved.tokens}`;
  if (contextWindowSent.get(sid) === key) return;
  contextWindowSent.set(sid, key);
  void getAgentBridge()
    .setModelContextWindow(sid, model, resolved.tokens, source)
    .catch(() => {
      contextWindowSent.delete(sid); // 失败下次重报
    });
}

/** 会话未读（2026-12-02 用户口径）：回合在用户没在看的会话里收口 → 左栏状态点换色
 *  提示「回答完毕但未阅读」，打开该会话即清。键=sessionId → 收口时刻；
 *  localStorage 持久化（bbc:agent-unread）——桌面端「后台跑完→关机→次日打开」是
 *  未读的主场景，纯内存态重启即丢则失去意义。sessionId 全局唯一，切账号不会误显；
 *  已删会话的残留条目由 init 对账剔除（见 reconcileUnread） */
const UNREAD_KEY = 'bbc:agent-unread';

function readUnread(): Record<string, number> {
  try {
    const raw = localStorage.getItem(UNREAD_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, number> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (k && typeof v === 'number' && Number.isFinite(v) && v > 0) out[k] = v;
    }
    return out;
  } catch {
    return {};
  }
}

function persistUnread(map: Record<string, number>): void {
  try {
    localStorage.setItem(UNREAD_KEY, JSON.stringify(map));
  } catch {
    /* 持久化失败静默——仅本次会话生效 */
  }
}

/** 未读表只保留当前列表里仍存在的会话（init 拉到列表成功后对账——拉取失败走
 *  catch 不对账，不会因瞬时失败误清；无残留则原样返回不写盘） */
function reconcileUnread(map: Record<string, number>, sessions: AgentSessionMeta[]): Record<string, number> {
  const alive = new Set(sessions.map((s) => s.id));
  let changed = false;
  const out: Record<string, number> = {};
  for (const [id, at] of Object.entries(map)) {
    if (alive.has(id)) out[id] = at;
    else changed = true;
  }
  if (!changed) return map;
  persistUnread(out);
  return out;
}

let itemSeq = 0;

// ---- stream.delta 前端合帧（2026-11-11 页面卡顿修复）----
// Rust 壳 80ms 合批只合并同 (session, channel)，flush 时跨会话/跨 channel 仍每条
// 一次 set（每 set 同步通知全部订阅 selector）；mock 桥更是每 token 直发。此处
// 50ms 窗口缓冲 delta、合并成一次 set，把流式期间 store 更新压到 ≤20 次/s；
// 任何非 delta 事件先同步 flush 保序（stream.done 必后于该会话全部 delta，
// tool.call 前的正文段不换位）。
const DELTA_FLUSH_MS = 50;
const deltaBuffer = new Map<string, Array<{ channel: 'text' | 'reasoning'; delta: string }>>();
let deltaTimer: ReturnType<typeof setTimeout> | null = null;

/** 冲刷缓冲的 delta（一次 set；相邻同 channel 段先合并，减少 appendDelta 数组复制） */
function flushDeltaBuffer(): void {
  if (deltaTimer) {
    clearTimeout(deltaTimer);
    deltaTimer = null;
  }
  if (deltaBuffer.size === 0) return;
  // 流式输出也是「有最新 agent 消息」：记进 30s 节流重排表（不在窗口内换位）
  for (const sid of deltaBuffer.keys()) activityAtBySession.set(sid, Date.now());
  noteSessionActivity();
  const buffered = [...deltaBuffer.entries()];
  deltaBuffer.clear();
  useAgentStore.setState((s) => {
    let streams = s.streams;
    for (const [sid, chunks] of buffered) {
      let list = streams[sid] ?? [];
      let i = 0;
      while (i < chunks.length) {
        const ch = chunks[i].channel;
        let text = '';
        while (i < chunks.length && chunks[i].channel === ch) {
          text += chunks[i].delta;
          i += 1;
        }
        if (text) list = appendDelta(list, ch, text, false);
      }
      streams = { ...streams, [sid]: list };
    }
    return { streams };
  });
}

/** 标题上限（2026-11-24 用户口径：标题要有最大长度；左栏有跑马灯，30 字兼顾
 *  信息量与列表整洁；重命名输入同限 60（RRT rename 回执口径）） */
export const SESSION_TITLE_MAX = 30;

/** 标题派生（2026-11-11 起；2026-11-24 智能化）：首个非空行 → 剥行首结构噪声
 *  （markdown 标题/列表/引用/序号——「## 修复登录」「1. 先做X」这类起头不该进
 *  标题）→ 超限时在后半窗找句读/空白边界收口（比硬切更可读），找不到才硬切加
 *  省略号；空白返回 null 不派生 */
export function deriveSessionTitle(text: string): string | null {
  const firstLine = text.split('\n').map((l) => l.trim()).find((l) => l.length > 0);
  if (!firstLine) return null;
  const cleaned =
    firstLine
      .replace(/^#{1,6}\s+/, '')
      .replace(/^[-*+>•·]\s+/, '')
      .replace(/^\d{1,3}[.、)]\s*/, '')
      .trim() || firstLine;
  const chars = [...cleaned];
  if (chars.length <= SESSION_TITLE_MAX) return cleaned;
  const window = chars.slice(0, SESSION_TITLE_MAX);
  for (let i = window.length - 1; i >= Math.floor(SESSION_TITLE_MAX / 2); i -= 1) {
    if ('。！？；，、．,.!?;: '.includes(window[i])) {
      return chars.slice(0, i + 1).join('').trimEnd();
    }
  }
  return `${window.join('')}…`;
}

/** 占位标题判定：'新会话'（DDL/前端缺省）/「会话 n」（宿主缓存）/title===id
 * （bbrt 老数据落库口径）——三者均视为未命名，首条消息派生可覆盖 */
export function isPlaceholderTitle(title: string, sessionId: string): boolean {
  return !title.trim() || title === '新会话' || /^会话 \d+$/.test(title) || title === sessionId;
}

function nextKey(prefix: string): string {
  itemSeq += 1;
  return `${prefix}-${itemSeq}`;
}

/** 步数收口提示卡文案（单源：直播 stateChanged 与重开回放 turnLimit 共用——
 *  2026-12-01 步数上限软化：不再 paused 卡死，收口 idle 可回「继续」接续） */
const STEP_LIMIT_HINT = '本回合步数已尽，回复「继续」接续';

/** 输出截断提示卡文案（单源：直播 stateChanged(reason=truncated) 与重开回放 turnTruncated
 *  共用——2026-12-02：模型回复被输出长度上限截断，此前按正常完成静默收口） */
const TRUNCATED_HINT = '回复达到输出长度上限被截断，可回复「继续」让其接着写';

/** 用户中断提示卡文案（单源：直播 stateChanged(reason=user-interrupt) 与重开回放
 *  turnInterrupted 共用——2026-12-02 用户报修：点「停止」后回合静默收口，半截回复
 *  看着像正常说完，没有任何「被你停掉」的标记） */
const INTERRUPTED_HINT = '已停止：你手动中断了本轮，可继续追问';

/** 补充指令未处理提示文案（单源：直播 steer.event{dropped} 与重开回放 steerDropped 行
 *  共用——D49：停止/出错收口时仍在队列的补充被丢弃，可见丢弃优于不可见排队） */
export const steerDroppedHint = (count: number): string => `${count} 条补充指令未处理`;

/** 补充行角标文案（D49）：无 state=已受理等步界注入 / injected=已注入当前回答 /
 *  dropped=收口时被丢弃 */
export const steerPillText = (state?: 'injected' | 'dropped'): string =>
  state === 'injected' ? '已生效' : state === 'dropped' ? '未处理' : '补充';

/** 回合活跃期（D49 steer 受理口径）：此期间到达的 user.message 按补充指令受理。
 *  门控等待期（waiting_*）工作台无输入入口，IM 发来的由 RT 分流、客户端只按回执补标记 */
function isSteerStatus(status: SessionStatus | undefined): boolean {
  return status === 'running' || status === 'subagent_fanout';
}

/** 受理回执前的乐观补充标记（seq=-1 占位；回执后 settleSteerRow 回填真实序号） */
const STEER_PENDING: { seq: number } = { seq: -1 };

/** 上下文压缩提示文案（单源：直播 compactionEvent 与重开回放 compaction 行共用——
 *  2026-12-03：压缩是步间同步调用，此前完全无 UI，界面静止=「回答像断掉」观感的
 *  主构成）。2026-12-06 压缩重做后分两种方式：prune=只清理早期工具输出（不调
 *  模型、毫秒级，不发 start）/ summarize=把更早的对话整理成结构化摘要；degraded=
 *  摘要模型未响应、改用机械整理的交接摘要（此前桥层读不到这个标记，降级提示直播
 *  时永远显示不出）。没有 mode 的是 2026-12-03~05 的旧行，沿用旧文案 */
const COMPACTING_HINT = '正在压缩上下文…';

function freedTokensText(freedTokens: number): string {
  if (freedTokens >= 1000) return `释放约 ${Math.round(freedTokens / 100) / 10}k tokens`;
  if (freedTokens > 0) return `释放约 ${freedTokens} tokens`;
  return '';
}

function compactionHint(
  freedTokens: number,
  degraded: boolean,
  mode?: CompactionMode,
  degradedReason?: string,
): string {
  const freed = freedTokensText(freedTokens);
  if (degraded) {
    // 失败原因随事件与 WAL 透出（2026-12-06：此前只说「失败」，是密钥错还是超时无从判断）
    const why = degradedReason?.trim();
    const reason = why ? `：${why.length > 120 ? `${why.slice(0, 120)}…` : why}` : '';
    return `已压缩上下文（摘要模型未响应${reason}，改用机械整理的交接摘要）${freed ? `，${freed}` : ''}`;
  }
  if (mode === 'prune') return freed ? `已清理早期工具输出，${freed}` : '已整理早期工具输出';
  if (mode === 'summarize') return `已压缩上下文（更早的对话整理成摘要）${freed ? `，${freed}` : ''}`;
  return freed ? `已压缩上下文，${freed}` : '已压缩上下文';
}

/** 未决门控作废（2026-12-02 用户报修「审批/提问弹窗在停止后没有一起关闭」）：
 *  回合收口后不可能再有未决审批/提问——运行时的等待循环必先作废（cancelled）。
 *  三道保证里的前两道在此：点「停止」本地先行（运行时要等 1s 轮询才回传 cancelled，
 *  弹层应点击即关）+ 终态 stateChanged 兜底（镜像在途丢失、运行时不发事件的收口
 *  路径）；第三道=运行时镜像事件本身（permissionResponse/clarifyResponse，未决
 *  才写，幂等）。无未决条目返回原数组（引用不变不触发渲染） */
function voidPendingGates(list: StreamItem[]): StreamItem[] {
  if (!list.some((it) => (it.kind === 'permission' && it.outcome === null) || (it.kind === 'clarify' && it.answer === null))) {
    return list;
  }
  const at = Date.now();
  return list.map((it) => {
    if (it.kind === 'permission' && it.outcome === null) return { ...it, outcome: { decision: 'cancelled' as const, at } };
    if (it.kind === 'clarify' && it.answer === null) return { ...it, answer: { decision: 'cancelled' as const, answers: '', at } };
    return it;
  });
}

/** 历史条目 → 流条目（回合气泡同构渲染；key 前缀 h- 区分直播条目。
 *  工具行合成 call/result 事件（args=脱敏 JSON 串 parse——D33 §3.4 WAL 补记后
 *  重启回放工具卡保真；旧行无 args → {} 降级）；reasoning 行→思考条目、
 *  user 行 ts/turnDoneAt 透传（折叠统计行冻结用时回放，旧行缺省 0/undefined） */
function historyToStreamItem(sid: string, it: HistoryItem, i: number): StreamItem | null {
  switch (it.kind) {
    case 'user':
      return { kind: 'user', key: `h-u${i}`, text: it.text, ts: it.ts ?? 0, turnDoneAt: it.turnDoneAt, attachments: it.attachments, llmCalls: it.llmCalls, steer: it.steer, source: it.source };
    // 补充指令丢弃提示（D49）：重开回放与直播 steer.event{dropped} 同文案单源
    case 'steerDropped':
      return { kind: 'system', key: `h-sd${i}`, text: steerDroppedHint(it.count) };
    case 'assistant':
      return { kind: 'agentText', key: `h-a${i}`, text: it.text, streaming: false };
    case 'reasoning':
      return { kind: 'reasoning', key: `h-r${i}`, text: it.text, streaming: false };
    case 'error':
      // 回合级信息随行带回（2026-12-02）：错误终止了回合时收尾卡带重试入口；
      // detail 键名两种形态都认（历史回执 camelCase 原样透传）
      return {
        kind: 'error',
        key: `h-e${i}`,
        code: it.code,
        message: it.message,
        fatal: it.fatal,
        turn: it.turn,
        detail: parseErrorDetail(it.detail),
      };
    case 'turnTruncated':
      return { kind: 'system', key: `h-t${i}`, text: TRUNCATED_HINT };
    case 'turnLimit':
      // 步数收口提示卡（2026-12-01 软化）：重开回放与直播同文案（STEP_LIMIT_HINT 单源）
      return { kind: 'system', key: `h-l${i}`, text: STEP_LIMIT_HINT };
    case 'turnInterrupted':
      // 用户中断提示（2026-12-02）：重开回放与直播同文案（INTERRUPTED_HINT 单源）
      return { kind: 'system', key: `h-i${i}`, text: INTERRUPTED_HINT, reason: 'user-interrupt' };
    case 'compaction':
      // 压缩完成灰条（2026-12-03）：重开回放与直播 done 同文案（compactionHint 单源）；
      // 摘要正文随行（2026-12-06），灰条上可展开查看
      return {
        kind: 'system',
        key: `h-c${i}`,
        text: compactionHint(it.freedTokens, it.degraded, it.mode, it.degradedReason),
        summary: it.summary,
      };
    case 'hook':
      // D50 hook 执行行：不投影进聊天流（用户拍板「很难看」——主流只留回合内容）；
      // 数据仍在 WAL，需要时经 run.history / devlog 查
      return null;
    case 'tool':
      return {
        kind: 'tool',
        key: `t-${it.callId}`,
        call: {
          type: 'toolCall',
          sessionId: sid,
          callId: it.callId,
          tool: it.tool,
          args: parseToolArgs(it.args),
          // risk/exitCode/durationMs/blockedCode/truncated=2026-12-12 run.history
          // 投影随行（子 agent 过程流回放与直播同保真）；会话历史行缺省降级
          risk: it.risk ?? 'low',
          parallel: false,
          source: 'self',
        },
        result:
          it.ok === undefined
            ? undefined
            : {
                type: 'toolResult',
                sessionId: sid,
                callId: it.callId,
                ok: it.ok,
                summary: it.summary ?? '',
                truncated: it.truncated === true,
                exitCode: it.exitCode,
                durationMs: it.durationMs,
                blocked:
                  it.blockedCode !== undefined
                    ? { code: it.blockedCode, rule: `sandbox-${it.blockedCode}`, kind: 'rule' as const }
                    : undefined,
              },
      };
  }
}

/** 会话行打点：刷 updatedAt 并把行提到列表头（2026-12-02 用户报障「agent 有新
 *  消息的会话不上浮，列表不是动态排序」）。sessions 数组不变式=最近活动在前：
 *  与桥层 listSessions 的 updated_at 倒序、createSession/pullSessions 的置顶
 *  同口径——此前只刷时间不换位，顺序冻结在拉取时刻。调用点（发消息/回合状态
 *  迁移/改名/切档/结束）与壳侧 updated_at 刷新时机一一对应，提位口径随之对齐 */
function touchSession(sessions: AgentSessionMeta[], sessionId: string, patch: Partial<AgentSessionMeta>): AgentSessionMeta[] {
  const idx = sessions.findIndex((s) => s.id === sessionId);
  if (idx < 0) return sessions;
  const touched = { ...sessions[idx], ...patch, updatedAt: Date.now() };
  return idx === 0
    ? [touched, ...sessions.slice(1)]
    : [touched, ...sessions.slice(0, idx), ...sessions.slice(idx + 1)];
}

// ---- 列表按最近活动重排（2026-12-19 用户口径：某会话有最新 agent 消息应上浮，
// 但不能每条消息实时换位——流式期间秒级重排会让正在点的行跳走）----
// 口径：30s 节流窗口。窗口内的流式活动（delta flush / stream.done）只记进
// activityAtBySession（模块级表，不写 store——sessions 引用保持稳定，左栏 memo
// 在流式期间照常跳过重渲）；窗口到期由下一次活动触发一次稳定重排（updatedAt
// 新者在前、时间相等保持原序），顺带把窗口内活动回填进行 updatedAt（行末时间
// 与后续排序的单源）。即时换位调用点（发消息/状态迁移/改名）行为不变。
const RESORT_INTERVAL_MS = 30_000;
/** 节流窗口（可经 setResortIntervalForTest 注入短窗口——走查夹具不等 30s 真实钟；
 *  注入时同步把窗口基线拉到当下，夹具从注入时刻起算，不受此前活动影响） */
let resortIntervalMs = RESORT_INTERVAL_MS;
let lastResortAt = 0;
/** 节流窗口内各会话最近一次流式活动时刻（重排即清空） */
const activityAtBySession = new Map<string, number>();
/** 窗口内活动后的到期兜底：活动落在窗口内且随后静默时，到期仍要补一次重排，
 *  否则该次上浮要等下一次任意活动才兑现 */
let resortTimer: ReturnType<typeof setTimeout> | null = null;

/** 记一笔流式活动：窗口已过期=立即重排；窗口内=记表+安排到期兜底（不换位）。
 *  delta flush 的记表在 flushDeltaBuffer 内做（那里才知道各 sid），此处只管节流判定 */
function noteSessionActivity(): void {
  const now = Date.now();
  if (now - lastResortAt >= resortIntervalMs) {
    resortSessions();
    return;
  }
  if (!resortTimer) {
    resortTimer = setTimeout(() => {
      resortTimer = null;
      resortSessions();
    }, lastResortAt + resortIntervalMs - now);
  }
}

/** 稳定重排：有效活动时刻 = updatedAt 与窗口内流式活动取较新。仅当确有行的
 *  有效时刻比它前面的行新（顺序真的过期）才换 store 引用并回填 updatedAt，
 *  常态零重渲 */
function resortSessions(): void {
  lastResortAt = Date.now();
  if (resortTimer) {
    clearTimeout(resortTimer);
    resortTimer = null;
  }
  useAgentStore.setState((s) => {
    const act = (m: AgentSessionMeta) => Math.max(m.updatedAt, activityAtBySession.get(m.id) ?? 0);
    let stale = false;
    for (let i = 1; i < s.sessions.length; i += 1) {
      if (act(s.sessions[i]) > act(s.sessions[i - 1])) {
        stale = true;
        break;
      }
    }
    if (!stale) return s;
    const sessions = [...s.sessions]
      .sort((a, b) => act(b) - act(a))
      .map((m) => (activityAtBySession.has(m.id) ? { ...m, updatedAt: act(m) } : m));
    return { sessions };
  });
  activityAtBySession.clear();
}

/** 仅走查夹具用：注入短节流窗口并把窗口基线拉到当下（真实应用恒 30s），测完须还原 */
export function setResortIntervalForTest(ms: number): void {
  resortIntervalMs = ms;
  lastResortAt = Date.now();
  if (resortTimer) {
    clearTimeout(resortTimer);
    resortTimer = null;
  }
  activityAtBySession.clear();
}

/** 追加/合并流式增量：尾部同 channel 且未闭合 → 拼接；切换 channel 时闭合上一段（如 reasoning→正文） */
function appendDelta(items: StreamItem[], channel: 'text' | 'reasoning', delta: string, done: boolean): StreamItem[] {
  const kind = channel === 'reasoning' ? 'reasoning' : 'agentText';
  const last = items[items.length - 1];
  if (last && last.kind === kind && last.streaming) {
    const next = [...items];
    next[next.length - 1] = { ...last, text: last.text + delta, streaming: !done };
    return next;
  }
  // 正文开始 → 闭合仍在流式中的思考摘要（或反之）
  const closed = items.map((it) =>
    (it.kind === 'agentText' || it.kind === 'reasoning') && it.kind !== kind && it.streaming ? { ...it, streaming: false } : it,
  );
  return [...closed, { kind, key: nextKey(kind), text: delta, streaming: !done }];
}

/** 关闭尾部未闭合的流式条目（stream.done） */
function closeStreaming(items: StreamItem[]): StreamItem[] {
  const last = items[items.length - 1];
  if (last && (last.kind === 'agentText' || last.kind === 'reasoning') && last.streaming) {
    const next = [...items];
    next[next.length - 1] = { ...last, streaming: false };
    return next;
  }
  return items;
}

/** 本回合 LLM 调用计数 +1（stream.done=一次模型响应完成）：记在最后一个 user 条目
 *  上（回合级属性，与 turnDoneAt 同款挂法）。流里没有 user 条目（外部驱动回合、
 *  补行尚未到达）返回原数组不挂账。补充行（D49 steer）是回合内条目不算「回合的
 *  user」——补充后模型多跑的调用仍记在原提问行 */
function bumpLlmCalls(items: StreamItem[]): StreamItem[] {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const it = items[i];
    if (it.kind === 'user' && !it.steer) {
      const next = [...items];
      next[i] = { ...it, llmCalls: (it.llmCalls ?? 0) + 1 };
      return next;
    }
  }
  return items;
}

/** 回合内重试（stream.retry{reset}，2026-12-02）：丢弃失败那次已流出的本步文本段。
 *  尾部连续的正文/思考条目即本步——上一步的正文之后必跟其工具条目（回合能继续
 *  到这一步说明上一步发了工具调用）；模型历史里本就没有半截内容，重试成功后两侧一致 */
function dropTrailingText(items: StreamItem[]): StreamItem[] {
  let end = items.length;
  while (end > 0 && (items[end - 1].kind === 'agentText' || items[end - 1].kind === 'reasoning')) end -= 1;
  return end === items.length ? items : items.slice(0, end);
}

/** 回合收口打点（2026-11-11）：终态 stateChanged 时给最后一个 user 条目盖
 *  turnDoneAt（覆盖式，终值=最后收口时刻）。补充行（D49 steer）不算——打最后一个
 *  **非补充** user，回合用时/LLM 调用数不被补充行重置。无 user 条目（纯事件流）不动 */
function stampTurnDone(streams: Record<string, StreamItem[]>, sessionId: string): Record<string, StreamItem[]> {
  const list = streams[sessionId];
  if (!list) return streams;
  for (let i = list.length - 1; i >= 0; i -= 1) {
    const it = list[i];
    if (it.kind === 'user' && !it.steer) {
      const next = [...list];
      next[i] = { ...it, turnDoneAt: Date.now() };
      return { ...streams, [sessionId]: next };
    }
  }
  return streams;
}

// ---- 外部来源会话补发现（2026-11-27 用户报障：Claude Code/CLI 调用后会话重启 App 才出现）----
// 会话列表只在 init 拉一次，此后仅前端自己的 createSession 往列表加行。外部智能体
// （A2A/MCP）、bbc ask CLI、定时任务都在壳侧 host.start_session 建会话——前端无创建
// 参与，也没有创建通知（session.ready 回执被泵按 reply_to 收走）→ 列表要等重启才
// 出现这些会话。不加新事件：它们的后续事件照常经 agent://event 到达，「列表不认识
// 的 sessionId 来了事件」即列表已过期的信号 → 拉一次列表补行。
// 流同理：user.message 没有事件镜像、也没人乐观上屏，外部驱动回合的提问行要从 WAL
// 历史补（回合开始的 session.state running 之后 RT 立即写 user.text，见
// loop_runner run_turn_with；拉取往返远早于首个流式增量）。

/** 拉取在途收到的未知会话事件补丁（sid → 最新状态）：拉取快照可能早于这些事件，
 *  合并后回放到新行上，否则新行停在快照时的旧状态（如已收口 idle 仍显运行中） */
const lateSessionPatches = new Map<string, Partial<AgentSessionMeta>>();
let sessionsPullInFlight = false;
let sessionsPullDirty = false;
/** 本地发起、尚未见到 running 的回合（sendText/sendTextTo 登记，stateChanged
 *  running 消费）：提问行已乐观上屏，回合开始的对账拉历史（整段 WAL）直接跳过 */
const localTurns = new Set<string>();
// D57 v6 §2.2：当前处于后台回合的会话（RT `session.turn.scope` 置位，回合收口清除）——
// 这些会话的流事件一律不落端内（巡检/到期/回报轮用户不该看到）
const bgTurns = new Set<string>();

/** 拉会话列表补行：合并式——只加本地没有的行（置顶），不动既有行（保留本地乐观态）。
 *  在途又有未知会话事件 → 本轮结束后再补一轮；失败静默（下一个未知会话事件/init
 *  重入会再试）。返回本轮是否拉到列表 */
async function pullSessions(): Promise<boolean> {
  if (sessionsPullInFlight) {
    sessionsPullDirty = true;
    return false;
  }
  sessionsPullInFlight = true;
  let ok = false;
  try {
    do {
      sessionsPullDirty = false;
      try {
        const fetched = await bridge.listSessions();
        ok = true;
        useAgentStore.setState((s) => {
          const known = new Set(s.sessions.map((x) => x.id));
          const added = fetched.filter((m) => !known.has(m.id)).map((m) => {
            const patch = lateSessionPatches.get(m.id);
            return patch ? { ...m, ...patch } : m;
          });
          return added.length > 0 ? { sessions: [...added, ...s.sessions] } : s;
        });
      } catch {
        /* 拉取失败静默：下一个未知会话事件 / init 重入会再补 */
      }
      // 补丁只对本轮快照有意义，不留到下一轮
      lateSessionPatches.clear();
    } while (sessionsPullDirty);
  } finally {
    sessionsPullInFlight = false;
  }
  return ok;
}

function noteUnknownSession(event: AgentEvent): void {
  if (event.type === 'stateChanged') {
    lateSessionPatches.set(event.sessionId, { status: event.state });
  } else if (event.type === 'sessionEnded') {
    lateSessionPatches.set(event.sessionId, { status: 'ended', endedAt: Date.now(), summary: event.summary });
  }
  void pullSessions();
}

/** 发送被拒的乐观提问行撤回（2026-12-23 真机「发文件给 agent 毫无反应」：壳侧
 *  agent_input 校验失败（附件不存在/非普通文件/RT 拒收）时此前只 delete localTurns
 *  再外抛——工作台两处调用点都是 `void sendText()` 不接 Promise，异常成 unhandled
 *  rejection，用户看到自己的消息挂在流里却永远没有回复、也没有任何报错）。
 *  撤掉乐观行（消息没发出去不该留在流里）+ 落一条系统行把原因显示出来；异常继续
 *  外抛，Composer 快照还原草稿（文字与附件回输入框） */
function withdrawRejectedMessage(sid: string, optimisticKey: string, err: unknown): void {
  const detail = err instanceof Error ? err.message : String(err);
  useAgentStore.setState((s) => ({
    streams: {
      ...s.streams,
      [sid]: [
        ...(s.streams[sid] ?? []).filter((it) => it.key !== optimisticKey),
        { kind: 'system' as const, key: nextKey('sys'), text: `发送失败：${detail}` },
      ],
    },
  }));
}

/** 受理回执回写乐观提问行（D49 steer）：mode=steer → 标为补充行并回填 seq（预判未命中
 *  ——IM 门控等待期发送、会话行状态滞后——也在此补标记）；mode=turn → 去掉预判的
 *  补充标记（回合恰好结束，成了新回合）。行已不在流里（被拒撤回）不动 */
function settleSteerRow(sid: string, optimisticKey: string, res: SendResult): void {
  useAgentStore.setState((s) => {
    const list = s.streams[sid];
    const idx = list ? list.findIndex((it) => it.key === optimisticKey) : -1;
    if (!list || idx < 0) return s;
    const it = list[idx];
    if (it.kind !== 'user') return s;
    const next = [...list];
    if (res.mode === 'steer') {
      next[idx] = { ...it, steer: { seq: res.seq } };
    } else if (it.steer) {
      const plain = { ...it };
      delete plain.steer;
      next[idx] = plain;
    }
    return next[idx] === it ? s : { streams: { ...s.streams, [sid]: next } };
  });
  // 补充不触发 running：登记留着会让下一个外部驱动回合的提问行对账被误跳过
  if (res.mode === 'steer') localTurns.delete(sid);
}

/** 回合开始对账提问气泡：外部驱动回合（外部智能体/CLI/定时任务，含对既有会话的
 *  续聊）流里没有本轮 user 行 → 按 WAL 历史的 user 行数补齐尾部差额（本地发送路径
 *  已乐观上屏，行数相等即无操作）。流尚未初始化（从未打开/刚补发现的外部会话）先走
 *  整段历史回填；回填被抢先落流的直播项顶掉时，对账仍把提问行补到流首 */
async function backfillTurnUserLine(sid: string): Promise<void> {
  const st = useAgentStore.getState();
  // 回合开始时的流尾位置：拉取往返期间本轮直播项若已抢先落流，提问行仍插在其前
  const anchor = (st.streams[sid] ?? []).length;
  if (!st.historyLoadedBySession[sid] && anchor === 0) await st.loadHistoryIfEmpty(sid);
  let items: HistoryItem[];
  try {
    items = (await bridge.loadHistory(sid)).items;
  } catch {
    return; // 历史拉取失败不阻断直播（缺提问行，重开会话由历史回放补上）
  }
  const userRows = items.filter((it): it is Extract<HistoryItem, { kind: 'user' }> => it.kind === 'user');
  useAgentStore.setState((s) => {
    const list = s.streams[sid] ?? [];
    const missing = userRows.slice(list.filter((it) => it.kind === 'user').length);
    if (missing.length === 0) return s;
    const at = Math.min(anchor, list.length);
    const lines: StreamItem[] = missing.map((it) => ({
      kind: 'user',
      key: nextKey('u'),
      text: it.text,
      ts: it.ts ?? 0,
      turnDoneAt: it.turnDoneAt,
      attachments: it.attachments,
      // 补行前的调用次数从 WAL 快照带出（此前 stream.done 因流里没有 user 条目未挂账），
      // 补行后的继续由 stream.done 累加
      llmCalls: it.llmCalls,
      steer: it.steer,
      source: it.source,
    }));
    return { streams: { ...s.streams, [sid]: [...list.slice(0, at), ...lines, ...list.slice(at)] } };
  });
}

/** 本地会话状态清理（2026-12-28 抽出：deleteSession / cleanupSessions 共用）：
 *  把 ids 从会话表、各会话索引表、流、右坞 tab、草稿、未读与活动会话里摘掉 */
function pruneSessionsLocal(s: AgentState, ids: Set<string>): Partial<AgentState> {
  // key 缺省=sid（各会话索引表）；草稿表键带前缀，单独清
  const prune = <T extends Record<string, unknown>>(rec: T): T => {
    const next = { ...rec };
    for (const id of ids) delete next[id];
    return next;
  };
  const drafts = { ...s.drafts };
  for (const id of ids) delete drafts[draftKeyForSession(id)];
  return {
    sessions: s.sessions.filter((x) => !ids.has(x.id)),
    streams: prune(s.streams),
    modelBySession: prune(s.modelBySession),
    usageBySession: prune(s.usageBySession),
    usageTotalsBySession: prune(s.usageTotalsBySession),
    runsBySession: prune(s.runsBySession),
    historyLoadedBySession: prune(s.historyLoadedBySession),
    dockActiveBySession: prune(s.dockActiveBySession),
    unreadBySession: prune(s.unreadBySession),
    // 只清归属这些会话的 tab；插件视图不属于任何会话，留着（D45 §5.3）
    dockTabs: s.dockTabs.filter((t) => t.type === 'plugin' || !t.sessionId || !ids.has(t.sessionId)),
    // 未发出的输入草稿随会话一并清（键前缀 session:；新建页草稿不动）
    drafts,
    // 消息编辑态指向被删会话时一并清（2026-12-03）
    editTarget: s.editTarget && ids.has(s.editTarget.sessionId) ? null : s.editTarget,
    activeSessionId: s.activeSessionId && ids.has(s.activeSessionId) ? null : s.activeSessionId,
  };
}

export const useAgentStore = create<AgentState>((set, get) => ({
  bridgeKind: bridge.kind,
  ready: false,

  sessions: [],
  sessionsLoading: false,
  sessionsError: null,
  createError: null,
  activeSessionId: null,
  viewingSessionId: null,
  unreadBySession: readUnread(),

  streams: {},
  historyLoadedBySession: {},
  modelBySession: {},
  providers: undefined,
  defaultModel: null,
  usageBySession: {},
  usageTotalsBySession: {},
  runsBySession: {},
  thinkLevel: initialModelPref.think,
  modelPref: initialModelPref.model,
  modelContextOverrides: readModelContextOverrides(),
  sideStreams: {},
  dockTabs: [],
  dockActiveBySession: {},
  dockCollapsed: readDockCollapsed(),
  dockPickerOpen: false,
  drafts: {},
  editTarget: null,

  workspaces: [],
  workspacesLoading: false,

  patchDraft: (key, patch) =>
    set((s) => {
      const prev = s.drafts[key];
      const base = prev ?? EMPTY_DRAFT;
      const merged: ComposerDraft = { ...base, ...(typeof patch === 'function' ? patch(base) : patch) };
      // 三个字段都没变 → 不产生新状态（删不存在的附件、清空已是空的文字）
      if (prev && prev.text === merged.text && sameAttachments(prev.attachments, merged.attachments) && prev.mode === merged.mode) return s;
      const drafts = { ...s.drafts };
      if (isEmptyDraft(merged)) delete drafts[key];
      else drafts[key] = merged;
      return { drafts };
    }),

  clearDraft: (key) =>
    set((s) => {
      if (!(key in s.drafts)) return s;
      const drafts = { ...s.drafts };
      delete drafts[key];
      return { drafts };
    }),


  init: async () => {
    // 事件订阅只装一次（App 挂载已兜底注册；此处幂等）
    ensureAgentEventSubscribed();
    if (get().sessionsLoading) return;
    // 已就绪的重入（错误态「重试」/进工作台/进聊天页预取）= 静默补行：只加本地没有的
    // 会话（外部来源会话的事件窗口期漏掉的在此兜底），拉到列表即清错误态
    if (get().ready) {
      void pullSessions().then((ok) => {
        if (ok) set({ sessionsError: null });
      });
      return;
    }

    set({ sessionsLoading: true, sessionsError: null });
    try {
      const sessions = await bridge.listSessions();
      set({ sessions, sessionsLoading: false, ready: true, unreadBySession: reconcileUnread(get().unreadBySession, sessions) });
    } catch (err) {
      set({ sessionsLoading: false, sessionsError: err instanceof Error ? err.message : '会话列表加载失败', ready: true });
    }
    // D19 项目登记表（左栏项目区数据源；失败静默——会话 workspace 路径兜底展示）
    void get().loadWorkspaces();
  },

  selectSession: (sessionId) => {
    set({ activeSessionId: sessionId });
    // 打开即已读：未读表摘除并落盘（无该条则不写盘）
    if (sessionId && get().unreadBySession[sessionId] !== undefined) {
      const next = { ...get().unreadBySession };
      delete next[sessionId];
      persistUnread(next);
      set({ unreadBySession: next });
    }
    // 打开会话即加载历史（本进程无流时；含 IM embedded 同一会话的跨端记录）
    if (sessionId) void get().loadHistoryIfEmpty(sessionId);
  },

  setViewingSession: (sessionId) => set({ viewingSessionId: sessionId }),

  loadHistoryIfEmpty: async (sid) => {
    if (!sid || (get().streams[sid] ?? []).length > 0) return;
    let res: HistoryLoadResult;
    try {
      res = await bridge.loadHistory(sid);
    } catch {
      // 历史加载失败不阻断（直播照常；空态=无历史）——同样置「已回填」，
      // 工作台据此出居中输入框可继续输入，而非一直停在加载态
      set((s) => ({ historyLoadedBySession: { ...s.historyLoadedBySession, [sid]: true } }));
      return;
    }
    // 拉取期间可能已有新事件（乐观上屏/直播）→ 仅在仍为空时回填；
    // D36：WAL 最后一条用量一并回填（重启后输入框状态条恢复）；
    // 2026-12-03：会话累计用量同源回填（「缓存」会话平均重启恢复）
    set((s) => ({
      historyLoadedBySession: { ...s.historyLoadedBySession, [sid]: true },
      ...((s.streams[sid] ?? []).length > 0
        ? {}
        : {
            streams: { ...s.streams, [sid]: res.items.map((it, i) => historyToStreamItem(sid, it, i)).filter((x): x is StreamItem => x != null) },
            ...(res.usage ? { usageBySession: { ...s.usageBySession, [sid]: res.usage } } : {}),
            ...(res.totals ? { usageTotalsBySession: { ...s.usageTotalsBySession, [sid]: res.totals } } : {}),
          }),
    }));
    // 重开旧会话：按最后一条用量的上游回报名解析并通报。此时 runtime 尚未装载该
    // 会话（首条消息才触发复活）——通报先记在待套用表；回报名若属于切模型之前的
    // 上一个模型，runtime 按事件先后不采
    syncContextWindow(sid, { modelOverride: get().modelBySession[sid], upstreamModel: res.usage?.model });
  },

  setThinkLevel: (level) => {
    set({ thinkLevel: level });
    persistModelPref(get().modelPref, level);
  },

  setModelPref: (model) => {
    set({ modelPref: model });
    persistModelPref(model, get().thinkLevel);
  },

  setModelContextOverride: (modelId, tokens) => {
    const key = modelId.trim().toLowerCase();
    if (!key) return;
    set((s) => {
      const next = { ...s.modelContextOverrides };
      if (tokens === null || !Number.isFinite(tokens) || tokens <= 0) delete next[key];
      else next[key] = Math.round(tokens);
      persistModelContextOverrides(next);
      return { modelContextOverrides: next };
    });
    // 已通报的窗口作废；当前会话按新值重报（默认档会话等下一次 stream.done 带上游
    // 回报名再报——手里的回报名未必出自当前模型）
    contextWindowSent.clear();
    const sid = get().activeSessionId;
    if (sid) syncContextWindow(sid, { modelOverride: get().modelBySession[sid] });
  },

  createSession: async (opts) => {
    // D19：workspace 缺省=日常对话（空串，无工作目录——文件/命令类工具不可用，
    // 记忆恒用户级）；项目会话由 openProject 传入目录。
    // model 三态（2026-11-26 单档化，取代原 settings.ai_default 服务端默认模型）：
    // 缺省=跟随本地常用模型（直达引用建会话前校验，失效回退默认并改写偏好）/
    // null=显式默认模型 / 字符串=直达引用（调用方保证来自本机供应商清单）
    let model: string | undefined;
    if (typeof opts?.model === 'string') {
      model = opts.model;
    } else if (opts?.model === undefined) {
      // 清单未加载先拉一次（本机 IPC，毫秒级）——失效判定要有清单才下得了结论
      if (!get().providers) await get().loadProviders();
      const remembered = resolveRememberedModel(get().modelPref, get().providers);
      if (remembered === undefined && get().modelPref !== DEFAULT_MODEL_KEY) set({ modelPref: DEFAULT_MODEL_KEY });
      model = remembered;
    }
    // title 可选初始标题（IM embedded 来源名）；缺省=占位，首条消息后自动派生
    // origin 场景来源（2026-11-23）：embedded 会话带 IM 来源，runtime 注入场景段
    // mode 权限档：缺省=默认档自主（工作台与 IM embedded 日常对话均走缺省，
    // 2026-12-01 起 embedded 不再固定 ask）
    const meta = await bridge.startSession(opts?.workspace ?? '', opts?.mode ?? DEFAULT_PERMISSION_MODE, model, opts?.title, opts?.origin);
    set((s) => ({
      createError: null,
      // 同 id 去重：session.ready 的 UNT 镜像若先于本命令返回到达，会按未知会话
      // 触发外部来源补行（noteUnknownSession），此处以本地投影为准合并
      sessions: [meta, ...s.sessions.filter((x) => x.id !== meta.id)],
      activeSessionId: meta.id,
      modelBySession: { ...s.modelBySession, [meta.id]: meta.modelOverride ?? DEFAULT_MODEL_KEY },
      // 新建即无历史：直接置已回填（工作台进会话首帧即居中输入框，不经加载态）
      historyLoadedBySession: { ...s.historyLoadedBySession, [meta.id]: true },
    }));
    // 直达引用的模型窗口建会话即通报；默认档要等首个响应里的上游回报名
    syncContextWindow(meta.id, { modelOverride: meta.modelOverride });
    return meta;
  },

  renameSessionTitle: async (sid, title) => {
    const t = title.trim();
    if (!t) return;
    try {
      const finalTitle = await bridge.renameSession(sid, t);
      set((s) => ({ sessions: touchSession(s.sessions, sid, { title: finalTitle || t }) }));
    } catch {
      // 桥失败本地先行（同标题派生口径：下次 listSessions 由库内真值校正）
      set((s) => ({ sessions: touchSession(s.sessions, sid, { title: t }) }));
    }
  },

  deleteSession: async (sid) => {
    await bridge.deleteSession(sid);
    set((s) => pruneSessionsLocal(s, new Set([sid])));
    // 未读表落盘在 set 外（prune 结果只在 store 内；无该条时写回同内容，无害）
    persistUnread(useAgentStore.getState().unreadBySession);
  },

  cleanupSessions: async (sids) => {
    const res = await bridge.cleanupSessions(sids);
    if (res.deleted.length > 0) {
      set((s) => pruneSessionsLocal(s, new Set(res.deleted)));
      persistUnread(useAgentStore.getState().unreadBySession);
    }
    return res;
  },

  startSession: async (mode, model) => {
    await get().createSession({ mode, model });
  },

  sendTextTo: async (sid, text, attachments, localQId) => {
    // 仅附件无文字也发送（attachments-only；text 传空串——RT 侧占位提示模型）
    if (!sid || (!text.trim() && !(attachments ?? []).length)) return;
    const wasFirst = !(get().streams[sid] ?? []).some((it) => it.kind === 'user');
    // 乐观上屏（与 sendText 同款；embedded 会话在 im 聊天卡消费，工作台打开时同样可见）
    // origin=im：EmbeddedAgentSync 只落流聊天页发起的回合（工作台发起不进 IM 消息流）
    // 本地回合登记（回合开始的提问行对账据此跳过）；IPC 失败作废。
    // 会话活跃期预判为补充行（D49 steer；受理回执为准，见 settleSteerRow）
    const optimisticKey = nextKey('u');
    const steer = isSteerStatus(get().sessions.find((m) => m.id === sid)?.status);
    set((s) => ({
      streams: { ...s.streams, [sid]: [...(s.streams[sid] ?? []), { kind: 'user', key: optimisticKey, text, ts: Date.now(), origin: 'im', attachments, localQId, ...(steer ? { steer: STEER_PENDING } : {}) }] },
      sessions: touchSession(s.sessions, sid, {}),
    }));
    localTurns.add(sid);
    let res: SendResult;
    try {
      res = await bridge.sendMessage(sid, text, get().thinkLevel, attachments);
    } catch (err) {
      localTurns.delete(sid);
      withdrawRejectedMessage(sid, optimisticKey, err);
      throw err;
    }
    settleSteerRow(sid, optimisticKey, res);
    // 首条用户消息自动命名（2026-11-11：标题以用户所问为准，对齐 zcode 感觉）。
    // 仅占位标题会话（'新会话'/'会话 n'/老数据 title=session_id）——embedded
    // 来源名等显式标题不被覆盖。失败静默（标题为辅链路，不阻断消息）。
    // 引用块剥离（2026-12-01）：标题取用户问题本身，不带 [引用消息…] 标记前缀
    if (wasFirst) void get().deriveTitleIfPlaceholder(sid, splitQuoteBlock(text).question);
    return res.mode;
  },

  sendExternalEvent: async (sid, text) => {
    if (!sid || !text.trim()) return { ok: true, mode: 'turn' };
    const wasFirst = !(get().streams[sid] ?? []).some((it) => it.kind === 'user');
    // 外部事件不上屏用户气泡；但首条仍要派生标题（会话由归属表建好后标题是对象名，
    // 这里是兜底）。新回合才登记 localTurns（steer 不算回合）
    const res = await bridge.sendMessage(sid, text, get().thinkLevel, undefined, 'external');
    if (res.mode === 'turn') {
      localTurns.add(sid);
      if (wasFirst) void get().deriveTitleIfPlaceholder(sid, text.slice(0, 60));
      set((s) => ({ sessions: touchSession(s.sessions, sid, {}) }));
    }
    return res;
  },

  sendText: async (text, attachments) => {
    const sid = get().activeSessionId;
    if (!sid || (!text.trim() && !(attachments ?? []).length)) return;
    const wasFirst = !(get().streams[sid] ?? []).some((it) => it.kind === 'user');
    // 乐观上屏（D08：agent_input 发送后 UI 乐观追加）；origin=workbench 不落 IM 卡；
    // 附件随条目上屏（气泡附件段；历史回放从 WAL attachments 同构渲染）。
    // 会话活跃期预判为补充行（D49 steer；受理回执为准，见 settleSteerRow）
    const optimisticKey = nextKey('u');
    const steer = isSteerStatus(get().sessions.find((m) => m.id === sid)?.status);
    set((s) => ({
      streams: { ...s.streams, [sid]: [...(s.streams[sid] ?? []), { kind: 'user', key: optimisticKey, text, ts: Date.now(), origin: 'workbench', attachments, ...(steer ? { steer: STEER_PENDING } : {}) }] },
      sessions: touchSession(s.sessions, sid, {}),
    }));
    localTurns.add(sid);
    let res: SendResult;
    try {
      res = await bridge.sendMessage(sid, text, get().thinkLevel, attachments);
    } catch (err) {
      localTurns.delete(sid);
      withdrawRejectedMessage(sid, optimisticKey, err);
      throw err;
    }
    settleSteerRow(sid, optimisticKey, res);
    if (wasFirst) void get().deriveTitleIfPlaceholder(sid, splitQuoteBlock(text).question);
    return res.mode;
  },

  sendEvolutionChat: async (workspaceId, sid, text, attachments) => {
    if (!text.trim() && !(attachments ?? []).length) return;
    if (!sid) {
      // 常驻会话尚未建立（项目还没跑过任何一轮）：没有可乐观上屏的流，等回合起来回填
      const res = await evolutionChat(workspaceId, text, attachments);
      return res.mode;
    }
    // 乐观上屏（同 sendText）；回合活跃期预判为补充行（D49 steer；以壳回执为准）
    const optimisticKey = nextKey('u');
    const steer = isSteerStatus(get().sessions.find((m) => m.id === sid)?.status);
    set((s) => ({
      streams: { ...s.streams, [sid]: [...(s.streams[sid] ?? []), { kind: 'user', key: optimisticKey, text, ts: Date.now(), origin: 'workbench', attachments, ...(steer ? { steer: STEER_PENDING } : {}) }] },
      sessions: touchSession(s.sessions, sid, {}),
    }));
    localTurns.add(sid);
    let res: Awaited<ReturnType<typeof evolutionChat>>;
    try {
      res = await evolutionChat(workspaceId, text, attachments);
    } catch (err) {
      localTurns.delete(sid);
      withdrawRejectedMessage(sid, optimisticKey, err);
      throw err;
    }
    // 受理回写乐观行：steer=补充行；queued=排队（气泡出「排队中」pil）；turn=普通行
    //（后台轮收口后起的 chat 轮在 WAL 里的 user 行由历史回填按行数对账——行已在流里
    // 不会重复）
    set((s) => {
      const list = s.streams[sid];
      const idx = list ? list.findIndex((it) => it.key === optimisticKey) : -1;
      if (!list || idx < 0) return s;
      const it = list[idx];
      if (it.kind !== 'user') return s;
      const next = [...list];
      if (res.mode === 'steer') {
        next[idx] = { ...it, steer: it.steer ?? { seq: -1 } };
      } else {
        const plain = { ...it };
        delete plain.steer;
        if (res.mode === 'queued') plain.queued = true;
        next[idx] = plain;
      }
      return { streams: { ...s.streams, [sid]: next } };
    });
    // 补充不触发 running：登记不消费会误跳过后面的提问行对账
    if (res.mode === 'steer') localTurns.delete(sid);
    return res.mode;
  },

  startEditMessage: (sid, item) => {
    const key = draftKeyForSession(sid);
    // 整份替换（清空后填充）：文字+附件都以被编辑消息为准，原草稿作废；
    // mode 草稿（新建页随行档位）不属于本键，原样保留
    set((s) => ({
      drafts: { ...s.drafts, [key]: { text: item.text, attachments: item.attachments ?? [], mode: s.drafts[key]?.mode } },
      editTarget: { sessionId: sid, userKey: item.key, text: item.text },
    }));
  },

  cancelEditMessage: () => set({ editTarget: null }),

  submitEdit: async (sid, text, attachments) => {
    const target = get().editTarget;
    if (!target || target.sessionId !== sid) return false;
    const items = get().streams[sid] ?? [];
    const idx = items.findIndex((it) => it.kind === 'user' && it.key === target.userKey);
    if (idx < 0) {
      // 目标条目已不在（其它操作清过流）：退出编辑态，按普通发送处理
      set({ editTarget: null });
      return false;
    }
    const targetItem = items[idx];
    if (targetItem.kind !== 'user') return false;
    // WAL 侧定位：第 ordinal 条 user.text（流与 WAL 1:1，expectText 校验兜漂移）
    const ordinal = items.filter((it) => it.kind === 'user').findIndex((it) => it.key === target.userKey);
    let rollbackUsage: RollbackUsage | undefined;
    try {
      // RT 物理删 WAL（含其后全部回答）+ 重建内存历史；命令同步回路，回执即刷新信号
      rollbackUsage = await bridge.rollbackMessage(sid, ordinal, target.text);
    } catch (err) {
      // 回退失败（回合进行中 8002/消息已变化 8003 等）：编辑态清场，提示行走
      // resumeTurn 同款系统行；草稿由 Composer 快照还原
      const message = err instanceof Error ? err.message : String(err);
      set((s) => ({
        editTarget: null,
        streams: { ...s.streams, [sid]: [...(s.streams[sid] ?? []), { kind: 'system' as const, key: nextKey('sys'), text: `回退失败：${message}` }] },
      }));
      return false;
    }
    // 本地流截断（与 WAL 物理删除同界：目标条目及其后全部移除）
    set((s) => ({
      streams: { ...s.streams, [sid]: (s.streams[sid] ?? []).slice(0, idx) },
    }));
    // 窗口重报（2026-12-24）：回退让 runtime 按重放事实重判窗口采信状态，可能回落
    // 默认 128k；去重表不因回退失效，不主动重报就永远不报（压缩判据缩成 128k）
    contextWindowSent.delete(sid);
    syncContextWindow(sid, { modelOverride: get().modelBySession[sid] });
    // 用量对齐（2026-12-03）：回执带剩余 WAL 投影——覆盖最近一次用量与会话累计表，
    // 被删回合的量不再残留；字段缺席=删后无用量行（同步删除本地条目）；
    // mock 桥无回执（整体 undefined）保留现值
    if (rollbackUsage) {
      set((s) => {
        const usageBySession = { ...s.usageBySession };
        if (rollbackUsage.usage) usageBySession[sid] = rollbackUsage.usage;
        else delete usageBySession[sid];
        const usageTotalsBySession = { ...s.usageTotalsBySession };
        if (rollbackUsage.totals) usageTotalsBySession[sid] = rollbackUsage.totals;
        else delete usageTotalsBySession[sid];
        return { usageBySession, usageTotalsBySession };
      });
    }
    // embedded 会话：IM 侧同步清理被回退轮的提问气泡/agent 卡（本机 KV+local 消息）。
    // 重落判据=原消息来自 IM（live origin，或历史回放丢了 origin 但本机轮次记录可按
    // ts 匹配——纯工作台轮 KV 无记录不落）
    let viaIm = targetItem.origin === 'im';
    const convId = get().sessions.find((m) => m.id === sid)?.convId ?? (await convIdOfSession(sid));
    if (convId) {
      viaIm = viaIm || (await hasAgentRoundAt(convId, targetItem.ts, splitQuoteBlock(targetItem.text).question));
      await removeAgentRoundsFrom(convId, targetItem.ts);
    } else {
      viaIm = false;
    }
    set({ editTarget: null });
    if (viaIm) {
      // 按 IM 通道重发：全新 localQId=新提问气泡/落卡的幂等键（经 EmbeddedAgentSync
      // 既有闸门照常落回聊天页）
      const localQId = `local-q-${typeof crypto !== 'undefined' && crypto.randomUUID ? crypto.randomUUID() : `${Date.now()}-${Math.random().toString(36).slice(2)}`}`;
      await get().sendTextTo(sid, text, attachments, localQId);
    } else {
      await get().sendText(text, attachments);
    }
    return true;
  },

  respondPermission: (requestId, decision, scope, editedArgs) => {
    // 卡片终态先落（权限响应镜像到达后幂等覆盖）；按 requestId 全流扫描——
    // D18 内嵌卡：embedded 会话往往不是 activeSessionId，不能只写当前会话
    set((s) => {
      const next: typeof s.streams = {};
      for (const [sid, list] of Object.entries(s.streams)) {
        next[sid] = list.map((it) =>
          it.kind === 'permission' && it.request.requestId === requestId && it.outcome === null
            ? { ...it, outcome: { decision, scope, at: Date.now(), editedArgs } }
            : it,
        );
      }
      return { streams: next };
    });
    void bridge.respondPermission(requestId, decision, scope, editedArgs).catch(() => undefined);
  },

  respondClarify: (questionId, answers, freeText) => {
    // D20：卡片终态先落（回执镜像到达后幂等覆盖）；按 questionId 全流扫描
    // （embedded 会话非 active 同口径）
    const answersText = answers.join('、') + (freeText?.trim() ? `；补充：${freeText.trim()}` : '');
    set((s) => {
      const next: typeof s.streams = {};
      for (const [sid, list] of Object.entries(s.streams)) {
        next[sid] = list.map((it) =>
          it.kind === 'clarify' && it.request.questionId === questionId && it.answer === null
            ? { ...it, answer: { decision: 'answered', answers: answersText, at: Date.now() } }
            : it,
        );
      }
      return { streams: next };
    });
    void bridge.respondClarify(questionId, answers, freeText).catch(() => undefined);
  },

  cancelRun: (runId) => {
    void bridge.cancelRun(runId).catch(() => undefined);
  },

  stopSession: (sid) => {
    if (!sid) return;
    // 弹层点击即关：未决审批/提问本地先行作废（见 voidPendingGates）——运行时
    // 等待循环 1s 轮询查中断旗，回传 cancelled 最长滞后 1s，这期间弹层不该还挂着
    set((s) => {
      const cur = s.streams[sid];
      if (!cur) return s;
      const cleared = voidPendingGates(cur);
      return cleared === cur ? s : { streams: { ...s.streams, [sid]: cleared } };
    });
    void bridge.interrupt(sid).catch(() => undefined);
  },

  stopActive: () => {
    const sid = get().activeSessionId;
    if (sid) get().stopSession(sid);
  },

  resumeTurn: (sessionId) => {
    // 已处置消隐（2026-12-20 用户报修「重试了错误卡还挂在那」）：续跑受理即隐藏本
    // 会话未处置的回合级错误卡（最末一张；历史轮的旧卡不在续跑入口旁，保持可见）。
    // 失败重演时 error 事件会落新卡，不会因为消隐而看不到
    set((s) => {
      const list = s.streams[sessionId];
      if (!list) return s;
      let idx = -1;
      for (let i = list.length - 1; i >= 0; i -= 1) {
        const it = list[i];
        if (it.kind === 'error' && !it.dismissed) {
          idx = i;
          break;
        }
      }
      if (idx < 0) return s;
      const next = [...list];
      const hit = next[idx]!;
      if (hit.kind === 'error') next[idx] = { ...hit, dismissed: true };
      return { streams: { ...s.streams, [sessionId]: next } };
    });
    void bridge.resume(sessionId).catch((err: unknown) => {
      const text = err instanceof Error ? err.message : String(err);
      set((s) => ({
        streams: {
          ...s.streams,
          [sessionId]: [...(s.streams[sessionId] ?? []), { kind: 'system', key: nextKey('sys'), text: `无法续跑：${text}` }],
        },
      }));
    });
  },
  /** 首条消息派生标题（占位判定见 isPlaceholderTitle；rename 落库 + 本地同步） */
  deriveTitleIfPlaceholder: async (sid, text) => {
    const meta = get().sessions.find((m) => m.id === sid);
    if (!meta || !isPlaceholderTitle(meta.title, meta.id)) return;
    const derived = deriveSessionTitle(text);
    if (!derived) return;
    try {
      const finalTitle = await bridge.renameSession(sid, derived);
      set((s) => ({ sessions: touchSession(s.sessions, sid, { title: finalTitle || derived }) }));
    } catch {
      // 桥失败不阻断；本地仍用派生标题（下次 listSessions 由库内真值校正）
      set((s) => ({ sessions: touchSession(s.sessions, sid, { title: derived }) }));
    }
  },
  endActive: () => {
    const sid = get().activeSessionId;
    if (sid) void bridge.endSession(sid).catch(() => undefined);
  },
  emergencyStop: () => {
    void bridge.emergencyStop().catch(() => undefined);
  },

  setMode: (mode) => {
    const sid = get().activeSessionId;
    if (!sid) return;
    set((s) => ({
      sessions: touchSession(s.sessions, sid, { mode }),
      // 时间线落一行系统提示（D08 PAG-07 切换即时生效 + 提示）
      streams: {
        ...s.streams,
        [sid]: [...(s.streams[sid] ?? []), { kind: 'system', key: nextKey('sys'), text: `权限模式已切换：${mode}` }],
      },
    }));
    void bridge.setMode(sid, mode).catch(() => undefined);
  },

  switchModel: (model) => {
    const sid = get().activeSessionId;
    if (!sid) return;
    // 状态更新（会话模型 + 本地常用模型）以 modelSwitched 回执事件驱动（与 Runtime 口径一致）
    void bridge.switchModel(sid, model).catch(() => undefined);
  },

  switchModelFor: async (sessionId, model) => {
    await bridge.switchModel(sessionId, model);
    // 回执事件 modelSwitched 也会置这两项；这里先置，调用方紧接着的续跑带上新模型
    set((s) => ({ modelBySession: { ...s.modelBySession, [sessionId]: model ?? DEFAULT_MODEL_KEY }, modelPref: model ?? DEFAULT_MODEL_KEY }));
  },

  loadProviders: async () => {
    let registry: ModelProviderRegistry;
    try {
      registry = await fetchModelProviders();
    } catch {
      return; // 未登录/壳异常：保持未加载态，不武断改写偏好
    }
    set({ providers: registry.providers, defaultModel: registry.defaultModel });
    const st = get();
    if (isModelPrefStale(st.modelPref, registry.providers)) st.setModelPref(DEFAULT_MODEL_KEY);
  },

  loadWorkspaces: async () => {
    set({ workspacesLoading: true });
    await bridge
      .listWorkspaces()
      .then((workspaces) => set({ workspaces, workspacesLoading: false }))
      .catch(() => set({ workspacesLoading: false }));
  },

  registerProject: async (path, name) => {
    const item = await bridge.registerWorkspace(path, name);
    // 新登记项目按加入顺序落位（2026-12-22）：不再按 lastOpenedAt 前插——左栏
    // 项目区排序由 utils/projectOrder 决定（createdAt 升序 + 拖动序），这里只
    // 保证行存在且不重复
    set((s) => ({
      workspaces: s.workspaces.some((w) => w.id === item.id)
        ? s.workspaces.map((w) => (w.id === item.id ? item : w))
        : [...s.workspaces, item],
    }));
    return item;
  },

  forgetProject: async (id) => {
    set((s) => {
      // 登记删除后 RT session.list 对这些会话查不出 workspace（LEFT JOIN agent_workspace
      // 落空返回 ""），但只在下次全量加载生效——内存快照必须同步清路径对齐，否则会话
      // 仍带旧路径进分组兜底，项目行「移除成功但页面不消失」（2026-12-08 用户报修）
      const gone = s.workspaces.find((w) => w.id === id)?.path;
      return {
        workspaces: s.workspaces.filter((w) => w.id !== id),
        sessions: gone ? s.sessions.map((x) => (x.workspace === gone ? { ...x, workspace: '' } : x)) : s.sessions,
      };
    });
    await bridge.forgetWorkspace(id).catch(() => undefined);
  },

  loadRuns: (sessionId) => {
    void bridge
      .listRuns(sessionId)
      .then((runs) => set((s) => ({ runsBySession: { ...s.runsBySession, [sessionId]: runs } })))
      .catch(() => undefined);
  },

  // ---- D33：右栏内容坞（子 agent 过程等内容的容器；按主会话归属/隔离）----

  openRunTab: (sessionId, runId, title) => {
    const key = `subagent:${runId}`;
    set((s) => ({
      // 去重登记（同 run 重复点击=聚焦既有 tab）；sessionId 固定落登记时刻的归属会话
      dockTabs: s.dockTabs.some((t) => t.key === key)
        ? s.dockTabs
        : [...s.dockTabs, { type: 'subagent', key, sessionId, runId, title }],
      dockActiveBySession: { ...s.dockActiveBySession, [sessionId]: key },
      dockCollapsed: false, // 点击打开=显式意图，收起态随之展开
    }));
    persistDockCollapsed(false);
    void get().loadRunHistory(runId);
  },

  closeDockTab: (key) => {
    // 插件 tab：关掉 = 记「不打开」，重启后不再自动开（D45 §5.3）
    const closing = get().dockTabs.find((t) => t.key === key);
    if (closing?.type === 'plugin') {
      const prefs = readDockViewPrefs();
      prefs[tabViewKey(closing)] = false;
      writeDockViewPrefs(prefs);
    }
    set((s) => {
      const tab = s.dockTabs.find((t) => t.key === key);
      if (!tab) return s;
      const rest = s.dockTabs.filter((t) => t.key !== key);
      const active = { ...s.dockActiveBySession };
      // 关的是某些会话的激活项 → 各自回落该会话可见的最后一个 tab（无则 null）。
      // 插件 tab 不属于任何会话，却可以是每个会话的激活项——所以逐会话判
      for (const [sid, k] of Object.entries(active)) {
        if (k !== key) continue;
        const siblings = rest.filter((t) => dockTabInSession(t, sid));
        active[sid] = siblings[siblings.length - 1]?.key ?? null;
      }
      return { dockTabs: rest, dockActiveBySession: active };
    });
  },

  setDockActive: (sessionId, key) => {
    set((s) => ({ dockActiveBySession: { ...s.dockActiveBySession, [sessionId]: key } }));
  },

  setDockCollapsed: (collapsed) => {
    persistDockCollapsed(collapsed);
    // 收起坞 = 「添加视图」空态一并收
    set({ dockCollapsed: collapsed, ...(collapsed ? { dockPickerOpen: false } : {}) });
  },

  // ---- D45 §5.3：插件视图的右坞 tab（工作台级，打开状态按用户持久化）----

  openPluginDockTab: (pluginId, viewId, title) => {
    const key = pluginTabKey(pluginId, viewId);
    const prefs = readDockViewPrefs();
    prefs[`${pluginId}:${viewId}`] = true;
    writeDockViewPrefs(prefs);
    set((s) => {
      // 已开着只聚焦；tab 顺序按打开先后
      const dockTabs: DockTab[] = s.dockTabs.some((t) => t.key === key)
        ? s.dockTabs
        : [...s.dockTabs, { type: 'plugin', key, pluginId, viewId, title, path: '/' }];
      // 每个会话的激活项都指向它（插件 tab 在每个会话的 tab 条里都在）；当前会话没有
      // 记录过的也补上，否则它靠「取最后一个」兜底，排在旧子任务 tab 后面就不一定轮到
      const sessions = Object.keys(s.dockActiveBySession);
      if (s.activeSessionId && !sessions.includes(s.activeSessionId)) sessions.push(s.activeSessionId);
      return {
        dockTabs,
        dockActiveBySession: Object.fromEntries(sessions.map((sid) => [sid, key])),
        dockCollapsed: false,
        dockPickerOpen: false,
      };
    });
    persistDockCollapsed(false);
  },

  setPluginDockTab: (key, patch) => {
    set((s) => ({
      dockTabs: s.dockTabs.map((t) => (t.type === 'plugin' && t.key === key ? { ...t, ...patch } : t)),
    }));
  },

  syncPluginDockTabs: (views) => {
    const known = new Set(views.map((v) => v.key));
    const prefs = readDockViewPrefs();
    let dirty = false;
    for (const k of Object.keys(prefs)) {
      if (!known.has(k)) {
        delete prefs[k];
        dirty = true;
      }
    }
    for (const v of views) {
      if (!(v.key in prefs)) {
        prefs[v.key] = v.defaultVisible;
        dirty = true;
      }
    }
    if (dirty) writeDockViewPrefs(prefs);
    set((s) => {
      // 视图没了的 tab 即时消失
      const rest = s.dockTabs.filter((t) => t.type !== 'plugin' || known.has(tabViewKey(t)));
      const present = new Set(rest.filter((t) => t.type === 'plugin').map((t) => t.key));
      const add: DockTab[] = [];
      for (const v of views) {
        const key = pluginTabKey(v.pluginId, v.viewId);
        if (prefs[v.key] && !present.has(key)) {
          add.push({ type: 'plugin', key, pluginId: v.pluginId, viewId: v.viewId, title: v.title, path: '/' });
        }
      }
      if (rest.length === s.dockTabs.length && add.length === 0) return s;
      return { dockTabs: [...rest, ...add] };
    });
  },

  setDockPickerOpen: (open) => set({ dockPickerOpen: open }),

  loadRunHistory: async (runId) => {
    // 本进程已有直播流（或已回放过）不重拉；拉取期间来了直播也不覆盖
    if (!runId || (get().sideStreams[runId] ?? []).length > 0) return;
    let items: HistoryItem[];
    try {
      items = await bridge.loadRunHistory(runId);
    } catch {
      return; // 回放失败不阻断（直播照常；空态=子任务卡摘要兜底）
    }
    set((s) =>
      (s.sideStreams[runId] ?? []).length > 0
        ? s
        : { sideStreams: { ...s.sideStreams, [runId]: items.map((it, i) => historyToStreamItem(runId, it, i)).filter((x): x is StreamItem => x != null) } },
    );
  },

  // ---- 事件分发（reducer 式；全部经此入口改 streams/sessions/…）----
  handleEvent: (event) => {
    // D57 v6 §2.2：后台回合（巡检/到期/后台回报/定时汇报/重启补跑）——RT 在回合
    // 开始上行 session.turn.scope{bg:true}，整轮的事件不落到端内流（用户看不到），
    // 回合收口（idle/error/ended）时解除。列表/状态勾勾仍走（会话状态要真实）
    if (event.type === 'turnScope') {
      if (event.bg) bgTurns.add(event.sessionId);
      else bgTurns.delete(event.sessionId);
      return;
    }
    if (event.type !== 'stateChanged' && event.sessionId && bgTurns.has(event.sessionId)) {
      return;
    }
    if (event.type === 'stateChanged' && event.sessionId) {
      const terminal =
        event.state === 'idle'
        || event.state === 'error'
        || event.state === 'ended'
        || event.state === 'paused';
      if (terminal) bgTurns.delete(event.sessionId);
    }
    // stream.delta 走合帧缓冲（50ms 窗口一次 set；见 flushDeltaBuffer 注释）；
    // 其余事件先同步冲刷缓冲保序，再进 reducer
    if (event.type === 'streamDelta') {
      const arr = deltaBuffer.get(event.sessionId);
      if (arr) arr.push({ channel: event.channel, delta: event.delta });
      else deltaBuffer.set(event.sessionId, [{ channel: event.channel, delta: event.delta }]);
      if (!deltaTimer) deltaTimer = setTimeout(() => flushDeltaBuffer(), DELTA_FLUSH_MS);
      return;
    }
    flushDeltaBuffer();
    // 列表不认识的会话来了事件 = 外部来源（外部智能体/CLI/定时任务）在壳侧建了会话
    // （或列表加载失败后、重试前的会话）→ 拉列表补行
    if (event.sessionId && !useAgentStore.getState().sessions.some((x) => x.id === event.sessionId)) {
      noteUnknownSession(event);
    }
    if (event.type === 'stateChanged') {
      // 回合开始对账提问气泡（外部驱动回合的 user 行从 WAL 补；本地回合已乐观上屏跳过）
      if (event.state === 'running' && !localTurns.delete(event.sessionId)) void backfillTurnUserLine(event.sessionId);
    } else if (event.type === 'error') {
      localTurns.delete(event.sessionId); // 本轮被拒不会再有 running：登记即作废
    }
    if (event.type === 'streamDone') {
      // 本步响应出自当前模型（回合中切模型被 runtime 跳过）：上游回报名解析的窗口
      // 对之后的请求成立，通报 runtime（同一值只报一次）
      syncContextWindow(event.sessionId, {
        modelOverride: useAgentStore.getState().modelBySession[event.sessionId],
        upstreamModel: event.usage.model,
      });
    } else if (event.type === 'modelSwitched') {
      // 切模型后旧通报作废；新模型是直达引用则当场按引用重报
      contextWindowSent.delete(event.sessionId);
      syncContextWindow(event.sessionId, { modelOverride: event.modelOverride ?? DEFAULT_MODEL_KEY });
    }
    set((s) => {
      switch (event.type) {
        case 'streamDone': {
          // 每步收口也是一次会话活动（30s 节流重排表记一笔；长思考/长工具的步进
          // 由此把会话带上浮）——记表在 reducer 内做（事件泵的流控逻辑不得在
          // reducer 前 setState，zustand 嵌套 set 会错乱中间态）
          activityAtBySession.set(event.sessionId, Date.now());
          const list = bumpLlmCalls(closeStreaming(s.streams[event.sessionId] ?? []));
          const prev = s.usageBySession[event.sessionId];
          // D36：cached/model 随 usage 一并替换（同一轮多步=最后一次调用为准）
          const same = prev && prev.in === event.usage.in && prev.out === event.usage.out
            && prev.cached === event.usage.cached && prev.model === event.usage.model;
          // 会话累计同步累加（2026-12-03）：每条 stream.done ↔ 一条 assistant.done
          // WAL 行（同源同数，llm_calls 同口径）；带 cached 的步进缓存三桶——
          // cachedIn=这些步的 in 合计，「缓存」会话平均分母只含可比步
          const pt = s.usageTotalsBySession[event.sessionId];
          const u = event.usage;
          const hasCached = typeof u.cached === 'number';
          const totals: UsageTotals = {
            in: (pt?.in ?? 0) + u.in,
            cached: (pt?.cached ?? 0) + (hasCached ? u.cached! : 0),
            cachedIn: (pt?.cachedIn ?? 0) + (hasCached ? u.in : 0),
            calls: (pt?.calls ?? 0) + 1,
            cachedCalls: (pt?.cachedCalls ?? 0) + (hasCached ? 1 : 0),
            model: u.model ?? pt?.model,
          };
          return {
            streams: { ...s.streams, [event.sessionId]: list },
            usageBySession: same ? s.usageBySession : { ...s.usageBySession, [event.sessionId]: event.usage },
            usageTotalsBySession: { ...s.usageTotalsBySession, [event.sessionId]: totals },
          };
        }
        case 'error': {
          // 全局错误（无会话归属，如 fatal 协议错）不落卡——控制台可观测即可
          if (!event.sessionId) {
            console.warn(`[agent] 全局错误 ${event.code}: ${event.message}`);
            return {};
          }
          const list = s.streams[event.sessionId] ?? [];
          const item: StreamItem = {
            kind: 'error',
            key: `e-${list.length}-${event.code}`,
            code: event.code,
            message: event.message,
            fatal: event.fatal,
            turn: event.turn,
            detail: event.detail,
          };
          return { streams: { ...s.streams, [event.sessionId]: [...list, item] } };
        }
        // 回合内自动重试（2026-12-02）：失败那次已流出半截内容时丢弃本步尾部文本段
        // （reset），并出「正在重试」提示——重试是 agent 的动作，须可见
        case 'streamRetry': {
          const cur = s.streams[event.sessionId] ?? [];
          const base = event.reset ? dropTrailingText(cur) : cur;
          const item: StreamItem = {
            kind: 'system',
            key: nextKey('sys'),
            text: `模型请求瞬时失败，正在自动重试（第 ${event.attempt}/${event.maxAttempts} 次）：${event.reason}`,
          };
          return { streams: { ...s.streams, [event.sessionId]: [...base, item] } };
        }
        // 上下文压缩过程（2026-12-03）：压缩是步间同步调用，此前事件被桥层静默丢弃、
        // 界面静止 25-85s=「回答像断掉」。start 插瞬态条；done 原位替换为结果灰条
        // （找不到瞬态条=start 丢失/只清理不调模型不发 start，直接落结果条兜底）；
        // cancelled（2026-12-06）=摘要中途被停止，本次压缩作废，移除瞬态条（回合随后
        // 按中断收口，另有「已停止」提示）
        case 'compactionEvent': {
          const cur = s.streams[event.sessionId] ?? [];
          if (event.phase === 'start') {
            const item: StreamItem = { kind: 'system', key: nextKey('sys'), text: COMPACTING_HINT };
            return { streams: { ...s.streams, [event.sessionId]: [...cur, item] } };
          }
          const list = [...cur];
          let idx = -1;
          for (let i = list.length - 1; i >= 0; i -= 1) {
            const it = list[i];
            if (it.kind === 'system' && it.text === COMPACTING_HINT) {
              idx = i;
              break;
            }
          }
          if (event.phase === 'cancelled') {
            if (idx >= 0) list.splice(idx, 1);
            return { streams: { ...s.streams, [event.sessionId]: list } };
          }
          const hint = compactionHint(event.freedTokens, event.degraded, event.mode, event.degradedReason);
          if (idx >= 0) {
            const found = list[idx];
            if (found.kind === 'system') list[idx] = { ...found, text: hint, summary: event.summary };
          } else {
            list.push({ kind: 'system', key: nextKey('sys'), text: hint, summary: event.summary });
          }
          return { streams: { ...s.streams, [event.sessionId]: list } };
        }
        case 'stateChanged': {
          // 状态机投影：会话列表状态点/头部徽标/输入区禁用规则共用
          // （prev=事件前的状态，未读登记据此只认 running/子任务并行→idle 的真实收口——
          //  新建会话 ready 镜像的 idle、revive 发消息前镜像的 idle 都不算「回答完毕」）
          const prevSession = s.sessions.find((x) => x.id === event.sessionId);
          const prev = prevSession?.status;
          const sessions = touchSession(s.sessions, event.sessionId, { status: event.state as SessionStatus });
          // 回合收口打点：仅终态 stateChanged（回合结束必有 idle/error/ended/paused 收口，
          // 含 interrupt）——streamDone 不打（多段回合每次 LLM 调用都触发会中途冻结）；
          // 流尾是裸 user 条目不打（revive：ended 会话发消息先镜像 idle 再 running，
          // 此时回合尚未开始）。覆盖式打最后一个 user（终值=最后收口时刻）
          const terminal = event.state === 'idle' || event.state === 'error' || event.state === 'ended' || event.state === 'paused';
          // 2026-12-28：会话转入 running → 刚排队（queued）的用户消息已经被起轮受理，
          // 气泡上的「排队中」标随之消掉
          if (event.state === 'running') {
            const curRunning = s.streams[event.sessionId];
            if (curRunning?.some((it) => it.kind === 'user' && it.queued)) {
              const next = curRunning.map((it) =>
                it.kind === 'user' && it.queued ? { ...it, queued: false } : it,
              );
              return { sessions, streams: { ...s.streams, [event.sessionId]: next } };
            }
          }
          if (!terminal) return { sessions };
          // 未读登记（2026-12-02）：回合在用户没在看的会话里收口（干净收口/步数耗尽/截断
          // 均是「agent 停下等你看」；error/ended/paused 另有红/灰点与文字，不在此列）
          let unreadBySession = s.unreadBySession;
          const wasRunning = prev === 'running' || prev === 'subagent_fanout';
          if (event.state === 'idle' && wasRunning && s.viewingSessionId !== event.sessionId) {
            unreadBySession = { ...s.unreadBySession, [event.sessionId]: Date.now() };
            persistUnread(unreadBySession);
            // 隐形会话（D57 项目进化/事项会话：origin=project-*）不叫人：不语音、
            // 不桌面通知（v6 口径——巡检/事项推进全程静默，用户零感知）
            const silent = Boolean(prevSession?.origin?.startsWith('project-'));
            if (!silent) {
              // 语音提醒：回合在没在看的会话里干净收口（「agent 停下等你看」同口径）
              playVoice('done');
              // 桌面通知（2026-12-28）：窗口在后台时角标看不见，用系统通知触达；点击回该会话
              void sendEventNotification({
                title: `${prevSession?.title ?? 'Agent'} · 已回复`,
                body: '回合已结束，点开查看结果',
                key: `turn:${event.sessionId}`,
                target: { path: '/agent', sessionId: event.sessionId },
              });
            }
          }
          // 步数收口提示卡（2026-12-01 软化）：直播落流尾——回「继续」接续；
          // 重开回放走 turn.limit WAL 行 → historyToStreamItem 同文案还原
          // 未决门控兜底作废（见 voidPendingGates）：回合已收口，仍显示为等待的审批/
          // 提问都是残留——不经「停止」按钮的收口路径、镜像在途丢失、旧运行时不回传
          const cur = s.streams[event.sessionId];
          const cleared = cur ? voidPendingGates(cur) : undefined;
          let streams = cleared && cleared !== cur ? { ...s.streams, [event.sessionId]: cleared } : s.streams;
          // 非干净收口的流尾提示（2026-12-02 回合生命周期）：步数耗尽 / 输出截断 /
          // 用户中断；模型错误的收尾卡由 error 事件自带（turn 字段），不在此重复
          const hint =
            event.reason === 'user-interrupt'
              ? { text: INTERRUPTED_HINT, reason: 'user-interrupt' as const }
              : event.reason === 'steps_exhausted'
                ? { text: STEP_LIMIT_HINT }
                : event.reason === 'truncated'
                  ? { text: TRUNCATED_HINT }
                  : null;
          if (hint) {
            const item: StreamItem = { kind: 'system', key: nextKey('sys'), text: hint.text, reason: hint.reason };
            streams = { ...streams, [event.sessionId]: [...(streams[event.sessionId] ?? []), item] };
          }
          const list = streams[event.sessionId] ?? [];
          const last = list.length > 0 ? list[list.length - 1] : undefined;
          // 流尾是补充行（D49 steer）不算「裸 user」：它不开回合，回合已真实收口
          return last && (last.kind !== 'user' || !!last.steer)
            ? { sessions, streams: stampTurnDone(streams, event.sessionId), unreadBySession }
            : { sessions, streams, unreadBySession };
        }
        // 补充指令注入/丢弃（D49 steer.event）：按 seq 回填乐观行的角标状态；seq 未命中
        // （回执前到达/外部端发送）按顺序标最早的待定补充行。丢弃另落流尾系统行
        // （与回放 steerDropped 同文案单源）——可见丢弃优于不可见排队
        case 'steerEvent': {
          const state = event.state;
          // D56：外部事件没有乐观行，卡状态（notificationAutomation）靠这个字段按 seq 追踪——
          // 不依赖下面是否命中行；每次事件都换引用（订阅方按 !== 判新）
          const steerSeen = { ...s, lastSteerEvent: { sessionId: event.sessionId, state, seqs: event.seqs, at: Date.now() } };
          const list = s.streams[event.sessionId];
          if (!list) return steerSeen;
          const next = [...list];
          const pendingIdx = (seq?: number) =>
            next.findIndex((it) => it.kind === 'user' && !!it.steer && it.steer.state === undefined && (seq === undefined || it.steer.seq === seq));
          let marked = 0;
          for (const seq of event.seqs) {
            let idx = pendingIdx(seq);
            if (idx < 0) idx = pendingIdx();
            if (idx < 0) continue;
            const it = next[idx];
            if (it.kind !== 'user' || !it.steer) continue;
            next[idx] = { ...it, steer: { seq: it.steer.seq, state } };
            marked += 1;
          }
          if (marked === 0) return steerSeen;
          if (state === 'dropped') next.push({ kind: 'system', key: nextKey('sys'), text: steerDroppedHint(marked) });
          return { ...steerSeen, streams: { ...s.streams, [event.sessionId]: next } };
        }
        // D50 hook 触发（hook.event）：finished 落过程区「hooks」系统行；
        // notice=systemMessage 顶部一次性提示（静态 message）；skipped 同过程区行
        // D50 hook 触发（hook.event）：不在主流插行（用户拍板「很难看」）——
        // 数据照常进 WAL（回放也不投影），排查走右坞 run 过程；notice=
        // hook 的 systemMessage，仍顶部一次性提示
        case 'hookEvent': {
          if (event.phase !== 'notice') return s;
          message.warning(event.message ?? '');
          return s;
        }
        case 'toolCall': {
          const list = s.streams[event.sessionId] ?? [];
          const item: StreamItem = { kind: 'tool', key: `t-${event.callId}`, call: event };
          return { streams: { ...s.streams, [event.sessionId]: [...list, item] } };
        }
        case 'toolResult': {
          const list = s.streams[event.sessionId] ?? [];
          return {
            streams: {
              ...s.streams,
              [event.sessionId]: list.map((it) => (it.kind === 'tool' && it.call.callId === event.callId ? { ...it, result: event } : it)),
            },
          };
        }
        case 'permissionRequest': {
          const list = s.streams[event.sessionId] ?? [];
          const item: StreamItem = { kind: 'permission', key: `p-${event.requestId}`, request: event, outcome: null };
          // 系统通知（2026-11-11 真机事故：审批弹框挂在活动卡/工作台页，用户不在场
          // 表现为"很久没响应"）。2026-12-28 统一口径：action 类穿透开关与免打扰，
          // 但用户正对着该会话那张卡时不弹；/im 等其它页面、窗口在后台仍弹
          // （审批不超时，等用户处理或中断）
          if (!(workbenchVisible() && s.viewingSessionId === event.sessionId)) {
            void sendEventNotification({
              title: 'Agent 请求审批',
              body: `${event.tool}（等待人工审批，不超时）`,
              key: `perm:${event.requestId}`,
              priority: 'action',
              target: { path: '/agent', sessionId: event.sessionId },
            });
          }
          playVoice('permission');
          return { streams: { ...s.streams, [event.sessionId]: [...list, item] } };
        }
        case 'permissionResponse': {
          // 宿主回执镜像（多端/快捷键一致）；已落定终态的保持原样。本地先行落定后
          // 镜像必到一次（2026-12-02 起运行时真的回传）——无未决匹配不产生新状态，
          // 否则每次审批整条流白重渲一次
          const list = s.streams[event.sessionId] ?? [];
          let changed = false;
          const next = list.map((it) => {
            if (it.kind === 'permission' && it.request.requestId === event.requestId && it.outcome === null) {
              changed = true;
              return { ...it, outcome: { decision: event.decision, scope: event.scope, at: Date.now() } };
            }
            return it;
          });
          return changed ? { streams: { ...s.streams, [event.sessionId]: next } } : s;
        }
        case 'clarifyRequest': {
          // D20：提问卡入流 + 系统通知（不超时——无 permTimers 同款倒计时）
          const list = s.streams[event.sessionId] ?? [];
          const item: StreamItem = { kind: 'clarify', key: `q-${event.questionId}`, request: event, answer: null };
          void sendEventNotification({
            title: 'Agent 有问题问你',
            body: event.question.slice(0, 80),
            key: `clarify:${event.questionId}`,
            priority: 'action',
            target: { path: '/agent', sessionId: event.sessionId },
          });
          playVoice('clarify');
          return { streams: { ...s.streams, [event.sessionId]: [...list, item] } };
        }
        case 'clarifyResponse': {
          // 宿主回执镜像（多端一致）；answered=答案串 / cancelled=用户中断。
          // 无未决匹配不产生新状态（同 permissionResponse）
          const list = s.streams[event.sessionId] ?? [];
          let changed = false;
          const next = list.map((it) => {
            if (it.kind === 'clarify' && it.request.questionId === event.questionId && it.answer === null) {
              changed = true;
              return { ...it, answer: { decision: event.decision, answers: event.answers, at: Date.now() } };
            }
            return it;
          });
          return changed ? { streams: { ...s.streams, [event.sessionId]: next } } : s;
        }
        case 'modelSwitched': {
          // 2026-11-12 用户口径：切换提示不进回复气泡（chip 即时反映模型，
          // 时间线插话打扰阅读）；仅更新会话模型状态。
          // 2026-11-26 选择即记住：会话内切换同步更新本地常用模型，新建会话沿用
          const model = event.modelOverride ?? DEFAULT_MODEL_KEY;
          // 失效自愈（2026-12-06 模型直连）：会话原来指向的模型已不在供应商清单里，
          // 运行时在回合开始/续跑时回退到默认模型。用户没点过切换，必须说一声——
          // 否则下一条回复悄悄换了模型。落一行系统提示；不动常用模型（这不是用户选择）
          if (event.reason === 'stale') {
            const cur = s.streams[event.sessionId] ?? [];
            const name = modelLabelOfRef(s.defaultModel ?? '', s.providers);
            return {
              modelBySession: { ...s.modelBySession, [event.sessionId]: model },
              streams: {
                ...s.streams,
                [event.sessionId]: [
                  ...cur,
                  { kind: 'system', key: nextKey('sys'), text: `会话原来使用的模型已不在供应商清单，已改用默认模型${name ? ` ${name}` : ''}` },
                ],
              },
            };
          }
          return {
            modelBySession: { ...s.modelBySession, [event.sessionId]: model },
            modelPref: model,
          };
        }
        case 'memorySaved': {
          // 记忆回执不出灰条（2026-11-25 真机反馈拍板：模型调用 memory_save 本就有
          // 工具调用块），但不再静默丢弃（2026-12-02 D42 §4.6）：落 record 条目，
          // 回合末「记录 N 条」归并行计数并列出标题——用户看得到 agent 记了什么。
          // 自动轨（说「记住」直存 / 同错教训 / 收尾蒸馏）原先完全不可见。
          // 回执插到尾部仍在流式的正文/思考之前：appendDelta/closeStreaming 只认
          // 尾条目，夹在流式段后面会把一段正文切成两段、光标卡住。运行时只在步骤
          // 之间发这个事件，正常碰不到——此处是不依赖时序的防御
          let list = s.streams[event.sessionId] ?? [];
          let at = list.length;
          while (at > 0) {
            const t = list[at - 1];
            if (t !== undefined && (t.kind === 'agentText' || t.kind === 'reasoning') && t.streaming) at -= 1;
            else break;
          }
          const item: StreamItem = {
            kind: 'record',
            key: nextKey('rec'),
            title: event.title,
            memoryType: event.memoryType,
            updated: event.updated,
            scope: event.scope,
          };
          list = [...list.slice(0, at), item, ...list.slice(at)];
          return { streams: { ...s.streams, [event.sessionId]: list } };
        }
        case 'sessionEnded': {
          const list = s.streams[event.sessionId] ?? [];
          return {
            sessions: touchSession(s.sessions, event.sessionId, { status: 'ended', endedAt: Date.now(), summary: event.summary }),
            streams: {
              ...s.streams,
              [event.sessionId]: [...list, { kind: 'system', key: nextKey('sys'), text: `会话已结束：${event.summary}` }],
            },
          };
        }
        // ---- 子 Agent 卡（D16 类型 1）----
        case 'subagentSpawn': {
          const list = s.streams[event.sessionId] ?? [];
          const item: StreamItem = {
            kind: 'subagent',
            key: `sa-${event.runId}`,
            sessionId: event.sessionId, // 归属主会话（右栏内容坞按此隔离）
            runId: event.runId,
            taskDigest: event.taskDigest,
            kindName: event.kind,
            status: 'running',
          };
          // D33：侧栏过程流播种（user 条目=主 agent 发给子 agent 的完整任务提示词——
          // 2026-12-26 起带 task 原文，此前只有 60 字摘要；trace 在其上追加）
          const side = s.sideStreams[event.runId] ?? [
            { kind: 'user' as const, key: `su-${event.runId}`, text: event.task || event.taskDigest, ts: Date.now() },
          ];
          return {
            streams: { ...s.streams, [event.sessionId]: [...list, item] },
            sideStreams: { ...s.sideStreams, [event.runId]: side },
          };
        }
        // D33 §3.2：probe 过程明细 → 侧栏 run 流（不进主时间线）。
        // text=每模型轮整段 agentText；reasoning=思考（2026-12-12 对齐工作台：
        // delta 直播逐段追加、整段=回放落条）；tool_call/tool_result 按 callId
        // 配对成标准 tool 条目（与主流 handleEvent 同构，渲染器零特判）
        case 'subagentTrace': {
          const runId = event.runId;
          let list = s.sideStreams[runId] ?? [
            { kind: 'user' as const, key: `su-${runId}`, text: '（子任务过程）', ts: Date.now() },
          ];
          if (event.item.kind === 'reasoning') {
            if (event.item.text) {
              if (event.item.delta) {
                // 流式增量：appendDelta 与主流同算法（尾部 reasoning 未闭合 → 拼接）
                list = appendDelta(list, 'reasoning', event.item.text, false);
              } else {
                // 整段（run.history 回放）：闭合在途流式条目后落完整思考块
                list = [
                  ...closeStreaming(list),
                  { kind: 'reasoning' as const, key: nextKey('sar'), text: event.item.text, streaming: false },
                ];
              }
            }
          } else if (event.item.kind === 'text') {
            if (event.item.text) {
              // 新模型轮开始 → 闭合在途的流式思考（appendDelta 同款闭合语义）
              list = [
                ...closeStreaming(list),
                { kind: 'agentText' as const, key: nextKey('sat'), text: event.item.text, streaming: false },
              ];
            }
          } else if (event.item.kind === 'tool_call') {
            list = [
              ...closeStreaming(list),
              {
                kind: 'tool' as const,
                key: `t-${event.item.callId}`,
                call: {
                  type: 'toolCall' as const,
                  sessionId: event.sessionId,
                  callId: event.item.callId,
                  tool: event.item.tool,
                  args: parseToolArgs(event.item.argsMasked),
                  risk: event.item.risk,
                  parallel: false,
                  source: 'self' as const,
                },
              },
            ];
          } else {
            // tool_result：按 callId 回填；孤儿（错过 call，如中途订阅）合成带结果的完整条目
            // （先解构——闭包内联合窄化失效）。exitCode/truncated/blockedCode=2026-12-12
            // 与主 tool.result 同口径（旧事件/旧行缺省 undefined）
            const { callId, ok, summary, durationMs, exitCode, truncated, blockedCode } = event.item;
            const result = {
              type: 'toolResult' as const,
              sessionId: event.sessionId,
              callId,
              ok,
              summary,
              truncated: truncated === true,
              durationMs,
              exitCode,
              // 拦截码结构化（与桥 tool.result 同形：rule 文案前端不消费、
              // ToolBlock 按 code 显示「被阻止 · 8020 权限/路径拦截」红条）
              blocked:
                blockedCode !== undefined
                  ? { code: blockedCode, rule: `sandbox-${blockedCode}`, kind: 'rule' as const }
                  : undefined,
            };
            let patched = false;
            list = list.map((it) => {
              if (it.kind === 'tool' && it.call.callId === callId && !it.result) {
                patched = true;
                return { ...it, result };
              }
              return it;
            });
            if (!patched) {
              list = [
                ...list,
                {
                  kind: 'tool' as const,
                  key: `t-${callId}`,
                  call: {
                    type: 'toolCall' as const,
                    sessionId: event.sessionId,
                    callId,
                    tool: '(unknown)',
                    args: {},
                    risk: 'low' as const,
                    parallel: false,
                    source: 'self' as const,
                  },
                  result,
                },
              ];
            }
          }
          return { sideStreams: { ...s.sideStreams, [runId]: list } };
        }
        case 'subagentEvent': {
          // delta=运行中反馈（补充指令注入等，D16 决策⑧）→ 刷新卡摘要；
          // 终态 done/fail 才刷卡（探查摘要以 done 一次性上报，D11 §7）。
          // 终态同时闭合侧栏流在途的流式思考/正文（2026-12-12：取消/失败打断
          // 的思考增量不能停在流式态）
          if (event.phase === 'delta') {
            const list0 = s.streams[event.sessionId] ?? [];
            return {
              streams: {
                ...s.streams,
                [event.sessionId]: list0.map((it) =>
                  it.kind === 'subagent' && it.runId === event.runId && event.summary
                    ? { ...it, summary: event.summary }
                    : it,
                ),
              },
            };
          }
          if (event.phase !== 'done' && event.phase !== 'fail') return s;
          const list = s.streams[event.sessionId] ?? [];
          const side = s.sideStreams[event.runId];
          return {
            streams: {
              ...s.streams,
              [event.sessionId]: list.map((it) =>
                it.kind === 'subagent' && it.runId === event.runId
                  ? { ...it, status: event.phase === 'done' ? 'done' : 'failed', summary: event.summary }
                  : it,
              ),
            },
            sideStreams: side ? { ...s.sideStreams, [event.runId]: closeStreaming(side) } : s.sideStreams,
          };
        }
        case 'subagentJoin': {
          const list = s.streams[event.sessionId] ?? [];
          const ok = event.results.filter((r) => r.ok).length;
          return {
            streams: {
              ...s.streams,
              [event.sessionId]: [
                ...list,
                { kind: 'system', key: nextKey('sys'), text: `并行探查完成：${ok}/${event.results.length} 项成功，结论已回填主对话` },
              ],
            },
          };
        }
        default:
          return s;
      }
    });
    // 常用模型落盘（modelSwitched 改写了 modelPref；思考强度保持现值）
    if (event.type === 'modelSwitched') {
      const st = useAgentStore.getState();
      persistModelPref(st.modelPref, st.thinkLevel);
    }
    // 子 agent 完成不通知（用户口径）：不弹桌面通知、不上报 agent_done 卡——
    // 子任务是主回合的内部细节，主回合收口那条通知（stateChanged idle）才是用户的信号。
    // run 生命周期事件 → 刷新该会话 run 面板（D16 §3.1；后台完成也可见）
    if (
      (event.type === 'subagentSpawn' ||
        event.type === 'subagentJoin' ||
        (event.type === 'subagentEvent' && (event.phase === 'done' || event.phase === 'fail'))) &&
      event.sessionId
    ) {
      useAgentStore.getState().loadRuns(event.sessionId);
    }
  },
}));

// ---- 选择器 ----

/** 当前激活会话（工作台中栏数据源） */
export function selectActiveSession(s: AgentState): AgentSessionMeta | null {
  return s.sessions.find((x) => x.id === s.activeSessionId) ?? null;
}

/** 阻塞中（等审批/等选择）的 embedded 会话 → 其 IM 会话（2026-12-10 用户报修「某会话
 *  进入需要审批/选择没在会话列表展示」）：IM 会话列表行据此出状态 chip——只认
 *  会话行 convId（session.list 已贯通 agent_session.conv_id），同一聊天多会话时
 *  任一阻塞即算阻塞。无阻塞=空表（恒 SAME_EMPTY 引用，列表不陪跑流式渲染） */
const NO_BLOCKED_CONV: ReadonlyMap<string, SessionStatus> = new Map();
export function selectBlockedByConv(s: AgentState): ReadonlyMap<string, SessionStatus> {
  let out: Map<string, SessionStatus> | null = null;
  for (const m of s.sessions) {
    if (!m.convId || !isBlockedStatus(m.status)) continue;
    out ??= new Map();
    if (!out.has(m.convId)) out.set(m.convId, m.status);
  }
  return out ?? NO_BLOCKED_CONV;
}

/** D62：阻塞会话总数（等审批/等回答，含任务/项目/嵌入 IM 的全部会话）——
 *  一级导航 Agent 项红色角标（与进化「需要决定」合计，用户拍板）与二级导航
 *  工作台 tab 角标的数据源。选择器返回原始数字，不产生新引用 */
export function selectBlockedCount(s: AgentState): number {
  let n = 0;
  for (const m of s.sessions) {
    if (isBlockedStatus(m.status)) n += 1;
  }
  return n;
}

/** D62：运行中会话数（含事项会话）——一级导航 Agent 项图标右下的主色呼吸点（不计数）。
 *  origin=project-lead 的进化后台轮是刻意静默的，不点亮 */
export function selectRunningCount(s: AgentState): number {
  let n = 0;
  for (const m of s.sessions) {
    if (isRunningStatus(m.status) && (m.origin ?? '') !== 'project-lead') n += 1;
  }
  return n;
}

/** D62：一级导航 Agent 项「在跑」呼吸点钩子（>0 才亮）。
 *  合计角标（阻塞+进化需要决定）在 evolution store 的 useAgentNavAttention——
 *  本文件不能反向 import evolution（会成环：evolution.ts 已 import 本 store） */
export function useAgentNavRunning(): boolean {
  return useAgentStore(selectRunningCount) > 0;
}

/** 指定会话的未决提问（D20；同审批口径，供三端提问卡） */
export function selectPendingClarifies(items: StreamItem[]): Array<Extract<StreamItem, { kind: 'clarify' }>> {
  return items.filter((it): it is Extract<StreamItem, { kind: 'clarify' }> => it.kind === 'clarify' && it.answer === null);
}

/** 输入区禁用规则（D08 §3.3：等待审批/提问不可发；ended 终态可复活）。运行中/子任务
 *  执行中可发——按补充指令受理（D49 steer：不打断在跑回合，steer=true 时 Composer
 *  切「补充」形态：placeholder/发送钮文案），停止钮并排保留 */
export function composerDisabledFor(status: SessionStatus | undefined): { disabled: boolean; hint?: string; steer?: boolean } {
  switch (status) {
    case undefined:
      return { disabled: true };
    case 'running':
    case 'subagent_fanout':
      return { disabled: false, steer: true, hint: '补充指令：运行中发送将注入当前任务，不打断' };
    case 'waiting_permission':
      return { disabled: true, hint: '等待你的审批…' };
    case 'waiting_clarify':
      return { disabled: true, hint: 'Agent 在等你回答提问…' };
    case 'paused':
      // 暂停入口已移除（2026-11-11）；步数上限 2026-12-01 软化后主循环已无
      // paused 生产者——分支保留防 mock 演示/旧会话镜像残留
      return { disabled: true, hint: '会话已自动暂停（内部限制），请新建会话继续' };
    // ended/error 不再禁输入（2026-11-11「会话不死」）：发消息即复活，
    // RT 重放事件镜像续上下文——落 default 可输入分支
    default:
      return { disabled: false };
  }
}
