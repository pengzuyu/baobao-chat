package integrationservice

// GitLab 连接器（D54 §9.3）：原始 payload → 统一信封。
//
// 只做三件事：类型翻译、**收件人推导**（reviewer/assignee/被 @ 者）、聚合键设计。
// 红线 1：actors ⊆ GitLab 自己会通知的人——操作者（user.id）不进 actors。
// 红线 2：只取标题/摘要/链接，不搬运正文与 diff。
import (
	"encoding/json"
	"fmt"
	"regexp"
	"strconv"
	"strings"
	"time"

	integrationapi "github.com/baobaochat/server/internal/integration/api"
)

// mentionRe 从评论正文解析 @username（GitLab Note Hook 不直接给被提及者）
var mentionRe = regexp.MustCompile(`@([A-Za-z0-9_.\-]{1,64})`)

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
		MergeRequest *struct {
			IID         int64   `json:"iid"`
			Title       string  `json:"title"`
			URL         string  `json:"url"`
			AssigneeIDs []int64 `json:"assignee_ids"`
		} `json:"merge_request"`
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
		group := fmt.Sprintf("gitlab:merge_request:%d:%d", head.Project.ID, oa.IID)
		link := integrationapi.Link{Label: "!" + strconv.FormatInt(oa.IID, 10), URL: oa.URL}
		// 分支后缀：两个字段都空时整段省略（否则摘要出现空括号「（）」——真 payload 见过）
		branchSuffix := ""
		if oa.SourceBranch != "" || oa.TargetBranch != "" {
			branchSuffix = "（" + oa.SourceBranch + " → " + oa.TargetBranch + "）"
		}
		var out []integrationapi.Envelope

		// ① 新增检视人 → review_requested（操作者自己不发给自己）
		added := minusIDs(oa.ReviewerIDs, idsFromAny(changes["reviewers"].Previous), head.User.ID)
		if len(added) > 0 {
			out = append(out, mk(
				fmt.Sprintf("gitlab:mr:%d:%d:review:%s", head.Project.ID, oa.IID, joinIDs(added)),
				integrationapi.TypeReviewRequested,
				"请你检视 "+link.Label+" "+oa.Title,
				fmt.Sprintf("%s 在 %s 把你加为检视人%s", actorName(head.User), proj, branchSuffix),
				reviewerActors(added), []integrationapi.Link{link}, scope, group))
		}

		// ② 新增受派人 / 新建 MR 带受派人 → assigned
		addedAssignees := minusIDs(oa.AssigneeIDs, idsFromAny(changes["assignees"].Previous), head.User.ID)
		if len(addedAssignees) > 0 {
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
		return out, nil

	case "note":
		var oa glNoteAttrs
		if err := json.Unmarshal(head.ObjectAttrs, &oa); err != nil {
			return nil, err
		}
		names := mentionNames(oa.Note)
		if len(names) == 0 {
			return nil, nil // 无 @ 的评论：GitLab 参与人口径不在 payload 里，P0 不处理（见 D54 §9.3）
		}
		// 不许给操作者自己发（正文里 @ 了自己也算）
		filtered := make([]string, 0, len(names))
		for _, n := range names {
			if !strings.EqualFold(n, head.User.Username) {
				filtered = append(filtered, n)
			}
		}
		if len(filtered) == 0 {
			return nil, nil
		}
		obj := "merge_request"
		if strings.EqualFold(oa.NoteableType, "Issue") {
			obj = "issue"
		}
		link := integrationapi.Link{Label: "评论", URL: oa.URL}
		acts := make([]integrationapi.Actor, 0, len(filtered))
		for _, n := range filtered {
			acts = append(acts, integrationapi.Actor{System: "gitlab", Username: n, Role: "mention"})
		}
		return []integrationapi.Envelope{mk(
			fmt.Sprintf("gitlab:note:%d", oa.ID),
			integrationapi.TypeMention,
			actorName(head.User)+" 在 "+proj+" 提到了你",
			truncate(oa.Note, 120),
			acts, []integrationapi.Link{link},
			map[string]string{
				"project": proj, "object": obj,
				"iid": strconv.FormatInt(oa.NoteableIID, 10),
			},
			fmt.Sprintf("gitlab:note-thread:%d:%d", head.Project.ID, oa.NoteableIID))}, nil

	case "pipeline":
		var oa glPipelineAttrs
		if err := json.Unmarshal(head.ObjectAttrs, &oa); err != nil {
			return nil, err
		}
		if !strings.EqualFold(oa.Status, "failed") {
			return nil, nil
		}
		var acts []integrationapi.Actor
		if head.User.ID > 0 {
			acts = append(acts, integrationapi.Actor{
				System: "gitlab", ExternalID: strconv.FormatInt(head.User.ID, 10), Username: head.User.Username, Role: "triggerer",
			})
		}
		if m := head.MergeRequest; m != nil {
			for _, id := range m.AssigneeIDs {
				acts = append(acts, integrationapi.Actor{System: "gitlab", ExternalID: strconv.FormatInt(id, 10), Role: "assignee"})
			}
		}
		if len(acts) == 0 {
			return nil, nil
		}
		url := ""
		if projWeb != "" && oa.ID > 0 {
			url = fmt.Sprintf("%s/-/pipelines/%d", projWeb, oa.ID)
		}
		title := fmt.Sprintf("%s 流水线 #%d 失败", proj, oa.ID)
		if oa.Ref != "" {
			title += "（" + oa.Ref + "）"
		}
		env := mk(
			fmt.Sprintf("gitlab:pipeline:%d:%d:failed", head.Project.ID, oa.ID),
			integrationapi.TypeFailed,
			title,
			fmt.Sprintf("提交 %s 触发的流水线失败", shortSHA(oa.SHA)),
			acts,
			[]integrationapi.Link{{Label: "#" + strconv.FormatInt(oa.ID, 10), URL: url}},
			map[string]string{"project": proj, "object": "pipeline", "pipeline_id": strconv.FormatInt(oa.ID, 10), "ref": oa.Ref},
			fmt.Sprintf("gitlab:pipeline:%d:%d", head.Project.ID, oa.ID))
		env.Severity = "high"
		return []integrationapi.Envelope{env}, nil
	}
	return nil, nil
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
