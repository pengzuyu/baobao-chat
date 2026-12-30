/**
 * Agent Bridge 层类型（权威：D08 §5/§6.3、D11 §3/§4、D15 §2.4/§3.3）：
 * - UI 与宿主（Tauri Rust 核心 → stdio Runtime）之间的前端友好视图：
 *   协议字段 snake_case → camelCase，点号事件名 → camelCase 联合类型成员
 * - 事件 payload 字段名与 D11 §4 全消息表一一对应（stream.delta/tool.call/permission.request…）
 * - 实现两份：bridge/mock.ts（定时器剧本，dev/preview 可演示）、bridge/tauri.ts（真实 IPC）
 */

/** 权限模式三档（09 §3.3；中文名见 AGENT_MODE_OPTIONS，D13-A1 官方口径） */
export type PermissionMode = 'ask' | 'auto-edit' | 'full-auto';

/** 新建会话默认档=自主（auto-edit）。D32 §7 口径「默认 auto-edit 开箱即用」——前端
 *  各建会话入口此前散落硬编码 ask 未对齐，2026-11-26 用户拍板收敛为单源。
 *  例外（各有独立口径，不走本缺省）：IM 内嵌会话固定 ask（D18 群聊注入防线）、
 *  定时任务（无人值守）、外部智能体通道（full-auto） */
export const DEFAULT_PERMISSION_MODE: PermissionMode = 'auto-edit';

/** 附件元数据（2026-11-26）：本机路径引用——发送/历史回放共用（壳 agent_attach_stat
 *  产出；RT 侧图片走视觉通道+读授权登记） */
export interface AttachmentMeta {
  path: string;
  name: string;
  size: number;
  kind: 'image' | 'file';
}

/** 发送附件（AttachmentMeta + 可选 mime；camelCase 与 RT 协议 Attachment 同构） */
export type AttachmentPayload = AttachmentMeta & { mime?: string };

/** 会话状态机枚举（D11 §3 + D20 waiting_clarify；session.state 上报同款）。
 *  无 starting：建会话 REQ 同步等完 session.ready 回执（壳侧阻塞），回执到即就绪 */
export type SessionStatus =
  | 'idle'
  | 'running'
  | 'waiting_permission'
  | 'waiting_clarify'
  | 'subagent_fanout'
  | 'paused'
  | 'error'
  | 'ended';

/** 工具风险级（09 §4.1 矩阵输入） */
export type RiskLevel = 'low' | 'mid' | 'high';

/** 会话场景来源（2026-11-23 场景提示词）：embedded=IM 私聊/群聊唤起
 *  （convId=im_history 参数、convType 区分单聊/群聊——runtime 在 SYSTEM_PROMPT
 *  末尾注入场景段，conv_id 常驻抗压缩）；任务/项目不传（workspace 判定） */
export interface SessionOriginInfo {
  kind: 'embedded';
  convId: string;
  convType: 'single' | 'group';
}

/** 模型错误的结构化详情（2026-12-06 模型直连；错误事件与 turn.error 历史行可选携带，
 *  旧 WAL 行没有）。运行时按「内容安全 → HTTP 状态 → 已知错误码 → 消息模式 → 传输层」
 *  归出的类别是错误卡标题与建议动作的键；上游原文已去网页标签、压单行、截断，
 *  密钥在客户端边界换成掩码 */
export interface ErrorDetail {
  /** 错误类别稳定标识（映射表键）：not_configured / auth / billing / rate_limit /
   *  model_not_found / content_blocked / context_overflow / bad_request / server_error /
   *  overloaded / connect_failed / timeout / tls / bad_endpoint / stream_interrupted /
   *  protocol / unknown */
  reason: string;
  /** 上游 HTTP 状态码（连接失败、证书、未配置等本地错误没有） */
  httpStatus?: number;
  /** 上游错误体里的 code / type（原样） */
  upstreamCode?: string;
  /** 上游原文摘要 */
  upstreamMessage?: string;
  /** 出错的供应商（「去设置」按 providerId 定位到该条；名称可能为空） */
  providerId?: string;
  provider?: string;
  model?: string;
  /** 供应商主机名（不带完整地址） */
  host?: string;
  /** 原样重发是否有机会成功：false = 确定性错误，重试无效 */
  retryable?: boolean;
  /** 失败那步的自动重试次数 */
  attempts?: number;
  /** 上游点名的请求参数（如 max_tokens、thinking） */
  param?: string;
}

/** 容错解析错误详情：直播事件（壳已递归转 snake_case）与历史回执（原样 camelCase）
 *  两种键名都认；字段逐个校验类型，不信任对端 */
export function parseErrorDetail(raw: unknown): ErrorDetail | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const r = raw as Record<string, unknown>;
  const str = (...keys: string[]) => {
    for (const k of keys) {
      const v = r[k];
      if (typeof v === 'string' && v !== '') return v;
    }
    return undefined;
  };
  const num = (...keys: string[]) => {
    for (const k of keys) {
      const v = r[k];
      if (typeof v === 'number' && Number.isFinite(v)) return v;
    }
    return undefined;
  };
  const detail: ErrorDetail = { reason: str('reason') ?? 'unknown' };
  const httpStatus = num('httpStatus', 'http_status');
  if (httpStatus !== undefined) detail.httpStatus = httpStatus;
  const upstreamCode = str('upstreamCode', 'upstream_code');
  if (upstreamCode) detail.upstreamCode = upstreamCode;
  const upstreamMessage = str('upstreamMessage', 'upstream_message');
  if (upstreamMessage) detail.upstreamMessage = upstreamMessage;
  const providerId = str('providerId', 'provider_id');
  if (providerId) detail.providerId = providerId;
  const provider = str('provider');
  if (provider) detail.provider = provider;
  const model = str('model');
  if (model) detail.model = model;
  const host = str('host');
  if (host) detail.host = host;
  if (typeof r.retryable === 'boolean') detail.retryable = r.retryable;
  const attempts = num('attempts');
  if (attempts !== undefined) detail.attempts = attempts;
  const param = str('param');
  if (param) detail.param = param;
  return detail;
}

/** 回合终止信息（2026-12-02 回合生命周期）：错误终止了回合时随 error 事件与
 *  turn.error 历史行携带（直播与重开回放同源）——错误卡据此升级为「回合级收尾卡」：
 *  说明为何停、完成了多少步、自动重试了几次、能否原样重发续跑 */
export interface TurnEndInfo {
  /** 停止原因标识：gateway_unreachable / stream_interrupted / gateway_rejected /
   *  context_overflow / protocol_error（前三个是服务端网关时代留下的线上取值，
   *  模型直连后沿用不改——旧 WAL 回放与前端映射不破；「网关」措辞只在文案层退役） */
  reason: string;
  /** 已完成步数（不含失败那步） */
  steps: number;
  /** 失败那步的自动重试次数（0=未重试） */
  attempts: number;
  /** 能否原样重发续跑（agent_resume；8010 超限/协议错为 false） */
  resumable: boolean;
}

/** 上下文压缩方式（2026-12-06 压缩重做）：prune=只清理早期工具输出（不调模型），
 *  summarize=更早的对话整理成了结构化摘要 */
export type CompactionMode = 'prune' | 'summarize';

/** 会话历史条目（session.history 回执；WAL 摘要级投影——工作台打开会话加载
 *  聊天记录，IM embedded 与工作台同一会话跨端共用。ok/summary 旧 WAL 行可缺；
 *  args=脱敏 JSON 字符串（D33 §3.4 工具卡回放保真），旧行可缺；
 *  ts/turnDoneAt=turn 行 created_at 配对（折叠统计行冻结用时回放，旧行可缺）；
 *  reasoning=思考全文（assistant.thinking 行投影，重开还原过程区）；
 *  error=回合错误（turn.error 行投影，2026-11-23：错误卡重开保留——
 *  模型不可用/流中断/超限等重进会话可见，旧行无此类型）；
 *  turnLimit=回合步数收口（turn.limit 行投影，2026-12-01 步数上限软化——
 *  提示卡重开保留，旧行无此类型） */
export type HistoryItem =
  | {
      kind: 'user';
      text: string;
      ts?: number;
      turnDoneAt?: number;
      /** 本轮附件（user.text 行投影；旧 WAL 行缺省 undefined） */
      attachments?: AttachmentMeta[];
      /** 本回合 LLM 调用数（回合内 assistant.done 行数；旧 WAL 行照常可算——按行数，
       *  不依赖行内字段。与直播 stream.done 次数同源同口径） */
      llmCalls?: number;
      /** 运行中补充指令（D49 steer；user.steer 行投影，普通 user.text 行缺省）：
       *  seq=会话内单调序号；state=injected 已注入当前回答 / dropped 未处理（停止或
       *  出错收口时仍在队列）。缺省=尚未注入（旧 WAL/事件未到） */
      steer?: { seq: number; state?: 'injected' | 'dropped' };
      /** 消息来源（2026-12-30 D61 v2：user.text 行 source 投影）——external=系统/
       *  外部注入（进化事项通知、D56 外部事件），非用户发言：渲染为系统通知行而非
       *  用户气泡；缺省=普通用户消息 */
      source?: string;
    }
  /** 补充指令被丢弃（steer.dropped 行投影；D49）：紧跟在对应的补充 user 项之后，
   *  客户端按 count 渲染「N 条补充指令未处理」系统行（与直播 steer.event 同文案单源） */
  | { kind: 'steerDropped'; count: number }
  | { kind: 'assistant'; text: string }
  | { kind: 'reasoning'; text: string }
  | {
      kind: 'error';
      code: number;
      message: string;
      fatal: boolean;
      turn?: TurnEndInfo;
      /** 模型错误的结构化详情（2026-12-06；camelCase 原样透传，消费方经 parseErrorDetail） */
      detail?: ErrorDetail;
    }
  /** 回合步数收口（turn.limit 行投影；2026-12-01 步数上限软化——不再 paused
   *  卡死，重开回放还原提示卡「回复继续接续」，旧 WAL 行无此类型） */
  | { kind: 'turnLimit'; steps: number }
  /** 回合输出被长度上限截断（turn.truncated 行投影；2026-12-02：此前按正常完成
   *  静默收口，用户看到半句话以为模型自己停了——重开回放还原提示卡） */
  | { kind: 'turnTruncated' }
  /** 回合被用户「停止」中断（turn.end 行 interrupted 旗投影；2026-12-02：此前中断的
   *  半截回复重开按正常完成静默呈现——重开回放还原「已停止」提示，旧 WAL 行无此类型） */
  | { kind: 'turnInterrupted' }
  /** 上下文压缩完成（compaction.done 行投影；2026-12-03：压缩此前完全无 UI——
   *  直播靠 compactionEvent 瞬态条，重开凭此行还原「已压缩」灰条，旧 WAL 行无此类型）。
   *  mode/keptRounds/summary 是 2026-12-06 新增，旧行没有（按旧文案显示） */
  | {
      kind: 'compaction';
      freedTokens: number;
      degraded: boolean;
      mode?: CompactionMode;
      keptRounds?: number;
      summary?: string;
      /** 摘要器失败的原因（degraded=true 时有；旧 WAL 行没有） */
      degradedReason?: string;
    }
  /** hook 执行行（hook.run 行投影；D50 过程区「hooks」组。旁路观察行不进模型
   *  上下文，旧 WAL 行无此类型） */
  | {
      kind: 'hook';
      /** 生命周期事件名（SessionStart / PreToolUse / …，PascalCase） */
      event: string;
      hookId: string;
      /** user / plugin:<id>@<ver> */
      source: string;
      /** allow / deny / ask / block / context / rewrite / error / skipped */
      decision?: string;
      durationMs?: number;
      /** 阻断原因 / 失败·超时·跳过摘要（≤200 字） */
      summary?: string;
    }
  // 2026-12-12：risk/exitCode/durationMs/blockedCode/truncated 仅 run.history（子 agent
  // 过程流）投影带；会话历史行不带（缺省）——旧 WAL 行同样缺省
  | {
      kind: 'tool';
      callId: string;
      tool: string;
      ok?: boolean;
      summary?: string;
      args?: string;
      risk?: RiskLevel;
      exitCode?: number;
      durationMs?: number;
      blockedCode?: number;
      truncated?: boolean;
    };

/**
 * 工具 args 归一（D33 §2 存量坑修复）：self 工具的 wire args 是 JSON **字符串**
 * （bridge.rs 包 Value::String 上行）——统一 parse 成
 * 对象；解析失败/非对象回落 {}。normalizeEvent 与 historyToStreamItem 共用。
 */
export function parseToolArgs(raw: unknown): Record<string, unknown> {
  if (typeof raw === 'string') {
    try {
      const v: unknown = JSON.parse(raw);
      return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : {};
    } catch {
      return {};
    }
  }
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
    return raw as Record<string, unknown>;
  }
  return {};
}

/** 审批记忆粒度（09 §4.2 三级记忆） */
export type GrantScope = 'once' | 'session' | 'permanent';

/** 知识记忆类型（D15 §2.1 四类 + D37 status=项目进度台账） */
export type MemoryType = 'user' | 'project' | 'feedback' | 'reference' | 'status';

/** 会话元信息（agent_session 表投影，D08 §6.1） */
export interface AgentSessionMeta {
  id: string;
  title: string;
  workspace: string;
  mode: PermissionMode;
  /** 会话级模型直达引用（0023 多供应商；p:<providerId>:<model>；缺省=本地默认模型——
   *  2026-11-26 对话档位单档化：快/强档位与 modelPolicy 字段退役） */
  modelOverride?: string;
  /** 场景形态（2026-12-01 贯通 session.list）：embedded=IM 日常对话——左栏日常/任务
   *  二分权威源（此前只靠 IndexedDB embedded 映射，登出 localClearAll 清库后映射
   *  恒空，日常会话全落错「任务」区）；缺省=老协议行（回退映射兜底） */
  form?: 'embedded' | 'workbench';
  /** embedded 会话来源聊天 ID（「回到聊天」按钮兜底数据源；映射被登出清理后仍可达） */
  convId?: string;
  /** 会话来源标记（011 迁移列；缺省=用户主动创建）。
   *  project-lead / project-evolution 是隐形会话（不进工作台左栏、不弹通知）；
   *  project-issue=事项会话，进工作台列表但归到所属项目下面（见 parentWorkspace/issueId） */
  origin?: string;
  /** D57：事项会话对应的项目号（I-001）；仅 origin=project-issue 行有 */
  issueId?: string;
  /** D57：事项会话归属的项目目录（工作树在 evolution/wt/<issueId>，左栏归组用） */
  parentWorkspace?: string;
  status: SessionStatus;
  createdAt: number;
  updatedAt: number;
  endedAt?: number;
  summary?: string;
}

/** 会话存储占用行（session_storage→RT session.storage；2026-12-28「会话清理」推荐） */
export interface SessionStorageItem {
  id: string;
  /** 会话事件条数（agent_event 行数；空会话 0） */
  events: number;
  /** 事件 payload 字节合计（不含 FTS/索引开销） */
  bytes: number;
}

/** 会话清理回执（session_cleanup_delete）：批量删除 + 回收库空闲页 */
export interface SessionCleanupResult {
  /** 已删除的会话 id */
  deleted: string[];
  /** 删除失败（如回合进行中）：逐条原因 */
  failed: { id: string; message: string }[];
  /** VACUUM 前后库文件字节（null=没删掉任何会话或整理失败） */
  vacuum: { beforeBytes: number; afterBytes: number } | null;
}

/** 子 Agent run 行（D16 §3.1 agent_run 投影；runs.list 数据源） */
export interface RunInfo {
  id: string;
  sessionId: string;
  rootSessionId: string;
  parentRunId: string;
  parentCallId: string;
  kind: 'probe' | 'explorer' | 'general_purpose' | 'expert' | 'terminal';
  defRef: string;
  status: 'running' | 'done' | 'failed' | 'cancelled' | 'interrupted';
  etaHintMs: number;
  etaActualMs: number;
  summary: string;
  createdAt: number;
  startedAt: number;
  endedAt?: number;
}

/** D19 项目（agent_workspace 投影；workspace.list/register 数据形状） */
export interface AgentWorkspaceInfo {
  /** ws-<ms>-<n> */
  id: string;
  /** realpath（唯一身份锚点） */
  path: string;
  name: string;
  isRepo: boolean;
  trusted: boolean;
  lastOpenedAt: number;
  createdAt: number;
}

/** 审批卡参数预览（D08 §6.3 preview 联合；read/read-sensitive=2026-11-26 读审批化） */
export type PermissionPreview =
  | { kind: 'command'; command: string; cwd: string; dangerFlags: string[] }
  | { kind: 'diff'; file: string; addLines: number; delLines: number }
  | { kind: 'read'; path: string }
  | { kind: 'read-sensitive'; path: string }
  | { kind: 'write'; path: string }
  | { kind: 'obo'; target: string; scopes: string[] };

/** 工具结果被拦截信息（D11 §4 tool.result blocked；code=8020-8026） */
export interface ToolBlocked {
  rule: string;
  kind: 'path' | 'network' | 'resource' | 'rule' | 'danger-cmd' | 'permission';
  code: number;
}

/** D20 澄清选项（clarify.request.options 项） */
export interface ClarifyOptionDTO {
  label: string;
  description?: string;
}

/** 一轮 LLM 调用用量（D36）：in=prompt（当前上下文大小）、out=completion、
 *  cached=缓存命中 tokens（上游未上报则缺省）、model=上游实际模型名（快照名可含日期） */
export interface TurnUsage {
  in: number;
  out: number;
  cached?: number;
  model?: string;
}

/** 会话累计模型用量（2026-12-03）：assistant.done 行累计（与直播 stream.done 同源同数）。
 *  口径=带 usage_in 的行计 calls/in；带 cached 的行另计缓存三桶——cachedIn=缓存桶内行的
 *  in 合计（「缓存」会话平均命中率的分母只含可比步，上游未回缓存不臆造 0%） */
export interface UsageTotals {
  in: number;
  cached: number;
  cachedIn: number;
  calls: number;
  cachedCalls: number;
  model?: string;
}

/**
 * 会话历史查询结果（D36）：items=历史条目；usage=WAL 最后一条 assistant.done 的用量
 * （重启后输入框状态条恢复用）；totals=会话累计用量（2026-12-03，「缓存」会话平均
 * 重启恢复的数据源）；旧会话/无记录时 usage/totals 缺省
 */
export interface HistoryLoadResult {
  items: HistoryItem[];
  usage?: TurnUsage;
  totals?: UsageTotals;
}

/** 消息回退回执载荷（2026-12-03 session.rollback.result 增）：回退后剩余 WAL 投影的
 *  用量——调用方（submitEdit）用它覆盖本地最近一次用量与会话累计表，被删回合的量
 *  不再残留失真 */
export interface RollbackUsage {
  usage?: TurnUsage;
  totals?: UsageTotals;
}

/**
 * UI 订阅的 Agent 事件联合（D08 §5.2 IPC 事件表的 camelCase 镜像）。
 * 命名 ↔ 协议：streamDelta=stream.delta / stateChanged=session.state /
 * toolCall=tool.call / toolResult=tool.result / permissionRequest=permission.request /
 * permissionResponse=permission.response / memorySaved=memory.saved（D15 §2.4）/
 * modelSwitched=model.switched / sessionEnded=session.ended
 */
export type AgentEvent =
  | { type: 'streamDelta'; sessionId: string; seq: number; delta: string; channel: 'text' | 'reasoning' }
  | { type: 'streamDone'; sessionId: string; finishReason: string; usage: TurnUsage }
  /** 回合内自动重试（stream.retry UNT；2026-12-02）：某步模型请求瞬时失败后会话循环
   *  退避重发同一请求。reset=true=失败那次已流出半截内容，须丢弃本步尾部文本段 */
  | { type: 'streamRetry'; sessionId: string; attempt: number; maxAttempts: number; reason: string; reset: boolean }
  /** 上下文压缩过程（compaction.event UNT；2026-12-03）：压缩是步间同步调用（此前
   *  25-85s 界面完全静止=「像断掉」观感的主构成）。start=开始生成摘要（插瞬态条；
   *  只清理、不调模型的压缩不发 start），done=完成（原位替换为结果灰条；degraded=
   *  摘要模型未响应、改用机械整理的交接摘要），cancelled=摘要中途被停止（移除瞬态条）。
   *  mode/keptRounds/summary 是 2026-12-06 新增；旧运行时不发 degraded */
  | {
      type: 'compactionEvent';
      sessionId: string;
      phase: 'start' | 'done' | 'cancelled';
      mode?: CompactionMode;
      freedTokens: number;
      keptRounds?: number;
      degraded: boolean;
      summary?: string;
      /** 摘要器失败的原因（degraded=true 时有） */
      degradedReason?: string;
    }
  /** 协议级错误（error NTF：8011 模型错误、8010 上下文超限、8013 未配置供应商；sessionId
   *  可空=全局错误）；turn=错误终止了回合时的回合级信息（非回合级错误缺省）；
   *  detail=模型错误的结构化详情（2026-12-06，旧运行时不带） */
  | { type: 'error'; sessionId: string; code: number; message: string; fatal: boolean; turn?: TurnEndInfo; detail?: ErrorDetail }
  | { type: 'stateChanged'; sessionId: string; state: SessionStatus; reason?: string }
  /** 运行中补充指令的注入/丢弃通知（steer.event UNT；D49）：seqs=本批涉及的补充
   *  序号（agent_input 受理为 steer 时回执的 seq）。injected=已在步界注入当前回合；
   *  dropped=停止/出错收口时仍在队列被丢弃（客户端另落「N 条补充指令未处理」系统行） */
  | { type: 'steerEvent'; sessionId: string; state: 'injected' | 'dropped'; seqs: number[] }
  // D57 v6 §2.2：本回合是否后台（巡检/到期/回报轮）——前端整轮不渲染
  | { type: 'turnScope'; sessionId: string; bg: boolean }
  /** hook 触发通知（hook.event UNT；D50）：finished=一条 hook 跑完（过程区
   *  「hooks」组一行）；skipped=配置非法（8061）/未信任跳过；notice=message 是
   *  hook 的 systemMessage（顶部一次性提示）。持久走会话历史 hook 行（不经此） */
  | {
      type: 'hookEvent';
      sessionId: string;
      event: string;
      hookId: string;
      source: string;
      phase: 'finished' | 'skipped' | 'notice';
      decision?: 'allow' | 'deny' | 'ask' | 'block' | 'context' | 'rewrite' | 'error';
      exit?: number;
      durationMs?: number;
      timedOut?: boolean;
      message?: string;
    }
  | {
      type: 'toolCall';
      sessionId: string;
      callId: string;
      tool: string;
      args: Record<string, unknown>;
      risk: RiskLevel;
      parallel?: boolean;
      source?: 'self';
    }
  | {
      type: 'toolResult';
      sessionId: string;
      callId: string;
      ok: boolean;
      summary: string;
      truncated?: boolean;
      exitCode?: number;
      durationMs?: number;
      blocked?: ToolBlocked;
    }
  | {
      type: 'permissionRequest';
      sessionId: string;
      requestId: string;
      tool: string;
      risk: RiskLevel;
      reason: string;
      preview: PermissionPreview;
      options: GrantScope[];
    }
  | {
      type: 'permissionResponse';
      sessionId: string;
      requestId: string;
      decision: 'allow' | 'deny' | 'cancelled';
      scope?: GrantScope;
    }
  /** D20 澄清提问（clarify.request；不超时——等用户或「停止」中断） */
  | {
      type: 'clarifyRequest';
      sessionId: string;
      questionId: string;
      question: string;
      header?: string;
      options: ClarifyOptionDTO[];
      multiSelect: boolean;
    }
  /** D20 澄清回执镜像（clarify.response 回显；answered=已答 / cancelled=中断） */
  | {
      type: 'clarifyResponse';
      sessionId: string;
      questionId: string;
      decision: 'answered' | 'cancelled';
      answers: string;
    }
  | { type: 'memorySaved'; sessionId: string; name: string; title: string; memoryType: MemoryType; updated: boolean; scope?: 'user' | 'project'; workspaceName?: string }
  | { type: 'sessionEnded'; sessionId: string; summary: string }
  /** 模型切换回执（model.switched；2026-11-26 单档化：档位 from/to 退役——modelOverride
   *  缺省=默认模型）。reason=auto/user/stale：stale=会话原来指向的模型已不在供应商
   *  清单里，运行时自愈回默认模型（2026-12-06；发在回合开始或续跑时） */
  | { type: 'modelSwitched'; sessionId: string; modelOverride?: string; reason: string }
  /**
   * 子 Agent（D16 类型 1：探查/通用子 agent）。sub_id 即持久任务 id（agent- 前缀+32hex）；
   * spawn 携 session 归属，event 按 runId 定位会话流内卡片。task=完整任务提示词
   * （主 agent 发给子 agent 的原文，右栏过程流顶部用户条目用）；taskDigest=60 字
   * 单行摘要（主流子任务行用）。旧运行时缺 task → 回落 taskDigest
   */
  | { type: 'subagentSpawn'; sessionId: string; runId: string; taskDigest: string; task: string; toolSubset: string[]; /** 派发类型（2026-12-18 起随 spawn 下发；旧运行时缺省 → 回落 runs.list 的类型） */ kind?: string }
  | { type: 'subagentEvent'; sessionId: string; runId: string; phase: 'spawn' | 'delta' | 'done' | 'fail'; summary?: string }
  | { type: 'subagentJoin'; sessionId: string; results: Array<{ runId: string; ok: boolean; summary: string }> }
  /**
   * 子 Agent 过程明细（D33 §3.2：probe 每步文本/思考/工具外发，按 runId 路由
   * sideStreams 侧栏 run 流，不进主时间线。text=每模型轮整段；reasoning=
   * 思考（2026-12-12：delta=true 流式增量直播、false 整段——回放）；argsMasked=
   * 脱敏 JSON 字符串；tool_result 的 exitCode/truncated/blockedCode 与主
   * tool.result 同口径，旧事件缺省）
   */
  | {
      type: 'subagentTrace';
      sessionId: string;
      runId: string;
      item:
        | { kind: 'text'; text: string }
        | { kind: 'reasoning'; text: string; delta: boolean }
        | { kind: 'tool_call'; callId: string; tool: string; argsMasked: string; risk: RiskLevel }
        | {
            kind: 'tool_result';
            callId: string;
            ok: boolean;
            summary: string;
            durationMs: number;
            exitCode?: number;
            truncated?: boolean;
            blockedCode?: number;
          };
    }

/** agent_input 受理结果（D49 steer 分流）：mode=turn 新回合；mode=steer 补充指令
 *  （seq=会话内序号，steer.event 据此回填角标） */
export type SendResult = { ok: true; mode: 'turn' } | { ok: true; mode: 'steer'; seq: number };

/**
 * Agent 桥接接口：UI 只面对该接口（D08 §5.1 Tauri 命令表的前端封装）。
 * mock/tauri 双实现，getAgentBridge() 运行时选择。
 */
export interface AgentBridge {
  readonly kind: 'mock' | 'tauri';

  /** 订阅事件流（宿主→WebView 镜像），返回取消订阅 */
  onEvent(cb: (event: AgentEvent) => void): () => void;

  /** 会话列表（session_list，按 updated_at 倒序） */
  listSessions(): Promise<AgentSessionMeta[]>;
  /** 新建会话（agent_start_session：workspace + 模式 + 模型直达引用（0023 可选；
   *  缺省=本地默认模型。2026-11-26 单档化：档位参数 modelPolicy 退役）；
   *  title 可选初始标题（IM embedded 来源名「与xxx的对话」），缺省占位由首条消息 rename 派生；
   *  origin 场景来源（2026-11-23，embedded 专用），任务/项目不传；
   *  （值守按回合：D56 起外部事件的消息带 source=external，创建时不设） */
  startSession(workspace: string, mode: PermissionMode, model?: string, title?: string, origin?: SessionOriginInfo): Promise<AgentSessionMeta>;
  /** 发送用户消息（agent_input；UI 乐观上屏，回复经 streamDelta 事件回流）；
   *  thinking 思考三档（2026-11-11 轮级生效）缺省=medium；
   *  attachments 附件（2026-11-26：本机路径引用，壳校验后透传 RT——图片走视觉
   *  通道/读授权登记）。
   *  受理形态（D49 steer）：mode=turn 新回合；mode=steer 回合活跃期到达、按补充
   *  指令受理（seq=会话内序号，对应后续 steer.event 的 seqs）——不打断在跑回合。
   *  同步被拒（8014 排队过多等）照常抛错 */
  sendMessage(
    sessionId: string,
    text: string,
    thinking?: 'low' | 'medium' | 'high',
    attachments?: AttachmentPayload[],
    source?: 'external',
  ): Promise<SendResult>;
  /** 会话内切换模型（agent_switch_model：model 非空=直达引用 p:<id>:<model>；
   *  缺省=清引用回默认模型。回执 modelSwitched 事件。2026-11-26 单档化：档位参数退役） */
  switchModel(sessionId: string, model?: string): Promise<void>;
  /** 会话模型上下文窗口通报（2026-12-05；NTF 无回执）：把按桌面端上下文注册表
   *  （本机覆盖 > 内置预设，与用量条同源）解析出的会话当前模型窗口下发给 runtime，
   *  压缩阈值按它走。source：ref=按直达引用里的模型名解析（对之后的请求恒成立）/
   *  upstream=按上游回报的实际模型名解析（runtime 只在最近一次响应出自当前模型时采信） */
  setModelContextWindow(sessionId: string, model: string, contextWindow: number, source: 'ref' | 'upstream'): Promise<void>;
  /** 中断当前轮（agent_interrupt：LLM 流内/工具间检查点断，收口 idle 可继续追问；
   *  2026-11-11 取代旧 pause/resume 用户通道——暂停按钮已移除） */
  interrupt(sessionId: string): Promise<void>;
  /** 回合续跑（agent_resume → session.resume；2026-12-02）：上一回合因模型错误失败
   *  中断后原样重发——不追加用户消息，历史完整，步数从零计。上一回合已正常结束
   *  runtime 回 8002（reject） */
  resume(sessionId: string): Promise<void>;
  /** 会话重命名（agent_rename：RT 落库 + 宿主缓存同步；返回截断后的最终标题） */
  renameSession(sessionId: string, title: string): Promise<string>;
  /** 删除会话（agent_delete_session→RT session.delete：回合运行中拒绝 8002；
   *  整体清除运行态+持久层——聊天历史/运行记录/上下文等不可恢复，宿主缓存行同步移除） */
  deleteSession(sessionId: string): Promise<void>;
  /** 会话存储占用统计（session_storage→RT session.storage；2026-12-28「会话清理」）：
   *  逐会话事件条数 + payload 字节——清理面板挑候选/排序/估释放量的数据源（点开面板才拉） */
  sessionStorage(): Promise<SessionStorageItem[]>;
  /** 会话清理（session_cleanup_delete；2026-12-28）：批量删除 + 回收磁盘（逐个走
   *  session.delete，有删成功即跑一次 VACUUM）；回合进行中的会话删不掉，列在 failed */
  cleanupSessions(sessionIds: string[]): Promise<SessionCleanupResult>;
  /** 结束会话（agent_stop，reason=user） */
  endSession(sessionId: string): Promise<void>;
  /** 会话历史（session.history 直读 WAL：打开会话加载聊天记录；空=无历史；
   *  D36：附最后一条 assistant.done 用量（重启后状态条恢复）） */
  loadHistory(sessionId: string): Promise<HistoryLoadResult>;
  /** 消息回退（session.rollback，2026-12-03 工作台消息编辑重发）：删第 userIndex 条
   *  （0 起，按 WAL user.text 行计）用户消息及其后全部事件（对话历史回退，文件不动）；
   *  expectText=被回退消息原文校验（不符 RT 回 8003 防漂移误删）；
   *  回合进行中回 8002 */
  rollbackMessage(sessionId: string, userIndex: number, expectText: string): Promise<RollbackUsage | undefined>;
  /** run 历史（D33 run.history：子 agent 侧栏过程回放——spawn→User/trace→Assistant·Tool；空=无过程行） */
  loadRunHistory(runId: string): Promise<HistoryItem[]>;
  /** 全局紧急停止（agent_emergency_stop：杀进程组 + 未决审批作废，INT-AG-12） */
  emergencyStop(): Promise<void>;
  /** 审批回应（agent_approve / agent_reject；editedArgs=命令卡改后回传，09 §6.1） */
  respondPermission(
    requestId: string,
    decision: 'allow' | 'deny',
    scope?: GrantScope,
    editedArgs?: Record<string, unknown>,
  ): Promise<void>;
  /** 澄清回答（D20 agent_clarify_respond；answers=所选 label，freeText=「其他」补充） */
  respondClarify(questionId: string, answers: string[], freeText?: string): Promise<void>;
  /** 会话内切换权限模式（agent_set_mode） */
  setMode(sessionId: string, mode: PermissionMode): Promise<void>;

  /** 取消后台 run（agent_run_cancel → run.cancel：terminal 后台命令/探查/专家通用） */
  cancelRun(runId: string): Promise<void>;

  /** D19 项目登记（workspace.register：realpath upsert，同目录重复打开不换身份） */
  registerWorkspace(path: string, name?: string): Promise<AgentWorkspaceInfo>;
  /** D19 项目列表（workspace.list；last_opened_at 倒序） */
  listWorkspaces(): Promise<AgentWorkspaceInfo[]>;
  /** D19 项目移除登记（workspace.forget；只删登记，不动会话/记忆分区） */
  forgetWorkspace(id: string): Promise<void>;

  /** run 清单（D16 §3.1 runs.list；sessionId 缺省=全部） */
  listRuns(sessionId?: string): Promise<RunInfo[]>;
}

// ---- 展示映射（纯数据，组件与 store 共用）----

/** 会话是否阻塞在等用户介入（waiting_permission=审批卡 / waiting_clarify=提问卡）。
 *  运行中/子任务并行不算——那是 agent 在忙，不需要人。列表「待处理」提示、
 *  IM 会话行 chip 与「阻塞中」汇总共用此口径（2026-12-10 用户报修「某个会话进入
 *  需要审批/需要选择没在会话列表展示，不打开会话就不知道哪个在阻塞」） */
export function isBlockedStatus(status: SessionStatus | undefined): boolean {
  return status === 'waiting_permission' || status === 'waiting_clarify';
}

/** 阻塞态短文案（列表位宽有限，比 SESSION_STATUS_LABELS 更短）；非阻塞态=空串 */
export function blockedStatusText(status: SessionStatus | undefined): string {
  if (status === 'waiting_permission') return '待审批';
  if (status === 'waiting_clarify') return '待选择';
  return '';
}

/** 会话是否在跑（running/subagent_fanout）：agent 在忙、不需要人。与 isBlockedStatus
 *  互补——项目行「N 运行中」徽标与阻塞「N 待处理」徽标共用一套折叠兜底口径
 *  （2026-12-19 用户报修「折叠了不知道哪个项目中有运行的会话」） */
export function isRunningStatus(status: SessionStatus | undefined): boolean {
  return status === 'running' || status === 'subagent_fanout';
}

/** D11 §3 状态枚举中文（状态徽标/列表状态点共用） */
export const SESSION_STATUS_LABELS: Record<SessionStatus, string> = {
  idle: '空闲',
  running: '运行中',
  waiting_permission: '需要审批',
  waiting_clarify: '等你回答',
  subagent_fanout: '子任务并行',
  paused: '已暂停',
  error: '错误',
  ended: '已结束',
};

/** 权限模式官方中文名与一句话说明（D13-A1 §2；full-auto 升档需二次确认）
 *  「项目与工作空间」= 可信读区（2026-12-04）：会话工作区、用户工作空间、工作台已登记项目
 *  ——其内读取三档都不弹卡，之外的读取才按档位审批（敏感文件除外，恒审批） */
export const AGENT_MODE_OPTIONS: Array<{ value: PermissionMode; label: string; desc: string }> = [
  { value: 'ask', label: '变更前确认', desc: '任何变更（写文件/执行命令）前都先问你' },
  { value: 'auto-edit', label: '自主', desc: '文件修改与命令自动执行；仅危险命令、触人操作、敏感及项目与工作空间之外的读取需审批' },
  { value: 'full-auto', label: '完全控制', desc: '在自主档基础上，读取项目与工作空间之外的文件也不再审批；危险命令与触人操作仍需审批' },
];

/** 风险级中文（工具卡/审批卡徽标） */
export const RISK_LABELS: Record<RiskLevel, string> = { low: '低危', mid: '中危', high: '高危' };

/** run 类型中文（右栏内容坞 tab/历史子任务下拉共用） */
/** run 类型标签（probe=旧值遗留行；explorer/general_purpose 自 2026-12-18 起按派发类型落库） */
export const RUN_KIND_LABELS: Record<RunInfo['kind'], string> = {
  probe: '探查',
  explorer: '探查',
  general_purpose: '通用',
  expert: '专家',
  terminal: '终端',
};

/** run 类型中文（未知类型回落原值）——词表单源在 agent 侧
 *  `loop_runner::RUN_KINDS`，前端加类型前先看那边；这里只负责不把未知值
 *  渲染成空白（2026-12-18：kind 从 schema 枚举放开，词表可能先于前端更新） */
export function runKindLabel(kind?: string): string {
  if (!kind) return '';
  return RUN_KIND_LABELS[kind as RunInfo['kind']] ?? kind;
}

/** run 状态中文（同上） */
export const RUN_STATUS_LABELS: Record<RunInfo['status'], string> = {
  running: '运行中',
  done: '完成',
  failed: '失败',
  cancelled: '已取消',
  interrupted: '已中断',
};
