package integrationservice

import (
	"context"
	"encoding/json"
	"net/http"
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
	svc    *Service
	repo   *integrationrepo.Memory
	clock  *fakeClock
	mu     sync.Mutex
	got    []Notice
	secret string
}

func newHarness(t *testing.T) *harness {
	t.Helper()
	h := &harness{
		repo:  integrationrepo.NewMemory(),
		clock: &fakeClock{now: time.Date(2026, 12, 16, 10, 0, 0, 0, time.UTC)},
	}
	h.svc = New(Options{
		Now: h.clock.Now,
		Notify: func(_ context.Context, n Notice) error {
			h.mu.Lock()
			defer h.mu.Unlock()
			h.got = append(h.got, n)
			return nil
		},
	}, h.repo)

	resp, err := h.svc.CreateSource(context.Background(), tenant, "admin", integrationapi.CreateSourceReq{
		System: "gitlab", Verify: integrationrepo.VerifyToken, RateLimit: 1000,
	})
	if err != nil {
		t.Fatalf("建源失败: %v", err)
	}
	h.secret = resp.Secret

	// 绑定两个开发者（外部数字 id）
	for _, kv := range []struct{ uid, ext string }{{uLisi, "5678"}, {uWangwu, "2222"}} {
		if _, err := h.svc.BindIdentity(context.Background(), tenant, kv.uid, integrationapi.BindReq{
			System: "gitlab", ExternalID: kv.ext,
		}); err != nil {
			t.Fatalf("绑定失败: %v", err)
		}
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
	envs, err = NormalizeGitlab([]byte(`{"object_kind":"pipeline","object_attributes":{"id":1,"status":"success"}}`), "", time.Now)
	if err != nil || len(envs) != 0 {
		t.Fatalf("成功流水线应忽略: %d %v", len(envs), err)
	}
}

// 分支字段缺失时摘要不得出现空括号（真 payload 见过「把你加为检视人（）」）
func TestGitlabDigestNoEmptyParens(t *testing.T) {
	payload := `{"object_kind":"merge_request","user":{"id":1234,"username":"zhangsan","name":"张三"},
	  "project":{"id":88,"path_with_namespace":"team-a/backend","web_url":"http://gitlab.corp/team-a/backend"},
	  "object_attributes":{"id":9001,"iid":42,"title":"修复登录超时","action":"update",
	    "url":"http://gitlab.corp/team-a/backend/-/merge_requests/42","reviewer_ids":[5678]}}`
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
	res, err := h.svc.TestEvent(context.Background(), tenant, uLisi, "gitlab")
	if err != nil {
		t.Fatalf("试推失败: %v", err)
	}
	if !res.Accepted || res.Delivered != 1 || res.DroppedUnbound != 0 {
		t.Fatalf("应投给操作者绑定: %+v", res)
	}
	stats, err := h.svc.SourceStats(context.Background(), tenant, "gitlab")
	if err != nil {
		t.Fatalf("统计失败: %v", err)
	}
	if len(stats.Recent) != 1 || stats.Recent[0].EventID == "" {
		t.Fatalf("事件幂等键不应为空: %+v", stats.Recent)
	}
	// 二次试推是新事件（ID 含纳秒），不该被判重复
	res2, err := h.svc.TestEvent(context.Background(), tenant, uLisi, "gitlab")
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

func mustJSON(t *testing.T, v any) []byte {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("序列化失败: %v", err)
	}
	return b
}
