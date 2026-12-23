package integrationservice

import (
	"context"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	integrationapi "github.com/baobaochat/server/internal/integration/api"
	integrationrepo "github.com/baobaochat/server/internal/integration/repo"
	errx "github.com/baobaochat/server/internal/platform/errors"
)

const (
	tenant   = int64(1)
	uLisi    = "11111111-1111-1111-1111-111111111111"
	uWangwu  = "22222222-2222-2222-2222-222222222222"
	uZhaoliu = "33333333-3333-3333-3333-333333333333"
)

type fakeClock struct {
	mu  sync.Mutex
	now time.Time
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.Add(d)
}

type harness struct {
	svc      *Service
	repo     *integrationrepo.Memory
	clock    *fakeClock
	mu       sync.Mutex
	got      []Notice
	secret   string
	sourceID int64
}

func newHarness(t *testing.T) *harness {
	t.Helper()
	h := &harness{
		repo:  integrationrepo.NewMemory(),
		clock: &fakeClock{now: time.Date(2026, 12, 16, 10, 0, 0, 0, time.UTC)},
	}
	h.svc = New(Options{
		Now: h.clock.Now,
		// admin 是管理员（看全量/跨创建者管），其他人只能管自己建的
		IsAdmin: func(_ context.Context, _ int64, userID string) bool { return userID == "admin" },
		Notify: func(_ context.Context, n Notice) error {
			h.mu.Lock()
			defer h.mu.Unlock()
			h.got = append(h.got, n)
			return nil
		},
	}, h.repo)

	// 连接由 lisi 创建（share 模型：任何人可建；用例里 lisi 能自己试推自己的连接）
	resp, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, RateLimit: 1000,
	})
	if err != nil {
		t.Fatalf("建源失败: %v", err)
	}
	h.secret = resp.Secret
	h.sourceID = resp.Source.ID

	// 绑定两个开发者（外部数字 id）
	for _, kv := range []struct{ uid, ext string }{{uLisi, "5678"}, {uWangwu, "2222"}} {
		if _, err := h.svc.BindIdentity(context.Background(), tenant, kv.uid, integrationapi.BindReq{
			System: "gitlab", ExternalID: kv.ext,
		}); err != nil {
			t.Fatalf("绑定失败: %v", err)
		}
	}
	// 0017 起收件人要自己同意（订阅即同意）：王五订阅这条连接，投递类断言才成立
	if _, err := h.svc.Subscribe(context.Background(), tenant, uWangwu, h.sourceID); err != nil {
		t.Fatalf("订阅失败: %v", err)
	}
	return h
}

func (h *harness) hdr() http.Header {
	return http.Header{"X-Bbc-Source": []string{"gitlab"}, "X-Bbc-Token": []string{h.secret}}
}

func (h *harness) notices() []Notice {
	h.mu.Lock()
	defer h.mu.Unlock()
	out := make([]Notice, len(h.got))
	copy(out, h.got)
	return out
}

func codeOf(err error) int { return int(errx.From(err).Code) }

// ── 信封管道 ──

// 两个已绑定收件人 → 各落一张卡；操作者不在 actors 里（红线 1 由连接器保证）
func TestIngestEnvelopeDeliversToBoundActors(t *testing.T) {
	h := newHarness(t)
	env := integrationapi.Envelope{
		V: 1, ID: "gitlab:mr:88:42:review", Type: integrationapi.TypeReviewRequested,
		Subject: "请你检视 !42", Summary: "张三 把你加为检视人",
		Actors: []integrationapi.Actor{
			{System: "gitlab", ExternalID: "5678", Role: "reviewer"},
			{System: "gitlab", ExternalID: "2222", Role: "reviewer"},
			{System: "gitlab", ExternalID: "5678", Role: "reviewer"}, // 重复收件人
		},
		Links:      []integrationapi.Link{{Label: "!42", URL: "http://gitlab.corp/mr/42"}},
		DedupGroup: "gitlab:mr:88:42",
	}
	body, _ := json.Marshal(env)
	res, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr())
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 2 || res.DroppedUnbound != 0 {
		t.Fatalf("应投递 2 人: %+v", res)
	}
	got := h.notices()
	if len(got) != 2 {
		t.Fatalf("通知条数应 2: %d", len(got))
	}
	if got[0].UserID != uLisi || got[1].UserID != uWangwu {
		t.Fatalf("收件人/顺序不符: %+v", got)
	}
	if got[0].DedupGroup != "gitlab:mr:88:42" || got[0].Severity != "normal" {
		t.Fatalf("聚合键/严重度不符: %+v", got[0])
	}
}

// 同一事件重推 → 幂等命中不重复投递
func TestIngestIdempotentReplay(t *testing.T) {
	h := newHarness(t)
	body := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "evt-same", Type: integrationapi.TypeAssigned, Subject: "派给你 !42",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
	})
	if _, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr()); err != nil {
		t.Fatalf("首次入站失败: %v", err)
	}
	res, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr())
	if err != nil {
		t.Fatalf("重推失败: %v", err)
	}
	if !res.Duplicate || res.Delivered != 0 {
		t.Fatalf("应幂等命中: %+v", res)
	}
	if n := len(h.notices()); n != 1 {
		t.Fatalf("重推不应再投递，实际 %d 条", n)
	}
}

// 未绑定收件人 → 静默丢弃并计数（宁漏不错）
func TestIngestUnboundActorCounted(t *testing.T) {
	h := newHarness(t)
	body := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "evt-unbound", Type: integrationapi.TypeMention, Subject: "@你",
		Actors: []integrationapi.Actor{
			{System: "gitlab", ExternalID: "5678"},
			{System: "gitlab", ExternalID: "9999"}, // 未绑定
		},
	})
	res, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr())
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 1 || res.DroppedUnbound != 1 {
		t.Fatalf("应 1 投递 1 未绑定: %+v", res)
	}
}

// 信封缺 actors → 9052（没有收件人的事件没有意义）
func TestIngestRejectsEmptyActors(t *testing.T) {
	h := newHarness(t)
	body := mustJSON(t, integrationapi.Envelope{V: 1, ID: "x", Type: integrationapi.TypeMention, Subject: "s"})
	_, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr())
	if codeOf(err) != int(errx.CodeIntegrationEnvelopeInvalid) {
		t.Fatalf("应 9052: %v", err)
	}
	// 外链协议不在白名单
	body = mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "y", Type: integrationapi.TypeMention, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		Links:  []integrationapi.Link{{Label: "x", URL: "file:///etc/passwd"}},
	})
	if _, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr()); codeOf(err) != int(errx.CodeIntegrationEnvelopeInvalid) {
		t.Fatalf("非法外链应 9052: %v", err)
	}
}

// 令牌不匹配 → 9051；源未配置 → 9050
func TestIngestSignatureAndUnknownSource(t *testing.T) {
	h := newHarness(t)
	body := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "z", Type: integrationapi.TypeMention, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
	})
	bad := http.Header{"X-Bbc-Source": []string{"gitlab"}, "X-Bbc-Token": []string{"wrong"}}
	if _, err := h.svc.Ingest(context.Background(), tenant, body, bad); codeOf(err) != int(errx.CodeIntegrationSignatureInvalid) {
		t.Fatalf("应 9051: %v", err)
	}
	unknown := http.Header{"X-Bbc-Source": []string{"jenkins"}, "X-Bbc-Token": []string{h.secret}}
	if _, err := h.svc.Ingest(context.Background(), tenant, body, unknown); codeOf(err) != int(errx.CodeIntegrationSourceUnknown) {
		t.Fatalf("应 9050: %v", err)
	}
}

// 目录外类型 / 默认不推类型 → 不投递（落幂等行）
func TestIngestTypeGates(t *testing.T) {
	h := newHarness(t)
	unknown := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "t1", Type: "whatever.happened", Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
	})
	res, err := h.svc.Ingest(context.Background(), tenant, unknown, h.hdr())
	if err != nil || !res.TypeUnknown || res.Delivered != 0 {
		t.Fatalf("目录外类型应不投递: %+v %v", res, err)
	}
	merged := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "t2", Type: integrationapi.TypeMerged, Subject: "已合入",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
	})
	res, err = h.svc.Ingest(context.Background(), tenant, merged, h.hdr())
	if err != nil || res.Delivered != 0 {
		t.Fatalf("merged 默认不推: %+v %v", res, err)
	}
	if n := len(h.notices()); n != 0 {
		t.Fatalf("不应有通知: %d", n)
	}
}

// 绑定冲突 → 9057（同一外部账号不能绑两人）
func TestBindIdentityConflict(t *testing.T) {
	h := newHarness(t)
	if _, err := h.svc.BindIdentity(context.Background(), tenant, uZhaoliu, integrationapi.BindReq{
		System: "gitlab", ExternalID: "5678",
	}); codeOf(err) != int(errx.CodeIntegrationIdentityConflict) {
		t.Fatalf("应 9057: %v", err)
	}
	// 改名重绑自己不冲突
	if _, err := h.svc.BindIdentity(context.Background(), tenant, uLisi, integrationapi.BindReq{
		System: "gitlab", ExternalID: "5678", ExternalName: "lisi",
	}); err != nil {
		t.Fatalf("自身重绑应成功: %v", err)
	}
}

// ── GitLab 连接器 ──

const mrReviewerPayload = `{
  "object_kind": "merge_request",
  "user": {"id": 1234, "username": "zhangsan", "name": "张三"},
  "project": {"id": 88, "path_with_namespace": "team-a/backend", "web_url": "http://gitlab.corp/team-a/backend"},
  "object_attributes": {"id": 9001, "iid": 42, "title": "修复登录超时", "action": "update",
    "url": "http://gitlab.corp/team-a/backend/-/merge_requests/42",
    "source_branch": "feature/login", "target_branch": "main",
    "author_id": 1234, "assignee_ids": [1234], "reviewer_ids": [5678, 2222]},
  "changes": {"reviewers": {"previous": [], "current": [{"id": 5678}, {"id": 2222}]}}
}`

// 新增检视人 → review_requested；操作者 1234 不在 actors；只投已绑定的两人
func TestGitlabReviewRequested(t *testing.T) {
	h := newHarness(t)
	res, err := h.svc.IngestGitlab(context.Background(), tenant, []byte(mrReviewerPayload),
		http.Header{"X-Gitlab-Token": []string{h.secret}})
	if err != nil {
		t.Fatalf("GitLab 入站失败: %v", err)
	}
	if res.Delivered != 2 {
		t.Fatalf("应投递 2 人: %+v", res)
	}
	envs, err := NormalizeGitlab([]byte(mrReviewerPayload), "http://gitlab.corp", h.clock.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	e := envs[0]
	if e.Type != integrationapi.TypeReviewRequested {
		t.Fatalf("类型不符: %s", e.Type)
	}
	if e.DedupGroup != "gitlab:merge_request:88:42" {
		t.Fatalf("聚合键不符: %s", e.DedupGroup)
	}
	if !strings.Contains(e.Subject, "!42") || !strings.Contains(e.Summary, "张三") {
		t.Fatalf("标题应含 MR、摘要应含操作者: %q / %q", e.Subject, e.Summary)
	}
	for _, a := range e.Actors {
		if a.ExternalID == "1234" {
			t.Fatalf("操作者不应成为收件人: %+v", e.Actors)
		}
	}
	if e.Scope["project"] != "team-a/backend" || e.Scope["object"] != "merge_request" {
		t.Fatalf("scope 不符: %+v", e.Scope)
	}
}

// MR 冲突 → conflicted：has_conflicts 与 detailed_merge_status / 旧字段 merge_status 两种形态
// 都认；severity high；收件人=作者 ∪ 受派人 − 操作者；scope 带分支；幂等键固定；非冲突不产出
func TestGitlabMergeRequestConflicted(t *testing.T) {
	h := newHarness(t)
	now := h.clock.Now
	mkPayload := func(attrs string, user, assignee int64) []byte {
		asn := strconv.FormatInt(assignee, 10)
		return []byte(`{"object_kind":"merge_request","user":{"id":` + strconv.FormatInt(user, 10) + `,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
		  "object_attributes":{"id":9001,"iid":42,"title":"修复登录超时","action":"update",
		    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/42","author_id":5678,"assignee_ids":[` + asn + `],
		    "source_branch":"feat/login","target_branch":"main"` + attrs + `},
		  "changes":{"assignees":{"previous":[{"id":` + asn + `}],"current":[{"id":` + asn + `}]}}}`)
	}
	// ① has_conflicts=true
	envs, err := NormalizeGitlab(mkPayload(`,"has_conflicts":true`, 1234, 2222), "http://gitlab.corp", now)
	if err != nil || len(envs) != 2 { // updated（参与人）+ conflicted 并存
		t.Fatalf("应归一化出 updated + conflicted 两条: %d %v", len(envs), err)
	}
	var cf *integrationapi.Envelope
	for i := range envs {
		if envs[i].Type == integrationapi.TypeConflicted {
			cf = &envs[i]
		}
	}
	if cf == nil {
		t.Fatalf("缺 conflicted 信封: %+v", envs)
	}
	if cf.Severity != "high" || cf.DedupKey != "gitlab:mr:88:42:conflict" || cf.DedupGroup != "gitlab:merge_request:88:42" {
		t.Fatalf("严重度/幂等键/聚合键不符: %+v", cf)
	}
	if len(cf.Actors) != 2 || cf.Actors[0].ExternalID != "5678" || cf.Actors[1].ExternalID != "2222" {
		t.Fatalf("收件人应为作者 ∪ 受派人: %+v", cf.Actors)
	}
	for _, a := range cf.Actors {
		if a.ExternalID == "1234" {
			t.Fatalf("操作者不应成为收件人: %+v", cf.Actors)
		}
	}
	if cf.Scope["source_branch"] != "feat/login" || cf.Scope["target_branch"] != "main" || cf.Scope["iid"] != "42" || cf.Scope["project"] != "team-a/backend" {
		t.Fatalf("scope 不符: %+v", cf.Scope)
	}
	if len(cf.Links) != 1 || !strings.Contains(cf.Links[0].URL, "/-/merge_requests/42") {
		t.Fatalf("链接应指向 MR: %+v", cf.Links)
	}
	// ② detailed_merge_status（新字段）
	for _, attrs := range []string{`,"detailed_merge_status":"conflict"`, `,"merge_status":"cannot_be_merged"`} {
		envs, err = NormalizeGitlab(mkPayload(attrs, 1234, 2222), "http://gitlab.corp", now)
		if err != nil {
			t.Fatal(err)
		}
		has := false
		for _, e := range envs {
			if e.Type == integrationapi.TypeConflicted {
				has = true
			}
		}
		if !has {
			t.Fatalf("%s 应产出 conflicted: %+v", attrs, envs)
		}
	}
	// ③ 非冲突 / merge 动作 / 候选人全是操作者 → 不产出
	for name, body := range map[string][]byte{
		"非冲突": mkPayload(`,"detailed_merge_status":"mergeable"`, 1234, 2222),
		"has_conflicts 但 merge 动作": []byte(`{"object_kind":"merge_request","user":{"id":1234},"project":{"id":88},
		  "object_attributes":{"id":9002,"iid":43,"action":"merge","author_id":5678,"has_conflicts":true}}`),
		"作者即操作者且无受派人": mkPayload(`,"has_conflicts":true`, 5678, 0),
	} {
		envs, err = NormalizeGitlab(body, "http://gitlab.corp", now)
		if err != nil {
			t.Fatal(err)
		}
		for _, e := range envs {
			if e.Type == integrationapi.TypeConflicted {
				t.Fatalf("%s 不应产出 conflicted: %+v", name, e)
			}
		}
	}
	// ④ 投递：默认不推（default_push=false），用户打开后收得到
	if _, err := h.svc.IngestGitlab(context.Background(), tenant, mkPayload(`,"has_conflicts":true`, 1234, 2222),
		http.Header{"X-Gitlab-Token": []string{h.secret}}); err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	for _, n := range h.notices() {
		if n.EventType == integrationapi.TypeConflicted {
			t.Fatalf("默认不该推 conflicted: %+v", n)
		}
	}
	// 打开后（另一个 iid：conflicted 的幂等键按 MR 固定，同 iid 重推是幂等命中）→ 作者收到
	if _, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, TypeStates: map[string]string{integrationapi.TypeConflicted: integrationapi.ActionNotify},
	}); err != nil {
		t.Fatal(err)
	}
	h.got = nil
	if _, err := h.svc.IngestGitlab(context.Background(), tenant, []byte(`{"object_kind":"merge_request","user":{"id":1234},
	  "project":{"id":88,"path_with_namespace":"team-a/backend"},
	  "object_attributes":{"id":9003,"iid":44,"title":"t","action":"open","url":"http://gitlab.corp/-/merge_requests/44",
	    "author_id":5678,"has_conflicts":true}}`), http.Header{"X-Gitlab-Token": []string{h.secret}}); err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	found := false
	for _, n := range h.notices() {
		if n.EventType == integrationapi.TypeConflicted && n.UserID == uLisi && n.Severity == "high" && n.SourceID == h.sourceID {
			found = true
		}
	}
	if !found {
		t.Fatalf("打开后应收到 conflicted: %+v", h.notices())
	}
}

// 同一 payload 重推 → 幂等（GitLab 会重投）
func TestGitlabReplayIdempotent(t *testing.T) {
	h := newHarness(t)
	hdr := http.Header{"X-Gitlab-Token": []string{h.secret}}
	if _, err := h.svc.IngestGitlab(context.Background(), tenant, []byte(mrReviewerPayload), hdr); err != nil {
		t.Fatalf("首推失败: %v", err)
	}
	res, err := h.svc.IngestGitlab(context.Background(), tenant, []byte(mrReviewerPayload), hdr)
	if err != nil {
		t.Fatalf("重推失败: %v", err)
	}
	if !res.Duplicate || res.Delivered != 0 {
		t.Fatalf("应幂等: %+v", res)
	}
	if n := len(h.notices()); n != 2 { // 首推两次投递
		t.Fatalf("通知应仍为 2 条: %d", n)
	}
}

// 评论 @ 提及：只给 username，按 external_name 解析；@ 自己不算
func TestGitlabMentionResolvedByName(t *testing.T) {
	h := newHarness(t)
	// lisi 绑定时带了 username（外部名）
	if _, err := h.svc.BindIdentity(context.Background(), tenant, uLisi, integrationapi.BindReq{
		System: "gitlab", ExternalID: "5678", ExternalName: "lisi",
	}); err != nil {
		t.Fatalf("重绑失败: %v", err)
	}
	payload := `{"object_kind":"note",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":7001,"note":"@lisi 帮忙看下 @zhangsan","noteable_type":"MergeRequest",
	    "noteable_iid":42,"url":"http://gitlab.corp/team-a/backend/-/merge_requests/42#note_7001"}}`
	envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", h.clock.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %v", err)
	}
	if len(envs[0].Actors) != 1 || envs[0].Actors[0].Username != "lisi" {
		t.Fatalf("@自己不该进 actors: %+v", envs[0].Actors)
	}
	res, err := h.svc.IngestGitlab(context.Background(), tenant, []byte(payload),
		http.Header{"X-Gitlab-Token": []string{h.secret}})
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 1 {
		t.Fatalf("应按用户名解析出 1 人: %+v", res)
	}
}

// 流水线失败 → failed + severity=high，投给触发者
func TestGitlabPipelineFailed(t *testing.T) {
	h := newHarness(t)
	payload := `{"object_kind":"pipeline",
	  "user":{"id":5678,"username":"lisi","name":"李四"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":1832,"status":"failed","ref":"main","sha":"abcdef1234567890"}}`
	envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", h.clock.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %v", err)
	}
	if envs[0].Type != integrationapi.TypeFailed || envs[0].Severity != "high" {
		t.Fatalf("类型/严重度不符: %+v", envs[0])
	}
	res, err := h.svc.IngestGitlab(context.Background(), tenant, []byte(payload),
		http.Header{"X-Gitlab-Token": []string{h.secret}})
	if err != nil || res.Delivered != 1 {
		t.Fatalf("应投递给触发者: %+v %v", res, err)
	}
	if got := h.notices()[0]; got.Severity != "high" || got.EventType != integrationapi.TypeFailed {
		t.Fatalf("通知内容不符: %+v", got)
	}
}

// 非 failed 流水线 / 无关事件 → 不产事件
func TestGitlabIgnoresIrrelevantEvents(t *testing.T) {
	envs, err := NormalizeGitlab([]byte(`{"object_kind":"push"}`), "", time.Now)
	if err != nil || len(envs) != 0 {
		t.Fatalf("push 应忽略: %d %v", len(envs), err)
	}
	// 成功流水线只在有触发者时才产事件（这条没有 user → 算不出收件人）
	envs, err = NormalizeGitlab([]byte(`{"object_kind":"pipeline","object_attributes":{"id":1,"status":"success"}}`), "", time.Now)
	if err != nil || len(envs) != 0 {
		t.Fatalf("无触发者的成功流水线应忽略: %d %v", len(envs), err)
	}
	// 非 failed/success 的状态（running/canceled）一律不产事件
	envs, err = NormalizeGitlab([]byte(`{"object_kind":"pipeline","user":{"id":5678,"username":"lisi"},
	  "object_attributes":{"id":2,"status":"running"}}`), "", time.Now)
	if err != nil || len(envs) != 0 {
		t.Fatalf("running 流水线应忽略: %d %v", len(envs), err)
	}
}

// 分支字段缺失时摘要不得出现空括号（真 payload 见过「把你加为检视人（）」）
func TestGitlabDigestNoEmptyParens(t *testing.T) {
	payload := `{"object_kind":"merge_request","user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":9001,"iid":42,"title":"修复登录超时","action":"update",
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/42","reviewer_ids":[5678]},
	  "changes":{"reviewers":{"previous":[],"current":[{"id":5678}]}}}`
	envs, err := NormalizeGitlab([]byte(payload), "", time.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	if strings.Contains(envs[0].Summary, "（）") || strings.Contains(envs[0].Subject, "（）") {
		t.Fatalf("摘要出现空括号: %q / %q", envs[0].Subject, envs[0].Summary)
	}
}

// 试推要投给操作者在该系统的绑定（否则永远 0 投递，管理员看不出管子通没通）；
// 同时幂等键必须有值（试推不走入口归一，曾出现 event_id 空串 + 二次试推被误判重复）
func TestTestEventDeliversToOperatorIdentity(t *testing.T) {
	h := newHarness(t)
	res, err := h.svc.TestEvent(context.Background(), tenant, uLisi, h.sourceID)
	if err != nil {
		t.Fatalf("试推失败: %v", err)
	}
	if !res.Accepted || res.Delivered != 1 || res.DroppedUnbound != 0 {
		t.Fatalf("应投给操作者绑定: %+v", res)
	}
	stats, err := h.svc.SourceStats(context.Background(), tenant, "admin", h.sourceID)
	if err != nil {
		t.Fatalf("统计失败: %v", err)
	}
	if len(stats.Recent) != 1 || stats.Recent[0].EventID == "" {
		t.Fatalf("事件幂等键不应为空: %+v", stats.Recent)
	}
	// 二次试推是新事件（ID 含纳秒），不该被判重复
	res2, err := h.svc.TestEvent(context.Background(), tenant, uLisi, h.sourceID)
	if err != nil || res2.Duplicate {
		t.Fatalf("两次试推应是两条独立事件: %+v %v", res2, err)
	}
}

// 入站回执与前端（admin 试推 / 通用入口）共用 snake 键
func TestIngestResultJSONKeys(t *testing.T) {
	b, err := json.Marshal(integrationapi.IngestResult{Accepted: true, DroppedUnbound: 2, TypeUnknown: true})
	if err != nil {
		t.Fatalf("序列化失败: %v", err)
	}
	for _, k := range []string{`"accepted"`, `"dropped_unbound"`, `"type_unknown"`, `"delivered"`} {
		if !strings.Contains(string(b), k) {
			t.Fatalf("回执缺键 %s: %s", k, string(b))
		}
	}
}

// ── 订阅偏好与未绑定明细（D54 §6.3 / §7.3）──

// 系统整关 → 不投递但计入 dropped_muted（事件仍落幂等行）
func TestPrefSystemDisabledMutes(t *testing.T) {
	h := newHarness(t)
	if _, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{Enabled: false}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	body := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "m1", Type: integrationapi.TypeReviewRequested, Subject: "请你检视 !42",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
	})
	res, err := h.svc.Ingest(context.Background(), tenant, body, h.hdr())
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 0 || res.DroppedMuted != 1 {
		t.Fatalf("应静音 1 人: %+v", res)
	}
}

// 类型静音与 scope 静音（项目前缀匹配）
func TestPrefTypeAndScopeMute(t *testing.T) {
	h := newHarness(t)
	if _, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, MutedTypes: []string{"merged"}, MutedScopes: []string{"team-a/"},
	}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	// ① scope 命中：team-a/backend 在 team-a 前缀内 → 静音
	inScope := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "m2", Type: integrationapi.TypeReviewRequested, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		Scope:  map[string]string{"project": "team-a/backend"},
	})
	if res, _ := h.svc.Ingest(context.Background(), tenant, inScope, h.hdr()); res.Delivered != 0 || res.DroppedMuted != 1 {
		t.Fatalf("scope 静音应生效: %+v", res)
	}
	// ② 别的项目 → 照常投递
	outScope := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "m3", Type: integrationapi.TypeReviewRequested, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		Scope:  map[string]string{"project": "team-b/api"},
	})
	if res, _ := h.svc.Ingest(context.Background(), tenant, outScope, h.hdr()); res.Delivered != 1 {
		t.Fatalf("别的项目应照常投递: %+v", res)
	}
	// ③ 类型静音：merged 本来默认不推，用默认推的类型对调——直接断言 muted 列表生效于 catalog 内类型
	if _, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, MutedTypes: []string{integrationapi.TypeMention},
	}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	mention := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "m4", Type: integrationapi.TypeMention, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		Scope:  map[string]string{"project": "team-b/api"},
	})
	if res, _ := h.svc.Ingest(context.Background(), tenant, mention, h.hdr()); res.Delivered != 0 || res.DroppedMuted != 1 {
		t.Fatalf("类型静音应生效: %+v", res)
	}
	// ④ 偏好是本人维度：王五不受影响
	if res, _ := h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "m5", Type: integrationapi.TypeMention, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "2222"}},
	}), h.hdr()); res.Delivered != 1 {
		t.Fatalf("他人偏好不应影响王五: %+v", res)
	}
}

// 未绑定账号要登记（管理端能说清少的是谁），绑定后自动摘除
func TestUnboundRegisterAndClearOnBind(t *testing.T) {
	h := newHarness(t)
	body := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "u1", Type: integrationapi.TypeReviewRequested, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "9999", Username: "wangwu"}},
	})
	if res, _ := h.svc.Ingest(context.Background(), tenant, body, h.hdr()); res.DroppedUnbound != 1 {
		t.Fatalf("应记 1 个未绑定: %+v", res)
	}
	rows, err := h.svc.ListUnbound(context.Background(), tenant, "admin", h.sourceID, 10)
	if err != nil || len(rows) != 1 || rows[0].ExternalID != "9999" || rows[0].Username != "wangwu" {
		t.Fatalf("未绑定明细不符: %+v %v", rows, err)
	}
	// 重投同一事件（幂等）不重复登记；另一事件同一个人 → hits 累加
	body2 := mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "u2", Type: integrationapi.TypeAssigned, Subject: "s",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "9999"}},
	})
	_, _ = h.svc.Ingest(context.Background(), tenant, body2, h.hdr())
	rows, _ = h.svc.ListUnbound(context.Background(), tenant, "admin", h.sourceID, 10)
	if len(rows) != 1 || rows[0].Hits != 2 {
		t.Fatalf("同一外部账号应累加 hits: %+v", rows)
	}
	// 绑上之后自动从清单消失
	if _, err := h.svc.BindIdentity(context.Background(), tenant, uZhaoliu, integrationapi.BindReq{
		System: "gitlab", ExternalID: "9999",
	}); err != nil {
		t.Fatalf("绑定失败: %v", err)
	}
	if rows, _ = h.svc.ListUnbound(context.Background(), tenant, "admin", h.sourceID, 10); len(rows) != 0 {
		t.Fatalf("绑定后应清空登记: %+v", rows)
	}
}

// 偏好读写：整串逗号输入归一 + 本人维度隔离
func TestPrefRoundTrip(t *testing.T) {
	h := newHarness(t)
	out, err := h.svc.SetPref(context.Background(), tenant, uLisi, "GitLab", integrationapi.SetPrefReq{
		Enabled: true, MutedTypes: []string{"merged, closed", "merged"}, MutedScopes: []string{" team-a , team-b "},
		TypeStates: map[string]string{integrationapi.TypeMerged: integrationapi.ActionNotify, integrationapi.TypeClosed: integrationapi.ActionIgnore},
	})
	if err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	if out.System != "gitlab" || len(out.MutedTypes) != 2 || len(out.MutedScopes) != 2 || out.MutedScopes[1] != "team-b" {
		t.Fatalf("归一化不符: %+v", out)
	}
	if out.TypeStates[integrationapi.TypeMerged] != integrationapi.ActionNotify || out.TypeStates[integrationapi.TypeClosed] != integrationapi.ActionIgnore {
		t.Fatalf("类型动作未回读: %+v", out.TypeStates)
	}
	mine, err := h.svc.ListPrefs(context.Background(), tenant, uLisi)
	if err != nil || len(mine) != 1 {
		t.Fatalf("列本人偏好失败: %+v %v", mine, err)
	}
	if mine[0].TypeStates[integrationapi.TypeMerged] != integrationapi.ActionNotify {
		t.Fatalf("列偏好应带 type_states: %+v", mine[0])
	}
	if other, _ := h.svc.ListPrefs(context.Background(), tenant, uWangwu); len(other) != 0 {
		t.Fatalf("他人不应看到我的偏好: %+v", other)
	}
}

// 偏好出参空列表必须是 [] 而不是 null（前端 .join/.map 会炸）——内存仓 clone 曾把空切片退成 nil
func TestPrefEmptyListsAreArrays(t *testing.T) {
	h := newHarness(t)
	out, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{Enabled: true})
	if err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	b, _ := json.Marshal(out)
	if strings.Contains(string(b), `"muted_types":null`) || strings.Contains(string(b), `"muted_scopes":null`) {
		t.Fatalf("空列表不能是 null: %s", string(b))
	}
	list, _ := h.svc.ListPrefs(context.Background(), tenant, uLisi)
	b2, _ := json.Marshal(list)
	if strings.Contains(string(b2), "null") {
		t.Fatalf("列表出参不能含 null: %s", string(b2))
	}
}

// 建源不填限流时落 600（不是 0——0 会让卡片显示「默认」而实现按 0 处理）
func TestCreateSourceDefaultRateLimit(t *testing.T) {
	h := newHarness(t)
	resp, err := h.svc.CreateSource(context.Background(), tenant, "admin", integrationapi.CreateSourceReq{
		System: "jenkins", Verify: integrationrepo.VerifyToken,
	})
	if err != nil {
		t.Fatalf("建源失败: %v", err)
	}
	if resp.Source.RateLimit != 600 {
		t.Fatalf("限流应默认 600: %+v", resp.Source)
	}
}

// 轮换 Secret 后：新 secret 立即可用，旧 secret 在 24h 双窗口内仍放行（避免换凭据期间断流）。
// 现场报修「轮换后用的还是旧 secret」先按此用例判定是设计语义还是真 bug。
func TestRotateSecretNewWorksAndOldStillWithinWindow(t *testing.T) {
	h := newHarness(t)
	body := func(id string) []byte {
		return mustJSON(t, integrationapi.Envelope{
			V: 1, ID: id, Type: integrationapi.TypeReviewRequested, Subject: "s",
			Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		})
	}
	oldSecret := h.secret
	if _, err := h.svc.Ingest(context.Background(), tenant, body("r1"), h.hdr()); err != nil {
		t.Fatalf("旧 secret 首推失败: %v", err)
	}

	rotated, err := h.svc.RotateSecret(context.Background(), tenant, "admin", h.sourceID)
	if err != nil {
		t.Fatalf("轮换失败: %v", err)
	}
	if rotated.Secret == "" || rotated.Secret == oldSecret {
		t.Fatalf("轮换应给出不同的新 secret")
	}

	withToken := func(tok string) http.Header {
		return http.Header{"X-Bbc-Source": []string{"gitlab"}, "X-Bbc-Token": []string{tok}}
	}
	// ① 新 secret 立即可用
	if _, err := h.svc.Ingest(context.Background(), tenant, body("r2"), withToken(rotated.Secret)); err != nil {
		t.Fatalf("新 secret 应立即可用: %v", err)
	}
	// ② 旧 secret 在窗口内仍放行（双窗口语义）
	if _, err := h.svc.Ingest(context.Background(), tenant, body("r3"), withToken(oldSecret)); err != nil {
		t.Fatalf("旧 secret 双窗口内应放行: %v", err)
	}
	// ③ 窗口过期后旧 secret 失效
	h.clock.advance(25 * time.Hour)
	if _, err := h.svc.Ingest(context.Background(), tenant, body("r4"), withToken(oldSecret)); codeOf(err) != int(errx.CodeIntegrationSignatureInvalid) {
		t.Fatalf("24h 后旧 secret 应失效: %v", err)
	}
}

// 卡片掩码必须与弹层给出的明文一致（此前错取了 sha256 前 4 位，现场报修「前缀对不上」）
func TestSecretMaskMatchesPlaintextPrefix(t *testing.T) {
	h := newHarness(t)
	if len(h.secret) < 4 {
		t.Fatalf("secret 太短")
	}
	before, err := h.svc.ListSources(context.Background(), tenant, "admin")
	if err != nil || len(before) != 1 {
		t.Fatalf("列源失败: %+v %v", before, err)
	}
	if before[0].SecretMask != h.secret[:4]+"****" {
		t.Fatalf("建源后掩码应与明文前缀一致: mask=%q prefix=%q", before[0].SecretMask, h.secret[:4])
	}
	rotated, err := h.svc.RotateSecret(context.Background(), tenant, "admin", h.sourceID)
	if err != nil {
		t.Fatalf("轮换失败: %v", err)
	}
	if rotated.Source.SecretMask != rotated.Secret[:4]+"****" {
		t.Fatalf("轮换响应掩码应与新明文一致: mask=%q", rotated.Source.SecretMask)
	}
	after, _ := h.svc.ListSources(context.Background(), tenant, "admin")
	if after[0].SecretMask != rotated.Secret[:4]+"****" {
		t.Fatalf("轮换后列表掩码应与新明文一致: mask=%q new=%q", after[0].SecretMask, rotated.Secret[:4])
	}
}

// ── 系统能力描述（加系统不发版的依据）──

// 内置连接器必须给出完整能力；通用源兜底也存在（任何人都能按信封推）
func TestSystemCapsCoverBuiltinAndGeneric(t *testing.T) {
	h := newHarness(t)
	caps, err := h.svc.SystemCaps(context.Background(), tenant)
	if err != nil {
		t.Fatalf("取能力失败: %v", err)
	}
	bySystem := map[string]integrationapi.SystemCaps{}
	for _, c := range caps {
		bySystem[c.System] = c
	}
	gl, ok := bySystem["gitlab"]
	if !ok {
		t.Fatalf("缺 gitlab 能力: %+v", caps)
	}
	if gl.Kind != "builtin" || len(gl.Types) == 0 || len(gl.ScopeKinds) == 0 || !gl.NeedsInstance {
		t.Fatalf("gitlab 能力不完整: %+v", gl)
	}
	if gl.ScopeKinds[0].Key != "project" || gl.ScopeKinds[0].Label != "项目" {
		t.Fatalf("scope 维度文案应由能力声明: %+v", gl.ScopeKinds)
	}
	if _, ok := bySystem[""]; !ok {
		t.Fatalf("应提供通用信封兜底能力（system 为空）: %+v", caps)
	}
	// 能力里出现的类型必须在目录内（否则前端选了也投不出去）
	for _, c := range caps {
		for _, tc := range c.Types {
			if !integrationapi.KnownTypes[tc.Type] {
				t.Fatalf("能力声明了目录外类型 %s/%s", c.System, tc.Type)
			}
		}
	}
	// D55：stale_secs 随目录透出（gitlab 与通用系统同一份值）；conflicted 在 gitlab 能力里
	staleOf := func(caps integrationapi.SystemCaps, typ string) (int64, bool) {
		for _, tc := range caps.Types {
			if tc.Type == typ {
				return tc.StaleSecs, true
			}
		}
		return 0, false
	}
	for _, c := range []integrationapi.SystemCaps{gl, bySystem[""]} {
		if v, ok := staleOf(c, integrationapi.TypeFailed); !ok || v != 1800 {
			t.Fatalf("%s 能力应透出 failed.stale_secs=1800: %d %v", c.System, v, ok)
		}
		if v, ok := staleOf(c, integrationapi.TypeMerged); !ok || v != 0 {
			t.Fatalf("%s 能力 merged.stale_secs 应为 0: %d %v", c.System, v, ok)
		}
	}
	if tc, ok := staleOf(gl, integrationapi.TypeConflicted); !ok {
		_ = tc
		t.Fatal("gitlab 能力应声明 conflicted")
	}
}

// 连接器实际会发的类型，必须都在它的能力声明里——否则用户在偏好页根本静音不了
func TestGitlabCapsCoverEverythingConnectorEmits(t *testing.T) {
	h := newHarness(t)
	caps, _ := h.svc.SystemCaps(context.Background(), tenant)
	declared := map[string]bool{}
	for _, c := range caps {
		if c.System != "gitlab" {
			continue
		}
		for _, tc := range c.Types {
			declared[tc.Type] = true
		}
	}
	// 用真实 payload 走一遍各类事件，收集实际产出的类型
	for _, payload := range []string{
		mrReviewerPayload, // review_requested
		`{"object_kind":"merge_request","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":9002,"iid":43,"title":"t","action":"merge","url":"http://gitlab.corp/p/-/merge_requests/43","author_id":5678}}`, // merged
		`{"object_kind":"pipeline","user":{"id":5678,"username":"lisi","name":"李四"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":1832,"status":"failed","ref":"main","sha":"abcdef1234567890"}}`, // failed
		`{"object_kind":"pipeline","user":{"id":5678,"username":"lisi","name":"李四"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":1833,"status":"success","ref":"main","sha":"abcdef1234567890"}}`, // succeeded
		`{"object_kind":"merge_request","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":9003,"iid":44,"title":"t","action":"approved",
		    "url":"http://gitlab.corp/p/-/merge_requests/44","author_id":2222,"reviewer_ids":[5678]}}`, // approved
		`{"object_kind":"merge_request","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":9004,"iid":45,"title":"t","action":"update",
		    "url":"http://gitlab.corp/p/-/merge_requests/45","author_id":2222,"reviewer_ids":[5678]}}`, // updated
		`{"object_kind":"issue","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":5001,"iid":7,"title":"t","action":"update","url":"http://gitlab.corp/p/-/issues/7",
		    "author_id":2222,"assignee_ids":[5678]},
		  "changes":{"assignees":{"previous":[],"current":[{"id":5678}]}}}`, // assigned
		`{"object_kind":"issue","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":5002,"iid":8,"title":"t","action":"close","url":"http://gitlab.corp/p/-/issues/8",
		    "author_id":2222,"assignee_ids":[5678]}}`, // closed
		`{"object_kind":"note","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/p"},
		  "object_attributes":{"id":7100,"note":"收到，我看下","noteable_type":"MergeRequest","noteable_iid":42,
		    "url":"http://gitlab.corp/p/-/merge_requests/42#note_7100"},
		  "merge_request":{"iid":42,"title":"t","author_id":2222,"reviewer_ids":[5678]}}`, // commented
		`{"object_kind":"group_member","event_name":"user_create","user":{"id":1234,"username":"zhangsan","name":"张三"},
		  "user_id":2222,"user_name":"王五","user_username":"wangwu","group_name":"team-a",
		  "group":{"id":9,"path_with_namespace":"team-a"},"created_at":"2026-12-27 10:00:00 UTC"}`, // member_added
	} {
		envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", h.clock.Now)
		if err != nil {
			t.Fatalf("归一化失败: %v", err)
		}
		for _, e := range envs {
			if !declared[e.Type] {
				t.Fatalf("连接器会发 %s，但能力声明里没有（偏好页静音不了）", e.Type)
			}
		}
	}
}

func mustJSON(t *testing.T, v any) []byte {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("序列化失败: %v", err)
	}
	return b
}

// ── 类型三态动作（type_states 优先，缺键回落目录 default_push：notify / ignore） ──

func TestPrefTypeStatesOverrideDefault(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	review := func(id string) []byte {
		return mustJSON(t, integrationapi.Envelope{
			V: 1, ID: id, Type: integrationapi.TypeReviewRequested, Subject: "请你检视",
			Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
			Scope:  map[string]string{"project": "team-a/backend"},
		})
	}
	merged := func(id string) []byte {
		return mustJSON(t, integrationapi.Envelope{
			V: 1, ID: id, Type: integrationapi.TypeMerged, Subject: "已合入",
			Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		})
	}

	// ① 显式关掉默认开的类型 → 不投
	if _, err := h.svc.SetPref(ctx, tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, TypeStates: map[string]string{integrationapi.TypeReviewRequested: integrationapi.ActionIgnore},
	}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	if res, _ := h.svc.Ingest(ctx, tenant, review("s1"), h.hdr()); res.Delivered != 0 || res.DroppedMuted != 1 {
		t.Fatalf("显式屏蔽应不投: %+v", res)
	}

	// ② 显式打开默认关的类型 → 投（notify：落卡无 action）
	if _, err := h.svc.SetPref(ctx, tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, TypeStates: map[string]string{integrationapi.TypeMerged: integrationapi.ActionNotify},
	}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	if res, _ := h.svc.Ingest(ctx, tenant, merged("s2"), h.hdr()); res.Delivered != 1 {
		t.Fatalf("显式打开应投递: %+v", res)
	}
	if got := h.notices(); len(got) != 1 || got[0].Action != "" {
		t.Fatalf("notify 动作不应带 action: %+v", got)
	}
	h.got = nil

	// ③ 清空（恢复默认）→ merged 回默认不推、review 回默认推
	if _, err := h.svc.SetPref(ctx, tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, TypeStates: map[string]string{},
	}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	if res, _ := h.svc.Ingest(ctx, tenant, merged("s3"), h.hdr()); res.Delivered != 0 {
		t.Fatalf("恢复默认后 merged 仍不该推: %+v", res)
	}
	if res, _ := h.svc.Ingest(ctx, tenant, review("s4"), h.hdr()); res.Delivered != 1 {
		t.Fatalf("恢复默认后 review 应推: %+v", res)
	}
}

// 目录外类型不许写进 type_states（脏键会永驻）；动作值必须在 ignore|notify|analyze 内
func TestSetPrefRejectsUnknownTypeState(t *testing.T) {
	h := newHarness(t)
	_, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, TypeStates: map[string]string{"gitlab.nonsense": integrationapi.ActionNotify},
	})
	if err == nil || errx.From(err).Code != errx.CodeBadRequest || !strings.Contains(err.Error(), "未知事件类型") {
		t.Fatalf("应拒绝未知类型: %v", err)
	}
	// 旧布尔值序列化不成字符串，但客户端若传 "true"/"agent" 这类值一律 400 并点明动作
	for _, bad := range []string{"true", "agent", "", "NOTIFY"} {
		_, err := h.svc.SetPref(context.Background(), tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
			Enabled: true, TypeStates: map[string]string{integrationapi.TypeFailed: bad},
		})
		if err == nil || errx.From(err).Code != errx.CodeBadRequest || !strings.Contains(err.Error(), "事件动作非法："+bad) {
			t.Fatalf("动作 %q 应 400「事件动作非法」: %v", bad, err)
		}
	}
}

// D55 三态投递：analyze 照常落卡且 Notice 带 action=analyze；meta 通用键 source_id / stale_secs
// 透传（failed 目录值 1800、其余 0）；缺键按目录默认；连接级偏好同样生效
func TestPrefAnalyzeDeliversWithActionAndMeta(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	failed := func(id string) []byte {
		return mustJSON(t, integrationapi.Envelope{
			V: 1, ID: id, Type: integrationapi.TypeFailed, Subject: "流水线失败",
			Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}, {System: "gitlab", ExternalID: "2222"}},
		})
	}
	// lisi 显式 analyze；王五缺行按目录默认（failed 默认开 → notify）
	if _, err := h.svc.SetPref(ctx, tenant, uLisi, "gitlab", integrationapi.SetPrefReq{
		Enabled: true, TypeStates: map[string]string{integrationapi.TypeFailed: integrationapi.ActionAnalyze},
	}); err != nil {
		t.Fatalf("写偏好失败: %v", err)
	}
	if res, _ := h.svc.Ingest(ctx, tenant, failed("a1"), h.hdr()); res.Delivered != 2 {
		t.Fatalf("两人都应收到: %+v", res)
	}
	got := h.notices()
	if len(got) != 2 {
		t.Fatalf("应落两张卡: %+v", got)
	}
	byUser := map[string]Notice{}
	for _, n := range got {
		byUser[n.UserID] = n
	}
	if n := byUser[uLisi]; n.Action != integrationapi.ActionAnalyze || n.SourceID != h.sourceID || n.StaleSecs != 1800 || n.EventType != integrationapi.TypeFailed {
		t.Fatalf("analyze 投递应带 action/source_id/stale_secs: %+v", n)
	}
	if n := byUser[uWangwu]; n.Action != "" || n.SourceID != h.sourceID || n.StaleSecs != 1800 {
		t.Fatalf("缺键按默认 notify：落卡但不带 action: %+v", n)
	}
	// 目录外补扫窗口为 0 的类型（review_requested）：stale_secs 透传 0
	h.got = nil
	if res, _ := h.svc.Ingest(ctx, tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "a2", Type: integrationapi.TypeReviewRequested, Subject: "请你检视",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
	}), h.hdr()); res.Delivered != 1 {
		t.Fatalf("应投给 lisi: %+v", res)
	}
	if n := h.notices()[0]; n.StaleSecs != 0 || n.Action != "" {
		t.Fatalf("非 failed 类型 stale_secs 应为 0: %+v", n)
	}
	// 连接级偏好：王五在这条连接上把 failed 屏蔽 → 不投，lisi 的系统级 analyze 不受影响
	h.got = nil
	srcID := h.sourceID
	if _, err := h.svc.SetPref(ctx, tenant, uWangwu, "gitlab", integrationapi.SetPrefReq{
		SourceID: &srcID, Enabled: true, TypeStates: map[string]string{integrationapi.TypeFailed: integrationapi.ActionIgnore},
	}); err != nil {
		t.Fatalf("写连接偏好失败: %v", err)
	}
	h.got = nil
	if res, _ := h.svc.Ingest(ctx, tenant, failed("a4"), h.hdr()); res.Delivered != 1 || res.DroppedMuted != 1 {
		t.Fatalf("连接级 ignore 应只投 lisi: %+v", res)
	}
	if got := h.notices(); len(got) != 1 || got[0].UserID != uLisi {
		t.Fatalf("收件人应只剩 lisi: %+v", got)
	}
}

// 订阅类事件（0017）：收件人=订阅者，与 actors 无关；没人订阅就不投
func TestSubscriptionTypeDeliversToSubscribers(t *testing.T) {
	h := newHarness(t)
	// 王五是唯一订阅者，payload 里只有操作人（张三，未绑定）→ 仍然投给王五
	res, err := h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "sub1", Type: integrationapi.TypePushed, Subject: "有新提交",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "9999", Username: "zhangsan"}},
	}), h.hdr())
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 1 || res.DroppedUnbound != 0 {
		t.Fatalf("应只投给订阅者（不按 actors 算未绑定）: %+v", res)
	}
	got := h.notices()
	if len(got) != 1 || got[0].UserID != uWangwu {
		t.Fatalf("收件人应是订阅者王五: %+v", got)
	}

	// 退订后无人订阅 → 不投，回执说明原因
	if err := h.svc.Unsubscribe(context.Background(), tenant, uWangwu, h.sourceID); err != nil {
		t.Fatalf("退订: %v", err)
	}
	res, err = h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "sub2", Type: integrationapi.TypeTagged, Subject: "有新标签",
	}), h.hdr())
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 0 || !strings.Contains(res.Note, "订阅") {
		t.Fatalf("无订阅者时不该投递: %+v", res)
	}
	if n := len(h.notices()); n != 1 {
		t.Fatalf("退订后不应再增通知: %d", n)
	}
}

// ── P1：GitLab 事件全声明（新增 object_kind） ──

// issue 受派 / 关闭：#7 派给 5678 → assigned；#8 关闭 → closed（参与人−操作者）
func TestGitlabIssueAssignedAndClosed(t *testing.T) {
	h := newHarness(t)
	assigned := `{"object_kind":"issue",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":5001,"iid":7,"title":"登录页报错","action":"update",
	    "url":"http://gitlab.corp/team-a/backend/-/issues/7","author_id":2222,"assignee_ids":[5678]},
	  "changes":{"assignees":{"previous":[],"current":[{"id":5678}]}}}`
	envs, err := NormalizeGitlab([]byte(assigned), "http://gitlab.corp", h.clock.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	if envs[0].Type != integrationapi.TypeAssigned || envs[0].Actors[0].ExternalID != "5678" {
		t.Fatalf("应产出 assigned 给 5678: %+v", envs[0])
	}
	if envs[0].Scope["object"] != "issue" || envs[0].Scope["iid"] != "7" {
		t.Fatalf("scope 不符: %+v", envs[0].Scope)
	}

	closed := `{"object_kind":"issue",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":5002,"iid":8,"title":"登录页报错","action":"close",
	    "url":"http://gitlab.corp/team-a/backend/-/issues/8","author_id":2222,"assignee_ids":[5678]}}`
	envs, err = NormalizeGitlab([]byte(closed), "http://gitlab.corp", h.clock.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	got := map[string]bool{}
	for _, a := range envs[0].Actors {
		got[a.ExternalID] = true
	}
	if envs[0].Type != integrationapi.TypeClosed || !got["2222"] || !got["5678"] || got["1234"] {
		t.Fatalf("closed 应给作者+受派人、不给操作者: %+v", envs[0].Actors)
	}
}

// 无 @ 的评论 → commented，收件人取被评论对象的参与人（作者/受派/检视人）− 操作者
func TestGitlabNoteWithoutMentionGoesToParticipants(t *testing.T) {
	payload := `{"object_kind":"note",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":7100,"note":"收到，我看下","noteable_type":"MergeRequest","noteable_iid":42,
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/42#note_7100"},
	  "merge_request":{"iid":42,"title":"修复登录超时","author_id":2222,"assignee_ids":[1234],"reviewer_ids":[5678]}}`
	envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", time.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	e := envs[0]
	if e.Type != integrationapi.TypeCommented {
		t.Fatalf("类型不符: %s", e.Type)
	}
	got := map[string]bool{}
	for _, a := range e.Actors {
		got[a.ExternalID] = true
	}
	if !got["2222"] || !got["5678"] || got["1234"] || len(e.Actors) != 2 {
		t.Fatalf("收件人应为作者+检视人（操作者 1234 既是评论人也是受派人，须排除）: %+v", e.Actors)
	}
	if !strings.Contains(e.Subject, "!42") {
		t.Fatalf("标题应含 MR 号: %q", e.Subject)
	}
	// payload 里没有 merge_request/issue 子对象 → 算不出参与人，不产事件（宁漏不错）
	noRef := `{"object_kind":"note","user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend"},
	  "object_attributes":{"id":7101,"note":"+1","noteable_type":"Issue","noteable_iid":9,"url":""}}`
	if envs, err := NormalizeGitlab([]byte(noRef), "http://gitlab.corp", time.Now); err != nil || len(envs) != 0 {
		t.Fatalf("缺参与人名单时不该产事件: %d %v", len(envs), err)
	}
}

// ── D56：thread_key 讨论对象标识（连接器确定性推导；取不到不生成=独立成会话）──
func TestGitlabThreadKeyRules(t *testing.T) {
	now := time.Now
	norm := func(payload string) []integrationapi.Envelope {
		t.Helper()
		envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", now)
		if err != nil {
			t.Fatalf("归一化失败: %v", err)
		}
		return envs
	}
	proj := `"project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"}`

	// ① MR 自身事件（含冲突派生）全部归 mr:88:42，scope 带 object_title
	mr := norm(`{"object_kind":"merge_request","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":900,"iid":42,"title":"修复登录超时","action":"update","has_conflicts":true,
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/42","author_id":2222,"assignee_ids":[5678],"reviewer_ids":[]},
	  "changes":{"assignees":{"previous":[{"id":5678}],"current":[{"id":5678}]}}}`)
	if len(mr) != 2 {
		// updated（受派人没变）+ conflicted 两条
		t.Fatalf("应出 updated + conflicted 两条: %d", len(mr))
	}
	for _, e := range mr {
		if e.ThreadKey != "mr:88:42" {
			t.Fatalf("MR 事件线程键应 mr:88:42: %q (%s)", e.ThreadKey, e.Type)
		}
		if e.Scope["object_title"] != "修复登录超时" {
			t.Fatalf("scope 应带 object_title: %+v", e.Scope)
		}
	}

	// ② MR 评论：线程键 mr:88:42，聚合键带对象类型
	note := norm(`{"object_kind":"note","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":7100,"note":"收到，我看下","noteable_type":"MergeRequest","noteable_iid":42,
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/42#note_7100"},
	  "merge_request":{"iid":42,"title":"修复登录超时","author_id":2222,"assignee_ids":[1234]}}`)
	if len(note) != 1 || note[0].ThreadKey != "mr:88:42" {
		t.Fatalf("MR 评论线程键应 mr:88:42: %+v", note)
	}
	if note[0].DedupGroup != "gitlab:note-thread:88:merge_request:42" {
		t.Fatalf("聚合键应带对象类型: %q", note[0].DedupGroup)
	}

	// ③ Issue 评论：线程键 issue:88:9；同编号 MR 与 Issue 不撞聚合组
	issueNote := norm(`{"object_kind":"note","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":7101,"note":"+1","noteable_type":"Issue","noteable_iid":9,
	    "url":"http://gitlab.corp/team-a/backend/-/issues/9#note_7101"},
	  "issue":{"iid":9,"title":"登录页报错","author_id":2222,"assignee_ids":[]}}`)
	if len(issueNote) != 1 || issueNote[0].ThreadKey != "issue:88:9" {
		t.Fatalf("Issue 评论线程键应 issue:88:9: %+v", issueNote)
	}
	if issueNote[0].DedupGroup == "gitlab:note-thread:88:9" {
		t.Fatalf("聚合键不得缺对象类型（与同编号 MR 撞组）: %q", issueNote[0].DedupGroup)
	}

	// ④ 非_mr/issue 的评论（Commit）不归属任何线程
	commitNote := norm(`{"object_kind":"note","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":7102,"note":"这个 commit 有问题","noteable_type":"Commit","noteable_iid":0,
	    "url":"http://gitlab.corp/team-a/backend/-/commit/abc#note_7102"},
	  "merge_request":{"iid":42,"title":"x","author_id":2222,"assignee_ids":[]}}`)
	if len(commitNote) != 1 || commitNote[0].ThreadKey != "" {
		t.Fatalf("Commit 评论不该有线程键: %+v", commitNote)
	}

	// ⑤ 流水线：payload 夹带 merge_request → 归 MR 线程（跨仓库按 target_project_id）；无 → 按流水线自身
	pipeMR := norm(`{"object_kind":"pipeline","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":1832,"status":"failed","ref":"main","sha":"abcdef1234567890"},
	  "merge_request":{"iid":42,"title":"修复登录超时","target_project_id":77,"assignee_ids":[5678]}}`)
	if len(pipeMR) != 1 || pipeMR[0].ThreadKey != "mr:77:42" {
		t.Fatalf("带 MR 块的流水线应归 mr:77:42（跨仓库按目标项目）: %+v", pipeMR)
	}
	if pipeMR[0].Scope["mr_iid"] != "42" || pipeMR[0].Scope["object_title"] != "修复登录超时" {
		t.Fatalf("流水线 scope 应带 mr_iid/object_title: %+v", pipeMR[0].Scope)
	}
	pipeAlone := norm(`{"object_kind":"pipeline","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":1833,"status":"failed","ref":"main","sha":"abcdef1234567890"}}`)
	if len(pipeAlone) != 1 || pipeAlone[0].ThreadKey != "pipeline:88:1833" {
		t.Fatalf("无 MR 块的流水线应按自身成线程 pipeline:88:1833: %+v", pipeAlone)
	}

	// ⑥ Issue 自身事件归 issue:88:9
	iss := norm(`{"object_kind":"issue","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":800,"iid":9,"title":"登录页报错","action":"close",
	    "url":"http://gitlab.corp/team-a/backend/-/issues/9","author_id":2222,"assignee_ids":[5678]}}`)
	if len(iss) != 1 || iss[0].ThreadKey != "issue:88:9" || iss[0].Scope["object_title"] != "登录页报错" {
		t.Fatalf("Issue 事件线程键应 issue:88:9: %+v", iss)
	}

	// ⑦ 缺 MR 块中 iid → 不归 MR，回落流水线自身（不生成 mr:88:0）
	pipeBadMR := norm(`{"object_kind":"pipeline","user":{"id":1234,"username":"zhangsan","name":"张三"},` + proj + `,
	  "object_attributes":{"id":1834,"status":"failed","ref":"main","sha":"abcdef1234567890"},
	  "merge_request":{"title":"x","assignee_ids":[5678]}}`)
	if len(pipeBadMR) != 1 || pipeBadMR[0].ThreadKey != "pipeline:88:1834" {
		t.Fatalf("MR 块缺 iid 应回落流水线线程: %+v", pipeBadMR)
	}
}

// thread_key 入口校验：长度上限 + 可打印无空白
func TestValidateThreadKey(t *testing.T) {
	mk := func(tk string) *integrationapi.Envelope {
		return &integrationapi.Envelope{V: 1, ID: "x", Type: integrationapi.TypeMention, Subject: "s",
			Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "1"}}, ThreadKey: tk}
	}
	if bad := validate(mk("mr:88:42"), "gitlab"); len(bad) != 0 {
		t.Fatalf("合法 thread_key 不该报错: %v", bad)
	}
	if bad := validate(mk(""), "gitlab"); len(bad) != 0 {
		t.Fatalf("空 thread_key 不该报错: %v", bad)
	}
	if bad := validate(mk(strings.Repeat("a", 129)), "gitlab"); len(bad) != 1 || bad[0] != "thread_key" {
		t.Fatalf("超长 thread_key 应报错: %v", bad)
	}
	if bad := validate(mk("mr 88"), "gitlab"); len(bad) != 1 || bad[0] != "thread_key" {
		t.Fatalf("含空白的 thread_key 应报错: %v", bad)
	}
}

// 流水线成功 → succeeded（只给触发者，不惊动受派人），severity 不升
func TestGitlabPipelineSucceeded(t *testing.T) {
	h := newHarness(t)
	payload := `{"object_kind":"pipeline",
	  "user":{"id":5678,"username":"lisi","name":"李四"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":1833,"status":"success","ref":"main","sha":"abcdef1234567890"},
	  "merge_request":{"iid":42,"assignee_ids":[2222]}}`
	envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", h.clock.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	e := envs[0]
	if e.Type != integrationapi.TypeSucceeded || e.Severity != "" {
		t.Fatalf("成功应为 succeeded 且不标 severity: %+v", e)
	}
	if len(e.Actors) != 1 || e.Actors[0].ExternalID != "5678" {
		t.Fatalf("成功只该给触发者: %+v", e.Actors)
	}
}

// 被加入组 → member_added；幂等键按「谁+加到哪+时间」，重投同一 payload 不重复
func TestGitlabMemberAddedIdempotentKey(t *testing.T) {
	payload := `{"object_kind":"group_member","event_name":"user_create",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "user_id":2222,"user_name":"王五","user_username":"wangwu","group_name":"team-a",
	  "group":{"id":9,"path_with_namespace":"team-a","web_url":"http://gitlab.corp/groups/team-a"},
	  "created_at":"2026-12-27 10:00:00 UTC"}`
	a, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", time.Now)
	if err != nil || len(a) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(a), err)
	}
	if a[0].Type != integrationapi.TypeMemberAdded || a[0].Actors[0].ExternalID != "2222" {
		t.Fatalf("应产出 member_added 给被加入者: %+v", a[0])
	}
	if a[0].Scope["group"] != "team-a" {
		t.Fatalf("scope 应带组路径: %+v", a[0].Scope)
	}
	b, _ := NormalizeGitlab([]byte(payload), "http://gitlab.corp", time.Now)
	if b[0].ID != a[0].ID || b[0].DedupKey != a[0].DedupKey {
		t.Fatalf("同一 payload 的幂等键必须稳定: %s vs %s", a[0].ID, b[0].ID)
	}
	// 用户自己改名的成员事件不产通知
	renamed := `{"object_kind":"group_member","event_name":"user_update",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "user_id":2222,"user_username":"wangwu","group_name":"team-a",
	  "group":{"id":9,"path_with_namespace":"team-a"}}`
	if envs, err := NormalizeGitlab([]byte(renamed), "http://gitlab.corp", time.Now); err != nil || len(envs) != 0 {
		t.Fatalf("非 user_create 不该产通知: %d %v", len(envs), err)
	}
}

// 定向事件不剔操作者（2026-12-28 用户拍板）：自己把自己加为检视人/受派人就是一次「点名",
// 照发通知（才有自动分析可起）。过去把操作者从 added 里减掉，事件被抹掉、退化出一条
// 发给别人的 updated——本人永远收不到。参与者类事件仍剔操作者（见 TestGitlabMergeApproved）。
func TestGitlabSelfAssignmentStillNotifies(t *testing.T) {
	now := time.Now
	// 张三（1234）在自己的 MR 上把自己加为检视人 + 受派人
	payload := `{"object_kind":"merge_request",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":9004,"iid":45,"title":"修复登录超时","action":"update",
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/45","author_id":1234,
	    "assignee_ids":[1234],"reviewer_ids":[1234]},
	  "changes":{"assignees":{"previous":[],"current":[{"id":1234}]},
	             "reviewers":{"previous":[],"current":[{"id":1234}]}}}`
	envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", now)
	if err != nil {
		t.Fatalf("归一化失败: %v", err)
	}
	if len(envs) != 2 {
		t.Fatalf("应恰好两条（review_requested + assigned），不额外出 updated: %d %+v", len(envs), envs)
	}
	got := map[string]bool{}
	for _, e := range envs {
		if len(e.Actors) != 1 || e.Actors[0].ExternalID != "1234" {
			t.Fatalf("收件人应是操作者本人: %s %+v", e.Type, e.Actors)
		}
		got[e.Type] = true
	}
	if !got[integrationapi.TypeReviewRequested] || !got[integrationapi.TypeAssigned] || got[integrationapi.TypeUpdated] {
		t.Fatalf("类型集合不符: %+v", got)
	}
	// issue 自己指派给自己同样照发
	issue := `{"object_kind":"issue",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":5003,"iid":9,"title":"登录页报错","action":"update",
	    "url":"http://gitlab.corp/team-a/backend/-/issues/9","author_id":1234,"assignee_ids":[1234]},
	  "changes":{"assignees":{"previous":[],"current":[{"id":1234}]}}}`
	envs, err = NormalizeGitlab([]byte(issue), "http://gitlab.corp", now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("issue 应归一化出 1 条: %d %v", len(envs), err)
	}
	if envs[0].Type != integrationapi.TypeAssigned || envs[0].Actors[0].ExternalID != "1234" {
		t.Fatalf("issue 自指派应产 assigned 给本人: %+v", envs[0])
	}
}

// MR 通过 → approved 给作者+检视人（操作者不通知自己）
func TestGitlabMergeApproved(t *testing.T) {
	payload := `{"object_kind":"merge_request",
	  "user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":9003,"iid":44,"title":"修复登录超时","action":"approved",
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/44",
	    "author_id":2222,"assignee_ids":[],"reviewer_ids":[5678]}}`
	envs, err := NormalizeGitlab([]byte(payload), "http://gitlab.corp", time.Now)
	if err != nil || len(envs) != 1 {
		t.Fatalf("应归一化出 1 条: %d %v", len(envs), err)
	}
	if envs[0].Type != integrationapi.TypeApproved {
		t.Fatalf("类型不符: %s", envs[0].Type)
	}
	got := map[string]bool{}
	for _, a := range envs[0].Actors {
		got[a.ExternalID] = true
	}
	if !got["2222"] || !got["5678"] || got["1234"] {
		t.Fatalf("应给作者+检视人: %+v", envs[0].Actors)
	}
}

// ── 分享模型（0016）────────────────────────────────────────────────────────

// 受众只管「这个连接在列表里能被谁看到」：创建者 + 受众里的人在，别人不在；
// 管理员看全量。投递仍由 payload 的 actors 决定（本用例不动投递）。
func TestSourceVisibilityFollowsAudience(t *testing.T) {
	h := newHarness(t)
	// lisi 建一条只分享给 wangwu 的连接（同系统第二条）
	resp, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "team-a",
		AudienceMode: integrationrepo.AudienceRefs, AudienceRefs: []string{"uid:" + uWangwu},
	})
	if err != nil {
		t.Fatalf("建连接: %v", err)
	}

	seen := func(user string) map[int64]integrationapi.SourceDTO {
		rows, err := h.svc.ListSources(context.Background(), tenant, user)
		if err != nil {
			t.Fatalf("列连接(%s): %v", user, err)
		}
		out := map[int64]integrationapi.SourceDTO{}
		for _, r := range rows {
			out[r.ID] = r
		}
		return out
	}

	mine := seen(uLisi)
	if _, ok := mine[resp.Source.ID]; !ok || !mine[resp.Source.ID].Mine || !mine[resp.Source.ID].CanManage {
		t.Fatalf("创建者应看到自己的连接并能管: %+v", mine[resp.Source.ID])
	}
	shared := seen(uWangwu)
	if dto, ok := shared[resp.Source.ID]; !ok || dto.Mine || dto.CanManage {
		t.Fatalf("被分享者应看到但不可管: ok=%v %+v", ok, dto)
	}
	if _, ok := seen(uZhaoliu)[resp.Source.ID]; ok {
		t.Fatalf("受众外的人不该看到这条连接")
	}
	if dto, ok := seen("admin")[resp.Source.ID]; !ok || !dto.CanManage {
		t.Fatalf("管理员应看到并能管全部连接: ok=%v %+v", ok, dto)
	}

	// 换受众：改成「全租户可见」后 zhaoliu 也能看到
	if _, err := h.svc.UpdateAudience(context.Background(), tenant, uLisi, resp.Source.ID,
		integrationapi.SetAudienceReq{Mode: integrationrepo.AudienceAll}); err != nil {
		t.Fatalf("改受众: %v", err)
	}
	if _, ok := seen(uZhaoliu)[resp.Source.ID]; !ok {
		t.Fatalf("改成 all 后应全租户可见")
	}

	// 受众外的人不能改；创建者与管理员能改
	if _, err := h.svc.UpdateAudience(context.Background(), tenant, uZhaoliu, resp.Source.ID,
		integrationapi.SetAudienceReq{Mode: integrationrepo.AudienceAll}); codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("受众外的人不该能改受众: %v", err)
	}
	if _, err := h.svc.RotateSecret(context.Background(), tenant, uZhaoliu, resp.Source.ID); codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("受众外的人不该能轮换: %v", err)
	}
	if _, err := h.svc.RotateSecret(context.Background(), tenant, uWangwu, resp.Source.ID); codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("被分享者只能看不能管: %v", err)
	}
}

// dept:<id> 受众命中看部门归属（MyDeptChain 注入）
func TestSourceVisibilityDeptAudience(t *testing.T) {
	h := newHarness(t)
	h.svc.opts.MyDeptChain = func(_ context.Context, _ int64, userID string) ([]int64, error) {
		if userID == uWangwu || userID == uLisi {
			return []int64{7}, nil // 创建者也在 7 → 自部门受众自动接受；王五同部门应可见
		}
		return nil, nil
	}
	resp, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "team-b",
		AudienceMode: integrationrepo.AudienceRefs, AudienceRefs: []string{"dept:7"},
	})
	if err != nil {
		t.Fatalf("建连接: %v", err)
	}
	has := func(user string) bool {
		rows, _ := h.svc.ListSources(context.Background(), tenant, user)
		for _, r := range rows {
			if r.ID == resp.Source.ID {
				return true
			}
		}
		return false
	}
	if !has(uWangwu) {
		t.Fatalf("dept:7 成员应看到")
	}
	if has(uZhaoliu) {
		t.Fatalf("dept:7 之外的人不该看到")
	}
}

// 同系统多条连接：入站按 secret 定位到具体行（各自限流额度、各自启停）
func TestIngestRoutesBySecretAmongSameSystem(t *testing.T) {
	h := newHarness(t)
	// 第二条连接（另一上游组织，rateLimit=1 便于验行级路由）
	other, err := h.svc.CreateSource(context.Background(), tenant, uWangwu, integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "team-b", RateLimit: 1,
	})
	if err != nil {
		t.Fatalf("建第二条连接: %v", err)
	}
	first := h.secret
	second := other.Secret
	body := func(id string) []byte {
		return mustJSON(t, integrationapi.Envelope{
			V: 1, ID: id, Type: integrationapi.TypeReviewRequested, Subject: "s",
			Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}},
		})
	}
	withToken := func(tok string) http.Header {
		return http.Header{"X-Bbc-Source": []string{"gitlab"}, "X-Bbc-Token": []string{tok}}
	}

	// 未知 secret 不匹配任何一行
	if _, err := h.svc.Ingest(context.Background(), tenant, body("x0"), withToken("nope")); codeOf(err) != int(errx.CodeIntegrationSignatureInvalid) {
		t.Fatalf("未知 secret 应签名错: %v", err)
	}
	// 第一条连接额度 1000：连推两次都过
	if _, err := h.svc.Ingest(context.Background(), tenant, body("x1"), withToken(first)); err != nil {
		t.Fatalf("第一条首推: %v", err)
	}
	if _, err := h.svc.Ingest(context.Background(), tenant, body("x2"), withToken(first)); err != nil {
		t.Fatalf("第一条二推: %v", err)
	}
	// 第二条连接额度 1：第二次同秒应被限流——证明命中的是另一行（不是第一条的额度）
	if _, err := h.svc.Ingest(context.Background(), tenant, body("y1"), withToken(second)); err != nil {
		t.Fatalf("第二条首推: %v", err)
	}
	if _, err := h.svc.Ingest(context.Background(), tenant, body("y2"), withToken(second)); codeOf(err) != int(errx.CodeIntegrationRateLimited) {
		t.Fatalf("第二条应被自己的额度限流: %v", err)
	}
	// 停用第二条：它自己的 secret 立刻 9050，第一条不受影响
	if err := h.svc.SetSourceEnabled(context.Background(), tenant, uWangwu, other.Source.ID, false); err != nil {
		t.Fatalf("停用第二条: %v", err)
	}
	if _, err := h.svc.Ingest(context.Background(), tenant, body("y3"), withToken(second)); codeOf(err) != int(errx.CodeIntegrationSourceUnknown) {
		t.Fatalf("停用后应 9050: %v", err)
	}
	if _, err := h.svc.Ingest(context.Background(), tenant, body("x3"), withToken(first)); err != nil {
		t.Fatalf("停一条不该影响另一条: %v", err)
	}
}

// ── 0017：订阅 + 邀请-接受（授权模型第二轮）────────────────────────────────

// 个人建的连接不能把通知推给没同意的人：actors 里点名也投不到（伪造防护）
func TestPersonalSourceCannotNotifyWithoutConsent(t *testing.T) {
	h := newHarness(t)
	// 赵六已绑定，但既不是创建者、也不在受众里、也没订阅
	if _, err := h.svc.BindIdentity(context.Background(), tenant, uZhaoliu, integrationapi.BindReq{
		System: "gitlab", ExternalID: "3333",
	}); err != nil {
		t.Fatalf("绑定: %v", err)
	}
	res, err := h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "forge-1", Type: integrationapi.TypeReviewRequested, Subject: "请你检视 !7",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "3333", Role: "reviewer"}},
	}), h.hdr())
	if err != nil {
		t.Fatalf("入站失败: %v", err)
	}
	if res.Delivered != 0 || !strings.Contains(res.Note, "未订阅") {
		t.Fatalf("未同意的收件人不该收到: %+v", res)
	}
	if got := h.notices(); len(got) != 0 {
		t.Fatalf("不该落卡: %+v", got)
	}

	// 赵六自己订阅后就能收到（订阅=自己同意）
	if _, err := h.svc.Subscribe(context.Background(), tenant, uZhaoliu, h.sourceID); err != nil {
		t.Fatalf("订阅: %v", err)
	}
	res, err = h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "forge-2", Type: integrationapi.TypeReviewRequested, Subject: "请你检视 !8",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "3333", Role: "reviewer"}},
	}), h.hdr())
	if err != nil || res.Delivered != 1 {
		t.Fatalf("订阅后应投递: %+v %v", res, err)
	}
}

// dept 受众：创建者不在该部门 → 待批期间不投不显；接受后才生效
func TestDeptAudienceNeedsAccept(t *testing.T) {
	h := newHarness(t)
	h.svc.opts.MyDeptChain = func(_ context.Context, _ int64, userID string) ([]int64, error) {
		if userID == uZhaoliu {
			return []int64{9, 3}, nil // 赵六在部门 9（父部门 3）
		}
		return []int64{7}, nil
	}
	resp, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
		System: "jenkins", Verify: integrationrepo.VerifyToken, UpstreamScope: "deploy",
		AudienceMode: integrationrepo.AudienceRefs, AudienceRefs: []string{"dept:9"},
	})
	if err != nil {
		t.Fatalf("建连接: %v", err)
	}
	if _, err := h.svc.BindIdentity(context.Background(), tenant, uZhaoliu, integrationapi.BindReq{
		System: "jenkins", ExternalID: "3333",
	}); err != nil {
		t.Fatalf("绑定: %v", err)
	}

	// 待批：赵六看不到连接，也收不到通知
	visible := false
	rows, _ := h.svc.ListSources(context.Background(), tenant, uZhaoliu)
	for _, r := range rows {
		if r.ID == resp.Source.ID {
			visible = true
		}
	}
	if visible {
		t.Fatalf("pending 期间不该对受众可见")
	}
	hdr := http.Header{"X-Bbc-Source": []string{"jenkins"}, "X-Bbc-Token": []string{resp.Secret}}
	res, err := h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "j1", Type: integrationapi.TypeReviewRequested, Subject: "请你检视 !1",
		Actors: []integrationapi.Actor{{System: "jenkins", ExternalID: "3333", Role: "reviewer"}},
	}), hdr)
	if err != nil || res.Delivered != 0 || res.DroppedMuted != 1 {
		t.Fatalf("pending 期间不该投递（且计入订阅过滤）: %+v %v", res, err)
	}

	// 赵六自己（部门 9 成员）在「待处理的邀请」里看到这条邀请，接受后生效
	invites, err := h.svc.ListInvites(context.Background(), tenant, uZhaoliu)
	if err != nil {
		t.Fatalf("列邀请: %v", err)
	}
	var hit *integrationapi.InviteDTO
	for i := range invites {
		if invites[i].SourceID == resp.Source.ID {
			hit = &invites[i]
		}
	}
	if hit == nil || hit.Kind != integrationrepo.RefKindDept || hit.Ref != "9" || hit.State != integrationrepo.GrantPending {
		t.Fatalf("待处理邀请不符: %+v", invites)
	}
	if _, err := h.svc.RespondInvite(context.Background(), tenant, uZhaoliu, hit.ID, true); err != nil {
		t.Fatalf("被邀请部门成员应能接受: %v", err)
	}
	// 处理过的邀请不能重复处理（9059）
	if _, err := h.svc.RespondInvite(context.Background(), tenant, uZhaoliu, hit.ID, true); codeOf(err) != int(errx.CodeIntegrationInviteHandled) {
		t.Fatalf("重复处理应 9059: %v", err)
	}
	res, err = h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "j2", Type: integrationapi.TypeReviewRequested, Subject: "请你检视 !2",
		Actors: []integrationapi.Actor{{System: "jenkins", ExternalID: "3333", Role: "reviewer"}},
	}), hdr)
	if err != nil || res.Delivered != 1 {
		t.Fatalf("接受后订阅者应收到: %+v %v", res, err)
	}
	if got := h.notices(); len(got) != 1 || got[0].UserID != uZhaoliu {
		t.Fatalf("收件人应是赵六: %+v", got)
	}
}

// 创建者给自己部门配受众 → 直接 accepted（自部门无需邀请）
func TestCreatorOwnDeptAutoAccepted(t *testing.T) {
	h := newHarness(t)
	h.svc.opts.MyDeptChain = func(_ context.Context, _ int64, userID string) ([]int64, error) {
		if userID == uLisi {
			return []int64{7, 3}, nil
		}
		if userID == uWangwu {
			return []int64{7}, nil
		}
		return nil, nil
	}
	resp, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "team-a",
		AudienceMode: integrationrepo.AudienceRefs, AudienceRefs: []string{"dept:7"},
	})
	if err != nil {
		t.Fatalf("建连接: %v", err)
	}
	if invites, _ := h.svc.ListInvites(context.Background(), tenant, "admin"); len(invites) != 0 {
		t.Fatalf("自部门受众不该产生待批邀请: %+v", invites)
	}
	// 王五同部门 + 已订阅（harness 默认只订了 harness 那条，这里补订）
	if _, err := h.svc.Subscribe(context.Background(), tenant, uWangwu, resp.Source.ID); err != nil {
		t.Fatalf("订阅: %v", err)
	}
	res, err := h.svc.Ingest(context.Background(), tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "own-1", Type: integrationapi.TypeReviewRequested, Subject: "请你检视 !9",
		Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "2222"}},
	}), h.hdr())
	if err != nil || res.Delivered != 1 {
		t.Fatalf("同部门同事应收到: %+v %v", res, err)
	}
}

// 开放订阅：subscribable=true 时全租户可发现并自助订阅；关闭时外人订阅被拒
func TestSubscribableDiscovery(t *testing.T) {
	h := newHarness(t)
	// refs 受众 + 未开放订阅：赵六既看不到也订不了
	closed, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "team-x",
		AudienceMode: integrationrepo.AudienceRefs, AudienceRefs: []string{"uid:" + uLisi},
	})
	if err != nil {
		t.Fatalf("建连接: %v", err)
	}
	if _, err := h.svc.Subscribe(context.Background(), tenant, uZhaoliu, closed.Source.ID); codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("未开放订阅的连接应拒订: %v", err)
	}
	// 创建者打开订阅 → 连接对全租户可见且可订阅
	out, err := h.svc.SetSubscribable(context.Background(), tenant, uLisi, closed.Source.ID, true)
	if err != nil {
		t.Fatalf("开放订阅: %v", err)
	}
	if !out.Subscribable {
		t.Fatalf("subscribable 应为 true: %+v", out)
	}
	var seen bool
	rows, _ := h.svc.ListSources(context.Background(), tenant, uZhaoliu)
	for _, r := range rows {
		if r.ID == closed.Source.ID {
			seen = true
			if r.Subscribed {
				t.Fatalf("还没订，Subscribed 应为 false: %+v", r)
			}
		}
	}
	if !seen {
		t.Fatalf("开放订阅的连接应对全租户可见")
	}
	sub, err := h.svc.Subscribe(context.Background(), tenant, uZhaoliu, closed.Source.ID)
	if err != nil || !sub.Subscribed {
		t.Fatalf("订阅应成功: %+v %v", sub, err)
	}
	// 被分享者不能改开关（只有创建者/管理员）
	if _, err := h.svc.SetSubscribable(context.Background(), tenant, uWangwu, closed.Source.ID, false); codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("非创建者不该能开关订阅: %v", err)
	}
}

// 邀请：发给我的部门 → 我看得到也能接受；发给别的部门 → 看不见、也处理不了（管理员看全量）
func TestInvitesToMyDept(t *testing.T) {
	h := newHarness(t)
	h.svc.opts.MyDeptChain = func(_ context.Context, _ int64, userID string) ([]int64, error) {
		if userID == uWangwu {
			return []int64{7, 3}, nil // 王五在部门 7（父部门 3）
		}
		return nil, nil
	}
	mk := func(scope, ref string) int64 {
		resp, err := h.svc.CreateSource(context.Background(), tenant, uLisi, integrationapi.CreateSourceReq{
			System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: scope,
			AudienceMode: integrationrepo.AudienceRefs, AudienceRefs: []string{ref},
		})
		if err != nil {
			t.Fatalf("建连接: %v", err)
		}
		return resp.Source.ID
	}
	mineID := mk("team-a", "dept:7")
	otherID := mk("team-b", "dept:9")

	invites, err := h.svc.ListInvites(context.Background(), tenant, uWangwu)
	if err != nil || len(invites) != 1 || invites[0].SourceID != mineID {
		t.Fatalf("应只看到发往本部门的邀请: %+v %v", invites, err)
	}
	// 别人的部门邀请：看不见也处理不了
	if _, err := h.svc.RespondInvite(context.Background(), tenant, uWangwu, invites[0].ID, true); err != nil {
		t.Fatalf("本部门邀请应能接受: %v", err)
	}
	all, _ := h.svc.ListSources(context.Background(), tenant, uWangwu)
	var sawOther bool
	for _, r := range all {
		if r.ID == otherID {
			sawOther = true
		}
	}
	if sawOther {
		t.Fatalf("别的部门的待接受连接不该出现在我的列表里")
	}
	if _, err := h.svc.RespondInvite(context.Background(), tenant, uWangwu, 987654321, true); codeOf(err) != int(errx.CodeNotFound) {
		t.Fatalf("不存在的邀请应 9002: %v", err)
	}
	// 管理员看全量
	if rows, _ := h.svc.ListInvites(context.Background(), tenant, "admin"); len(rows) != 1 || rows[0].SourceID != otherID {
		t.Fatalf("管理员应看到剩下那条待处理邀请: %+v", rows)
	}
}

func TestSourcePrefIsolation(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	second, err := h.svc.CreateSource(ctx, tenant, uLisi, integrationapi.CreateSourceReq{System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "team-b"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err = h.svc.SetPref(ctx, tenant, uLisi, "gitlab", integrationapi.SetPrefReq{Enabled: false}); err != nil {
		t.Fatal(err)
	}
	if _, err = h.svc.SetPref(ctx, tenant, uLisi, "GitLab", integrationapi.SetPrefReq{SourceID: &h.sourceID, Enabled: true}); err != nil {
		t.Fatal(err)
	}
	rows, err := h.svc.ListPrefs(ctx, tenant, uLisi)
	if err != nil || len(rows) != 2 || rows[0].SourceID != 0 || rows[0].Enabled || rows[1].SourceID != h.sourceID || !rows[1].Enabled {
		t.Fatalf("偏好未隔离: %+v %v", rows, err)
	}
	if other, err := h.svc.ListPrefs(ctx, tenant, uWangwu); err != nil || len(other) != 0 {
		t.Fatalf("跨用户: %+v %v", other, err)
	}
	for _, id := range []int64{h.sourceID, second.Source.ID} {
		src, err := h.repo.GetSourceByID(ctx, tenant, id)
		if err != nil {
			t.Fatal(err)
		}
		res, err := h.svc.deliver(ctx, tenant, src, &integrationapi.Envelope{V: 1, ID: "pref-isolation", Type: integrationapi.TypeReviewRequested, Subject: "review", Actors: []integrationapi.Actor{{System: "gitlab", ExternalID: "5678"}}})
		if err != nil {
			t.Fatal(err)
		}
		if (id == h.sourceID && res.Delivered != 1) || (id == second.Source.ID && res.DroppedMuted != 1) {
			t.Fatalf("连接 %d 投递错误: %+v", id, res)
		}
	}
}

func TestSourcePrefValidation(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	set := func(tid, id int64, system string) error {
		_, err := h.svc.SetPref(ctx, tid, uWangwu, system, integrationapi.SetPrefReq{SourceID: &id})
		return err
	}
	if err := set(tenant, h.sourceID, "gitlab"); err != nil {
		t.Fatal(err)
	}
	if set(tenant+1, h.sourceID, "gitlab") == nil || set(tenant, h.sourceID, "jenkins") == nil || set(tenant, 0, "gitlab") == nil {
		t.Fatal("未拒绝跨租户、错误系统或无效 ID")
	}
	if err := h.repo.UpdateSourceAudience(ctx, tenant, h.sourceID, integrationrepo.AudienceRefs, []string{"uid:" + uZhaoliu}, h.clock.Now()); err != nil {
		t.Fatal(err)
	}
	if set(tenant, h.sourceID, "gitlab") == nil {
		t.Fatal("不可见连接仍可写")
	}
	if rows, err := h.svc.ListPrefs(ctx, tenant, uWangwu); err != nil || len(rows) != 0 {
		t.Fatalf("不可见连接偏好泄露: %+v %v", rows, err)
	}
}

func TestSourceAccessSnapshot(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	// 姓名解析桩：uid → 固定名，便于断言（生产经 OrgLabel 走通讯录）
	h.svc.opts.OrgLabel = func(_ context.Context, _ int64, uid string, deptID int64) (string, string) {
		if deptID != 0 {
			return "", "研发部"
		}
		return map[string]string{uWangwu: "王五", uZhaoliu: "赵六"}[uid], ""
	}
	if err := h.repo.UpdateSourceAudience(ctx, tenant, h.sourceID, integrationrepo.AudienceRefs, []string{"uid:" + uZhaoliu, "dept:7"}, h.clock.Now()); err != nil {
		t.Fatal(err)
	}
	rows, err := h.svc.ListSources(ctx, tenant, uLisi)
	if err != nil || len(rows) != 1 || rows[0].Access == nil {
		t.Fatalf("创建者应拿到访问快照: %+v %v", rows, err)
	}
	a := rows[0].Access
	if len(a.Members) != 1 || a.Members[0].UID != uZhaoliu || a.Members[0].Name != "赵六" || a.Members[0].State != "accepted" {
		t.Fatalf("受众成员不对: %+v", a.Members)
	}
	if len(a.Pending) != 1 || a.Pending[0].DeptID != 7 || a.Pending[0].Dept != "研发部" || a.Pending[0].State != integrationrepo.GrantPending {
		t.Fatalf("待接受邀请不对: %+v", a.Pending)
	}
	if len(a.Subscribers) != 1 || a.Subscribers[0].UID != uWangwu || a.Subscribers[0].Name != "王五" {
		t.Fatalf("订阅者不对: %+v", a.Subscribers)
	}
	// refs 受众外的王五：整条连接不可见（可见性判定先于名单）
	if other, err := h.svc.ListSources(ctx, tenant, uWangwu); err != nil || len(other) != 0 {
		t.Fatalf("受众外不应看到连接: %+v %v", other, err)
	}
	// 开放订阅后王五可见（他是订阅者），但不是创建者/管理员 → 不下发访问名单
	if err := h.repo.SetSubscribable(ctx, tenant, h.sourceID, true); err != nil {
		t.Fatal(err)
	}
	other, err := h.svc.ListSources(ctx, tenant, uWangwu)
	if err != nil || len(other) != 1 || other[0].Access != nil {
		t.Fatalf("非管理者不应拿到访问名单: %+v %v", other, err)
	}
	// 管理员看得到全量连接，也拿得到名单
	if admin, err := h.svc.ListSources(ctx, tenant, "admin"); err != nil || len(admin) != 1 || admin[0].Access == nil {
		t.Fatalf("管理员应拿到访问名单: %+v %v", admin, err)
	}
}

// ── 删除连接 ──

// 创建者能删；删后主行、订阅、连接级偏好、事件行全部清掉，同系统另一条连接不受影响
func TestDeleteSourceCreatorCascadesAndKeepsSiblings(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	srcID := h.sourceID
	if _, err := h.svc.SetPref(ctx, tenant, uWangwu, "gitlab", integrationapi.SetPrefReq{
		SourceID: &srcID, Enabled: false, TypeStates: map[string]string{},
	}); err != nil {
		t.Fatalf("写连接偏好: %v", err)
	}
	if _, err := h.svc.Ingest(ctx, tenant, mustJSON(t, integrationapi.Envelope{
		V: 1, ID: "evt-del", Type: integrationapi.TypePushed, Subject: "有新提交",
	}), h.hdr()); err != nil {
		t.Fatalf("入站: %v", err)
	}
	// 同系统第二条连接（admin 建），删除不应波及
	sib, err := h.svc.CreateSource(ctx, tenant, "admin", integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, UpstreamScope: "group/b",
	})
	if err != nil {
		t.Fatalf("建第二条: %v", err)
	}

	if err := h.svc.DeleteSource(ctx, tenant, uLisi, h.sourceID); err != nil {
		t.Fatalf("创建者删除: %v", err)
	}
	if _, err := h.repo.GetSourceByID(ctx, tenant, h.sourceID); err == nil {
		t.Fatal("主行应已删除")
	}
	if subs, _ := h.repo.ListSubscribers(ctx, tenant, h.sourceID); len(subs) != 0 {
		t.Fatalf("订阅应清空: %v", subs)
	}
	if prefs, _ := h.repo.ListPrefs(ctx, tenant, uWangwu); len(prefs) != 0 {
		t.Fatalf("连接级偏好应清空: %+v", prefs)
	}
	if evs, _ := h.repo.Stats(ctx, tenant, h.sourceID); evs.Events != 0 {
		t.Fatalf("事件行应清空: %+v", evs)
	}
	// 身份绑定是系统级，不该随连接删除
	if ids, _ := h.svc.ListIdentities(ctx, tenant, uWangwu); len(ids) != 1 {
		t.Fatalf("身份绑定应保留: %+v", ids)
	}
	// 兄弟连接完好
	if got, err := h.repo.GetSourceByID(ctx, tenant, sib.Source.ID); err != nil || !got.Enabled {
		t.Fatalf("同系统另一条连接应完好: %+v %v", got, err)
	}
	// 旧 secret 入站：同系统还有兄弟连接时按兄弟的 token 比对 → 9051 不匹配；没有则 9050 未知源。
	// 两种都是拒绝，关键是不再被接受
	_, err = h.svc.Ingest(ctx, tenant, mustJSON(t, integrationapi.Envelope{V: 1, ID: "evt-after", Type: integrationapi.TypePushed}), h.hdr())
	if code := codeOf(err); code != int(errx.CodeIntegrationSourceUnknown) && code != int(errx.CodeIntegrationSignatureInvalid) {
		t.Fatalf("删除后旧 secret 入站应被拒（9050/9051），得 %v", err)
	}
	// 再删一次：不存在
	if err := h.svc.DeleteSource(ctx, tenant, uLisi, h.sourceID); codeOf(err) != int(errx.CodeIntegrationSourceUnknown) {
		t.Fatalf("重复删除应报不存在，得 %v", err)
	}
}

// 管理员能跨创建者删；非创建者非管理员被拒；受众邀请随连接清掉
func TestDeleteSourceAdminAllowedOthersDenied(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	// 把王五所在部门设为受众，产生一条待接受邀请
	if _, err := h.svc.UpdateAudience(ctx, tenant, uLisi, h.sourceID, integrationapi.SetAudienceReq{
		Mode: integrationrepo.AudienceRefs, Refs: []string{"dept:7"},
	}); err != nil {
		t.Fatalf("设受众: %v", err)
	}
	grants, err := h.repo.ListAudienceGrants(ctx, tenant, h.sourceID)
	if err != nil || len(grants) == 0 {
		t.Fatalf("受众邀请应存在: %+v %v", grants, err)
	}

	// 王五是订阅者不是创建者 → 无权
	err = h.svc.DeleteSource(ctx, tenant, uWangwu, h.sourceID)
	if codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("非创建者删除应被拒，得 %v", err)
	}
	// 管理员跨创建者删
	if err := h.svc.DeleteSource(ctx, tenant, "admin", h.sourceID); err != nil {
		t.Fatalf("管理员删除: %v", err)
	}
	if grants, _ := h.repo.ListAudienceGrants(ctx, tenant, h.sourceID); len(grants) != 0 {
		t.Fatalf("受众邀请应随连接清掉: %+v", grants)
	}
}

// ── 连接显示名（0019） ──

// 建连接给 name 就用 name；不给回落 system · scope；同系统同创建者靠 name 区分多条（scope 可相同）
func TestSourceNameCreateAndDefault(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	// harness 那条没给 name、scope 为空 → 回落 system
	rows, _ := h.svc.ListSources(ctx, tenant, uLisi)
	if len(rows) != 1 || rows[0].Name != "gitlab" {
		t.Fatalf("没给 name 应回落 system: %+v", rows)
	}
	// 显式名字：同 scope（都为空）再建一条，靶的是 name 维度唯一
	named, err := h.svc.CreateSource(ctx, tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Name: "xx项目 GitLab", Verify: integrationrepo.VerifyToken,
	})
	if err != nil {
		t.Fatalf("建命名连接: %v", err)
	}
	if named.Source.Name != "xx项目 GitLab" {
		t.Fatalf("DTO 应回显 name: %+v", named.Source)
	}
	src, _ := h.repo.GetSourceByID(ctx, tenant, named.Source.ID)
	if src == nil || src.Label() != "xx项目 GitLab" {
		t.Fatalf("repo Label 应优先 name: %+v", src)
	}
	// 不给 name 但给 scope → system · scope
	sc, err := h.svc.CreateSource(ctx, tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", UpstreamScope: "/team-a/", Verify: integrationrepo.VerifyToken,
	})
	if err != nil {
		t.Fatalf("建带 scope 连接: %v", err)
	}
	if sc.Source.Name != "gitlab · team-a" {
		t.Fatalf("scope 回落名应为 gitlab · team-a: %q", sc.Source.Name)
	}
	// 同名再建 = 覆盖更新（UpsertSource 语义），不新增行
	again, err := h.svc.CreateSource(ctx, tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Name: "xx项目 GitLab", Verify: integrationrepo.VerifyToken, Instance: "http://gitlab.corp",
	})
	if err != nil {
		t.Fatalf("同名重建: %v", err)
	}
	if again.Source.ID != named.Source.ID {
		t.Fatalf("同名重建应命中同一行: %d != %d", again.Source.ID, named.Source.ID)
	}
	rows, _ = h.svc.ListSources(ctx, tenant, uLisi)
	if len(rows) != 3 {
		t.Fatalf("应 3 条连接: %d", len(rows))
	}
	// 超长名字拒
	if _, err := h.svc.CreateSource(ctx, tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Name: strings.Repeat("长", 61), Verify: integrationrepo.VerifyToken,
	}); codeOf(err) != int(errx.CodeBadRequest) {
		t.Fatalf("超长 name 应 400: %v", err)
	}
}

// 改名：创建者能改、管理员能改、被分享者不能；重名 9060；空名回落
func TestSourceRename(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	id := h.sourceID
	// 受众里加王五，让他看得见但管不了
	if _, err := h.svc.UpdateAudience(ctx, tenant, uLisi, id, integrationapi.SetAudienceReq{
		Mode: integrationrepo.AudienceRefs, Refs: []string{"uid:" + uWangwu},
	}); err != nil {
		t.Fatalf("设受众: %v", err)
	}
	if _, err := h.svc.RenameSource(ctx, tenant, uWangwu, id, "x"); codeOf(err) != int(errx.CodePermPointDenied) {
		t.Fatalf("被分享者不该能改名: %v", err)
	}
	// 另建一条占住名字
	if _, err := h.svc.CreateSource(ctx, tenant, uLisi, integrationapi.CreateSourceReq{
		System: "gitlab", Name: "订单中心 GitLab", Verify: integrationrepo.VerifyToken,
	}); err != nil {
		t.Fatalf("建占名连接: %v", err)
	}
	if _, err := h.svc.RenameSource(ctx, tenant, uLisi, id, "订单中心 GitLab"); codeOf(err) != int(errx.CodeIntegrationSourceRename) {
		t.Fatalf("重名应 9060: %v", err)
	}
	// 创建者改成新名
	dto, err := h.svc.RenameSource(ctx, tenant, uLisi, id, "  结算平台 GitLab  ")
	if err != nil {
		t.Fatalf("改名: %v", err)
	}
	if dto.Name != "结算平台 GitLab" || !dto.Mine || !dto.CanManage {
		t.Fatalf("改名 DTO: %+v", dto)
	}
	// 列表回读到新名
	rows, _ := h.svc.ListSources(ctx, tenant, uLisi)
	var hit *integrationapi.SourceDTO
	for i := range rows {
		if rows[i].ID == id {
			hit = &rows[i]
		}
	}
	if hit == nil || hit.Name != "结算平台 GitLab" {
		t.Fatalf("列表应回读新名: %+v", hit)
	}
	// 管理员跨创建者改；空名回落 system
	dto, err = h.svc.RenameSource(ctx, tenant, "admin", id, "   ")
	if err != nil {
		t.Fatalf("管理员改名: %v", err)
	}
	if dto.Name != "gitlab" || !dto.CanManage || dto.Mine {
		t.Fatalf("空名回落 system、admin 视角能管但不是自己的: %+v", dto)
	}
	// 不存在的连接
	if _, err := h.svc.RenameSource(ctx, tenant, uLisi, id+9999, "x"); codeOf(err) != int(errx.CodeIntegrationSourceUnknown) {
		t.Fatalf("不存在应 9050: %v", err)
	}
}
