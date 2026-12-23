//! D57 v4 事项视图（契约 §1/§1.1）：把内存清单 + 盘上四类源（state.json 的
//! opportunities/proposals、decisions/*.json、suggestions.json、proposals/<P>/implement.json）
//! 拍平成前端列表卡。**纯派生**——不写盘、不改任何磁盘格式。
//!
//! 派生口径与契约的差异（真实数据里没有 candidate/confirmed 这两个状态，见
//! out/d57-v4-notes.md）：investigating 族 → 调查中、confirmedRounds≥1 → 已有结论。
//! received / implementing / verifying / paused 本期无数据源，枚举值保留给前端。

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use super::store::{Decision, State, StateOpportunity, StateProposal};
use super::truncate_chars;

/// 一句话现状上限（契约 §1：summary ≤160 字）
const SUMMARY_CAP: usize = 160;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueProgress {
    /// done | current | todo | none
    pub research: &'static str,
    pub plan: &'static str,
    pub implement: &'static str,
    pub verify: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueRefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opportunity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion_id: Option<String>,
    /// 实施分支（implemented 时）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests_passed: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCounts {
    pub evidence: u32,
    pub risks: u32,
    pub comments: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueView {
    /// 机会 "O-001" / 建议 "S-001" / 决策 "D-001"
    pub id: String,
    /// defect | improvement | idea | decision | research
    pub kind: &'static str,
    /// user | agent | patrol | repo
    pub source: &'static str,
    pub title: String,
    /// received|investigating|concluded|planning|reviewing|planned|implementing|verifying|
    /// done|paused|cancelled|awaiting_user
    pub stage: &'static str,
    pub stage_label: &'static str,
    /// high | normal | low
    pub priority: &'static str,
    pub summary: String,
    pub next_action: String,
    pub progress: IssueProgress,
    pub refs: IssueRefs,
    pub counts: IssueCounts,
    pub actions: Vec<&'static str>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// stage → 中文标签（契约 §1 stageLabel）
fn stage_label(stage: &str) -> &'static str {
    match stage {
        "received" => "待处理",
        "investigating" => "调查中",
        "concluded" => "已有结论",
        "planning" => "制定方案",
        "reviewing" => "评审中",
        "planned" => "方案就绪",
        "implementing" => "实施中",
        "verifying" => "验证中",
        "done" => "已完成",
        "paused" => "已暂停",
        "cancelled" => "已取消",
        "awaiting_user" => "等你决定",
        _ => "待处理",
    }
}

/// 四阶段流水线（契约 §1.1 progress 推导）。`stage` 取流水线本身的位置；
/// `has_impl` = 该提案 implement.json 最新一条 outcome=implemented
fn progress_for(stage: &str, has_impl: bool) -> IssueProgress {
    let (research, plan, implement) = match stage {
        "received" | "investigating" => ("current", "todo", "todo"),
        "concluded" => ("done", "todo", "todo"),
        "planning" => ("done", "current", "todo"),
        "reviewing" | "planned" => ("done", "done", "todo"),
        "implementing" => ("done", "done", "current"),
        "verifying" => ("done", "done", "done"),
        "done" => ("done", "done", "done"),
        // 已取消/已暂停/等你决定：流水线不适用（前端画灰格）
        _ => ("none", "none", "none"),
    };
    let verify = match stage {
        "done" => "done",
        "verifying" => "current",
        _ if has_impl => "current",
        _ if implement == "todo" => "todo",
        _ => "todo",
    };
    IssueProgress {
        research,
        plan,
        implement,
        verify,
    }
}

/// 首句（≤SUMMARY_CAP 字）：只按中文句读/换行切，不按 `.`（会切断 `src/main.rs:12`）
fn first_sentence(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        return String::new();
    }
    let cut = t
        .find(['。', '！', '？', '；', '\n'])
        .map(|i| i + t[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(0))
        .unwrap_or(t.len());
    truncate_chars(t[..cut].trim(), SUMMARY_CAP)
}

/// 拼接「一句话现状」（超长截断到 SUMMARY_CAP）
fn join_summary(base: &str, extra: &str) -> String {
    let base = first_sentence(base);
    let extra = extra.trim();
    if extra.is_empty() {
        return base;
    }
    if base.is_empty() {
        return truncate_chars(extra, SUMMARY_CAP);
    }
    truncate_chars(&format!("{base}（{extra}）"), SUMMARY_CAP)
}

/// 机会 kind → 契约 kind（bug→defect，其余创新类都算 improvement）
fn issue_kind(opportunity_kind: &str) -> &'static str {
    match opportunity_kind {
        "bug" => "defect",
        "research" => "research",
        _ => "improvement",
    }
}

/// 机会 source → 契约 source（仓库内线索归 repo，其余归 agent）
fn issue_source(opportunity_source: &str) -> &'static str {
    match opportunity_source {
        "user" => "user",
        "code" | "git" | "docs" | "tests" => "repo",
        _ => "agent",
    }
}

fn priority_of(kind: &str, stage: &str) -> &'static str {
    if stage == "cancelled" {
        return "low";
    }
    if kind == "decision" || kind == "defect" || stage == "awaiting_user" {
        return "high";
    }
    "normal"
}

/// implement.json 最新一条的 (outcome, branch, testsPassed)
fn impl_of(rec: Option<&Value>) -> (bool, Option<String>, Option<u32>) {
    let Some(r) = rec else {
        return (false, None, None);
    };
    let outcome = r.get("outcome").and_then(Value::as_str).unwrap_or("");
    let branch = r
        .get("branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tests = r
        .get("testsPassed")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    (outcome == "implemented", branch, tests)
}

fn opportunity_issue(
    o: &StateOpportunity,
    prop: Option<&StateProposal>,
    impl_rec: Option<&Value>,
    implementing: Option<(&str, &str)>,
) -> IssueView {
    let (has_impl, branch, tests_passed) = impl_of(impl_rec);
    let cancelled = matches!(o.status.as_str(), "rejected" | "archived" | "superseded");
    // 实施轮正在跑：这条提案（若就是当前在实施的那条）置 implementing——否则用户在整个
    // 实施期间看到的仍是「方案就绪」，问「做到哪了」答不上来
    let impl_branch = implementing
        .filter(|(pid, _)| prop.is_some_and(|p| p.id == *pid))
        .map(|(_, branch)| branch.to_string());
    let (stage, next_action): (&'static str, String) = if cancelled {
        (
            "cancelled",
            if o.reason.trim().is_empty() {
                "已结束".into()
            } else {
                format!("已结束：{}", truncate_chars(o.reason.trim(), SUMMARY_CAP))
            },
        )
    } else if let Some(branch) = impl_branch {
        ("implementing", format!("实施中 · {branch}"))
    } else if let Some(p) = prop {
        match p.status.as_str() {
            "shaping" | "draft" => ("planning", "方案制定中".into()),
            "reviewing" => ("reviewing", "评审中".into()),
            "final" => ("planned", "方案就绪 · 可采纳实施".into()),
            "implemented" => ("done", "已实施 · 合入由你定".into()),
            "accepted" => ("planned", "已采纳 · 可实施".into()),
            "deferred" => ("paused", "已暂缓".into()),
            "rejected" => (
                "cancelled",
                if p.note.trim().is_empty() {
                    "方案已否决".into()
                } else {
                    format!("方案已否决：{}", truncate_chars(p.note.trim(), SUMMARY_CAP))
                },
            ),
            _ => ("planning", "方案制定中".into()),
        }
    } else {
        match o.status.as_str() {
            "proposed" | "shaping" | "reviewing" | "waiting_decision" => {
                ("planning", "方案制定中".into())
            }
            _ if o.confirmed_rounds >= 1 => ("concluded", "已复核确认 · 待升方案".into()),
            _ => ("investigating", "技术分析调查中".into()),
        }
    };

    let summary = if cancelled {
        join_summary(&o.problem, &o.reason)
    } else if let Some(p) = prop {
        if p.status == "rejected" {
            join_summary(p.scenario.as_str(), p.note.as_str())
        } else {
            join_summary(p.scenario.as_str(), "")
        }
    } else {
        join_summary(&o.problem, "")
    };

    let kind = issue_kind(&o.kind);
    let actions: Vec<&'static str> = match (stage, prop.map(|p| p.status.as_str())) {
        ("cancelled", _) | ("done", _) => vec![],
        (_, Some("final")) | (_, Some("accepted")) => vec!["comment", "implement", "reject"],
        ("planning", _) | ("reviewing", _) => vec!["comment", "reject"],
        _ => vec!["reject"],
    };

    IssueView {
        id: o.id.clone(),
        kind,
        source: issue_source(&o.source),
        title: o.title.clone(),
        stage,
        stage_label: stage_label(stage),
        priority: priority_of(kind, stage),
        summary,
        next_action,
        progress: progress_for(stage, has_impl),
        refs: IssueRefs {
            opportunity_id: Some(o.id.clone()),
            proposal_id: prop.map(|p| p.id.clone()),
            branch,
            tests_passed,
            ..Default::default()
        },
        counts: IssueCounts {
            evidence: o.evidence.len() as u32,
            risks: o.risks.len() as u32,
            comments: prop.map(|p| p.user_comments.len() as u32).unwrap_or(0),
        },
        actions,
        created_at: o.created_at,
        updated_at: prop
            .map(|p| p.updated_at.max(o.updated_at))
            .unwrap_or(o.updated_at),
    }
}

/// 待定夺决策 → 独立事项（契约 §1.1「独立条目」）
fn decision_issue(d: &Decision) -> IssueView {
    IssueView {
        id: d.id.clone(),
        kind: "decision",
        source: "agent",
        title: d.title.clone(),
        stage: "awaiting_user",
        stage_label: stage_label("awaiting_user"),
        priority: "high",
        summary: first_sentence(&d.why_user),
        next_action: "等你定夺".into(),
        progress: progress_for("", false),
        refs: IssueRefs {
            decision_id: Some(d.id.clone()),
            opportunity_id: (!d.opportunity_id.is_empty()).then(|| d.opportunity_id.clone()),
            proposal_id: (!d.proposal_id.is_empty()).then(|| d.proposal_id.clone()),
            ..Default::default()
        },
        counts: IssueCounts::default(),
        actions: vec!["decide"],
        created_at: d.created_at,
        updated_at: d.created_at,
    }
}

/// 巡检建议（status=new）→ 独立事项（契约 §1.1「独立条目」）
fn suggestion_issue(s: &Value) -> IssueView {
    IssueView {
        id: s["id"].as_str().unwrap_or("").to_string(),
        kind: "idea",
        source: "patrol",
        title: s["title"].as_str().unwrap_or("").to_string(),
        stage: "awaiting_user",
        stage_label: stage_label("awaiting_user"),
        priority: "normal",
        summary: first_sentence(s["why"].as_str().unwrap_or("")),
        next_action: "巡检建议 · 等你定".into(),
        progress: progress_for("", false),
        refs: IssueRefs {
            suggestion_id: s["id"].as_str().map(str::to_string),
            ..Default::default()
        },
        counts: IssueCounts::default(),
        actions: vec!["suggest_accept", "suggest_dismiss"],
        created_at: s["at"].as_i64().unwrap_or(0),
        updated_at: s["at"].as_i64().unwrap_or(0),
    }
}

/// 聚合：opportunities + proposals + implement.json + pending decisions + 新建议（契约 §1.1）
pub fn build(
    state: &State,
    decisions: &[Decision],
    suggestions: &[Value],
    impls: &HashMap<String, Vec<Value>>,
    // v4：正在实施的提案（当前轮 trigger=implement 未收口）——(提案 id, 分支名)
    implementing: Option<(&str, &str)>,
) -> Vec<IssueView> {
    // 提案按机会索引（同一机会多提案 → 取最近更新的一条）
    let mut proposal_of: HashMap<&str, &StateProposal> = HashMap::new();
    for p in &state.proposals {
        if p.opportunity_id.is_empty() {
            continue;
        }
        match proposal_of.get(p.opportunity_id.as_str()) {
            Some(cur) if cur.updated_at >= p.updated_at => {}
            _ => {
                proposal_of.insert(p.opportunity_id.as_str(), p);
            }
        }
    }

    let mut out: Vec<IssueView> = state
        .opportunities
        .iter()
        .map(|o| {
            let prop = proposal_of.get(o.id.as_str()).copied();
            let rec = prop
                .and_then(|p| impls.get(&p.id))
                .and_then(|v| v.last())
                .cloned();
            opportunity_issue(o, prop, rec.as_ref(), implementing)
        })
        .collect();

    let pending: Vec<&Decision> = decisions.iter().filter(|d| d.status == "pending").collect();

    // 关联事项：该决策在等的提案/机会 → 那条 issue 也进「等你决定」
    for d in &pending {
        for it in out.iter_mut() {
            let hit = it
                .refs
                .proposal_id
                .as_deref()
                .is_some_and(|p| p == d.proposal_id && !p.is_empty())
                || it
                    .refs
                    .opportunity_id
                    .as_deref()
                    .is_some_and(|o| o == d.opportunity_id && !o.is_empty());
            if !hit {
                continue;
            }
            if it.stage != "cancelled" && it.stage != "done" {
                it.stage = "awaiting_user";
                it.stage_label = stage_label("awaiting_user");
                it.next_action = if it.refs.proposal_id.is_some() {
                    "等你定方向".into()
                } else {
                    "等你决定".into()
                };
                if it.priority != "high" {
                    it.priority = "high";
                }
            }
        }
    }

    out.extend(pending.iter().map(|d| decision_issue(d)));
    out.extend(
        suggestions
            .iter()
            .filter(|s| s["status"].as_str() == Some("new"))
            .filter(|s| !s["id"].as_str().unwrap_or("").is_empty())
            .map(suggestion_issue),
    );

    // 排序：priority（high 先）→ updatedAt 降序
    let rank = |p: &str| match p {
        "high" => 0,
        "normal" => 1,
        _ => 2,
    };
    out.sort_by(|a, b| {
        rank(a.priority)
            .cmp(&rank(b.priority))
            .then(b.updated_at.cmp(&a.updated_at))
            .then(a.id.cmp(&b.id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opp(id: &str, status: &str, updated_at: i64) -> StateOpportunity {
        StateOpportunity {
            id: id.into(),
            title: format!("机会{id}"),
            kind: "bug".into(),
            source: "code".into(),
            status: status.into(),
            problem: "列表在窄窗口下换行错位。补充说明不进首句。".into(),
            evidence: vec!["src/a.rs:1".into(), "user:原话".into()],
            risks: vec!["回归".into()],
            created_at: 100,
            updated_at,
            ..Default::default()
        }
    }

    fn prop(id: &str, opp_id: &str, status: &str, updated_at: i64) -> StateProposal {
        StateProposal {
            id: id.into(),
            status: status.into(),
            opportunity_id: opp_id.into(),
            title: "提案".into(),
            scenario: "窄窗口下列表换行错位。".into(),
            created_at: 100,
            updated_at,
            ..Default::default()
        }
    }

    fn state(opps: Vec<StateOpportunity>, props: Vec<StateProposal>) -> State {
        State {
            opportunities: opps,
            proposals: props,
            ..Default::default()
        }
    }

    /// 三态映射：机会（调查中）→ 提案 final（方案就绪）→ 已实施（已完成）
    #[test]
    fn maps_opportunity_proposal_and_implemented_stages() {
        // ① 只有机会：调查中
        let v = build(
            &state(vec![opp("O-001", "investigating", 10)], vec![]),
            &[],
            &[],
            &HashMap::new(),
            None,
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].stage, "investigating");
        assert_eq!(v[0].stage_label, "调查中");
        assert_eq!(v[0].next_action, "技术分析调查中");
        assert_eq!(v[0].kind, "defect", "bug → defect");
        assert_eq!(v[0].source, "repo", "code → repo");
        assert_eq!(v[0].summary, "列表在窄窗口下换行错位。", "首句截断");
        assert_eq!(v[0].counts.evidence, 2);
        assert_eq!(v[0].counts.risks, 1);
        assert_eq!(v[0].progress.research, "current");
        assert_eq!(
            (v[0].progress.plan, v[0].progress.implement),
            ("todo", "todo")
        );

        // ② 机会 + final 提案：方案就绪
        let v = build(
            &state(
                vec![opp("O-001", "proposed", 10)],
                vec![prop("P-001", "O-001", "final", 20)],
            ),
            &[],
            &[],
            &HashMap::new(),
            None,
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].stage, "planned");
        assert_eq!(v[0].stage_label, "方案就绪");
        assert_eq!(v[0].next_action, "方案就绪 · 可采纳实施");
        assert_eq!(v[0].refs.proposal_id.as_deref(), Some("P-001"));
        assert_eq!(v[0].actions, vec!["comment", "implement", "reject"]);
        assert_eq!(
            (v[0].progress.research, v[0].progress.plan),
            ("done", "done")
        );

        // ③ 已实施：implement.json 给出分支与测试数
        let mut impls = HashMap::new();
        impls.insert(
            "P-001".to_string(),
            vec![json!({"outcome": "implemented", "branch": "evo/P-001-1", "testsPassed": 7})],
        );
        let v = build(
            &state(
                vec![opp("O-001", "proposed", 10)],
                vec![prop("P-001", "O-001", "implemented", 30)],
            ),
            &[],
            &[],
            &impls,
            None,
        );
        assert_eq!(v[0].stage, "done");
        assert_eq!(v[0].next_action, "已实施 · 合入由你定");
        assert_eq!(v[0].refs.branch.as_deref(), Some("evo/P-001-1"));
        assert_eq!(v[0].refs.tests_passed, Some(7));
        assert_eq!(v[0].progress.implement, "done");
        assert_eq!(v[0].progress.verify, "done");
        assert!(v[0].actions.is_empty(), "已实施不再给可执行动作");
        // 线上形态（前端按 camelCase 读）
        let j = serde_json::to_value(&v[0]).unwrap();
        assert_eq!(j["stage"], "done");
        assert_eq!(j["stageLabel"], "已完成");
        assert_eq!(j["nextAction"], "已实施 · 合入由你定");
        assert_eq!(j["progress"]["implement"], "done");
        assert_eq!(j["progress"]["verify"], "done");
        assert_eq!(j["refs"]["branch"], "evo/P-001-1");
        assert_eq!(j["refs"]["testsPassed"], 7);
        assert_eq!(j["counts"]["evidence"], 2);
        assert_eq!(j["createdAt"], 100);
    }

    /// pending 决策出独立事项，且关联的机会事项也置 awaiting_user
    #[test]
    fn pending_decision_adds_issue_and_marks_related() {
        let d = Decision {
            id: "D-001".into(),
            title: "先按项目还是按状态分组".into(),
            why_user: "改的是你每天看的列表，方向得你定。".into(),
            opportunity_id: "O-001".into(),
            proposal_id: "P-001".into(),
            status: "pending".into(),
            created_at: 50,
            ..Default::default()
        };
        let st = state(
            vec![opp("O-001", "proposed", 10)],
            vec![prop("P-001", "O-001", "reviewing", 20)],
        );
        let v = build(&st, std::slice::from_ref(&d), &[], &HashMap::new(), None);
        assert_eq!(v.len(), 2, "关联事项 + 独立决策事项");
        let dec = v.iter().find(|x| x.id == "D-001").unwrap();
        assert_eq!(dec.kind, "decision");
        assert_eq!(dec.stage, "awaiting_user");
        assert_eq!(dec.next_action, "等你定夺");
        assert_eq!(dec.actions, vec!["decide"]);
        assert_eq!(dec.summary, "改的是你每天看的列表，方向得你定。");
        let related = v.iter().find(|x| x.id == "O-001").unwrap();
        assert_eq!(related.stage, "awaiting_user");
        assert_eq!(related.next_action, "等你定方向");
        assert_eq!(related.priority, "high");
        assert!(
            related.progress.research != "none",
            "关联事项保留流水线位置"
        );

        // resolved 的决策不再出事项，关联事项也不再是 awaiting_user
        let mut done = d.clone();
        done.status = "resolved".into();
        let v = build(&st, &[done], &[], &HashMap::new(), None);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].stage, "reviewing");
    }

    /// 排序：priority（high 先）→ updatedAt 降序；也覆盖建议与已取消
    #[test]
    fn sorts_high_first_then_updated_desc() {
        let mut o1 = opp("O-001", "investigating", 900);
        o1.kind = "improvement".into(); // 改进类 = normal
        let mut o2 = opp("O-002", "rejected", 950);
        o2.kind = "improvement".into();
        // 缺陷 = high，与决策同档，按 updatedAt 降序排（决策 100 先于 10）
        let o3 = opp("O-003", "investigating", 10);
        let st = state(vec![o1, o2, o3], vec![]);
        let d = Decision {
            id: "D-001".into(),
            title: "要不要换方案".into(),
            status: "pending".into(),
            created_at: 100,
            ..Default::default()
        };
        let suggests = vec![
            json!({"id": "S-001", "title": "建议一", "why": "因为一", "at": 800, "status": "new"}),
            json!({"id": "S-002", "title": "已采纳", "why": "", "at": 850, "status": "adopted"}),
        ];
        let v = build(&st, &[d], &suggests, &HashMap::new(), None);
        let ids: Vec<&str> = v.iter().map(|x| x.id.as_str()).collect();
        // high（决策 + 缺陷）→ normal（机会 O-001 updated 900 先于建议 S-001 800）→ low（已取消）
        assert_eq!(ids, vec!["D-001", "O-003", "O-001", "S-001", "O-002"]);
        assert_eq!(v[0].priority, "high");
        assert_eq!(v[3].stage, "awaiting_user");
        assert_eq!(v[3].source, "patrol");
        assert_eq!(v[3].actions, vec!["suggest_accept", "suggest_dismiss"]);
        assert_eq!(v[4].stage, "cancelled");
        assert_eq!(v[4].priority, "low");
    }
}
