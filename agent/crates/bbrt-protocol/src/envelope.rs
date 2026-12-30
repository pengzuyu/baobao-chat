//! stdio JSONL 协议消息与信封（D11 §2.1 / §4 全消息表，v1 共 44 个消息类型 = 38 + D15 追加 6）。
//!
//! 落码约定：
//! - 消息枚举用 `#[serde(tag = "type")]` 判别：序列化形如 `{"type":"session.start", ...字段}`；
//!   `Envelope::wrap/unwrap` 负责把 `type` 提升到信封层、其余字段收进 `payload`，
//!   对齐 D11 §4 线路格式 `{"v":1,"id":"h-..","type":"..","ts":..,"payload":{..}}`。
//! - 前向兼容：不开 `deny_unknown_fields`（未知字段必须容忍）；未知消息 type 的
//!   "忽略+计数上报"决策属调用方（bbrt-hostapi），本 crate 只报反序列化错误。
//! - 可选字段一律 `Option`（缺席不序列化），集合字段带 `default` 容忍缺省。

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 协议当前版本（D11 §2.1 version.rs：PROTOCOL_VERSION=1；协商语义见 §10.2）
pub const PROTOCOL_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// 共享枚举（D11 §2.1 common.rs 对应；序列化名以 §4 payload 说明与 §11 DDL CHECK 为准）
// ---------------------------------------------------------------------------

/// 权限模式三档（09 篇；"ask"/"auto-edit"/"full-auto"）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    Ask,
    AutoEdit,
    FullAuto,
}

/// 工具风险级（TODO: 分级口径与 09 篇风险矩阵对齐）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

/// 三级权限记忆授权范围（09 §4.2）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrantScope {
    Once,
    Session,
    Permanent,
}

/// 权限确认决定（permission.response）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Allow,
    Deny,
}

/// 审批落定结果（RT→宿主镜像上行）：allow/deny=用户应答回执，
/// cancelled=「停止」中断时运行时主动作废（下行应答不出现此值）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedDecision {
    Allow,
    Deny,
    Cancelled,
}

/// 提问落定结果（RT→宿主镜像上行）：answered=已作答，cancelled=「停止」中断
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClarifyResolution {
    Answered,
    Cancelled,
}

/// 澄清选项（clarify.request.options 项；D20）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClarifyOption {
    /// 选项短文案（回答回传此值）
    pub label: String,
    /// 补充说明（可选，UI 副行展示）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 会话结束原因（session.end）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndReason {
    Normal,
    Logout,
    Revoked,
}

/// 工具热重载原因（tools.reload：app/skill/policy/plugin）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolsReloadReason {
    App,
    Skill,
    Policy,
    /// 插件装卸/启禁（D22/L3：skills 重扫多根 + MCP 重配后）
    Plugin,
    /// hooks 配置变化（D50：eco/hooks.json / 插件 hooks 文件 / 信任表；
    /// 插件装卸复用 Plugin 原因亦可，这里给设置页一个语义明确的理由）
    Hook,
}

/// MCP server 装配 wire（mcp.config 载荷；D22 §5.3）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerWire {
    /// 命名空间段：工具全名 mcp.{name}.{tool}
    pub name: String,
    pub transport: McpTransportWire,
    /// 来源元数据（D26 OQ-3 同批自省面：list_plugins 工具据此回答
    /// "装了哪些插件"——corp/local/plugin/personal 四源标注）。
    /// Option 缺省=旧宿主 wire 零兼容负担
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<McpServerMetaWire>,
}

/// server 来源元数据 wire（list_plugins 自省面；宿主装配期填）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerMetaWire {
    /// 来源：corp（公司域网关）/ local（壳本地工具面）/ plugin / personal
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    /// 展示名（plugin.json name，缺省回落 plugin_id）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_name: Option<String>,
    /// 插件 activeVersion（非插件源为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// 传输配置 wire（stdio 子进程 / 远程 HTTP；env 为 map 形态，Runtime 侧转 Vec 对）。
/// 变体字段名自带 rename_all：枚举容器级 rename_all 只传导变体名
/// （stdio/http），不传导变体字段——漏写曾致宿主 camelCase `baseUrl`
/// 永久 9001 解析失败（mcp.config/装配全链静默拒收，2026-11-26 真机破案）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum McpTransportWire {
    #[serde(rename_all = "camelCase")]
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: std::collections::HashMap<String, String>,
    },
    #[serde(rename_all = "camelCase")]
    Http {
        base_url: String,
        /// 自定义请求头（外部系统鉴权如 Private-Token；值中 `${BBC_USER_TOKEN}`
        /// 由 Runtime 调用层动态替换——token 15min 轮换不静态化；`${CONFIG:*}`
        /// 宿主装配时已替换。自定义 Authorization 覆盖自动 Bearer。D22 §6.1/L4）
        #[serde(default)]
        headers: std::collections::HashMap<String, String>,
        /// 统一身份声明（D38：`x-bbc-auth` 归一后的 wire 形态）——声明即由
        /// Runtime 按受众取 agent 票逐请求注入 Bearer；None=匿名调用不注入
        #[serde(default)]
        auth: Option<McpAuthWire>,
    },
}

/// 统一身份 wire（D38 §3.5）：type 固定 "obo"；audience 由宿主装配期显式填
/// （生态应用=该 server url、corp=bbc-corp），Runtime 不做任何推导；scope=
/// 可选权限收窄（缺省空=票按用户全量签，见宿主换票请求）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAuthWire {
    pub r#type: String,
    pub audience: String,
    #[serde(default)]
    pub scope: Vec<String>,
}

/// D38 保留逻辑受众（与服务端 platform/agentjwt 常量同值——内部端点收编单票制）
pub const AUD_CORP: &str = "bbc-corp";
pub const AUD_AIGW: &str = "bbc-aigw";

/// 单张 agent 票（obo.token 载荷元素；D38 §3.5——audience 为该票唯一预期消费方）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OboTokenEntry {
    pub audience: String,
    pub token: String,
    /// 过期时刻（unix 秒；宿主按 OBO_EXP_MARGIN 预留缓冲后交付）
    pub exp: u64,
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// OBO 续签原因（obo.renew）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenewReason {
    Expiring,
    Insufficient,
}

/// 上下文压缩阶段（compaction.event）。cancelled（2026-12-06）：摘要中途被停止，
/// 本次压缩作废、历史不动——界面据此收掉「压缩中」瞬态条
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionPhase {
    Start,
    Done,
    Cancelled,
}

/// 上下文压缩方式（2026-12-06）：prune=只清理旧工具结果（不调模型），
/// summarize=更早的对话换成了结构化摘要
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMode {
    Prune,
    Summarize,
}

/// 子 Agent 生命周期（subagent.event）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentPhase {
    Spawn,
    Delta,
    Done,
    Fail,
}

/// 子 Agent 过程条目（D33 §3.2 subagent.trace 的 item 四态：每模型轮整段文本 /
/// 思考 / 工具发起（脱敏后）/ 工具落定）。WAL `subagent.trace` 行 payload 同构复用
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SubagentTraceItem {
    #[serde(rename = "text")]
    Text { text: String },
    /// 思考（2026-12-12 子 agent 过程对齐工作台，此前 reasoning 丢弃不外发）：
    /// delta=true 流式增量（直播 sink-only 不落 WAL）；delta=false 整段全文
    /// （模型轮结束落 WAL，run.history 回放还原）。缺省 false=旧读者按整段处理
    #[serde(rename = "reasoning", rename_all = "camelCase")]
    Reasoning {
        text: String,
        #[serde(default)]
        delta: bool,
    },
    #[serde(rename = "tool_call", rename_all = "camelCase")]
    ToolCall {
        call_id: String,
        tool: String,
        args_masked: String,
        risk: RiskLevel,
    },
    #[serde(rename = "tool_result", rename_all = "camelCase")]
    ToolResult {
        call_id: String,
        ok: bool,
        summary: String,
        duration_ms: u64,
        /// 与主 tool.result 同口径（2026-12-12：此前子 agent 工具卡无 exit 码 /
        /// 截断标记 / 拦截码——终端命令看不出非零退出，被拦只显「失败」）；旧 WAL 行缺省
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked_code: Option<u32>,
    },
}

/// 模型切档原因（model.switched）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelSwitchReason {
    /// 运行时自动切换
    Auto,
    /// 用户切换
    User,
    /// 降档
    Downgrade,
    /// 会话原模型已解析不到（供应商被删、旧会话指向已退役的供应商），运行时回落
    /// 本地默认模型（2026-12-06）。单列是为了让前端提示「模型已变更」——这是用户
    /// 没主动做的变更，不能悄悄发生
    Stale,
}

/// 模型调用失败的结构化详情（2026-12-06 模型直连）：错误事件与 `turn.error` 历史条目
/// 可选携带。此前所有模型错误压成一个 8011 加一句笼统文案，密钥无效、余额不足、
/// 模型不存在、地址填错在界面上长得一样，也没有「去哪儿修」的依据。前端据
/// `reason` 出标题与建议动作，据 `retryable` 决定出不出「重试」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorDetail {
    /// 错误类别稳定标识（前端映射表的键，不要随意改拼写）：not_configured / auth /
    /// billing / rate_limit / model_not_found / content_blocked / context_overflow /
    /// bad_request / server_error / overloaded / connect_failed / timeout / tls /
    /// bad_endpoint / stream_interrupted / protocol / unknown
    pub reason: String,
    /// 上游 HTTP 状态码（连接失败、证书、未配置等本地错误没有）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    /// 上游错误体里的 code / type（原样，可能为空）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_code: String,
    /// 上游原文摘要（去网页标签、压单行、截断；密钥已替换为掩码）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_message: String,
    /// 出错的供应商（「去设置」按 providerId 定位到该条）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 供应商主机名（不带完整地址与密钥）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// 原样重发是否有机会成功：false=确定性错误，重试无效
    pub retryable: bool,
    /// 本步骤已自动重试次数
    pub attempts: u32,
    /// 上游点名的请求参数（如 `max_tokens`、`thinking`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
}

/// 供应商下的一个模型（`model.providers` 下发项）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderModelWire {
    /// 模型 ID（即模型引用的第三段，发往上游的模型名）
    pub id: String,
    /// 界面显示名（缺省显示 ID）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// 一个 OpenAI 兼容供应商（`model.providers` 下发项）。地址与密钥出自同一条记录，
/// 运行时按模型引用解析——不存在「密钥发往别家主机」的组合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderWire {
    /// 供应商 ID（本地 uuid；模型引用 `p:<id>:<model>` 的第二段）
    pub id: String,
    pub name: String,
    /// OpenAI 兼容根地址，**需自带版本路径**（如 `https://api.deepseek.com/v1`）
    pub base_url: String,
    /// 用户 API Key（明文；仅经本 stdin 通道下发，不过 WebView、不落运行时磁盘）
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub models: Vec<ModelProviderModelWire>,
    /// 接口习惯（画像标识；2026-12-07 供应商适配层）：思考参数形态、历史思考回传、
    /// 流式思考字段名、错误码按哪一家的习惯处理。空 = 按地址识别；旧壳不带此字段
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
}

/// 测试连接结果四态（`model.probe.result`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    /// 2xx 且返回模型清单
    Ok,
    /// 密钥无效、无权限或欠费（401 / 402 / 403）
    Rejected,
    /// 连不上、超时、证书、限流等：没验成，不等于密钥错
    Unverifiable,
    /// 接口地址不对（返回了网页、泛化 404）
    BadEndpoint,
}

/// 测试连接失败原因
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeError {
    /// 错误类别标识（同 [`ErrorDetail::reason`]）
    pub reason: String,
    /// 给人看的一句话（含上游原文，密钥已掩码）
    pub message: String,
}

/// 上下文窗口的解析来源（model.context_window）：ref=按会话直达引用里的模型名
/// 解析；upstream=按上游在 stream.done 里回报的实际模型名解析
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextWindowSource {
    Ref,
    Upstream,
}

/// 流式增量通道（D11 §4：text|reasoning）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamChannel {
    Text,
    Reasoning,
}

/// tool.call 事件来源：self=本产品工具管线
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolSource {
    #[serde(rename = "self")]
    Local,
}

// ---------------------------------------------------------------------------
// payload 复合结构
// ---------------------------------------------------------------------------

/// 一轮生成用量（stream.done.usage{in,out}；字段名 `in` 是保留字，用 rename 映射）。
/// D36 增可选 cached_tokens/model：cached=上游缓存命中（未上报=None）；model=上游实际
/// 模型名（桌面端据此在本机上下文注册表解析上限，不落服务端）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(rename = "in")]
    pub in_tokens: u64,
    #[serde(rename = "out")]
    pub out_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// 会话累计模型用量（2026-12-03：输入框状态条「缓存」改会话平均命中率的数据源）。
/// 口径=WAL assistant.done 行累计（与直播 stream.done 事件同源同数）：带 usage_in
/// 的行计 calls/in；带 cached_tokens 的行另计缓存三桶——cachedIn=缓存桶内行的 in
/// 合计（平均命中率分母只含可比步，上游未回缓存的步不进分子分母，不臆造 0%）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    #[serde(rename = "in")]
    pub in_tokens: u64,
    #[serde(rename = "cached")]
    pub cached_tokens: u64,
    #[serde(rename = "cachedIn")]
    pub cached_in_tokens: u64,
    pub calls: u32,
    #[serde(rename = "cachedCalls")]
    pub cached_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// 子 Agent 汇总结果（summary ≤2k tokens，不回传原文，D11 §7）
/// 线路契约 camel：嵌套 struct 的 rename_all 不随枚举变体传导，必须自带
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentResult {
    pub sub_id: String,
    pub ok: bool,
    pub summary: String,
}

/// 工具被阻断信息（tool.result.blocked{rule,kind}；kind 见 §11 agent_sandbox_violation）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Blocked {
    pub rule: String,
    pub kind: String,
}

/// 权限确认预览（permission.request.preview{kind:command/diff/read/obo,...}）
/// TODO: diff/obo 的字段细节以 09 §6.1 审批卡设计为准
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Preview {
    Command {
        command: String,
    },
    Diff {
        path: String,
    },
    /// 文件读取审批（2026-11-26 读审批化）：sensitive=true=敏感文件红卡（仅本次）
    Read {
        path: String,
        sensitive: bool,
    },
    /// 文件写入审批（2026-12-28 写审批化）：会话工作根之外的已登记目录写入
    Write {
        path: String,
    },
    Obo {
        scopes: Vec<String>,
    },
}

// ---------------------------------------------------------------------------
// D15 记忆协议增量（D15 §2.4，追加进 D11 §4 全消息表）
// 嵌套 struct 一律自带 rename_all（rename_all 不随枚举变体传导，7698c52 教训）
// ---------------------------------------------------------------------------

/// memory.list 回执条目（D15 §2.4：{name,title,type,updated_at,hook}）
/// wire 字段名逐字照 D15：type 与 updated_at 显式 rename 覆盖 camelCase
/// （嵌套 struct 无 tag 冲突，可以持有名为 type 的线路字段）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryListItem {
    pub name: String,
    pub title: String,
    #[serde(rename = "type")]
    pub memory_type: String,
    #[serde(rename = "updated_at")]
    pub updated_at: u64,
    /// 召回触发特征（W2 启发式正则；无则为空串）
    pub hook: String,
    /// D19 作用域（缺省 user=旧口径兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<MemoryScope>,
    /// D19 项目分区名（scope=project 时携带；目录名-路径短哈希）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_name: Option<String>,
    /// D23 公共层十类标签（画像/偏好/…；携带=该条在 USER.md 压实视图中，
    /// 删除走 memory.forget 而非 memory.delete）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_type: Option<String>,
}

// ---------------------------------------------------------------------------
// D19 项目/日常双区协议增量（会话 workspace 空串=日常；项目登记/查询、
// 会话持久列表、记忆作用域。嵌套 struct 一律自带 rename_all——既有教训）
// ---------------------------------------------------------------------------

/// 知识记忆作用域（D19：user=用户级（缺省兼容旧口径）；project=项目级分区）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    User,
    Project,
}

/// 项目目录行（D19；agent_workspace 投影。path 为 realpath，业务身份锚点）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceItem {
    /// ws-<ms>-<n>
    pub id: String,
    /// realpath（唯一）
    pub path: String,
    pub name: String,
    /// .git 探测结果
    pub is_repo: bool,
    /// 信任确认（D08 §4.4；D19 简化=目录选择动作即显式信任，注册恒 true）
    pub trusted: bool,
    pub last_opened_at: i64,
    pub created_at: i64,
}

/// 会话列表行（D19；agent_session JOIN agent_workspace。宿主重启后持久恢复数据源）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListItem {
    pub id: String,
    pub title: String,
    /// 工作目录（""=日常对话；未关联 workspace 的历史行同样为 ""）
    pub workspace: String,
    pub mode: String,
    /// 场景形态（2026-12-01 贯通）：embedded=IM 日常对话 / workbench=工作台任务·项目
    /// ——宿主工作台左栏日常/任务二分权威源（替代登出即清的前端 IndexedDB 映射）。
    /// default 兼容旧 RT 行缺键（宿主与 RT 同包分发，防御性）
    #[serde(default)]
    pub form: String,
    /// embedded 会话来源聊天 ID（None=非 embedded；「回到聊天」按钮兜底数据源）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conv_id: Option<String>,
    /// 会话来源标记（011 迁移列；None=用户主动创建）。隐形会话
    /// （project-evolution / project-issue）由前端按它从列表与通知里剔除
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// 会话级模型直达引用（p:<供应商ID>:<模型>；缺省=本地默认模型——2026-12-06
    /// 模型直连：公司默认档退役，供应商由用户自配）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// 会话存储占用行（2026-12-28「会话清理」推荐；session.storage.result 项）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStorageItem {
    pub id: String,
    /// 会话事件条数（agent_event 行数；空会话 0）
    pub events: u32,
    /// 事件 payload 字节合计（不含 FTS/索引开销）
    pub bytes: i64,
}

/// 回合终止信息（2026-12-02 回合生命周期：错误事件若导致回合终止，随 error NTF 与
/// turn.error WAL 行携带——直播与重开回放同源，错误卡据此升级为「回合级收尾卡」：
/// 说明为何停、完成了多少、自动重试了几次、能否原样重发续跑）。非回合级错误
/// （协议错/管理类 8xxx）与旧 WAL 行缺省 None。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEndInfo {
    /// 停止原因稳定标识（前端据此出文案与重试入口）：gateway_unreachable /
    /// stream_interrupted / gateway_rejected / context_overflow / protocol_error
    pub reason: String,
    /// 本回合已完成步数（模型往返次数；重试不重复计）
    pub steps: u32,
    /// 失败步骤的自动重试次数（0=未重试）
    pub attempts: u32,
    /// 能否原样重发续跑（8011 诸类=true：已完成的步骤都在历史里；8010 超限/
    /// 协议错=false：重发只会得到同样结果）
    pub resumable: bool,
    /// Stop hook 阻断收口的续跑次数（D50 决策 7：连续 8 次上限、模型调工具
    /// 即重置。旧行缺省 None=未发生）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_hook_blocks: Option<u32>,
}

/// 补充指令（D49 steer）在模型历史里的处置状态。受理=尚在队列（None）；
/// injected=已注入某一步的模型输入；dropped=因停止/错误收口被丢弃
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SteerState {
    Injected,
    Dropped,
}

/// 用户条目的补充指令标记（D49 §3.6；`HistoryItem::User.steer`，旧行缺省 None）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteerMark {
    /// 会话内单调序号（`steer.accepted` 回执同一值，前端据此把乐观行与事件对上）
    pub seq: u64,
    /// 处置状态（受理后尚未注入/丢弃时缺省）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SteerState>,
}

/// 会话历史条目（session.history 回执；工作台打开会话加载聊天记录）。
/// WAL 摘要级投影：user 原文 / assistant 原文 / 工具名+结果摘要；
/// 审批·澄清卡是即时交互不入历史（WAL 不回放）。旧 WAL 行缺新字段时
/// assistant 旧轮无原文（跳过）、tool 无结果摘要（name-only 行）——渐进降级
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum HistoryItem {
    #[serde(rename = "user", rename_all = "camelCase")]
    User {
        text: String,
        /// 回合起点毫秒（turn.start 行 created_at 投影；旧 WAL 行可缺 →
        /// 前端 ts=0 降级，折叠统计行不带冻结用时）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<i64>,
        /// 回合收口时刻毫秒（turn.end 行 created_at 投影）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_done_at: Option<i64>,
        /// 本轮附件（user.text 行 attachments 投影；旧 WAL 行无此字段 → 空）
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        /// 本回合 LLM 调用数（2026-12-02：回合统计「N 次LLM调用」此前按 stages 的
        /// 文本/工具交替反推——模型无正文直调工具时每个工具行被各算一次，显示值≈
        /// 工具数。权威口径=本回合完成的模型响应次数：直播=stream.done 事件数，
        /// 回放=回合内 assistant.done 行数——两者在同处先后发出，严格同源）。
        /// 旧 WAL 行照常可算（按行数，不依赖行内字段）；子代理 run 级行/回合尚未
        /// 产生响应时为 None
        #[serde(default, skip_serializing_if = "Option::is_none")]
        llm_calls: Option<u32>,
        /// 运行中补充指令标记（D49 steer；`user.steer` WAL 行投影）。缺省=普通提问
        #[serde(default, skip_serializing_if = "Option::is_none")]
        steer: Option<SteerMark>,
        /// 消息来源（2026-12-30 D61 v2：`user.text` WAL 行的 source 投影——
        /// external=系统/外部注入（进化事项通知、D56 外部事件），不是用户发的话。
        /// 缺省（历史行/用户直发）=None=普通用户消息；前端按它渲染系统通知样式
        /// 而非用户气泡，助手侧则一直靠场景段纪律区分）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    #[serde(rename = "assistant")]
    Assistant { text: String },
    /// 思考全文（assistant.thinking WAL 行投影；与 stream.delta(reasoning)
    /// 同一词。D33 思考回放批次：纯聊天轮过程区不再重开即丢）
    #[serde(rename = "reasoning")]
    Reasoning { text: String },
    /// 回合错误（turn.error WAL 行投影：8011 模型不可用/流中断、8010 超限、8013 未配置
    /// 供应商等——重开回放保留错误卡，用户能看到 agent 为何没回复；旧 WAL 行无此类型）
    #[serde(rename = "error", rename_all = "camelCase")]
    Error {
        code: u32,
        message: String,
        fatal: bool,
        /// 该错误是否终止了回合及其回合级信息（旧 WAL 行缺省 None=仅错误行）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnEndInfo>,
        /// 模型调用失败的结构化详情（旧 WAL 行缺省 None）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ErrorDetail>,
    },
    /// 回合步数收口（turn.limit WAL 行投影；2026-12-01 步数上限软化：不再
    /// paused 卡死——收口 idle+提示卡，重开回放保留提示，用户能看到上轮
    /// 为何停在半路；文案在前端单源，此处只带回执步数；旧 WAL 行无此类型）
    #[serde(rename = "turnLimit", rename_all = "camelCase")]
    TurnLimit { steps: u32 },
    /// 回合输出被长度上限截断（turn.truncated WAL 行投影；2026-12-02：模型回复
    /// 因 max_tokens 截断——旧实现按「正常完成」静默收口，用户看到半句话以为
    /// 模型自己停了。重开回放提示「可回复继续接着写」；文案在前端单源）
    #[serde(rename = "turnTruncated")]
    TurnTruncated,
    /// 回合被用户「停止」中断（turn.end 行 interrupted:true 投影；2026-12-02：
    /// 此前中断的半截回复重开按正常完成静默呈现——与步数/截断同款回放提示，
    /// 用户能看到上轮为何停在半路；文案在前端单源）
    #[serde(rename = "turnInterrupted")]
    TurnInterrupted,
    /// 补充指令被丢弃（`steer.dropped` WAL 行投影；D49 决策⑤：停止/错误收口时未
    /// 处理的运行中补充）。count=本行丢弃条数，文案在前端单源「{n} 条补充指令未处理」；
    /// 与 turnInterrupted 同款回放提示
    #[serde(rename = "steerDropped", rename_all = "camelCase")]
    SteerDropped { count: u32 },
    /// 上下文压缩完成（compaction.done WAL 行投影；2026-12-03：压缩此前完全
    /// 无 UI——直播靠 compaction.event 瞬态条，重开凭此行还原「已压缩」灰条；
    /// 文案在前端单源；旧 WAL 行无此类型）。2026-12-06 起 recover 认带摘要正文
    /// 的行重建压缩态，本条目随带方式/尾部轮数/摘要正文
    #[serde(rename = "compaction", rename_all = "camelCase")]
    Compaction {
        freed_tokens: u64,
        degraded: bool,
        /// 压缩方式（2026-12-06；旧行没有 → None，界面按旧的「摘要」文案显示）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<CompactionMode>,
        /// 尾部原样保留的轮数
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept_rounds: Option<u32>,
        /// 摘要正文（方式为 summarize 时有；界面「查看摘要」用）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        /// 退化原因（compaction.done 行的 degraded_reason；旧行缺省）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        degraded_reason: Option<String>,
    },
    #[serde(rename = "tool", rename_all = "camelCase")]
    // 变体级：enum 级 rename_all 只管变体名不管字段
    Tool {
        call_id: String,
        tool: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        /// 脱敏后参数原文（D33 §3.4：工具卡历史回放保真——命令/路径/diff 重启
        /// 可见；旧 WAL 行无此字段 → None 降级 name-only）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<String>,
        /// 以下五项 2026-12-12 run.history 回放对齐直播（子 agent 过程流工具卡：
        /// 风险标签/耗时/exit 码/拦截码/截断标记此前回放全丢）；会话历史
        /// tool.call/tool.result 行不投影这些（None），旧 WAL 行缺省
        #[serde(default, skip_serializing_if = "Option::is_none")]
        risk: Option<RiskLevel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked_code: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        truncated: Option<bool>,
    },
    /// hook 执行行（hook.run WAL 行投影；D50 过程区「hooks」组。只给 UI 不进
    /// 模型上下文——hook 是旁路观察行；旧 WAL 行无此类型）
    #[serde(rename = "hook", rename_all = "camelCase")]
    Hook {
        /// 生命周期事件名（SessionStart / PreToolUse / …，PascalCase）
        event: String,
        hook_id: String,
        /// user / plugin:<id>@<ver>
        source: String,
        /// allow / deny / ask / block / context / rewrite / error / skipped
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        /// 阻断原因 / 失败·超时·跳过摘要（≤200 字，文案在前端单源）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// 会话状态枚举（D11 §3 状态机，starting + 9 态）
// session.state 消息 payload 与 §11 agent_session.status 共用此枚举。
// 有意不加 #[non_exhaustive]：状态集合一旦变化，bbrt-session 状态机必须同步修改（编译期强制）。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Starting,
    Idle,
    Running,
    WaitingPermission,
    WaitingClarify,
    SubagentFanout,
    Paused,
    Error,
    Ended,
}

impl SessionState {
    /// 线路/DDL 名（与 serde 序列化结果一致）
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionState::Starting => "starting",
            SessionState::Idle => "idle",
            SessionState::Running => "running",
            SessionState::WaitingPermission => "waiting_permission",
            SessionState::WaitingClarify => "waiting_clarify",
            SessionState::SubagentFanout => "subagent_fanout",
            SessionState::Paused => "paused",
            SessionState::Error => "error",
            SessionState::Ended => "ended",
        }
    }

    /// 由线路/DDL 名解析（未知返回 None，调用方按需报 9001）
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "starting" => Some(SessionState::Starting),
            "idle" => Some(SessionState::Idle),
            "running" => Some(SessionState::Running),
            "waiting_permission" => Some(SessionState::WaitingPermission),
            "waiting_clarify" => Some(SessionState::WaitingClarify),
            "subagent_fanout" => Some(SessionState::SubagentFanout),
            "paused" => Some(SessionState::Paused),
            "error" => Some(SessionState::Error),
            "ended" => Some(SessionState::Ended),
            _ => None,
        }
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Host → Runtime 消息（D11 §4 表"宿主→RT"全部 + 双向 ping/pong）
// ---------------------------------------------------------------------------

/// 思考强度三档（2026-11-11：zcode 同款 low/medium/high；轮级随 user.message）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThinkingLevel {
    /// 不思考（直答）
    Low,
    /// 默认思考
    Medium,
    /// 深度思考（更大思考预算）
    High,
}

/// 用户消息附件类型（宿主按扩展名判定；runtime 复核后才决定是否走视觉）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttachmentKind {
    /// 图片（png/jpeg/gif/webp；支持视觉的模型以图像形式接收）
    Image,
    /// 普通文件（runtime 只把路径告诉模型，由模型自行 read_file）
    File,
}

/// 用户消息附件（2026-11-26）：本机文件**路径引用**——不复制、不内联字节
/// （协议单行上限 `MAX_LINE_BYTES` 255KB，内联图片走不通；由 runtime 自行读盘）。
/// 用户亲自附带的文件视为已授权读取（工作区外也不弹读审批）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    /// 本机绝对路径
    pub path: String,
    pub kind: AttachmentKind,
    /// 展示文件名（路径被改名后仍可读；缺省取 path 文件名）
    pub name: String,
    /// 字节数
    #[serde(default)]
    pub size: u64,
    /// MIME（图片 png/jpeg/gif/webp；普通文件可缺省）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
}

/// user.message 的来源（D56）：决定回合值守与注入语义。由宿主按调用入口填——
/// 定时任务/通知自动分析传 external，用户输入不填；payload 不能自报为 user
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MessageSource {
    #[default]
    User,
    External,
}

/// 宿主下发消息（15 个宿主→RT 类型 + D15 追加 3 类型 + 双向 ping/pong）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive] // 前向兼容：新增变体不破坏下游匹配（D11 §2.1）
#[serde(tag = "type")]
pub enum HostToRuntime {
    /// 握手（REQ→initialize.result）
    #[serde(rename = "initialize", rename_all = "camelCase")]
    Initialize {
        protocol_version: u32,
        #[serde(default)]
        capabilities: Vec<String>,
        data_dir: String,
        /// 代理配置内容宿主侧自定义，可空（无代理场景）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proxy_config: Option<Value>,
    },

    /// 新建/恢复会话（REQ→session.ready）
    #[serde(rename = "session.start", rename_all = "camelCase")]
    SessionStart {
        session_id: String,
        /// 工作目录。D19：空串=日常/任务对话（2026-11-12 改口径：文件/命令类
        /// 工具可用，沙箱根=用户工作空间 ~/.baobaochat/workspace，记忆恒用户
        /// 作用域）；非空=项目会话（realpath 归一，自动 upsert
        /// agent_workspace 并回填 session.workspace_id，工具沙箱根=该目录）
        workspace: String,
        mode: PermissionMode,
        /// 会话级模型直达引用（0023 多供应商）：p:<供应商ID>:<模型>；
        /// 缺省=本地默认模型（2026-12-06 模型直连：公司默认档退役，供应商由用户
        /// 自配、经 model.providers 下发）。仅主循环对话模型，内部辅助调用恒走
        /// 默认模型
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        skills: Vec<String>,
        /// 恢复指针：崩溃恢复时指向本地事件镜像
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history_ref: Option<String>,
        /// 初始标题（2026-11-11：IM embedded 会话创建即带来源名「与xxx的对话」；
        /// 缺省=库内默认「新会话」，由宿主在首条用户消息后经 session.rename 派生）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// D35 定时任务：无人值守执行——禁用 ask_user（工具面移除+分支防御）、
        /// SYSTEM_PROMPT 追加“不能提问、按合理默认继续”约束
        /// （审批等待窗口 approval_timeout_secs 已随“审批不超时”拍板退役，
        /// 2026-11-25；旧宿主多发该字段会被 serde 忽略，无兼容负担）
        #[serde(default, skip_serializing_if = "is_false")]
        unattended: bool,
        /// 会话场景来源（2026-11-23 三区块场景提示词）："embedded"=IM 私聊/群聊
        /// 唤起（SYSTEM_PROMPT 末尾注入聊天场景段，conv_id 常驻抗压缩）；
        /// "task"=任务区新建（不绑定单一项目段）。缺省时按 workspace 判定：
        /// 非空=项目会话（项目段），空=任务会话（兼容历史数据）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        /// embedded 场景的来源聊天会话 ID（im_history 工具参数；仅 origin=embedded
        /// 有意义，随场景段注入 system prompt）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv_id: Option<String>,
        /// embedded 场景的聊天类型："single"=私聊 / "group"=群聊（场景事实，
        /// 群聊=多人发言指代更模糊）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv_type: Option<String>,
        /// 用户显示名（D50 hooks：stdin `bbc_user.name` 供记录器做身份归属；
        /// 旧宿主不发=缺省，hook 侧自回落 git config user.name）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
    },

    /// 用户输入（REQ，回执=接受入队）
    #[serde(rename = "user.message", rename_all = "camelCase")]
    UserMessage {
        session_id: String,
        text: String,
        /// 附件（本机路径引用，见 [`Attachment`]；空=无附件。2026-11-26 前为占位
        /// 字符串数组且 runtime 不消费）
        #[serde(default)]
        attachments: Vec<Attachment>,
        /// 斜杠指令（/strong 等）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slash: Option<String>,
        /// 思考强度（2026-11-11 三档，轮级生效）：low=不思考 / medium=默认 /
        /// high=思考+大预算；缺省=medium（旧口径兼容）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<ThinkingLevel>,
        /// 消息来源（D56）：`external`=外部系统事件（GitLab 评论/流水线等经通知自动
        /// 分析投递）——回合无人值守（需审批即拒）、运行中以外部事件前缀注入、不进用户
        /// 意图锚点。缺省/`user`=用户输入。来源由宿主按调用入口定，payload 不能自报
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<MessageSource>,
        /// 后台回合（D57 v6 §2.2，2026-12-23）：true=由调度器而非用户发起（巡检/到期/
        /// 后台回报/定时汇报/重启补跑）——`user.text` WAL 行带 bg、历史投影跳过、
        /// 前端整轮不渲染；缺省=false=用户对话
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bg: Option<bool>,
    },

    /// 权限确认回执（permission.request 的下行应答）
    #[serde(rename = "permission.response", rename_all = "camelCase")]
    PermissionResponse {
        request_id: String,
        decision: Decision,
        scope: GrantScope,
        /// 用户改命令再执行
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edited_args: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        accepted_hunks: Option<Vec<String>>,
    },

    /// 澄清回答回执（clarify.request 的下行应答；D20——ask_user 工具阻塞等待此消息）
    #[serde(rename = "clarify.response", rename_all = "camelCase")]
    ClarifyResponse {
        question_id: String,
        /// 所选选项 label（multi_select 多个）；「其他」自由输入只进 free_text
        #[serde(default)]
        answers: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        free_text: Option<String>,
    },

    /// 取消后台 run（terminal 后台命令/探查/专家在跑任务统一入口；
    /// graceful=true 优雅取消——SIGINT→宽限→强杀由各执行体解释）
    #[serde(rename = "run.cancel", rename_all = "camelCase")]
    RunCancel {
        session_id: String,
        run_id: String,
        graceful: bool,
    },

    /// 会话模型切换（D11 §4 model.switched 产生方；回执经 model.switched 事件，
    /// 非 REQ→RES——切换结果事件化与 14 篇推送语义一致）
    #[serde(rename = "model.switch", rename_all = "camelCase")]
    ModelSwitch {
        /// 目标会话（None=全部活跃会话）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// 直达引用（0023）：非空=切到 p:<id>:<model>；
        /// null/缺省=清除 override 回本地默认模型（2026-11-26 单档化：档位字段 to 退役）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },

    /// 供应商清单整代下发（NTF 无回执；2026-12-06 模型直连）：用户在设置页配置的
    /// OpenAI 兼容供应商，宿主落盘后推给运行时，运行时按模型引用解析地址与密钥、
    /// 直连调用。整代覆盖（清单变即全量重推）；拉起运行时后首推一次。密钥明文经
    /// 本通道下发，运行时只在内存持有
    #[serde(rename = "model.providers", rename_all = "camelCase")]
    ModelProviders {
        #[serde(default)]
        providers: Vec<ModelProviderWire>,
        /// 本地默认模型引用 `p:<供应商ID>:<模型>`（未配置时缺省）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default_model: Option<String>,
    },

    /// 供应商测试连接（REQ→model.probe.result；2026-12-06）：`GET {baseUrl}/models`，
    /// 与真实调用共用传输、证书与分类器。测的是表单里正在填的地址与密钥——
    /// 不要求先保存
    #[serde(rename = "model.probe", rename_all = "camelCase")]
    ModelProbe {
        base_url: String,
        #[serde(default)]
        api_key: String,
        /// 用户声明的接口习惯（画像标识；空 = 按地址识别，键不出现——旧壳的形态）
        #[serde(default, skip_serializing_if = "String::is_empty")]
        profile: String,
    },

    /// 会话模型上下文窗口通报（2026-12-05；NTF 无回执）：宿主按桌面端上下文注册表
    /// （内置预设 + 本机覆盖）解析出会话当前模型的真实窗口后下发，runtime 以它为
    /// 预算公式的 W——压缩时机跟模型真实窗口走，而不是写死的默认 128k（glm-5.4
    /// 标称 1M，此前也按 128k 算，压缩在真实窗口 6% 处就触发）。
    /// 会话尚未装载（应用重启后前端读历史即下发，早于首条消息触发的复活）时先
    /// 记在 runtime 的待套用表里，装载时套用
    #[serde(rename = "model.context_window", rename_all = "camelCase")]
    ModelContextWindow {
        session_id: String,
        /// 解析所用模型名（直达引用里的模型名，或上游回报的实际模型名；留痕用）
        model: String,
        /// 上下文窗口 tokens
        context_window: u64,
        /// ref=按会话直达引用解析，对之后的请求恒成立；upstream=按上游回报的
        /// 实际模型名解析——只在 runtime 确认「最近一次响应出自当前模型」时采信
        /// （切过模型还没收到响应时，这个值是旧模型的，runtime 不采）
        source: ContextWindowSource,
    },

    /// run 清单查询（D16 §3.1：REQ→runs.list.result；session_id 缺省=全部会话）
    #[serde(rename = "runs.list", rename_all = "camelCase")]
    RunsList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },

    /// 中断当前轮（2026-11-11 取代旧 session.pause/resume 用户操作通道——暂停/恢复
    /// 按钮已随「停止=中断当前轮、会话保留」口径移除；RT 内部自动暂停触发不受影响）。
    /// 语义：置中断旗标，LLM 流内/工具间检查点立即断，收口报 idle（可继续追问）
    #[serde(rename = "session.interrupt", rename_all = "camelCase")]
    SessionInterrupt { session_id: String },

    /// 会话中途切权限模式（NTF 无成对回执；补旧协议缺口——此前宿主仅本地记录，
    /// runtime 恒用 session.start 时的模式，切档不生效）。即时生效：下一个工具
    /// 调用按新模式门控（升档 full-auto 的二次确认在宿主侧完成）
    #[serde(rename = "session.set_mode", rename_all = "camelCase")]
    SessionSetMode {
        session_id: String,
        mode: PermissionMode,
    },
    /// 回合续跑（2026-12-02）：上一回合因模型调用失败中断后原样重发——不追加用户
    /// 消息，历史完整进入同一循环。上一回合已正常结束回 8002；回执=状态镜像
    /// （同 user.message），过程经 stream.* / session.state 事件回流
    #[serde(rename = "session.resume", rename_all = "camelCase")]
    SessionResume { session_id: String },

    /// 会话重命名（REQ→session.renamed；标题派生/手动改名统一通道）
    #[serde(rename = "session.rename", rename_all = "camelCase")]
    SessionRename { session_id: String, title: String },

    /// 结束会话（任意态→ended）
    #[serde(rename = "session.end", rename_all = "camelCase")]
    SessionEnd {
        session_id: String,
        reason: EndReason,
    },

    /// 会话删除（2026-11-24 工作台需求；REQ→session.deleted）。回合进行中拒绝；
    /// 删除=运行态收口 + 持久层整体清除（agent_session 及事件 WAL/上下文/会话级
    /// 授权/审计索引/沙箱违规/run 子表 + 审计 JSONL 文件），不可恢复
    #[serde(rename = "session.delete", rename_all = "camelCase")]
    SessionDelete { session_id: String },

    /// 消息回退（2026-12-03 工作台消息编辑重发；REQ→session.rollback.result）。
    /// 删除第 user_index 条（0 起，按 WAL user.text 行计数）用户消息**及其后全部
    /// 事件**（物理删除，FTS/run 子表随之清理），内存历史按 WAL 重建——只回退
    /// 对话历史，不动 agent 已修改的文件。expect_text=被回退消息的原文（前端
    /// 从流条目携带）——不符回 8003（防流/WAL 漂移误删）。回合进行中拒绝 8002
    #[serde(rename = "session.rollback", rename_all = "camelCase")]
    SessionRollback {
        session_id: String,
        /// 目标用户消息序数（0 起，按 WAL user.text 行计）
        user_index: usize,
        /// 目标消息原文校验（不符 8003）
        expect_text: String,
    },

    /// agent 票发放/续签（NTF；D38 §3.5 票据代——全受众同批下发，齐进齐出；
    /// token 仅此通道，不过 WebView/不下发子进程）
    #[serde(rename = "obo.token", rename_all = "camelCase")]
    OboToken { tokens: Vec<OboTokenEntry> },

    /// 工具热重载（10 篇通道/策略变更）
    #[serde(rename = "tools.reload", rename_all = "camelCase")]
    ToolsReload { reason: ToolsReloadReason },

    /// MCP 装配动态下发（NTF；D22 §5.3/L3：插件安装/更新/启禁/卸载后宿主推
    /// **全量**装配——系统级（corp 等）+插件级两源合并、`${PLUGIN_ROOT}` 已
    /// 替换为版本目录绝对路径；Runtime 按名重配：保留未变连接/断开移除/
    /// 新增懒连。启动持久性=宿主每次 spawn ready 后重推一次）
    #[serde(rename = "mcp.config", rename_all = "camelCase")]
    McpConfig { servers: Vec<McpServerWire> },

    /// 个人 MCP server 连接测试（REQ→mcp.test.result；D26 §6：一次性连接即弃
    /// ——TLS/TOKEN 动态注入/懒连接全走生产代码路径，测的就是真实链路）
    #[serde(rename = "mcp.test", rename_all = "camelCase")]
    McpTest { server: McpServerWire },

    /// 健康（REQ；宿主每 20s 发，5s 未回 pong 判不健康）
    #[serde(rename = "ping")]
    Ping,

    /// 健康（ping 应答；标注"双向"故两枚举都保留）
    #[serde(rename = "pong")]
    Pong,

    // -- D15 §2.4/§3.3 追加（REQ；成对回执见 RuntimeToHost 的 *.result 变体） --
    /// 记忆列表查询（D15 §2.4；REQ→memory.list.result）
    #[serde(rename = "memory.list", rename_all = "camelCase")]
    MemoryList {
        /// 条数上限（D15 标注 limit?，可缺省）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// D19 作用域过滤（缺省=全部两域）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<MemoryScope>,
        /// D19 项目路径过滤（realpath 精确匹配；scope=project 时可选）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
    },

    /// 记忆删除（D15 §2.4；REQ→memory.delete.result{ok}）
    #[serde(rename = "memory.delete", rename_all = "camelCase")]
    MemoryDelete {
        name: String,
        /// D19 作用域（缺省 user=旧口径兼容）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<MemoryScope>,
        /// D19 项目路径（scope=project 时定位分区）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<String>,
    },

    /// 公共层记忆移除（D23 §3.5/M3；REQ→memory.forget.result{removed[]}）：
    /// 条目粒度 tombstone——同类型文本包含 contains 的条目全部移除并回显清单
    #[serde(rename = "memory.forget", rename_all = "camelCase")]
    MemoryForget {
        /// 十类标签（画像/偏好/风格/习惯/禁止/授权/人际/术语/目标/教训）；
        /// 信封 type 已被 tag 占用，线路名沿用 memoryType（同 MemorySaved）
        memory_type: String,
        /// 匹配串
        contains: String,
    },

    // -- D19 项目/日常双区追加（REQ；成对回执见 RuntimeToHost） --
    /// 项目目录登记（D19；REQ→workspace.registered。realpath 归一 upsert：
    /// 同目录重复打开不换身份；name 缺省=目录名；is_repo 由 .git 探测）
    #[serde(rename = "workspace.register", rename_all = "camelCase")]
    WorkspaceRegister {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },

    /// 项目列表（D19；REQ→workspace.listed；last_opened_at 倒序）
    #[serde(rename = "workspace.list", rename_all = "camelCase")]
    WorkspaceList,

    /// 项目移除登记（D19；REQ→workspace.forgot{ok}；只删登记行，不动会话/记忆分区）
    #[serde(rename = "workspace.forget", rename_all = "camelCase")]
    WorkspaceForget { id: String },

    /// 会话历史查询（REQ→session.history.result；工作台打开会话加载聊天记录。
    /// 直读 agent_event WAL——会话不须在运行态，历史/结束会话同样可查）
    #[serde(rename = "session.history", rename_all = "camelCase")]
    SessionHistory { session_id: String },

    /// run 历史查询（REQ→run.history.result；D33 §3.3 子 agent 侧栏回放——
    /// agent_event 按 run_id 过滤投影：spawn→User / trace→Assistant·Tool）
    #[serde(rename = "run.history", rename_all = "camelCase")]
    RunHistory { run_id: String },

    /// 会话持久列表（D19；REQ→session.listed。agent_session JOIN agent_workspace，
    /// 宿主重启后恢复会话列表的数据源；活跃状态以宿主缓存叠加为准）
    #[serde(rename = "session.list", rename_all = "camelCase")]
    SessionList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        /// 分页偏移（2026-12-25）：壳按页取全量——只给 limit 时按全量 updated_at
        /// 截断，项目进化的内部会话（project-lead/project-issue）同样占窗口，会把
        /// 用户历史会话挤出列表；缺省 0（旧调用方一次取一页，行为不变）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u32>,
    },

    /// 会话存储占用统计（2026-12-28「会话清理」推荐；REQ→session.storage.result）：
    /// 逐会话事件条数 + payload 字节，壳侧「会话清理」面板据此挑候选与排优先级
    #[serde(rename = "session.storage")]
    SessionStorage,

    /// 回收库空闲页（2026-12-28「会话清理」；REQ→store.vacuum.result）：会话删除后
    /// 调 VACUUM 重建库文件 + 截断 WAL，回收删掉的事件占用的磁盘空间（同步阻塞，
    /// 数百 MB 库约数秒）
    #[serde(rename = "store.vacuum")]
    StoreVacuum,

    // -- D57 v6 §5 执行侧自研 executor（2026-12-23）：与工作台会话完全无关的
    //    另一条执行通道。不建会话行、不写 WAL、无审批——一个 runId 一个执行体 --
    /// 起一个执行体（REQ→exec.started；成功后再起线程跑循环）
    #[serde(rename = "exec.start", rename_all = "camelCase")]
    ExecStart {
        /// 本次运行的 id（壳生成：r-<hex>；claims.json 里就记它）
        run_id: String,
        /// 任务号（project_task_finish 校验用）
        task_id: String,
        /// 工作目录：项目根或派发时代建的隔离工作树
        workspace: String,
        /// 首条消息（任务书；壳侧 `worker_first_message` 生成）
        text: String,
        /// 模型直达引用；缺省=本地默认模型
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// 步数上限（缺省 30，夹 1..=200）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_steps: Option<u32>,
        /// 时间上限（分钟；缺省 30）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_minutes: Option<u32>,
    },

    /// 停一个执行体（REQ→exec.cancelled；取消旗置位，run_command 杀子进程）
    #[serde(rename = "exec.cancel", rename_all = "camelCase")]
    ExecCancel { run_id: String },

    /// 列正在跑的 runId（REQ→exec.list.result；壳据此判 claim 死活）
    #[serde(rename = "exec.list")]
    ExecList,
}

// ---------------------------------------------------------------------------
// Runtime → Host 消息（D11 §4 表"RT→宿主"全部 + 双向 ping/pong）
// ---------------------------------------------------------------------------

/// Runtime 上行消息（21 个 RT→宿主类型 + D15 追加 6 类型 + 双向 ping/pong）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive] // 前向兼容：新增变体不破坏下游匹配（D11 §2.1）
#[serde(tag = "type")]
pub enum RuntimeToHost {
    /// 握手回执
    #[serde(rename = "initialize.result", rename_all = "camelCase")]
    InitializeResult {
        runtime_version: String,
        #[serde(default)]
        tools: Vec<String>,
        #[serde(default)]
        capabilities: Vec<String>,
    },

    /// 就绪信号（NTF；握手后、进入服务态前，宿主以此为可接收 session.start 的信号）
    #[serde(rename = "runtime.ready", rename_all = "camelCase")]
    RuntimeReady {
        runtime_version: String,
        active_sessions: u32,
        wal_healthy: bool,
    },

    /// 会话可用（=08 篇 session.started 的 D11 细化命名）
    #[serde(rename = "session.ready", rename_all = "camelCase")]
    SessionReady {
        session_id: String,
        restored: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replayed_events: Option<u32>,
        #[serde(default)]
        warnings: Vec<String>,
    },

    /// 流式增量（UNT；seq 会话内单调递增）
    #[serde(rename = "stream.delta", rename_all = "camelCase")]
    StreamDelta {
        session_id: String,
        delta: String,
        seq: u64,
        channel: StreamChannel,
    },

    /// 一轮生成结束（UNT）
    #[serde(rename = "stream.done", rename_all = "camelCase")]
    StreamDone {
        session_id: String,
        finish_reason: String,
        usage: Usage,
    },

    /// 回合内自动重试通知（UNT；2026-12-02 回合韧性）：某一步模型请求瞬时失败
    /// （连不上/断流/限流/5xx），会话循环按退避重发同一请求。attempt 从 1 起；
    /// reset=true 表示失败那次已向界面流出过半截正文/思考——前端丢弃本步尾部
    /// 未闭合的流式段后接新内容（模型历史里本就没有半截内容，重试成功后两侧一致）
    #[serde(rename = "stream.retry", rename_all = "camelCase")]
    StreamRetry {
        session_id: String,
        attempt: u32,
        max_attempts: u32,
        /// 失败原因（错误卡同源文案）
        reason: String,
        reset: bool,
    },

    /// 工具调用展示（UNT；args 已脱敏，全文在 Runtime 内部）
    #[serde(rename = "tool.call", rename_all = "camelCase")]
    ToolCall {
        call_id: String,
        session_id: String,
        tool: String,
        args: Value,
        risk: RiskLevel,
        parallel: bool,
        source: ToolSource,
    },

    /// 工具结果摘要（UNT）
    #[serde(rename = "tool.result", rename_all = "camelCase")]
    ToolResult {
        /// 发起会话（2026-11-12 补：与 permission.request 同因——wire 无会话字段
        /// 则宿主壳无法路由，前端工具行永停 running（圈圈不停）；缺省空串兼容旧宿主）
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        call_id: String,
        ok: bool,
        summary: String,
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<Blocked>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },

    /// 权限确认请求（UNT；等待下行 permission.response，120s 超时=拒绝）
    #[serde(rename = "permission.request", rename_all = "camelCase")]
    PermissionRequest {
        /// 发起会话（2026-11-12 补：wire 原不带会话字段，宿主壳无从路由 → 审批
        /// 弹框在真机链路永不弹、120s 全超时；缺省空串兼容旧宿主/旧 golden）
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        request_id: String,
        tool: String,
        risk: RiskLevel,
        args: Value,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<Preview>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<GrantScope>,
    },

    /// 澄清提问（UNT；等待下行 clarify.response，**不超时**——用户可随时答，
    /// 会话「停止」可中断收口 cancelled。D20 ask_user 工具触发）
    #[serde(rename = "clarify.request", rename_all = "camelCase")]
    ClarifyRequest {
        /// 发起会话（2026-11-12 补：与 permission.request 同因——wire 无会话字段
        /// 则宿主壳无法路由到会话流，提问卡永不弹；缺省空串兼容旧宿主）
        #[serde(default, skip_serializing_if = "String::is_empty")]
        session_id: String,
        question_id: String,
        /// 完整问题文本
        question: String,
        /// 短标签（≤12 字，UI chip 展示）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        header: Option<String>,
        options: Vec<ClarifyOption>,
        /// true=可多选；false/缺省=单选
        #[serde(default)]
        multi_select: bool,
    },

    /// 审批落定镜像（UNT；循环层 PermissionResolved 上行）。allow/deny=用户应答的
    /// 回执镜像；cancelled=「停止」中断时运行时主动作废未决审批。与下行
    /// permission.response 同名双向（ping/pong 同款）。
    /// 2026-12-02：此前 bridge 把镜像当「宿主自己发的」丢弃且无上行变体——中断
    /// 作废永远到不了宿主，审批弹层在停止后残留
    #[serde(rename = "permission.response", rename_all = "camelCase")]
    PermissionResolved {
        session_id: String,
        request_id: String,
        decision: ResolvedDecision,
        scope: GrantScope,
    },

    /// 提问落定镜像（UNT；循环层 ClarifyResolved 上行）。answered=已作答（answers
    /// 为所选 label 拼接）；cancelled=「停止」中断。与下行 clarify.response 同名双向
    #[serde(rename = "clarify.response", rename_all = "camelCase")]
    ClarifyResolved {
        session_id: String,
        question_id: String,
        decision: ClarifyResolution,
        answers: String,
    },

    /// 上下文压缩通知（UNT；phase=start/cancelled 时只有 mode）。2026-12-06 起
    /// 带 degraded（此前桥接层丢弃，界面降级提示直播时永远显示不出）、方式与
    /// 摘要正文；kept_rounds 是真实尾部轮数（此前写死 6）
    #[serde(rename = "compaction.event", rename_all = "camelCase")]
    CompactionEvent {
        session_id: String,
        phase: CompactionPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<CompactionMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        freed_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kept_rounds: Option<u32>,
        /// true = 摘要器失败，走了确定性交接（仅 done 阶段带；false 不序列化）
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        degraded: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        /// 退化原因（摘要器失败的原文；辅助调用失败不中断回合，但要向用户说明原因）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        degraded_reason: Option<String>,
    },

    /// 会话模型切换（UNT；2026-11-26 单档化：档位字段 from/to 退役——旧 WAL 行多出的
    /// from/to 按前向兼容口径忽略，回放不断裂）
    #[serde(rename = "model.switched", rename_all = "camelCase")]
    ModelSwitched {
        session_id: String,
        /// 切换后的直达引用（0023；None=本地默认模型）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        reason: ModelSwitchReason,
    },

    /// 子 Agent 派生（UNT；并发 ≤3）
    #[serde(rename = "subagent.spawn", rename_all = "camelCase")]
    SubagentSpawn {
        session_id: String,
        sub_id: String,
        task_digest: String,
        /// 完整任务提示词（主 Agent 发给子 agent 的 task 原文）：右栏 run 过程流
        /// 顶部的用户条目用它——此前只带 60 字摘要，用户看不出主 agent 到底派了
        /// 什么。旧行缺省空串 → 宿主回落 task_digest
        #[serde(default, skip_serializing_if = "String::is_empty")]
        task: String,
        #[serde(default)]
        tool_subset: Vec<String>,
        /// 派发类型（explorer / general_purpose / expert；2026-12-18 起随 spawn
        /// 下发，此前前端只能回查 agent_run.kind）。旧 WAL 行缺省空串 → 宿主
        /// 回落 runs.list 的类型
        #[serde(default, skip_serializing_if = "String::is_empty")]
        kind: String,
        /// 派发角色（D57 项目进化：项目负责人给子 agent 的职责标签，如「技术分析」
        /// 「反方评审」，随 spawn 下发供进化页 Agent 团队视图展示；普通会话空串）
        #[serde(default, skip_serializing_if = "String::is_empty")]
        role: String,
    },

    /// 子 Agent 事件（UNT；session_id 由 bin bridge 补挂——变体本身可选）
    #[serde(rename = "subagent.event", rename_all = "camelCase")]
    SubagentEvent {
        #[serde(default)]
        session_id: String,
        sub_id: String,
        phase: SubagentPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },

    /// 子 Agent 汇总完成（UNT；失败子任务带 fail 标注）
    #[serde(rename = "subagent.join", rename_all = "camelCase")]
    SubagentJoin {
        session_id: String,
        #[serde(default)]
        results: Vec<SubagentResult>,
    },

    /// 子 Agent 过程明细（UNT；D33 §3.2：probe 每步文本/工具外发——宿主按
    /// sub_id 路由到侧栏 run 流，不进主时间线）
    #[serde(rename = "subagent.trace", rename_all = "camelCase")]
    SubagentTrace {
        #[serde(default)]
        session_id: String,
        sub_id: String,
        item: SubagentTraceItem,
    },

    /// 状态迁移（UNT；state 为 D11 §3 枚举）
    #[serde(rename = "session.state", rename_all = "camelCase")]
    SessionStateReport {
        session_id: String,
        state: SessionState,
        reason: String,
    },

    /// 会话结束回执
    #[serde(rename = "session.ended", rename_all = "camelCase")]
    SessionEnded { session_id: String, summary: String },

    /// 请求 agent 票续签（REQ；D38 拍板 9 票据代——不带受众，整代全量重签）
    #[serde(rename = "obo.renew", rename_all = "camelCase")]
    OboRenew { reason: RenewReason },

    /// 健康（标注"双向"故两枚举都保留）
    #[serde(rename = "ping")]
    Ping,

    /// 健康（ping 应答，RT 收 ping 立即回）
    #[serde(rename = "pong")]
    Pong,

    /// 协议级错误（NTF；fatal=true 时 Runtime 退出前 flush WAL）。模型调用相关：
    /// 8010 上下文超限 / 8011 模型调用失败（结构化详情见 detail）/ 8013 尚未配置
    /// 模型供应商或模型引用失效（2026-12-06）
    #[serde(rename = "error", rename_all = "camelCase")]
    Error {
        code: u32,
        message: String,
        fatal: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// 错误终止了回合时的回合级信息（停止原因/完成步数/重试次数/能否续跑）；
        /// 非回合级错误缺省
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnEndInfo>,
        /// 模型调用失败的结构化详情（8010/8011/8013；旧运行时与其他错误缺省）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ErrorDetail>,
    },

    // -- D15 §2.4/§3.3 追加（UNT 事件 + REQ 成对回执） --
    /// 记忆写入/更新（D15 §2.4；UNT）
    /// 字段名 memory_type：内部 tag 模式下变体字段不得与 tag 名 type 同名（D15 实现既有约定），
    /// 线路名即 memoryType，不与信封层 type 冲突。
    #[serde(rename = "memory.saved", rename_all = "camelCase")]
    MemorySaved {
        session_id: String,
        name: String,
        title: String,
        memory_type: String,
        /// true=同题更新既有条目；false=新建（D15 §2.2）
        updated: bool,
        /// D19 作用域（缺省 user=旧口径兼容）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<MemoryScope>,
        /// D19 项目分区名（scope=project 时携带）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_name: Option<String>,
    },

    /// 记忆淘汰（D15 §2.4；UNT；reason 目前取值 "capacity"）
    #[serde(rename = "memory.evicted", rename_all = "camelCase")]
    MemoryEvicted {
        /// LRU 淘汰可能发生在会话之外（启动索引重建），可缺省
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        name: String,
        reason: String,
    },

    /// memory.list 回执（D15 §2.4；回执 type 命名沿用 initialize→initialize.result 的 *.result 约定）
    #[serde(rename = "memory.list.result", rename_all = "camelCase")]
    MemoryListResult {
        #[serde(default)]
        items: Vec<MemoryListItem>,
    },

    /// memory.delete 回执（D15 §2.4）
    #[serde(rename = "memory.delete.result", rename_all = "camelCase")]
    MemoryDeleteResult { ok: bool },

    /// memory.forget 回执（D23 §3.5/M3：公共层条目移除清单——UI 同步删除）
    #[serde(rename = "memory.forget.result", rename_all = "camelCase")]
    MemoryForgetResult {
        /// 被移除条目文本（0/1/N；同名误伤回显）
        #[serde(default)]
        removed: Vec<String>,
    },

    /// runs.list 回执（D16 §3.1：agent_run 行 camelCase 投影，字段全集）
    #[serde(rename = "runs.list.result", rename_all = "camelCase")]
    RunsListResult {
        #[serde(default)]
        items: Vec<Value>,
    },

    /// model.probe 回执（2026-12-06）。四态：有效（带模型数）/ 被拒（密钥、权限、
    /// 欠费）/ 无法验证（连不上、超时、证书、限流——不等于密钥错）/ 地址不对；
    /// 地址不对而「加或去掉 /v1」的候选可用时带建议地址，由用户决定是否改用
    #[serde(rename = "model.probe.result", rename_all = "camelCase")]
    ModelProbeResult {
        status: ProbeStatus,
        elapsed_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_count: Option<usize>,
        /// 有效时的模型 ID 清单（去重保序、封顶 200）——界面「测试连接并拉取模型」
        /// 的点选候选；旧运行时不带此字段
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        models: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ProbeError>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggested_base_url: Option<String>,
        /// 解析出的接口习惯（画像标识）：用户声明优先，否则按地址识别——界面据此
        /// 显示「将按某家的习惯处理」。旧运行时不带此字段
        #[serde(default, skip_serializing_if = "String::is_empty")]
        profile: String,
    },

    /// mcp.test 回执（D26 §6：ok=false 时 error 带原因；tools 为短名清单）
    #[serde(rename = "mcp.test.result", rename_all = "camelCase")]
    McpTestResult {
        name: String,
        ok: bool,
        #[serde(default)]
        tools: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    // -- D19 项目/日常双区回执 --
    /// workspace.register 回执（D19；登记/更新后的项目行）
    #[serde(rename = "workspace.registered", rename_all = "camelCase")]
    WorkspaceRegistered { item: WorkspaceItem },

    /// workspace.list 回执（D19；last_opened_at 倒序）
    #[serde(rename = "workspace.listed", rename_all = "camelCase")]
    WorkspaceListed { items: Vec<WorkspaceItem> },

    /// workspace.forget 回执（D19）
    #[serde(rename = "workspace.forgot", rename_all = "camelCase")]
    WorkspaceForgot { ok: bool },

    /// session.list 回执（D19；updated_at 倒序）
    #[serde(rename = "session.listed", rename_all = "camelCase")]
    SessionListed { items: Vec<SessionListItem> },

    /// session.storage 回执（2026-12-28「会话清理」）：逐会话事件条数 + payload 字节
    #[serde(rename = "session.storage.result", rename_all = "camelCase")]
    SessionStorageResult { items: Vec<SessionStorageItem> },

    /// store.vacuum 回执（2026-12-28「会话清理」）：VACUUM 前后库文件字节
    #[serde(rename = "store.vacuum.result", rename_all = "camelCase")]
    StoreVacuumResult { before_bytes: i64, after_bytes: i64 },

    /// session.interrupt 回执（2026-11-11；置旗即回，实际中断以 session.state 上行为准）
    #[serde(rename = "session.interrupted", rename_all = "camelCase")]
    SessionInterrupted { session_id: String },

    /// hook 触发通知（D50）：工作台过程区「hooks」组一行；phase=notice 时
    /// message 是 hook 的 systemMessage（顶部一次性提示）。WAL hook.run 照落
    /// （回放走 HistoryItem::Hook，不经此事件）
    #[serde(rename = "hook.event", rename_all = "camelCase")]
    HookEvent {
        session_id: String,
        /// 生命周期事件名（PascalCase）
        event: String,
        hook_id: String,
        /// user / plugin:<id>@<ver>
        source: String,
        /// finished | skipped | notice
        phase: String,
        /// allow / deny / ask / block / context / rewrite / error
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default)]
        timed_out: bool,
        /// 阻断原因 / systemMessage / 跳过原因
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },

    /// user.message 被受理为运行中补充指令的回执（D49 steer；回合进行中到达的
    /// 非斜杠消息入会话队列、不打断在跑工具）。只作请求回执——未受理时照旧回
    /// `session.state{running, reason:"queued"}`；队列满回 Error 8014
    #[serde(rename = "steer.accepted", rename_all = "camelCase")]
    SteerAccepted { session_id: String, seq: u64 },

    /// 补充指令处置通知（D49 steer）：injected=已在步界注入模型输入；
    /// dropped=停止/错误收口时清队丢弃（不补发）。seqs=本次处置的补充序号
    #[serde(rename = "steer.event", rename_all = "camelCase")]
    SteerEvent {
        session_id: String,
        state: SteerState,
        seqs: Vec<u64>,
    },

    /// session.rename 回执（2026-11-11；落库后的最终标题）
    #[serde(rename = "session.renamed", rename_all = "camelCase")]
    SessionRenamed { session_id: String, title: String },

    /// session.delete 回执（会话不存在回 Error 8001、回合进行中回 8002）
    #[serde(rename = "session.deleted", rename_all = "camelCase")]
    SessionDeleted { session_id: String },

    /// session.rollback 回执（2026-12-03 消息回退；目标不存在/文本不符回 8003、
    /// 回合进行中回 8002、会话不存在回 8001）
    #[serde(rename = "session.rollback.result", rename_all = "camelCase")]
    SessionRollbackResult {
        session_id: String,
        /// 回退后剩余 WAL 投影的用量（2026-12-03：前端用回执覆盖本地最近一次
        /// 用量与会话累计表——被删回合的量不再残留失真；失败路径无回执）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_usage: Option<Usage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_usage: Option<UsageTotals>,
    },

    /// session.history 回执（seq 升序；空=无历史或会话不存在）。
    /// D36：lastUsage=WAL 最后一条 assistant.done 的用量（重启后输入框状态条恢复；
    /// 旧会话/无记录=None）。
    #[serde(rename = "session.history.result", rename_all = "camelCase")]
    SessionHistoryResult {
        session_id: String,
        #[serde(default)]
        items: Vec<HistoryItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_usage: Option<Usage>,
        /// 会话累计模型用量（2026-12-03：重启后「缓存」会话平均恢复的数据源；
        /// assistant.done 行累计，与 last_usage 同一数据源同一次遍历产出）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_usage: Option<UsageTotals>,
    },

    /// run.history 回执（D33；空=run 不存在或无过程行）
    #[serde(rename = "run.history.result", rename_all = "camelCase")]
    RunHistoryResult {
        run_id: String,
        #[serde(default)]
        items: Vec<HistoryItem>,
    },

    // -- D57 v6 §5 执行侧自研 executor（2026-12-23） --
    /// exec.start 回执（成功已起线程；失败走 Error 8002/8014）
    #[serde(rename = "exec.started", rename_all = "camelCase")]
    ExecStarted { run_id: String },

    /// exec.cancel 回执（未找到该 run 也回 ok=false，不报错）
    #[serde(rename = "exec.cancelled", rename_all = "camelCase")]
    ExecCancelled { run_id: String, ok: bool },

    /// exec.list 回执（运行中 runId）
    #[serde(rename = "exec.list.result", rename_all = "camelCase")]
    ExecListResult {
        #[serde(default)]
        runs: Vec<String>,
    },

    /// 执行事件（UNT；kind=started|step|tool|note|finish|error|heartbeat）
    #[serde(rename = "exec.event", rename_all = "camelCase")]
    ExecEvent {
        run_id: String,
        kind: String,
        #[serde(default)]
        payload: Value,
    },

    /// 本回合是否后台（D57 v6 §2.2）：回合开始时上行一次，前端据此整轮不渲染；
    /// 回合收口（session.state idle/error/ended）失效
    #[serde(rename = "session.turn.scope", rename_all = "camelCase")]
    SessionTurnScope { session_id: String, bg: bool },
}

// ---------------------------------------------------------------------------
// 信封（D11 §4：{"v":1,"id":"h-..|r-..","reply_to":"..?","type":"..","ts":..,"payload":{..}}）
// ---------------------------------------------------------------------------

/// stdio JSONL 信封。id 前缀：h-=宿主、r-=Runtime；REQ 的成对结果用 reply_to 指回。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u32,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<u64>,
    #[serde(rename = "type")]
    pub msg_type: String,
    /// ping/pong 等无字段消息可缺省 payload 键（反序列化为 Null）
    #[serde(default)]
    pub payload: Value,
}

impl Envelope {
    /// 把消息（tag="type" 判别枚举）打包进信封：type 提升到信封层，其余字段落入 payload。
    pub fn wrap<M: Serialize>(
        v: u32,
        id: impl Into<String>,
        message: &M,
    ) -> Result<Self, ProtocolError> {
        let value =
            serde_json::to_value(message).map_err(|e| ProtocolError::Serialize(e.to_string()))?;
        let mut map = match value {
            Value::Object(map) => map,
            _ => return Err(ProtocolError::PayloadNotObject),
        };
        let msg_type = match map.remove("type") {
            Some(Value::String(s)) => s,
            _ => return Err(ProtocolError::MissingTag),
        };
        Ok(Self {
            v,
            id: id.into(),
            reply_to: None,
            ts: None,
            msg_type,
            payload: Value::Object(map),
        })
    }

    /// 从信封还原消息：payload + 信封 type 重组为 tag 判别枚举。
    /// payload 中若已含 "type" 键会被信封 type 覆盖（信封才是权威）。
    pub fn unwrap<M: serde::de::DeserializeOwned>(&self) -> Result<M, ProtocolError> {
        let mut obj = match &self.payload {
            Value::Object(map) => map.clone(),
            Value::Null => Map::new(),
            _ => return Err(ProtocolError::PayloadNotObject),
        };
        obj.insert("type".to_string(), Value::String(self.msg_type.clone()));
        serde_json::from_value(Value::Object(obj))
            .map_err(|e| ProtocolError::Deserialize(e.to_string()))
    }

    /// 设置 reply_to（REQ 成对结果指向原请求 id）
    pub fn with_reply_to(mut self, reply_to: impl Into<String>) -> Self {
        self.reply_to = Some(reply_to.into());
        self
    }

    /// 设置 ts（unix 毫秒由调用方决定，本 crate 不取时钟）
    pub fn with_ts(mut self, ts: u64) -> Self {
        self.ts = Some(ts);
        self
    }
}

// ---------------------------------------------------------------------------
// 错误类型（实现 std::error::Error，经 thiserror 派生）
// ---------------------------------------------------------------------------

/// 信封与消息互转错误（未知消息 type 表现为 Deserialize，"忽略+计数"由调用方决策）
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("消息序列化失败: {0}")]
    Serialize(String),
    #[error("消息反序列化失败: {0}")]
    Deserialize(String),
    #[error("payload 不是 JSON 对象")]
    PayloadNotObject,
    #[error("消息缺少 type 判别字段")]
    MissingTag,
}

/// serde skip_serializing_if 辅助：bool 为 false 时省略（D35 unattended 旧 golden 兼容）
fn is_false(b: &bool) -> bool {
    !*b
}
