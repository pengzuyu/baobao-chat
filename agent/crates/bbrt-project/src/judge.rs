//! D57 v7 §4 判定器：事项会话的回合收口判定。
//!
//! 形态是**无状态函数**——输入「事项卡 + 本轮摘要」，输出「卡的新版本 + 一条进展」。
//! 不起会话、不写 WAL、不进列表、不跑 hooks、不弹通知；跑完即焚。
//!
//! 权力边界（2026-12-24 用户拍板第三条）：**只回填，不指挥**。它能改的只有
//! `stage / runState / outcome / nextStep / summary` 与一条 progress 行，
//! 改不了 requirements、plan、autoState，也没有任何打断/steer 手段。
//!
//! 宁可不动，不可乱动：输出非法、越权改字段、过不了 [`Issue::check_transition`]
//! 都整条丢弃，落一行「判定未给出结论」的进展，卡保持原样。

use serde_json::{json, Value};

use crate::issue::{Issue, ISSUE_OUTCOMES, ISSUE_RUN_STATES, ISSUE_STAGES};

/// 判定器的系统提示：一次调用、只输出 JSON、不调工具。
pub const JUDGE_SYSTEM: &str = "\
You are the closing judge of one item of work in a software project. An autonomous session just \
finished one turn of it. Your job is to update the item's card: what stage the work is at now, \
whether it is blocked or waiting for a person, and what the next turn should do.\n\n\
You are NOT a supervisor: you cannot talk to that session, cannot interrupt it, cannot change the \
item's requirements or plan. You only write down where things stand. Your nextStep is read by the \
session at the start of its next turn as advice, so make it concrete and small.\n\
The round may be either one turn of the item's own session or the result of a worker task that \
ran for this item (outcome / summary / evidence); judge it the same way.\n\n\
Rules:\n\
1. Judge ONLY from the material given: the card and this turn's digest. Do not invent facts.\n\
2. MOVE FORWARD, never back: keep the current stage unless this turn clearly reached the next \
one. Do not restart finished work.\n\
3. stage=done requires outcome completed / verified / no_change_needed — if the turn says it is \
finished but gives no evidence, use completed only when the turn actually did the work and \
reported it as done; otherwise keep the previous stage and say what is still missing.\n\
4. Every non-terminal card must keep a non-empty nextStep: ONE concrete action for the next turn \
(not a restatement of the goal, not \"continue working\").\n\
5. Set runState=waiting_decision only when the turn explicitly asks the user to choose \
something; blocked when it cannot continue without something outside its control; \
idle otherwise.\n\
6. If this turn only reported on work that was already there and changed nothing, say so in \
summary and keep the card as it was (progress can still note it).\n\
7. summary must carry the turn's CONCLUSION (decision-level, self-sufficient without the \
card). When the turn's report cites evidence anchors (file:line, commands and their output, \
key numbers), collect them into evidence — one short line; leave evidence empty when the \
turn carries none.\n\n\
Answer with ONE JSON object and nothing else:\n\
{\"stage\":\"...\",\"runState\":\"...\",\"outcome\":\"...\",\"nextStep\":\"...\",\
\"summary\":\"...\",\"progress\":\"...\",\"evidence\":\"...\"}\n\
summary, progress and evidence are one short line each, in Chinese, written for the project \
owner; evidence is optional (empty or omitted when the turn carries no anchors).";

/// 输入里本轮摘要的上限（防判定轮自己吃爆上下文）
const ARGS_CHARS: usize = 120;
const EXCERPT_CHARS: usize = 200;
const FINAL_TEXT_CHARS: usize = 1500;
const PROGRESS_TAIL_LINES: usize = 3;

/// 本轮摘要（壳从 WS 事件流机械累积，零额外协议）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoundDigest {
    /// 本轮回合数（`turn.start` 条数）
    pub turns: u32,
    /// 工具调用（名 + 参数截断 + 成败 + 结果摘要截断）
    pub tools: Vec<ToolEntry>,
    /// worker_note 内容（没有就空）
    pub notes: Vec<String>,
    /// 本轮最后一条正文（≤1500 字）
    pub final_text: String,
    /// turn.error 文案
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolEntry {
    pub name: String,
    pub args: String,
    pub ok: bool,
    pub excerpt: String,
}

impl RoundDigest {
    /// 累积一次工具调用（壳在 `tool.call` / `tool.result` 配对后调用）
    pub fn push_tool(&mut self, name: &str, args: &str, ok: bool, excerpt: &str) {
        self.tools.push(ToolEntry {
            name: name.to_string(),
            args: head(args, ARGS_CHARS),
            ok,
            excerpt: head(excerpt, EXCERPT_CHARS),
        });
    }

    /// 本轮是否什么都没发生（没有工具、没有正文、没有错误）——此时不值得起判定轮
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.final_text.trim().is_empty() && self.errors.is_empty()
    }
}

/// 判定输入（`json!` 形态直接进 user 消息）
pub fn judge_input(issue: &Issue, digest: &RoundDigest, progress_tail: &[String]) -> Value {
    json!({
        "issue": {
            "id": issue.id,
            "title": issue.title,
            "kind": issue.kind,
            "stage": issue.stage,
            "runState": issue.run_state,
            "outcome": issue.outcome,
            "requirements": issue
                .requirements
                .iter()
                .map(|r| r.text.as_str())
                .collect::<Vec<_>>(),
            "plan": issue.plan.steps.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
            "nextStep": issue.next_step,
            "summary": issue.summary,
            "progressTail": progress_tail.iter().take(PROGRESS_TAIL_LINES).collect::<Vec<_>>(),
        },
        "round": {
            "turns": digest.turns,
            "tools": digest
                .tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "args": t.args,
                    "ok": t.ok,
                    "excerpt": t.excerpt,
                }))
                .collect::<Vec<_>>(),
            "notes": digest.notes,
            "finalText": head(&digest.final_text, FINAL_TEXT_CHARS),
            "errors": digest.errors,
        },
    })
}

/// 判定结果（只含白名单字段；evidence 不落卡——权力边界不变，只是随判定输出
/// 供回投时转述用，D61 A6 2026-12-29）
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub stage: String,
    pub run_state: String,
    pub outcome: String,
    pub next_step: String,
    pub summary: String,
    pub progress: String,
    /// 本轮证据锚点（file:line / 命令与输出摘要 / 关键数字），可选——执行体报告
    /// 没带证据时为空串；不进事项卡（apply 不碰它），随判定输出供壳回投时取用
    pub evidence: String,
}

/// 解析模型输出：整段 JSON 优先，其次取首 `{` 到末 `}`。字段白名单 + 不越权。
///
/// 越权判定：模型若把 requirements / plan / autoState 之类也写进 JSON，这里直接忽略
/// （白名单外的键一律不读）；缺字段就是「不表态」，由 [`apply`] 保留原值。
pub fn parse_verdict(text: &str) -> Result<Verdict, String> {
    let parsed = serde_json::from_str::<Value>(text.trim())
        .ok()
        .or_else(|| {
            let start = text.find('{')?;
            let end = text.rfind('}')?;
            (end > start)
                .then(|| serde_json::from_str::<Value>(&text[start..=end]).ok())
                .flatten()
        })
        .ok_or_else(|| "输出不是合法 JSON".to_string())?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| "输出不是 JSON 对象".to_string())?;
    let pick = |k: &str| {
        obj.get(k)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let stage = pick("stage").ok_or_else(|| "缺 stage".to_string())?;
    if !ISSUE_STAGES.contains(&stage.as_str()) {
        return Err(format!("stage「{stage}」不在允许取值内"));
    }
    let run_state = pick("runState").unwrap_or_else(|| "idle".into());
    if !ISSUE_RUN_STATES.contains(&run_state.as_str()) {
        return Err(format!("runState「{run_state}」不在允许取值内"));
    }
    let outcome = pick("outcome").unwrap_or_else(|| "none".into());
    if !ISSUE_OUTCOMES.contains(&outcome.as_str()) {
        return Err(format!("outcome「{outcome}」不在允许取值内"));
    }
    Ok(Verdict {
        stage,
        run_state,
        outcome,
        // 空 nextStep 由 apply 保留原值（终态事项允许没有下一步）
        next_step: pick("nextStep").unwrap_or_default(),
        summary: pick("summary").unwrap_or_default(),
        progress: pick("progress").unwrap_or_default(),
        // D61 A6：可选证据字段——缺省空串（不表态），与其它可选字段同口径
        evidence: pick("evidence").unwrap_or_default(),
    })
}

/// 把判定结果落到卡上：白名单五字段 + 过 [`Issue::check_transition`]。
///
/// 校验失败整条丢弃（返回 Err，调用方写机械兜底行），**不写半截**；
/// requirements / plan / autoState / pauseReason 等字段一律不碰（判定器没有那个权力）。
pub fn apply(issue: &Issue, verdict: &Verdict, now: i64) -> Result<Issue, String> {
    let mut next = issue.clone();
    next.stage = verdict.stage.clone();
    next.run_state = verdict.run_state.clone();
    next.outcome = verdict.outcome.clone();
    if !verdict.next_step.is_empty() {
        next.next_step = verdict.next_step.clone();
    }
    if !verdict.summary.is_empty() {
        next.summary = verdict.summary.clone();
    }
    next.updated_at = now;
    // 从终态被推出来（不是显式重开 received）是判定器最典型的误判——直接拦
    if issue.is_terminal() && next.stage != issue.stage {
        return Err(format!(
            "事项已终态（{}），判定器不能改阶段（{}）",
            issue.stage, next.stage
        ));
    }
    issue.check_transition(&next)?;
    Ok(next)
}

/// 机械兜底的一行进展（判定轮超时/报错/输出非法）
pub fn fallback_progress(reason: &str) -> String {
    format!("判定未给出结论（{}）", reason)
}

fn head(s: &str, n: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= n {
        return t.to_string();
    }
    let mut out: String = t.chars().take(n).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue() -> Issue {
        let mut i = Issue::new("I-007", "登录超时", 1000);
        i.stage = "implementing".into();
        i.run_state = "running".into();
        i.next_step = "把 A/B 两个调用点改成异步".into();
        i
    }

    #[test]
    fn digest_accumulates_tools_and_detects_empty_rounds() {
        let mut d = RoundDigest::default();
        assert!(d.is_empty());
        d.push_tool("edit_file", &"x".repeat(500), true, &"y".repeat(500));
        assert!(!d.is_empty());
        assert!(d.tools[0].args.chars().count() <= ARGS_CHARS + 1, "{:?}", d.tools[0]);
        assert!(d.tools[0].excerpt.chars().count() <= EXCERPT_CHARS + 1);
    }

    #[test]
    fn judge_input_carries_card_and_round_only() {
        let i = issue();
        let mut d = RoundDigest::default();
        d.turns = 3;
        d.push_tool("read_file", "a.rs", true, "内容");
        d.notes.push("确认了 2 个调用点".into());
        d.final_text = "改完 A，B 还没动".into();
        let v = judge_input(&i, &d, &["第一行".into(), "第二行".into()]);
        assert_eq!(v["issue"]["id"], "I-007");
        assert_eq!(v["issue"]["stage"], "implementing");
        assert_eq!(v["issue"]["nextStep"], "把 A/B 两个调用点改成异步");
        assert_eq!(v["round"]["turns"], 3);
        assert_eq!(v["round"]["tools"][0]["name"], "read_file");
        assert_eq!(v["round"]["notes"][0], "确认了 2 个调用点");
        assert_eq!(v["round"]["finalText"], "改完 A，B 还没动");
    }

    #[test]
    fn parse_verdict_reads_whitelist_and_tolerates_fences() {
        let text = "```json\n{\"stage\":\"implementing\",\"runState\":\"idle\",\
                    \"outcome\":\"partial\",\"nextStep\":\"改 B\",\"summary\":\"A 已改\",\
                    \"progress\":\"第 3 步完成\",\"requirements\":[\"越权\"],\"autoState\":\"hold\"}\n```";
        let v = parse_verdict(text).unwrap();
        assert_eq!(v.stage, "implementing");
        assert_eq!(v.outcome, "partial");
        assert_eq!(v.next_step, "改 B");
        // 白名单外的键被忽略（不是报错，也不是生效）
        let next = apply(&issue(), &v, 2000).unwrap();
        assert_eq!(next.auto_state, "free", "判定器不能改自主度");
        assert_eq!(next.requirements.len(), issue().requirements.len());
    }

    #[test]
    fn parse_verdict_rejects_out_of_range_values() {
        // 缺 outcome 时默认 none——「done + none」不是解析错，是 apply 会被
        // check_transition 拦（分层：解析只管取值域，语义归校验）
        assert_eq!(parse_verdict("{\"stage\":\"done\"}").unwrap().outcome, "none");
        assert!(parse_verdict("{\"stage\":\"nope\"}").unwrap_err().contains("stage"));
        assert!(parse_verdict("{\"stage\":\"implementing\",\"outcome\":\"半成品\"}")
            .unwrap_err()
            .contains("outcome"));
        assert!(parse_verdict("不是 JSON").is_err());
    }

    #[test]
    fn apply_keeps_next_step_when_verdict_omits_it() {
        let i = issue();
        let v = Verdict {
            stage: "implementing".into(),
            run_state: "idle".into(),
            outcome: "partial".into(),
            next_step: String::new(),
            summary: String::new(),
            progress: "定位完成".into(),
            evidence: String::new(),
        };
        let next = apply(&i, &v, 3000).unwrap();
        assert_eq!(next.next_step, "把 A/B 两个调用点改成异步", "空 nextStep 保留原值");
        assert_eq!(next.summary, i.summary);
        assert_eq!(next.updated_at, 3000);
    }

    #[test]
    fn apply_rejects_done_without_done_outcome() {
        // 第 ⑬ 条验收：stage=done + outcome=partial → 整条丢弃、卡不变
        let i = issue();
        let v = Verdict {
            stage: "done".into(),
            run_state: "ended".into(),
            outcome: "partial".into(),
            next_step: "收尾".into(),
            summary: "自以为做完".into(),
            progress: "完成".into(),
            evidence: String::new(),
        };
        assert!(apply(&i, &v, 4000).is_err());
        // 卡确实没被改：调用方在 Err 分支只写兜底进展行
        assert_eq!(i.stage, "implementing");
    }

    #[test]
    fn apply_rejects_terminal_rewrite() {
        let mut i = issue();
        i.stage = "done".into();
        i.outcome = "completed".into();
        i.next_step = String::new();
        let v = Verdict {
            stage: "implementing".into(),
            run_state: "running".into(),
            outcome: "partial".into(),
            next_step: "继续".into(),
            summary: String::new(),
            progress: String::new(),
            evidence: String::new(),
        };
        let err = apply(&i, &v, 5000).unwrap_err();
        assert!(err.contains("终态"), "{err}");
    }

    #[test]
    fn non_terminal_requires_next_step() {
        // 非终态卡若原 nextStep 被前端清空、判定又不给 → check_transition 拦
        let mut i = issue();
        i.next_step = String::new();
        let v = Verdict {
            stage: "implementing".into(),
            run_state: "idle".into(),
            outcome: "partial".into(),
            next_step: String::new(),
            summary: String::new(),
            progress: String::new(),
            evidence: String::new(),
        };
        assert!(apply(&i, &v, 6000).unwrap_err().contains("nextStep"));
    }

    /// D61 A6（2026-12-29）：evidence 可选——带了收纳、缺省空串、不落卡（权力边界不变）
    #[test]
    fn parse_verdict_collects_optional_evidence_without_touching_the_card() {
        // 执行体报告带证据锚点 → evidence 收纳
        let text = "{\"stage\":\"implementing\",\"runState\":\"idle\",\"outcome\":\"partial\",\
                     \"summary\":\"已改 A\",\"evidence\":\"agent/修.rs:12 改了 A\"}";
        let v = parse_verdict(text).unwrap();
        assert_eq!(v.evidence, "agent/修.rs:12 改了 A");
        // 缺省允许（旧输出无此键）
        assert_eq!(
            parse_verdict("{\"stage\":\"implementing\"}").unwrap().evidence,
            ""
        );
        // 空串同缺省
        assert_eq!(
            parse_verdict("{\"stage\":\"implementing\",\"evidence\":\"\"}")
                .unwrap()
                .evidence,
            ""
        );
        // evidence 不进事项卡（apply 只写白名单五字段）
        let mut e = v.clone();
        e.evidence = "x.rs:1".into();
        e.stage = "implementing".into();
        e.outcome = "partial".into();
        e.run_state = "running".into();
        let next = apply(&issue(), &e, 7000).unwrap();
        // 卡上没有 evidence 字段（结构体无此字段，这里断言的是 apply 不因此报错/不越权）
        assert_eq!(next.stage, "implementing");
        // 系统提示把 evidence 写进了输出契约（模板与规则各一处）
        assert!(JUDGE_SYSTEM.contains("\"evidence\":\"...\""));
        assert!(JUDGE_SYSTEM.contains("collect them into evidence"));
    }

    #[test]
    fn fallback_line_is_stable() {
        assert_eq!(fallback_progress("超时"), "判定未给出结论（超时）");
        assert_eq!(fallback_progress("非法输出"), "判定未给出结论（非法输出）");
    }
}
