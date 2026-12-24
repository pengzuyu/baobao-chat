//! 会话对外事件（SessionSink 回调载荷）。
//! 设计：D11 §4 全消息表的会话侧子集 + D15 记忆/日报事件；
//! 独立于 bbrt-protocol（bin/hostapi 装配时映射为 stdio 协议消息，
//! 依赖倒置使 session 可脱离协议层独立测试——对 D11 §1.2 依赖方向的
//! 唯一刻意偏差，登记于代码注释与提交说明）。
//! serde 规则：嵌套 struct 一律自带 rename_all="camelCase"（7698c52 教训）。

use serde::{Deserialize, Serialize};

/// 一轮流式输出的通道（D11 §4 stream.delta.channel）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamChannel {
    Text,
    Reasoning,
}

/// 会话事件全集（camelCase；仅枚举变体名蛇形——tag 用 type）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// session.turn.scope（D57 v6 §2.2）：本回合是否后台——前端整轮不渲染；
    /// 只在后台回合发（用户回合不占带宽）
    TurnScope {
        session_id: String,
        bg: bool,
    },
    /// session.ready（D11 §4：初始化/重放完成）
    SessionReady {
        session_id: String,
        #[serde(rename = "restored")]
        restored: bool,
        replayed_events: u32,
    },
    /// session.state（状态机迁移，D11 §3）
    StateChanged {
        session_id: String,
        state: String,
        reason: String,
    },
    /// stream.delta
    StreamDelta {
        session_id: String,
        delta: String,
        seq: u32,
        #[serde(rename = "channel")]
        channel: StreamChannel,
    },
    /// stream.done
    StreamDone {
        session_id: String,
        finish: String, // stop | tool_calls | length
        usage_in: u64,
        usage_out: u64,
        /// D36：上游缓存命中 tokens（None=未上报）
        cached_tokens: Option<u64>,
        /// D36：上游实际模型名（None=上游未回）
        model: Option<String>,
    },
    /// tool.call（参数已脱敏）
    ToolCall {
        session_id: String,
        call_id: String,
        tool: String,
        args_masked: String,
        risk: String, // low | medium | high
    },
    /// tool.result
    ToolResult {
        session_id: String,
        call_id: String,
        ok: bool,
        summary: String,
        truncated: bool,
        #[serde(rename = "exitCode", default)]
        exit_code: Option<i32>,
        duration_ms: u64,
        #[serde(rename = "blockedCode", default)]
        blocked_code: Option<u32>,
    },
    /// permission.request（D11 §4：120s 超时=拒绝）
    PermissionRequest {
        session_id: String,
        request_id: String,
        tool: String,
        risk: String,
        args_masked: String,
        reason: String,
        preview_kind: String, // command | diff | none
        preview: String,      // 命令文本/差异摘要（可编辑回传）
        /// 可选记忆档位（高危不出现 permanent）
        options: Vec<String>, // ["once","session","permanent"] 子集
    },
    /// permission.response 镜像（供 UI 回显）
    PermissionResolved {
        session_id: String,
        request_id: String,
        decision: String, // allow | deny | timeout
        scope: String,    // once | session | permanent
    },
    /// clarify.request（D20 ask_user 工具触发；不超时，等用户或「停止」中断）
    ClarifyRequest {
        session_id: String,
        question_id: String,
        question: String,
        /// 短标签（≤12 字，UI chip）
        header: Option<String>,
        /// 选项 JSON：[{"label":"..","description":".."}]（description 可缺省）
        options_json: String,
        multi_select: bool,
    },
    /// clarify.response 镜像（供 UI 回显；decision: answered | cancelled）
    ClarifyResolved {
        session_id: String,
        question_id: String,
        decision: String,
        /// 所选 label 逗号拼接（回显用）
        answers: String,
    },
    /// compaction.event（2026-12-06 重做）。phase：start（仅摘要方式——即将调用
    /// 模型，可能持续几十秒到几分钟；清理方式不调模型、不发 start）| done |
    /// cancelled（摘要中途被停止：本次压缩作废、历史不动，回合按中断收口）。
    /// start/cancelled 只有 mode，其余字段为零值
    Compaction {
        session_id: String,
        phase: String, // start | done | cancelled
        /// 压缩方式：prune=只清理旧工具结果 / summarize=旧区换成结构化摘要
        mode: Option<bbrt_context::CompactionMode>,
        freed_tokens: usize,
        /// 尾部原样保留的轮数（done）
        kept_rounds: usize,
        /// 摘要正文（done 且方式为摘要；界面「查看摘要」用）
        summary: String,
        /// true = 摘要器失败，走了确定性交接（此前桥接层把它丢了，界面永远显示不出）
        degraded: bool,
        /// 退化原因（摘要器失败的原文；仅 done 且 degraded 时有）
        degraded_reason: Option<String>,
    },
    /// model.switched（用户切换 / 失效引用自愈）。2026-11-26 单档化：档位 from/to
    /// 退役——会话模型只剩「直达引用 / 本地默认模型」两态；旧 WAL 行多出的 from/to
    /// 反序列化时忽略
    ModelSwitched {
        session_id: String,
        /// 切换后的直达引用（0023；None=本地默认模型）
        model_override: Option<String>,
        reason: String,
    },
    /// subagent.spawn（08 §4.5 探查子 Agent 派生）。task=完整任务原文
    /// （右栏 run 流用户条目；task_digest 只是主流子任务行的单行摘要）
    SubagentSpawned {
        session_id: String,
        sub_id: String,
        task_digest: String,
        task: String,
        tool_subset: Vec<String>,
        /// 派发类型（explorer / general_purpose / expert；旧 WAL 行缺省空串）——
        /// 前端子任务行的类型文案不再依赖 agent_run 行（2026-12-18）
        kind: String,
        /// 派发角色（D57 项目进化：项目负责人的职责标签，如「反方评审」；普通会话空串）
        role: String,
    },
    /// subagent.event（探查生命周期；phase: spawn|delta|done|fail）
    SubagentProbeEvt {
        session_id: String,
        sub_id: String,
        phase: String,
        summary: Option<String>,
    },
    /// subagent.trace（D33 §3.2：probe 每步过程明细——每模型轮整段文本/工具
    /// 发起与落定；宿主按 sub_id 路由侧栏 run 流，不进主时间线）
    SubagentTrace {
        session_id: String,
        sub_id: String,
        item: bbrt_protocol::SubagentTraceItem,
    },
    /// subagent.join（join 汇总；失败子任务带 fail 标注）
    SubagentJoined {
        session_id: String,
        results: Vec<bbrt_protocol::SubagentResult>,
    },
    /// session.ended
    SessionEnded { session_id: String, summary: String },
    /// D15：记忆写入/更新（D19 增作用域两字段）
    MemorySaved {
        session_id: String,
        name: String,
        title: String,
        #[serde(rename = "memoryType")]
        memory_type: String,
        updated: bool,
        /// D19："user" | "project"（缺省 user）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        /// D19 项目分区名（scope=project 时）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_name: Option<String>,
    },
    /// D15：容量淘汰
    MemoryEvicted {
        session_id: String,
        name: String,
        reason: String,
    },
    /// error（协议级错误镜像；fatal=true 会话终止）
    Error {
        session_id: String,
        code: u32,
        message: String,
        fatal: bool,
        /// 错误终止了回合时的回合级信息（2026-12-02：停止原因/完成步数/重试次数/
        /// 能否续跑——错误卡据此升级为回合级收尾卡）；非回合级错误缺省
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<bbrt_protocol::TurnEndInfo>,
        /// 模型调用失败的结构化详情（2026-12-06 模型直连：类别/上游原文/供应商与
        /// 模型/能否重试——错误卡据此出标题与建议动作）；非模型错误缺省
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<bbrt_protocol::ErrorDetail>,
    },
    /// steer.event（D49 steer：运行中补充指令的处置通知）。injected=已在步界
    /// 注入模型输入（seqs=本次合并注入的序号）；dropped=停止/错误收口清队丢弃
    SteerEvent {
        session_id: String,
        state: bbrt_protocol::SteerState,
        seqs: Vec<u64>,
    },
    /// hook 触发通知（D50）：一条 hook 跑完（Finished）或被跳过（Skipped：
    /// 8061 配置非法 / 项目级未信任——项目级先不做，留枚举）。直播给工作台
    /// 过程区；持久走 WAL hook.run（回放投影 HistoryItem::Hook，不经此事件）
    HookEvent {
        session_id: String,
        /// 生命周期事件（PascalCase 名经 as_str 上线）
        event: crate::hooks::HookEvent,
        hook_id: String,
        /// user / plugin:<id>@<ver>
        source: String,
        phase: HookPhase,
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
    /// 回合内自动重试通知（2026-12-02 回合韧性）：某一步模型请求瞬时失败，会话
    /// 循环按退避重发同一请求。reset=true=失败那次已向界面流出过半截内容，前端
    /// 丢弃本步尾部未闭合流式段后接新内容（不落 WAL：重试成功属瞬时过程噪音，
    /// 只有最终失败才经 turn.error 持久化）
    StreamRetry {
        session_id: String,
        attempt: u32,
        max_attempts: u32,
        reason: String,
        reset: bool,
    },
}

/// hook 通知的阶段（D50）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookPhase {
    /// 一条 hook 跑完（决策/上下文/改参/失败都在 decision+message 里）
    Finished,
    /// 被跳过（8061 单源隔离 / 未信任）
    Skipped,
    /// 仅提示（hook 的 systemMessage）
    Notice,
}

/// 事件出口（hostapi/bin 装配时实现；测试用收集器）
pub trait SessionSink: Send + Sync {
    fn emit(&self, evt: SessionEvent);
}

/// 丢弃全部事件（静默运行/部分测试）
pub struct NullSink;
impl SessionSink for NullSink {
    fn emit(&self, _evt: SessionEvent) {}
}
