package integrationservice

// GitLab 连接器（D54 §9.3）：原始 payload → 统一信封。
//
// 只做三件事：类型翻译、**收件人推导**（reviewer/assignee/被 @ 者）、聚合键设计。
// 红线 1：actors ⊆ 上游会通知的人——定向事件（assigned/review_requested）连「自己点名自己」
// 也算（2026-12-28 用户拍板），参与者类事件（approved/merged/updated/commented）仍剔操作者
// （否则自己给自己的 MR 评论会自己通知自己）。
// 红线 2：只取标题/摘要/链接，不搬运正文与 diff。
import (
	"encoding/json"
	"fmt"
	"maps"
	"regexp"
	"strconv"
	"strings"
	"time"

	integrationapi "github.com/baobaochat/server/internal/integration/api"
)

// mentionRe 从评论正文解析 @username（GitLab Note Hook 不直接给被提及者）
var mentionRe = regexp.MustCompile(`@([A-Za-z0-9_.\-]{1,64})`)

// threadKey 讨论对象标识（D56）：任一 ID 缺失（≤0）返回空=不归属、独立成会话——
// 宁独立不错并（错关联不可逆难察觉，漏关联下次事件自愈）
func threadKey(kind string, ids ...int64) string {
	parts := make([]string, 0, len(ids)+1)
	parts = append(parts, kind)
	for _, id := range ids {
		if id <= 0 {
			return ""
		}
		parts = append(parts, strconv.FormatInt(id, 10))
	}
	return strings.Join(parts, ":")
}

type glUser struct {
	ID       int64  `json:"id"`
	Username string `json:"username"`
	Name     string `json:"name"`
}

type glProject struct {
	ID                int64  `json:"id"`
	PathWithNamespace string `json:"path_with_namespace"`
	WebURL            string `json:"web_url"`
}

type glChanges struct {
	Previous []any `json:"previous"`
	Current  []any `json:"current"`
}

// glMergeAttrs MR 与 issue 的 object_attributes 同形（issue 无分支字段，解析为空即可）
type glMergeAttrs struct {
	ID           int64   `json:"id"`
	IID          int64   `json:"iid"`
	Title        string  `json:"title"`
	Action       string  `json:"action"`
	State        string  `json:"state"`
	URL          string  `json:"url"`
	SourceBranch string  `json:"source_branch"`
	TargetBranch string  `json:"target_branch"`
	AuthorID     int64   `json:"author_id"`
	AssigneeIDs  []int64 `json:"assignee_ids"`
	ReviewerIDs  []int64 `json:"reviewer_ids"`
	// 冲突态（conflicted 派生依据，D55）：has_conflicts 15.x+ 自带；detailed_merge_status（新）
	// 与 merge_status（旧）任一取 conflict / cannot_be_merged 也算——两个版本字段都认
	HasConflicts        bool   `json:"has_conflicts"`
	DetailedMergeStatus string `json:"detailed_merge_status"`
	MergeStatus         string `json:"merge_status"`
}

// glRef note/流水线事件里夹带的所属对象（merge_request / issue），用于推导参与人
type glRef struct {
	IID         int64   `json:"iid"`
	Title       string  `json:"title"`
	URL         string  `json:"url"`
	AuthorID    int64   `json:"author_id"`
	AssigneeIDs []int64 `json:"assignee_ids"`
	ReviewerIDs []int64 `json:"reviewer_ids"`
	// 跨仓库 MR 的归属项目（D56 线程键按 MR 所在项目算，不是流水线所在项目）
	TargetProjectID int64 `json:"target_project_id"`
}

type glNoteAttrs struct {
	ID           int64  `json:"id"`
	Note         string `json:"note"`
	NoteableType string `json:"noteable_type"`
	NoteableIID  int64  `json:"noteable_iid"`
	URL          string `json:"url"`
}

type glPipelineAttrs struct {
	ID     int64  `json:"id"`
	Status string `json:"status"`
	Ref    string `json:"ref"`
	SHA    string `json:"sha"`
}

// NormalizeGitlab 把 GitLab webhook payload 归一化成 0..N 条信封（0 = 本连接器不处理）
func NormalizeGitlab(body []byte, instance string, now func() time.Time) ([]integrationapi.Envelope, error) {
	var head struct {
		ObjectKind   string          `json:"object_kind"`
		User         glUser          `json:"user"`
		Project      glProject       `json:"project"`
		ObjectAttrs  json.RawMessage `json:"object_attributes"`
		Changes      json.RawMessage `json:"changes"`
		MergeRequest *glRef          `json:"merge_request"`
		Issue        *glRef          `json:"issue"`
		Group        glProject       `json:"group"`
		// 成员事件（group_member / project_member）是扁平字段，不套 object_attributes
		MemberUserID       int64  `json:"user_id"`
		MemberUserName     string `json:"user_name"`
		MemberUserUsername string `json:"user_username"`
		GroupName          string `json:"group_name"`
		ProjectName        string `json:"project_name"`
		EventName          string `json:"event_name"`
		MemberCreatedAt    string `json:"created_at"` // 成员事件自带，用于幂等键（无独立事件 id）
	}
	if err := json.Unmarshal(body, &head); err != nil {
		return nil, err
	}
	ts := now().UnixMilli()
	src := integrationapi.SourceRef{System: "gitlab", Instance: instance}
	proj := head.Project.PathWithNamespace
	projWeb := strings.TrimRight(head.Project.WebURL, "/")

	mk := func(id, typ, subject, summary string, actors []integrationapi.Actor, links []integrationapi.Link, scope map[string]string, group string) integrationapi.Envelope {
		return integrationapi.Envelope{
			V: 1, ID: id, Source: src, Type: typ, Subject: subject, Summary: summary,
			Scope: scope, Actors: actors, Links: links, DedupKey: id, DedupGroup: group, OccurredAt: ts,
		}
	}

	switch head.ObjectKind {
	case "merge_request":
		var oa glMergeAttrs
		if err := json.Unmarshal(head.ObjectAttrs, &oa); err != nil {
			return nil, err
		}
		var changes map[string]glChanges
		_ = json.Unmarshal(head.Changes, &changes)
		scope := map[string]string{
			"project": proj, "repo_id": strconv.FormatInt(head.Project.ID, 10),
			"object": "merge_request", "iid": strconv.FormatInt(oa.IID, 10),
		}
		if oa.Title != "" {
			scope["object_title"] = oa.Title // 会话标题用（D56）：客户端按对象起名而非首条事件
		}
		group := fmt.Sprintf("gitlab:merge_request:%d:%d", head.Project.ID, oa.IID)
		thread := threadKey("mr", head.Project.ID, oa.IID)
		link := integrationapi.Link{Label: "!" + strconv.FormatInt(oa.IID, 10), URL: oa.URL}
		// 分支后缀：两个字段都空时整段省略（否则摘要出现空括号「（）」——真 payload 见过）
		branchSuffix := ""
		if oa.SourceBranch != "" || oa.TargetBranch != "" {
			branchSuffix = "（" + oa.SourceBranch + " → " + oa.TargetBranch + "）"
		}
		var out []integrationapi.Envelope

		// ① 新增检视人 → review_requested
		// 只有 payload 真给了 changes.reviewers（或初次新建 MR）才算「新增」——否则 approved/merge
		// 这类动作也带 reviewer_ids 列表，会被误判成刚被加为检视人（实测踩过）
		//
		// 定向事件不剔操作者（2026-12-28 用户拍板）：assigned/review_requested 的语义是「点名
		// 到你」，自己把自己加为检视人/受派人同样是一次点名——过去把操作者从 added 里减掉，
		// 结果是事件被抹掉、退化出一条发给别人的 updated，本人永远收不到通知与自动分析。
		// 参与者类事件（approved/merged/closed/updated/commented）仍走 − user.id，避免自己
		// 通知自己（D54 §9.4 坑 2 的原始动机只适用于那类事件）。
		_, reviewerChanged := changes["reviewers"]
		added := minusIDs(oa.ReviewerIDs, idsFromAny(changes["reviewers"].Previous))
		if len(added) > 0 && (reviewerChanged || oa.Action == "open") {
			out = append(out, mk(
				fmt.Sprintf("gitlab:mr:%d:%d:review:%s", head.Project.ID, oa.IID, joinIDs(added)),
				integrationapi.TypeReviewRequested,
				"请你检视 "+link.Label+" "+oa.Title,
				fmt.Sprintf("%s 在 %s 把你加为检视人%s", actorName(head.User), proj, branchSuffix),
				reviewerActors(added), []integrationapi.Link{link}, scope, group))
		}

		// ② 新增受派人 / 新建 MR 带受派人 → assigned（同上：自己指派给自己也算点名）
		_, assigneeChanged := changes["assignees"]
		addedAssignees := minusIDs(oa.AssigneeIDs, idsFromAny(changes["assignees"].Previous))
		if len(addedAssignees) > 0 && (assigneeChanged || oa.Action == "open") {
			out = append(out, mk(
				fmt.Sprintf("gitlab:mr:%d:%d:assign:%s", head.Project.ID, oa.IID, joinIDs(addedAssignees)),
				integrationapi.TypeAssigned,
				"派给你 "+link.Label+" "+oa.Title,
				fmt.Sprintf("%s 在 %s 把 MR 指派给你%s", actorName(head.User), proj, branchSuffix),
				assigneeActors(addedAssignees), []integrationapi.Link{link}, scope, group))
		}

		// ③ 合入 / 关闭（默认不推，仍产事件供后续订阅开关）
		if oa.Action == "merge" || oa.Action == "close" {
			typ, verb := integrationapi.TypeClosed, "关闭"
			if oa.Action == "merge" {
				typ, verb = integrationapi.TypeMerged, "合入"
			}
			acts := append([]int64{oa.AuthorID}, oa.ReviewerIDs...)
			out = append(out, mk(
				fmt.Sprintf("gitlab:mr:%d:%d:%s", head.Project.ID, oa.IID, oa.Action),
				typ,
				"MR "+link.Label+" 已"+verb+"："+oa.Title,
				fmt.Sprintf("%s 在 %s %s了该 MR", actorName(head.User), proj, verb),
				reviewerActors(minusIDs(acts, nil, head.User.ID)), []integrationapi.Link{link}, scope, group))
		}

		// ④ 通过 / 新建 / 更新：默认不推，用户可在偏好卡自行打开（P1 全声明）
		// 收件人=参与人（作者+受派+检视人）− 操作者；操作者自己动的手不通知自己
		parts := participantActors(minusIDs(
			unionIDs([]int64{oa.AuthorID}, oa.AssigneeIDs, oa.ReviewerIDs), nil, head.User.ID))
		switch oa.Action {
		case "approved":
			out = append(out, mk(
				fmt.Sprintf("gitlab:mr:%d:%d:approved", head.Project.ID, oa.IID),
				integrationapi.TypeApproved,
				link.Label+" 已通过："+oa.Title,
				fmt.Sprintf("%s 在 %s 通过了该 MR%s", actorName(head.User), proj, branchSuffix),
				parts, []integrationapi.Link{link}, scope, group))
		case "open":
			if len(parts) > 0 {
				out = append(out, mk(
					fmt.Sprintf("gitlab:mr:%d:%d:open", head.Project.ID, oa.IID),
					integrationapi.TypeCreated,
					"新建 MR "+link.Label+"："+oa.Title,
					fmt.Sprintf("%s 在 %s 新建了该 MR%s", actorName(head.User), proj, branchSuffix),
					parts, []integrationapi.Link{link}, scope, group))
			}
		case "update":
			// 只报「没引起检视人/受派人变化」的更新，避免与上面两条重复计数
			if len(added) == 0 && len(addedAssignees) == 0 && len(parts) > 0 {
				out = append(out, mk(
					fmt.Sprintf("gitlab:mr:%d:%d:update", head.Project.ID, oa.IID),
					integrationapi.TypeUpdated,
					"MR "+link.Label+" 有更新："+oa.Title,
					fmt.Sprintf("%s 在 %s 更新了该 MR", actorName(head.User), proj),
					parts, []integrationapi.Link{link}, scope, group))
			}
		}

		// ⑤ 合并冲突 → conflicted（severity high；收件人=MR 作者 ∪ 受派人 − 操作者；与上面各条并存）
		// GitLab 没有独立的冲突事件：从 merge_request hook 的冲突态字段派生——object_attributes.
		// has_conflicts==true，或 detailed_merge_status / 旧字段 merge_status 取值 ∈ {conflict,
		// cannot_be_merged}；且 action ∈ {open, reopen, update}（merge/close 之后不会再进入冲突态）。
		// 幂等键不带时间：已知局限——7 天幂等窗内同一 MR 只报一次冲突，窗内解决后再次冲突不会
		// 再报；要逐次报须换带时间戳的键，代价是 GitLab 重投同一 hook 会重复通知
		if mrHasConflict(oa) && (oa.Action == "open" || oa.Action == "reopen" || oa.Action == "update") {
			conflicted := participantActors(minusIDs(unionIDs([]int64{oa.AuthorID}, oa.AssigneeIDs), nil, head.User.ID))
			if len(conflicted) > 0 {
				cscope := maps.Clone(scope)
				if oa.SourceBranch != "" {
					cscope["source_branch"] = oa.SourceBranch
				}
				if oa.TargetBranch != "" {
					cscope["target_branch"] = oa.TargetBranch
				}
				env := mk(
					fmt.Sprintf("gitlab:mr:%d:%d:conflict", head.Project.ID, oa.IID),
					integrationapi.TypeConflicted,
					"MR "+link.Label+" 出现合并冲突："+oa.Title,
					fmt.Sprintf("%s 在 %s 的变更使该 MR 无法合并%s", actorName(head.User), proj, branchSuffix),
					conflicted, []integrationapi.Link{link}, cscope, group)
				env.Severity = "high"
				out = append(out, env)
			}
		}
		for i := range out {
			out[i].ThreadKey = thread
		}
		return out, nil

	case "note":
		var oa glNoteAttrs
		if err := json.Unmarshal(head.ObjectAttrs, &oa); err != nil {
			return nil, err
		}
		// 讨论对象只认 MergeRequest / Issue（D56）：Commit/Snippet 等评论不归属任何线程；
		// 对象类型进聚合键——同项目同编号的 MR 与 Issue 不再撞组
		// GitLab 的 noteable_type 取值：MergeRequest / Issue / Commit / Snippet（大小写不敏感）
		var obj string
		switch strings.ToLower(oa.NoteableType) {
		case "mergerequest":
			obj = "merge_request"
		case "issue":
			obj = "issue"
		case "commit":
			obj = "commit"
		case "snippet":
			obj = "snippet"
		default:
			obj = "unknown"
		}
		thread := ""
		switch obj {
		case "merge_request":
			thread = threadKey("mr", head.Project.ID, oa.NoteableIID)
		case "issue":
			thread = threadKey("issue", head.Project.ID, oa.NoteableIID)
		}
		link := integrationapi.Link{Label: "评论", URL: oa.URL}
		scope := map[string]string{
			"project": proj, "object": obj,
			"iid": strconv.FormatInt(oa.NoteableIID, 10),
		}
		if ref := head.MergeRequest; ref != nil && ref.Title != "" {
			scope["object_title"] = ref.Title
		} else if ref := head.Issue; ref != nil && ref.Title != "" {
			scope["object_title"] = ref.Title
		}
		group := fmt.Sprintf("gitlab:note-thread:%d:%s:%d", head.Project.ID, obj, oa.NoteableIID)

		// ① 正文里 @ 了人 → mention（GitLab Note Hook 不直接给被提及者，从正文解析）
		names := mentionNames(oa.Note)
		filtered := make([]string, 0, len(names))
		for _, n := range names {
			// 不许给操作者自己发（正文里 @ 了自己也算）
			if !strings.EqualFold(n, head.User.Username) {
				filtered = append(filtered, n)
			}
		}
		if len(filtered) > 0 {
			acts := make([]integrationapi.Actor, 0, len(filtered))
			for _, n := range filtered {
				acts = append(acts, integrationapi.Actor{System: "gitlab", Username: n, Role: "mention"})
			}
			env := mk(
				fmt.Sprintf("gitlab:note:%d", oa.ID),
				integrationapi.TypeMention,
				actorName(head.User)+" 在 "+proj+" 提到了你",
				truncate(oa.Note, 120),
				acts, []integrationapi.Link{link}, scope, group)
			env.ThreadKey = thread
			return []integrationapi.Envelope{env}, nil
		}

		// ② 没 @ 人 → commented：收件人取被评论对象的参与人（作者/受派/检视人）− 操作者
		// payload 里夹带的 merge_request/issue 子对象才有这份名单；缺了就不产事件（宁漏不错）
		ref := head.MergeRequest
		if ref == nil {
			ref = head.Issue
		}
		if ref == nil {
			return nil, nil
		}
		acts := participantActors(minusIDs(
			unionIDs([]int64{ref.AuthorID}, ref.AssigneeIDs, ref.ReviewerIDs), nil, head.User.ID))
		if len(acts) == 0 {
			return nil, nil
		}
		title := "有新评论"
		if ref.IID > 0 {
			title = fmt.Sprintf("%s %s!%d 有新评论", proj, map[string]string{"issue": "#", "merge_request": "!"}[obj], ref.IID)
		}
		env := mk(
			fmt.Sprintf("gitlab:note:%d:commented", oa.ID),
			integrationapi.TypeCommented,
			title,
			actorName(head.User)+"："+truncate(oa.Note, 120),
			acts, []integrationapi.Link{link}, scope, group)
		env.ThreadKey = thread
		return []integrationapi.Envelope{env}, nil

	case "pipeline":
		var oa glPipelineAttrs
		if err := json.Unmarshal(head.ObjectAttrs, &oa); err != nil {
			return nil, err
		}
		status := strings.ToLower(oa.Status)
		if status != "failed" && status != "success" {
			return nil, nil // 其余状态（running/pending/canceled）不产事件
		}
		acts := []integrationapi.Actor{}
		if head.User.ID > 0 {
			acts = append(acts, integrationapi.Actor{
				System: "gitlab", ExternalID: strconv.FormatInt(head.User.ID, 10), Username: head.User.Username, Role: "triggerer",
			})
		}
		// 失败才惊动受派人；成功只告诉触发者（否则每次绿都刷一遍全组）
		if status == "failed" {
			if m := head.MergeRequest; m != nil {
				acts = append(acts, assigneeActors(m.AssigneeIDs)...)
			}
		}
		if len(acts) == 0 {
			return nil, nil
		}
		url := ""
		if projWeb != "" && oa.ID > 0 {
			url = fmt.Sprintf("%s/-/pipelines/%d", projWeb, oa.ID)
		}
		typ, verb := integrationapi.TypeFailed, "失败"
		if status == "success" {
			typ, verb = integrationapi.TypeSucceeded, "成功"
		}
		title := fmt.Sprintf("%s 流水线 #%d %s", proj, oa.ID, verb)
		if oa.Ref != "" {
			title += "（" + oa.Ref + "）"
		}
		// 线程归属（D56）：payload 明确夹带 merge_request 才归到 MR——跨仓库 MR 按 MR 所属目标项目
		// 归，不是流水线所在项目；拿不到就按流水线自身成线程（同一流水线重试再失败进同一会话）。
		// 不查 API、不按分支名/SHA 猜：宁独立不错并
		pscope := map[string]string{"project": proj, "object": "pipeline", "pipeline_id": strconv.FormatInt(oa.ID, 10), "ref": oa.Ref}
		thread := ""
		if m := head.MergeRequest; m != nil {
			mrProj := m.TargetProjectID
			if mrProj <= 0 {
				mrProj = head.Project.ID
			}
			thread = threadKey("mr", mrProj, m.IID)
			if m.IID > 0 {
				pscope["mr_iid"] = strconv.FormatInt(m.IID, 10)
			}
			if m.Title != "" {
				pscope["object_title"] = m.Title
			}
		}
		if thread == "" {
			thread = threadKey("pipeline", head.Project.ID, oa.ID)
		}
		env := mk(
			fmt.Sprintf("gitlab:pipeline:%d:%d:%s", head.Project.ID, oa.ID, status),
			typ,
			title,
			fmt.Sprintf("提交 %s 触发的流水线%s", shortSHA(oa.SHA), verb),
			acts,
			[]integrationapi.Link{{Label: "#" + strconv.FormatInt(oa.ID, 10), URL: url}},
			pscope,
			fmt.Sprintf("gitlab:pipeline:%d:%d", head.Project.ID, oa.ID))
		env.ThreadKey = thread
		if status == "failed" {
			env.Severity = "high"
		}
		return []integrationapi.Envelope{env}, nil

	case "issue":
		var oa glMergeAttrs // issue 与 MR 的 object_attributes 同形
		if err := json.Unmarshal(head.ObjectAttrs, &oa); err != nil {
			return nil, err
		}
		var changes map[string]glChanges
		_ = json.Unmarshal(head.Changes, &changes)
		scope := map[string]string{
			"project": proj, "repo_id": strconv.FormatInt(head.Project.ID, 10),
			"object": "issue", "iid": strconv.FormatInt(oa.IID, 10),
		}
		if oa.Title != "" {
			scope["object_title"] = oa.Title
		}
		group := fmt.Sprintf("gitlab:issue:%d:%d", head.Project.ID, oa.IID)
		thread := threadKey("issue", head.Project.ID, oa.IID)
		link := integrationapi.Link{Label: "#" + strconv.FormatInt(oa.IID, 10), URL: oa.URL}
		parts := participantActors(minusIDs(
			unionIDs([]int64{oa.AuthorID}, oa.AssigneeIDs), nil, head.User.ID))
		var out []integrationapi.Envelope

		// ① 新增受派人 → assigned（同上：只在 changes 真给了受派人变动时判定；自己指派给自己也照发）
		_, assigneeChanged := changes["assignees"]
		added := minusIDs(oa.AssigneeIDs, idsFromAny(changes["assignees"].Previous))
		if len(added) > 0 && (assigneeChanged || oa.Action == "open") {
			out = append(out, mk(
				fmt.Sprintf("gitlab:issue:%d:%d:assign:%s", head.Project.ID, oa.IID, joinIDs(added)),
				integrationapi.TypeAssigned,
				"派给你 "+link.Label+" "+oa.Title,
				fmt.Sprintf("%s 在 %s 把 issue 指派给你", actorName(head.User), proj),
				assigneeActors(added), []integrationapi.Link{link}, scope, group))
		}

		// ② 新建 / 关闭 / 其余更新（默认不推，可在偏好卡打开）
		switch oa.Action {
		case "open":
			if len(parts) > 0 {
				out = append(out, mk(
					fmt.Sprintf("gitlab:issue:%d:%d:open", head.Project.ID, oa.IID),
					integrationapi.TypeCreated,
					"新建 issue "+link.Label+"："+oa.Title,
					fmt.Sprintf("%s 在 %s 新建了该 issue", actorName(head.User), proj),
					parts, []integrationapi.Link{link}, scope, group))
			}
		case "close":
			if len(parts) > 0 {
				out = append(out, mk(
					fmt.Sprintf("gitlab:issue:%d:%d:close", head.Project.ID, oa.IID),
					integrationapi.TypeClosed,
					"Issue "+link.Label+" 已关闭："+oa.Title,
					fmt.Sprintf("%s 在 %s 关闭了该 issue", actorName(head.User), proj),
					parts, []integrationapi.Link{link}, scope, group))
			}
		case "reopen", "update":
			if len(added) == 0 && len(parts) > 0 {
				out = append(out, mk(
					fmt.Sprintf("gitlab:issue:%d:%d:update", head.Project.ID, oa.IID),
					integrationapi.TypeUpdated,
					"Issue "+link.Label+" 有更新："+oa.Title,
					fmt.Sprintf("%s 在 %s 更新了该 issue", actorName(head.User), proj),
					parts, []integrationapi.Link{link}, scope, group))
			}
		}
		for i := range out {
			out[i].ThreadKey = thread
		}
		return out, nil

	case "group_member", "project_member":
		// 成员事件是扁平字段：user_id 是被加入者，user 是操作者（管理员）
		if head.MemberUserID <= 0 {
			return nil, nil
		}
		if head.EventName != "" && head.EventName != "user_create" {
			return nil, nil // 只报「被加入」，改权限/改名不报
		}
		name := head.GroupName
		scope := map[string]string{"object": strings.TrimSuffix(head.ObjectKind, "_member")}
		if name == "" {
			name = head.ProjectName
		}
		if head.Group.ID > 0 {
			scope["group"] = head.Group.PathWithNamespace
			name = head.Group.PathWithNamespace
		} else if proj != "" {
			scope["project"] = proj
			name = proj
		}
		if name == "" {
			return nil, nil
		}
		label := "组"
		if head.ObjectKind == "project_member" {
			label = "项目"
		}
		acts := []integrationapi.Actor{{
			System: "gitlab", ExternalID: strconv.FormatInt(head.MemberUserID, 10),
			Username: head.MemberUserUsername, Role: "member",
		}}
		// 幂等键：成员事件没有独立 id，用「谁+加到哪+发生时间」——重投同一 webhook 不会重复通知
		return []integrationapi.Envelope{mk(
			fmt.Sprintf("gitlab:member:%s:%d:%s:%s", head.ObjectKind, head.MemberUserID, name, head.MemberCreatedAt),
			integrationapi.TypeMemberAdded,
			"你被加入 "+label+" "+name,
			actorName(head.User)+" 把你加入了该"+label,
			acts, nil, scope,
			fmt.Sprintf("gitlab:member:%s:%s", head.ObjectKind, name))}, nil
	}
	return nil, nil
}

// mrHasConflict 冲突态判定：has_conflicts 或两种版本的合并状态字段任一命中
func mrHasConflict(oa glMergeAttrs) bool {
	if oa.HasConflicts {
		return true
	}
	for _, st := range []string{oa.DetailedMergeStatus, oa.MergeStatus} {
		switch strings.ToLower(strings.TrimSpace(st)) {
		case "conflict", "cannot_be_merged":
			return true
		}
	}
	return false
}

// unionIDs 合并多组 id（去重、忽略 0、保序）
func unionIDs(groups ...[]int64) []int64 {
	seen := map[int64]bool{}
	out := make([]int64, 0, 8)
	for _, g := range groups {
		for _, id := range g {
			if id <= 0 || seen[id] {
				continue
			}
			seen[id] = true
			out = append(out, id)
		}
	}
	return out
}

// participantActors 参与人（作者/受派/检视人）——非「专门点你」，所以单独一个角色
func participantActors(ids []int64) []integrationapi.Actor {
	out := make([]integrationapi.Actor, 0, len(ids))
	for _, id := range ids {
		out = append(out, integrationapi.Actor{System: "gitlab", ExternalID: strconv.FormatInt(id, 10), Role: "participant"})
	}
	return out
}

// ── 小工具 ──────────────────────────────────────────────────────────────────

func actorName(u glUser) string {
	if u.Name != "" {
		return u.Name
	}
	if u.Username != "" {
		return u.Username
	}
	return "有人"
}

// idsFromAny changes.previous 里是 [{"id":123,...}] 形态（不同版本也可能是 []）
func idsFromAny(v []any) []int64 {
	out := make([]int64, 0, len(v))
	for _, raw := range v {
		switch x := raw.(type) {
		case float64:
			out = append(out, int64(x))
		case map[string]any:
			if id, ok := x["id"].(float64); ok {
				out = append(out, int64(id))
			}
		}
	}
	return out
}

// minusIDs 当前 - 之前 - 排除（操作者自己）
func minusIDs(cur, prev []int64, exclude ...int64) []int64 {
	skip := map[int64]bool{}
	for _, p := range prev {
		skip[p] = true
	}
	for _, e := range exclude {
		if e > 0 {
			skip[e] = true
		}
	}
	out := make([]int64, 0, len(cur))
	for _, c := range cur {
		if c == 0 || skip[c] {
			continue
		}
		skip[c] = true
		out = append(out, c)
	}
	return out
}

func joinIDs(ids []int64) string {
	parts := make([]string, 0, len(ids))
	for _, id := range ids {
		parts = append(parts, strconv.FormatInt(id, 10))
	}
	return strings.Join(parts, ",")
}

func reviewerActors(ids []int64) []integrationapi.Actor {
	out := make([]integrationapi.Actor, 0, len(ids))
	for _, id := range ids {
		out = append(out, integrationapi.Actor{System: "gitlab", ExternalID: strconv.FormatInt(id, 10), Role: "reviewer"})
	}
	return out
}

func assigneeActors(ids []int64) []integrationapi.Actor {
	out := make([]integrationapi.Actor, 0, len(ids))
	for _, id := range ids {
		out = append(out, integrationapi.Actor{System: "gitlab", ExternalID: strconv.FormatInt(id, 10), Role: "assignee"})
	}
	return out
}

// mentionNames 解析正文里的 @username（去重、保序）
func mentionNames(text string) []string {
	seen := map[string]bool{}
	out := []string{}
	for _, m := range mentionRe.FindAllStringSubmatch(text, -1) {
		name := m[1]
		if key := strings.ToLower(name); !seen[key] {
			seen[key] = true
			out = append(out, name)
		}
	}
	return out
}

func truncate(s string, n int) string {
	r := []rune(strings.TrimSpace(s))
	if len(r) <= n {
		return string(r)
	}
	return string(r[:n]) + "…"
}

func shortSHA(s string) string {
	if len(s) > 8 {
		return s[:8]
	}
	return s
}
