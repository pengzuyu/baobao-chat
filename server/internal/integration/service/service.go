// Package integrationservice 跨系统通知平台服务（D54）。
//
// 四步固定管道（对所有系统一致）：验签 → 幂等 → actors→uid 映射 → 默认口径过滤 → 投递。
// 「该通知谁」不在这里推导——由连接器放进信封 actors（红线 1）；平台不代理内容（红线 2，
// 只发标题+摘要+链接，正文与权限留上游）；没有用户订阅表，P0 只做默认口径（红线 3 的前提）。
package integrationservice

import (
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	integrationapi "github.com/baobaochat/server/internal/integration/api"
	integrationrepo "github.com/baobaochat/server/internal/integration/repo"
	errx "github.com/baobaochat/server/internal/platform/errors"
)

const (
	maxBodyLimit    = 1 << 20 // 1MB（D54 §5.4）
	idempotentTTL   = 7 * 24 * time.Hour
	maxSubjectRunes = 200
	maxSummaryRunes = 500
	maxLinks        = 8
	maxActors       = 200
	maxThreadKeyLen = 128 // thread_key 字节上限（D56；连接器自定不透明标识）
	maxAudience     = 200 // 受众上限（uid/dept token 条数）
	purgeEveryN     = 500
)

// Notice 投递内容（main 侧闭包转成 message 域通知卡）
type Notice struct {
	TenantID   int64
	UserID     string
	System     string
	EventType  string
	Severity   string
	Title      string
	Digest     string
	Scope      map[string]string
	Links      []integrationapi.Link
	DedupGroup string
	EventID    string
	// SourceID 来源连接 id / StaleSecs 目录补扫窗口 / Action 动作（仅 analyze 时非空）——
	// 落卡与推送的 meta 通用键（D55）
	SourceID  int64
	StaleSecs int64
	Action    string
	// ThreadKey 讨论对象标识（D56）：随 meta 落卡并进推送逐事件块
	ThreadKey string
	// OccurredAt 事件发生时间（ms，信封自带；0 则用入站时间）
	OccurredAt int64
}

// Options 服务配置（跨域能力全闭包，D02 §4：不 import 其它域的 service/repo）
type Options struct {
	// Now 时钟注入（测试）
	Now func() time.Time
	// Notify 落通知卡（main 装配接 message 域；nil=不投递，仅统计）
	Notify func(ctx context.Context, n Notice) error
	// LookupExternal 绑定校验：按上游用户名解析数字 id（GitLab API；nil=不支持仅名绑定）
	LookupExternal func(ctx context.Context, system, instance, username string) (string, error)
	// Audit 管理端写操作审计（nil=跳过）
	Audit func(ctx context.Context, tenantID int64, operatorID, action, target string, detail map[string]any) error
	// IsAdmin 是否管理员（D54 分享模型：管理员看全部连接、跨创建者管；nil=全部当非管理员）
	IsAdmin func(ctx context.Context, tenantID int64, userID string) bool
	// OrgLabel 邀请卡展示用：uid → 姓名、dept id → 部门名（nil=不展示）
	OrgLabel func(ctx context.Context, tenantID int64, uid string, deptID int64) (userName, deptName string)
	// MyDeptChain 用户所属部门 ∪ 祖先链（解析受众 dept: token——父部门受众要能覆盖子部门成员，也要能从子部门反查父部门；nil=部门受众不展开）
	MyDeptChain func(ctx context.Context, tenantID int64, userID string) ([]int64, error)
}

func (o *Options) fillDefaults() {
	if o.Now == nil {
		o.Now = time.Now
	}
}

// Service 服务实现
type Service struct {
	repo integrationrepo.Repo
	opts Options

	rlMu  sync.Mutex
	rlHit map[string][]time.Time // "tenant|sourceID" → 最近 1s 时间戳
	purge int
}

var _ integrationapi.Service = (*Service)(nil)

// New 构造
func New(opts Options, r integrationrepo.Repo) *Service {
	opts.fillDefaults()
	return &Service{repo: r, opts: opts, rlHit: map[string][]time.Time{}}
}

// ── 入站 ────────────────────────────────────────────────────────────────────

// Ingest 公共信封入口
func (s *Service) Ingest(ctx context.Context, tenantID int64, body []byte, hdr http.Header) (*integrationapi.IngestResult, error) {
	if len(body) > maxBodyLimit {
		return nil, errx.New(errx.CodeIntegrationBodyTooLarge, "事件体超过 1MB")
	}
	system := strings.TrimSpace(hdr.Get("X-BBC-Source"))
	if system == "" {
		return nil, errx.New(errx.CodeIntegrationEnvelopeInvalid, "缺少 X-BBC-Source 头")
	}
	src, err := s.activeSource(ctx, tenantID, system, body, hdr, "X-BBC-Token", "X-BBC-Signature")
	if err != nil {
		return nil, err
	}
	var env integrationapi.Envelope
	if err := json.Unmarshal(body, &env); err != nil {
		return nil, errx.New(errx.CodeIntegrationEnvelopeInvalid, "信封不是合法 JSON: "+err.Error())
	}
	if missing := validate(&env, system); len(missing) > 0 {
		return nil, errx.New(errx.CodeIntegrationEnvelopeInvalid, "信封字段非法: "+strings.Join(missing, ", "))
	}
	return s.deliver(ctx, tenantID, src, &env)
}

// IngestGitlab GitLab 原始 payload 入口（内置连接器）
func (s *Service) IngestGitlab(ctx context.Context, tenantID int64, body []byte, hdr http.Header) (*integrationapi.IngestResult, error) {
	if len(body) > maxBodyLimit {
		return nil, errx.New(errx.CodeIntegrationBodyTooLarge, "事件体超过 1MB")
	}
	src, err := s.activeSource(ctx, tenantID, "gitlab", body, hdr, "X-Gitlab-Token", "X-BBC-Signature")
	if err != nil {
		return nil, err
	}
	envs, err := NormalizeGitlab(body, src.Instance, s.opts.Now)
	if err != nil {
		return nil, errx.New(errx.CodeIntegrationEnvelopeInvalid, "GitLab payload 解析失败: "+err.Error())
	}
	out := &integrationapi.IngestResult{Accepted: true}
	if len(envs) == 0 {
		out.Note = "该事件不在本连接器处理范围（忽略）"
		return out, nil
	}
	for i := range envs {
		r, err := s.deliver(ctx, tenantID, src, &envs[i])
		if err != nil {
			return out, err
		}
		out.Delivered += r.Delivered
		out.DroppedUnbound += r.DroppedUnbound
		out.DroppedMuted += r.DroppedMuted
		out.Duplicate = out.Duplicate || r.Duplicate
	}
	return out, nil
}

// activeSource 定位要接收这条事件的那个连接（D54 分享模型：同一系统可多条）。
//
// 定位靠 secret：逐条比签名/令牌，谁对得上就是谁——上游 url 不用改，一个 GitLab 组一条
// 连接各自持不同 token 就行了。全部对不上返回签名不匹配（不泄露「这条连接存不存在」）。
func (s *Service) activeSource(ctx context.Context, tenantID int64, system string, body []byte, hdr http.Header, tokenHeader, sigHeader string) (*integrationrepo.Source, error) {
	cands, err := s.repo.ListSourcesBySystem(ctx, tenantID, system)
	if err != nil {
		return nil, err
	}
	if len(cands) == 0 {
		return nil, errx.New(errx.CodeIntegrationSourceUnknown, "事件源未配置："+system)
	}
	var firstErr error
	for i := range cands {
		if !cands[i].Enabled {
			continue
		}
		if err := s.verify(&cands[i], body, hdr, tokenHeader, sigHeader); err != nil {
			if firstErr == nil {
				firstErr = err
			}
			continue
		}
		if !s.allow(&cands[i]) {
			return nil, errx.New(errx.CodeIntegrationRateLimited, "连接触发限流："+cands[i].Label())
		}
		return &cands[i], nil
	}
	// 令牌/签名对上了但那条连接被停用：明确告知（持 secret 者才知道，不算信息泄露）
	for i := range cands {
		if cands[i].Enabled {
			continue
		}
		if err := s.verify(&cands[i], body, hdr, tokenHeader, sigHeader); err == nil {
			return nil, errx.New(errx.CodeIntegrationSourceUnknown, "连接已停用："+cands[i].Label())
		}
	}
	if firstErr != nil {
		return nil, firstErr
	}
	return nil, errx.New(errx.CodeIntegrationSignatureInvalid, "没有匹配的连接："+system)
}

// allow 简单滑动窗口限流（每源 QPS）
func (s *Service) allow(src *integrationrepo.Source) bool {
	limit := src.RateLimit
	if limit <= 0 {
		limit = 20
	}
	// 限流按连接算（同一系统下多条连接互不占额度）
	key := strconv.FormatInt(src.TenantID, 10) + "|" + strconv.FormatInt(src.ID, 10)
	now := s.opts.Now()
	cut := now.Add(-time.Second)

	s.rlMu.Lock()
	defer s.rlMu.Unlock()
	hits := s.rlHit[key][:0]
	for _, t := range s.rlHit[key] {
		if t.After(cut) {
			hits = append(hits, t)
		}
	}
	if len(hits) >= limit {
		s.rlHit[key] = hits
		return false
	}
	s.rlHit[key] = append(hits, now)
	return true
}

// verify 验签（token 比对哈希 / hmac 比对签名；轮换期旧值 24h 双活）
func (s *Service) verify(src *integrationrepo.Source, body []byte, hdr http.Header, tokenHeader, sigHeader string) error {
	if src.Verify == integrationrepo.VerifyToken {
		got := strings.TrimSpace(hdr.Get(tokenHeader))
		if got == "" {
			got = strings.TrimSpace(hdr.Get("X-BBC-Token"))
		}
		if got == "" {
			return errx.New(errx.CodeIntegrationSignatureInvalid, "缺少令牌头 "+tokenHeader)
		}
		sum := sha256.Sum256([]byte(got))
		if hashEqual(hex.EncodeToString(sum[:]), src.SecretHash) ||
			(src.RotatedAt != nil && s.opts.Now().Sub(*src.RotatedAt) < 24*time.Hour &&
				hashEqual(hex.EncodeToString(sum[:]), src.PrevSecretHash)) {
			return nil
		}
		return errx.New(errx.CodeIntegrationSignatureInvalid, "令牌不匹配")
	}
	// hmac-sha256：签名头形如 "sha256=<hex>"（body 原文的 HMAC）
	got := strings.TrimSpace(hdr.Get(sigHeader))
	got = strings.TrimPrefix(got, "sha256=")
	if got == "" {
		return errx.New(errx.CodeIntegrationSignatureInvalid, "缺少签名头 "+sigHeader)
	}
	for _, key := range []string{src.SecretHash, src.PrevSecretHash} {
		if key == "" {
			continue
		}
		mac := hmac.New(sha256.New, []byte(key))
		mac.Write(body)
		if hashEqual(got, hex.EncodeToString(mac.Sum(nil))) {
			return nil
		}
	}
	return errx.New(errx.CodeIntegrationSignatureInvalid, "签名不匹配")
}

func hashEqual(a, b string) bool {
	if a == "" || b == "" {
		return false
	}
	return hmac.Equal([]byte(a), []byte(b))
}

// validate 信封校验（返回缺失/非法字段名；空=通过）
func validate(env *integrationapi.Envelope, system string) []string {
	var bad []string
	if env.V != 0 && env.V != 1 {
		bad = append(bad, "v")
	}
	if strings.TrimSpace(env.ID) == "" || len(env.ID) > 128 {
		bad = append(bad, "id")
	}
	if env.Source.System != "" && env.Source.System != system {
		bad = append(bad, "source.system")
	}
	if strings.TrimSpace(env.Type) == "" {
		bad = append(bad, "type")
	}
	if strings.TrimSpace(env.Subject) == "" || len([]rune(env.Subject)) > maxSubjectRunes {
		bad = append(bad, "subject")
	}
	if len([]rune(env.Summary)) > maxSummaryRunes {
		bad = append(bad, "summary")
	}
	// 订阅类事件（push/tag/release/deploy）收件人来自订阅表，信封不需要 actors
	if !integrationapi.NeedsSubscription(env.Type) && len(env.Actors) == 0 {
		bad = append(bad, "actors")
	}
	if len(env.Actors) > maxActors {
		bad = append(bad, "actors")
	}
	for _, a := range env.Actors {
		if strings.TrimSpace(a.ExternalID) == "" && strings.TrimSpace(a.Username) == "" {
			bad = append(bad, "actors[].external_id|username")
			break
		}
	}
	if len(env.Links) > maxLinks {
		bad = append(bad, "links")
	}
	for _, l := range env.Links {
		u, err := url.Parse(l.URL)
		if err != nil || (u.Scheme != "http" && u.Scheme != "https") {
			bad = append(bad, "links[].url")
			break
		}
	}
	switch env.Severity {
	case "", "low", "normal", "high":
	default:
		bad = append(bad, "severity")
	}
	env.Source.System = system
	if env.DedupKey == "" {
		env.DedupKey = env.ID
	}
	// thread_key（D56）：平台不解析语义，只限长度与字符（可打印、无空白）——它是连接器自定的
	// 不透明标识，客户端原样拼进会话归属键
	if len(env.ThreadKey) > maxThreadKeyLen {
		bad = append(bad, "thread_key")
	} else {
		for _, r := range env.ThreadKey {
			if r <= ' ' || r == 0x7f {
				bad = append(bad, "thread_key")
				break
			}
		}
	}
	return bad
}

// deliver 幂等 → 映射 → 过滤 → 投递
func (s *Service) deliver(ctx context.Context, tenantID int64, src *integrationrepo.Source, env *integrationapi.Envelope) (*integrationapi.IngestResult, error) {
	out := &integrationapi.IngestResult{Accepted: true}
	now := s.opts.Now()
	// 幂等键兜底：入口会归一（dedup_key 缺省取 id），但试推/内部直调不走入口
	if env.DedupKey == "" {
		env.DedupKey = env.ID
	}
	scopeJSON, _ := json.Marshal(env.Scope)

	fresh, err := s.repo.ClaimEvent(ctx, &integrationrepo.Event{
		TenantID: tenantID, SourceID: src.ID, SourceSystem: src.System, EventID: env.DedupKey,
		Type: env.Type, Scope: scopeJSON, ReceivedAt: now,
	})
	if err != nil {
		return nil, err
	}
	s.maybePurge(ctx, now)
	if !fresh {
		out.Duplicate = true
		out.Note = "重复事件（幂等命中，未重复投递）"
		return out, nil
	}

	if !integrationapi.KnownTypes[env.Type] {
		out.TypeUnknown = true
		out.Note = "类型不在目录内（" + env.Type + "），未投递"
		return out, nil
	}
	// 收件人：actor 类事件按 actors 映射并收敛到「自己同意/被同意」的范围；
	// 订阅类事件（push/tag/release/deploy）payload 只有操作人，收件人=订阅者（0017）
	var uids []string
	var unboundRows []integrationrepo.Unbound
	if integrationapi.NeedsSubscription(env.Type) {
		subs, err := s.repo.ListSubscribers(ctx, tenantID, src.ID)
		if err != nil {
			return nil, err
		}
		uids = subs
		if len(uids) == 0 {
			out.Note = "订阅类事件（" + env.Type + "）：该连接暂无订阅者，未投递"
			return out, nil
		}
	} else {
		uids, unboundRows = s.resolveActors(ctx, tenantID, env.Actors)
		var dropped int
		uids, dropped = s.restrictRecipients(ctx, tenantID, src, uids)
		if dropped > 0 {
			out.DroppedMuted += dropped // 同意缺口计入「订阅过滤」，统计与试推回执同一口径
			out.Note = strconv.Itoa(dropped) + " 位收件人未订阅该连接（订阅或受众接受后才投）"
		}
	}
	out.DroppedUnbound = len(unboundRows)
	if len(unboundRows) > 0 {
		// 登记未绑定账号，管理端才能说清「少的是谁」（D54 §7.3）
		if err := s.repo.BumpUnbound(ctx, tenantID, src.System, unboundRows, now); err != nil {
			out.Note = "未绑定登记失败: " + err.Error()
		}
	}
	prefs := s.prefsOf(ctx, tenantID, uids, src)
	confirm := ""
	for _, uid := range uids {
		// 类型动作按人判：有显式选择用选择，没有就用目录默认（D55 三态）。
		// 订阅类事件的默认口径是「通知」——订阅就是同意，订完还得再逐个开类型等于白订
		if actionOf(prefs[uid], env.Type) == integrationapi.ActionIgnore {
			out.DroppedMuted++
			continue
		}
		if mutedByPref(prefs[uid], env) {
			out.DroppedMuted++
			continue
		}
		if s.opts.Notify == nil {
			continue
		}
		n := Notice{
			TenantID: tenantID, UserID: uid, System: src.System, EventType: env.Type,
			Severity: defaultSeverity(env.Severity, env.Type), Title: env.Subject, Digest: env.Summary,
			Scope: env.Scope, Links: env.Links, DedupGroup: env.DedupGroup, EventID: env.DedupKey,
			SourceID: src.ID, StaleSecs: integrationapi.TypeStaleSecs(env.Type), ThreadKey: env.ThreadKey,
			OccurredAt: env.OccurredAt,
		}
		if actionOf(prefs[uid], env.Type) == integrationapi.ActionAnalyze {
			n.Action = integrationapi.ActionAnalyze
		}
		if err := s.opts.Notify(ctx, n); err != nil {
			confirm = err.Error()
			continue
		}
		out.Delivered++
	}
	if confirm != "" {
		if out.Note != "" {
			out.Note += "；"
		}
		out.Note += "部分投递失败: " + confirm
	}
	if err := s.repo.BumpEventStats(ctx, tenantID, src.ID, env.DedupKey, out.Delivered, out.DroppedUnbound, out.DroppedMuted); err != nil {
		return out, err
	}
	return out, nil
}

// resolveActors actors → 平台 uid（未绑定不落卡，改为带回明细供登记；输出有序去重，便于断言）
func (s *Service) resolveActors(ctx context.Context, tenantID int64, actors []integrationapi.Actor) ([]string, []integrationrepo.Unbound) {
	seen := map[string]bool{}
	unbound := make([]integrationrepo.Unbound, 0, len(actors))
	unboundSeen := map[string]bool{}
	for _, a := range actors {
		var id *integrationrepo.Identity
		var err error
		if strings.TrimSpace(a.ExternalID) != "" {
			id, err = s.repo.GetIdentityByExternal(ctx, tenantID, a.System, a.ExternalID)
		} else {
			id, err = s.repo.GetIdentityByName(ctx, tenantID, a.System, a.Username)
		}
		if err != nil || id.UserID == "" {
			key := a.ExternalID + "|" + a.Username
			if !unboundSeen[key] {
				unboundSeen[key] = true
				unbound = append(unbound, integrationrepo.Unbound{ExternalID: a.ExternalID, Username: a.Username, Hits: 1})
			}
			continue
		}
		seen[id.UserID] = true
	}
	out := make([]string, 0, len(seen))
	for uid := range seen {
		out = append(out, uid)
	}
	sort.Strings(out)
	return out, unbound
}

// restrictRecipients 把 actors 映射出的收件人收敛到「自己同意或被同意」的范围（0017）。
//
// 授权模型（用户拍板）：订阅（opt-in，收是自己选的，无需任何人批）+ 邀请-接受
// （dept: 受众只在你所在部门、且你已接受后才生效）。唯一不允许的是创建者单方面
// 把一群人塞进收件人范围——所以 uid: 受众直接生效（只针对本人），dept: 必须 accepted。
//
// 平台级连接（creator 为空，管理员建的全租户通道）不收敛，保持 0017 前的行为。
func (s *Service) restrictRecipients(ctx context.Context, tenantID int64, src *integrationrepo.Source, uids []string) ([]string, int) {
	if len(uids) == 0 || src.CreatorUID == "" {
		return uids, 0
	}
	allowed := map[string]bool{src.CreatorUID: true}
	if subs, err := s.repo.ListSubscribers(ctx, tenantID, src.ID); err == nil {
		for _, u := range subs {
			allowed[u] = true
		}
	}
	grants, err := s.repo.ListAudienceGrants(ctx, tenantID, src.ID)
	if err != nil {
		return uids, 0 // 存储故障时宁可按老口径投，也不静默吞通知
	}
	deptIDs := make([]int64, 0, len(grants))
	for _, g := range grants {
		switch {
		case g.Kind == integrationrepo.RefKindUser && g.State != integrationrepo.GrantRejected:
			allowed[g.Ref] = true
		case g.Kind == integrationrepo.RefKindDept && g.State == integrationrepo.GrantAccepted:
			if id, err := strconv.ParseInt(g.Ref, 10, 64); err == nil {
				deptIDs = append(deptIDs, id)
			}
		}
	}
	out := make([]string, 0, len(uids))
	for _, uid := range uids {
		if allowed[uid] {
			out = append(out, uid)
			continue
		}
		if len(deptIDs) > 0 {
			if chain, err := s.deptChain(ctx, tenantID, uid); err == nil && intersects(chain, deptIDs) {
				out = append(out, uid)
				continue
			}
		}
	}
	return out, len(uids) - len(out)
}

func containsInt(list []int64, v int64) bool {
	for _, x := range list {
		if x == v {
			return true
		}
	}
	return false
}

func intersects(a, b []int64) bool {
	for _, x := range a {
		for _, y := range b {
			if x == y {
				return true
			}
		}
	}
	return false
}

// prefsOf 取收件人的连接偏好，缺行继承系统偏好
func (s *Service) prefsOf(ctx context.Context, tenantID int64, uids []string, src *integrationrepo.Source) map[string]*integrationrepo.Pref {
	out := make(map[string]*integrationrepo.Pref, len(uids))
	for _, uid := range uids {
		p, err := s.repo.GetEffectivePref(ctx, tenantID, uid, src.System, src.ID)
		if err != nil || p == nil {
			continue
		}
		out[uid] = p
	}
	return out
}

// actionOf 类型动作（D55 三态）：缺行/缺键 = 按目录 default_push（true→notify，false→ignore）；
// 显式键值优先（空串视同缺键——jsonb 里的空值不参与）
func actionOf(p *integrationrepo.Pref, typ string) string {
	if p != nil {
		if v, ok := p.TypeStates[typ]; ok && v != "" {
			return v
		}
	}
	if integrationapi.DefaultPushTypes[typ] {
		return integrationapi.ActionNotify
	}
	return integrationapi.ActionIgnore
}

// mutedByPref 订阅过滤（D54 §6.3）：系统整关 / 类型静音（旧口径）/ scope 静音（前缀匹配）
// 静音只影响「投不投给我」，事件本身照常落幂等行与统计（宁漏不错）。
func mutedByPref(p *integrationrepo.Pref, env *integrationapi.Envelope) bool {
	if p == nil {
		return false
	}
	if !p.Enabled {
		return true
	}
	for _, t := range p.MutedTypes {
		if t == "*" || t == env.Type {
			return true
		}
	}
	for _, muted := range p.MutedScopes {
		muted = strings.TrimSpace(strings.Trim(muted, "/"))
		if muted == "" {
			continue
		}
		for _, v := range env.Scope {
			v = strings.Trim(v, "/")
			if v == muted || strings.HasPrefix(v, muted+"/") {
				return true
			}
		}
	}
	return false
}

func defaultSeverity(got, typ string) string {
	if got != "" {
		return got
	}
	if typ == integrationapi.TypeFailed {
		return "high"
	}
	return "normal"
}

// maybePurge 低频清理幂等行（7 天窗口外）
func (s *Service) maybePurge(ctx context.Context, now time.Time) {
	s.purge++
	if s.purge%purgeEveryN != 0 {
		return
	}
	_, _ = s.repo.PurgeEvents(ctx, now.Add(-idempotentTTL))
}

// ── 管理端 ──────────────────────────────────────────────────────────────────

// ── 连接（源）管理：D54 分享模型 ────────────────────────────────────────────
//
// 模型（用户拍板）：连接所有人都能建，但「这个连接能通知谁」由创建者决定——创建者维护
// 受众，被选中的人能在列表里看到这个连接（像分享）。受众只管**可见性**：投递收件人
// 仍由事件 payload 的 actors 决定（红线 1 不变），受众不额外筛人。

// ListSources 我能看到的连接：管理员看全量，「我创建的」∪「分享给我的」
func (s *Service) ListSources(ctx context.Context, tenantID int64, userID string) ([]integrationapi.SourceDTO, error) {
	rows, err := s.repo.ListSources(ctx, tenantID)
	if err != nil {
		return nil, err
	}
	admin := s.isAdmin(ctx, tenantID, userID)
	depts, _ := s.deptChain(ctx, tenantID, userID)
	subs := map[int64]bool{}
	if ids, err := s.repo.ListSubscriptionsOf(ctx, tenantID, userID); err == nil {
		for _, id := range ids {
			subs[id] = true
		}
	}
	pending := map[int64]bool{}     // 该连接有待处理邀请（管理员提示去处理）
	accepted := map[int64][]int64{} // 连接 → 已接受 dept（可见性判定）
	grants, _ := s.repo.ListAudienceGrantsOfTenant(ctx, tenantID)
	for _, g := range grants {
		if g.State == integrationrepo.GrantPending {
			pending[g.SourceID] = true
		}
	}
	for _, g := range grants {
		if g.Kind == integrationrepo.RefKindDept && g.State == integrationrepo.GrantAccepted {
			if id, err := strconv.ParseInt(g.Ref, 10, 64); err == nil {
				accepted[g.SourceID] = append(accepted[g.SourceID], id)
			}
		}
	}
	out := make([]integrationapi.SourceDTO, 0, len(rows))
	for i := range rows {
		src := &rows[i]
		mine := src.CreatorUID != "" && src.CreatorUID == userID
		// 开放订阅的连接对全租户可见——跨组共同关注同一业务系统的通知，靠这条发现并自助订阅
		if !admin && !mine && !src.Subscribable && !visibleTo(src, userID, depts, accepted[src.ID]) {
			continue
		}
		dto := toSourceDTO(src)
		dto.Mine = mine
		dto.CanManage = admin || mine
		dto.Subscribed = subs[src.ID]
		dto.InvitePending = pending[src.ID]
		if dto.CanManage {
			dto.Access = s.accessOf(ctx, tenantID, src, grants)
		}
		out = append(out, dto)
	}
	return out, nil
}

// accessOf 连接的访问者快照（创建者/管理员视角）：受众名单（uid/dept，含邀请状态）+ 订阅者名单。
// 订阅者只对开放订阅/受众内的连接存在；list 一次取全，姓名经 OrgLabel 解析（nil=只给 uid）。
func (s *Service) accessOf(ctx context.Context, tenantID int64, src *integrationrepo.Source, grants []integrationrepo.AudienceGrant) *integrationapi.SourceAccessDTO {
	out := &integrationapi.SourceAccessDTO{
		Members:     []integrationapi.AccessEntryDTO{},
		Pending:     []integrationapi.AccessEntryDTO{},
		Subscribers: []integrationapi.AccessEntryDTO{},
	}
	label := func(uid string, deptID int64) (string, string) {
		if s.opts.OrgLabel == nil {
			return "", ""
		}
		return s.opts.OrgLabel(ctx, tenantID, uid, deptID)
	}
	// 受众：refs 里的每一项；dept 走 0017 邀请-接受（pending 不显不投），uid 直接可见
	for _, ref := range src.AudienceRefs {
		switch {
		case strings.HasPrefix(ref, "uid:"):
			uid := strings.TrimPrefix(ref, "uid:")
			name, _ := label(uid, 0)
			out.Members = append(out.Members, integrationapi.AccessEntryDTO{UID: uid, Name: name, State: "accepted"})
		case strings.HasPrefix(ref, "dept:"):
			id, err := strconv.ParseInt(strings.TrimPrefix(ref, "dept:"), 10, 64)
			if err != nil {
				continue
			}
			_, deptName := label("", id)
			g := findGrant(grants, src.ID, integrationrepo.RefKindDept, ref)
			state := "pending"
			if g != nil {
				state = g.State
			}
			entry := integrationapi.AccessEntryDTO{DeptID: id, Dept: deptName, State: state}
			if g != nil {
				entry.Invited = g.InvitedBy
			}
			if state == integrationrepo.GrantAccepted {
				out.Members = append(out.Members, entry)
			} else {
				out.Pending = append(out.Pending, entry)
			}
		}
	}
	// 订阅者：这条连接现在谁在收
	if uids, err := s.repo.ListSubscribers(ctx, tenantID, src.ID); err == nil {
		for _, uid := range uids {
			name, _ := label(uid, 0)
			out.Subscribers = append(out.Subscribers, integrationapi.AccessEntryDTO{UID: uid, Name: name})
		}
	}
	return out
}

func findGrant(grants []integrationrepo.AudienceGrant, sourceID int64, kind, ref string) *integrationrepo.AudienceGrant {
	for i := range grants {
		g := &grants[i]
		if g.SourceID == sourceID && g.Kind == kind && g.Ref == ref {
			return g
		}
	}
	return nil
}

// CreateSource 建连接（返回明文 secret，仅此一次）；创建者自动成为受众维护人
func (s *Service) CreateSource(ctx context.Context, tenantID int64, operatorID string, req integrationapi.CreateSourceReq) (*integrationapi.SourceSecretResp, error) {
	system := strings.ToLower(strings.TrimSpace(req.System))
	if !validSystem(system) {
		return nil, errx.New(errx.CodeBadRequest, "system 只能是小写字母/数字/中划线")
	}
	verify := strings.TrimSpace(req.Verify)
	if verify == "" {
		verify = integrationrepo.VerifyHMAC
	}
	if verify != integrationrepo.VerifyHMAC && verify != integrationrepo.VerifyToken {
		return nil, errx.New(errx.CodeBadRequest, "verify 只能是 token 或 hmac-sha256")
	}
	mode, refs, err := normalizeAudience(req.AudienceMode, req.AudienceRefs)
	if err != nil {
		return nil, err
	}
	secret, err := randomSecret()
	if err != nil {
		return nil, err
	}
	rateLimit := req.RateLimit
	if rateLimit <= 0 {
		rateLimit = 600 // 与卡片提示、限流默认一致
	}
	name, err := normalizeSourceName(req.Name, system, req.UpstreamScope)
	if err != nil {
		return nil, err
	}
	src := &integrationrepo.Source{
		TenantID: tenantID, System: system, Name: name, Instance: strings.TrimSpace(req.Instance),
		UpstreamScope: normalizeScope(req.UpstreamScope),
		CreatorUID:    operatorID, AudienceMode: mode, AudienceRefs: refs,
		Subscribable: req.Subscribable,
		Verify:       verify, SecretHash: hashSecret(secret), SecretPrefix: prefixOf(secret), Enabled: true, RateLimit: rateLimit,
	}
	if err := s.repo.UpsertSource(ctx, src); err != nil {
		return nil, err
	}
	if err := s.syncGrants(ctx, tenantID, src, operatorID); err != nil {
		return nil, err
	}
	dto := toSourceDTO(src)
	dto.Mine, dto.CanManage = true, true
	s.audit(ctx, tenantID, operatorID, "integration.source.create", sourceTarget(src), map[string]any{
		"verify": verify, "name": src.Name, "upstream_scope": src.UpstreamScope, "audience_mode": mode, "audience": len(refs),
		"subscribable": src.Subscribable,
	})
	return &integrationapi.SourceSecretResp{Source: dto, Secret: secret}, nil
}

// UpdateAudience 创建者维护受众（全量替换；mode=all 时 refs 清空）
func (s *Service) UpdateAudience(ctx context.Context, tenantID int64, operatorID string, id int64, req integrationapi.SetAudienceReq) (*integrationapi.SourceDTO, error) {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return nil, err
	}
	mode, refs, err := normalizeAudience(req.Mode, req.Refs)
	if err != nil {
		return nil, err
	}
	if err := s.repo.UpdateSourceAudience(ctx, tenantID, id, mode, refs, s.opts.Now()); err != nil {
		return nil, s.wrapSourceErr(err, id, "")
	}
	src.AudienceMode, src.AudienceRefs = mode, refs
	if err := s.syncGrants(ctx, tenantID, src, operatorID); err != nil {
		return nil, err
	}
	dto := toSourceDTO(src)
	dto.CanManage = true
	if src.CreatorUID == operatorID {
		dto.Mine = true
	}
	s.audit(ctx, tenantID, operatorID, "integration.source.audience", sourceTarget(src), map[string]any{
		"audience_mode": mode, "audience": len(refs),
	})
	return &dto, nil
}

// RotateSecret 轮换 secret（旧值 24h 双活）
func (s *Service) RotateSecret(ctx context.Context, tenantID int64, operatorID string, id int64) (*integrationapi.SourceSecretResp, error) {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return nil, err
	}
	secret, err := randomSecret()
	if err != nil {
		return nil, err
	}
	now := s.opts.Now()
	if err := s.repo.RotateSecret(ctx, tenantID, id, hashSecret(secret), prefixOf(secret), "", now); err != nil {
		return nil, s.wrapSourceErr(err, id, "")
	}
	src.SecretHash, src.SecretPrefix, src.SecretEnc, src.PrevSecretHash, src.RotatedAt = hashSecret(secret), prefixOf(secret), "", "", &now
	dto := toSourceDTO(src)
	dto.CanManage = true
	s.audit(ctx, tenantID, operatorID, "integration.source.rotate", sourceTarget(src), nil)
	return &integrationapi.SourceSecretResp{Source: dto, Secret: secret}, nil
}

// SetSourceEnabled 启停
func (s *Service) SetSourceEnabled(ctx context.Context, tenantID int64, operatorID string, id int64, enabled bool) error {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return err
	}
	if err := s.repo.SetSourceEnabled(ctx, tenantID, id, enabled); err != nil {
		return s.wrapSourceErr(err, id, "")
	}
	s.audit(ctx, tenantID, operatorID, "integration.source.enabled", sourceTarget(src), map[string]any{"enabled": enabled})
	return nil
}

// RenameSource 改显示名（创建者或管理员）。只改 name，不动唯一键其它维度；重名 → 冲突错误
func (s *Service) RenameSource(ctx context.Context, tenantID int64, operatorID string, id int64, raw string) (*integrationapi.SourceDTO, error) {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return nil, err
	}
	name, err := normalizeSourceName(raw, src.System, src.UpstreamScope)
	if err != nil {
		return nil, err
	}
	if err := s.repo.RenameSource(ctx, tenantID, id, name, s.opts.Now()); err != nil {
		if errors.Is(err, integrationrepo.ErrConflict) {
			return nil, errx.New(errx.CodeIntegrationSourceRename, "同一系统下已有同名连接，换一个名字")
		}
		return nil, s.wrapSourceErr(err, id, "")
	}
	src.Name = name
	s.audit(ctx, tenantID, operatorID, "integration.source.rename", sourceTarget(src), map[string]any{"name": name})
	dto := toSourceDTO(src)
	dto.CanManage = true
	if src.CreatorUID == operatorID {
		dto.Mine = true
	}
	return &dto, nil
}

// normalizeSourceName 显示名规整：trim、≤60 rune；空则回落 system · scope（与 0019 存量回填同口径）
func normalizeSourceName(raw, system, scope string) (string, error) {
	name := strings.TrimSpace(raw)
	if name == "" {
		name = system
		if scope = strings.Trim(strings.TrimSpace(scope), "/"); scope != "" {
			name = system + " · " + scope
		}
	}
	if r := []rune(name); len(r) > 60 {
		return "", errx.New(errx.CodeBadRequest, "连接名称最多 60 个字符")
	}
	return name, nil
}

// DeleteSource 删除连接：主行 + 订阅 + 受众邀请（含待接受）+ 连接级偏好 + 幂等/统计事件行。
// 身份绑定（按系统）与已投递的通知不删——它们不属于单条连接。旧 Secret 随主行失效，入站走 9050/9051。
func (s *Service) DeleteSource(ctx context.Context, tenantID int64, operatorID string, id int64) error {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return err
	}
	if err := s.repo.DeleteSource(ctx, tenantID, id); err != nil {
		return s.wrapSourceErr(err, id, "")
	}
	s.audit(ctx, tenantID, operatorID, "integration.source.delete", sourceTarget(src),
		map[string]any{"creator": src.CreatorUID, "enabled": src.Enabled, "subscribable": src.Subscribable})
	return nil
}

// SetSubscribable 开放/关闭订阅（创建者或管理员）：开放后全租户可发现并自助订阅，
// 这是跨组共同关注同一系统通知的通道，不需要任何人批；关掉不影响已订阅的人。
func (s *Service) SetSubscribable(ctx context.Context, tenantID int64, operatorID string, id int64, open bool) (*integrationapi.SourceDTO, error) {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return nil, err
	}
	if err := s.repo.SetSubscribable(ctx, tenantID, id, open); err != nil {
		return nil, s.wrapSourceErr(err, id, "")
	}
	src.Subscribable = open
	dto := toSourceDTO(src)
	dto.CanManage = true
	if src.CreatorUID == operatorID {
		dto.Mine = true
	}
	s.audit(ctx, tenantID, operatorID, "integration.source.subscribable", sourceTarget(src), map[string]any{"open": open})
	return &dto, nil
}

// TestEvent 发一条 system.test 走完整管道（不依赖外部系统推）
func (s *Service) TestEvent(ctx context.Context, tenantID int64, operatorID string, id int64) (*integrationapi.IngestResult, error) {
	src, err := s.mustManage(ctx, tenantID, operatorID, id)
	if err != nil {
		return nil, err
	}
	system := src.System
	// 收件人优先取操作者在该系统的绑定（试推才有意义）；没绑就走未绑定丢弃，
	// 回执里 dropped_unbound=1 提醒管理员「管道通了但没人收」。
	externalID, username := operatorID, ""
	if mine, err := s.repo.ListIdentities(ctx, tenantID, operatorID); err == nil {
		for _, id := range mine {
			if id.System == src.System {
				externalID, username = id.ExternalID, id.ExternalName
				break
			}
		}
	}
	// 事件 ID 带随机尾巴：只靠时钟会在同一纳秒/冻结时钟（测试）下撞键，被判幂等重复
	rnd := make([]byte, 4)
	_, _ = rand.Read(rnd)
	env := &integrationapi.Envelope{
		V: 1, ID: "test-" + system + "-" + strconv.FormatInt(s.opts.Now().UnixNano(), 10) + "-" + hex.EncodeToString(rnd),
		Source:  integrationapi.SourceRef{System: src.System, Instance: src.Instance},
		Type:    integrationapi.TypeSystemTest,
		Subject: "【连通性测试】" + src.System + " 事件通道",
		Summary: "从客户端触发的测试事件，确认源配置与投递链路可用",
		Actors:  []integrationapi.Actor{{System: src.System, ExternalID: externalID, Username: username}},
	}
	return s.deliver(ctx, tenantID, src, env)
}

// SourceStats 投递统计（近 7 天 + 最近事件；统计口径=这条连接，0017 前是整系统合计）
func (s *Service) SourceStats(ctx context.Context, tenantID int64, userID string, id int64) (*integrationapi.SourceStats, error) {
	src, err := s.mustManage(ctx, tenantID, userID, id)
	if err != nil {
		return nil, err
	}
	st, err := s.repo.Stats(ctx, tenantID, src.ID)
	if err != nil {
		return nil, err
	}
	out := &integrationapi.SourceStats{
		Events: st.Events, Delivered: st.Delivered,
		DroppedUnbound: st.DroppedUnbound, DroppedMuted: st.DroppedMuted,
	}
	rows, err := s.repo.ListEvents(ctx, tenantID, src.ID, 20)
	if err == nil {
		for _, e := range rows {
			out.Recent = append(out.Recent, integrationapi.EventDTO{
				EventID: e.EventID, Type: e.Type, ReceivedAt: e.ReceivedAt.Format(time.RFC3339),
				Delivered: e.Delivered, DroppedUnbound: e.DroppedUnbound, DroppedMuted: e.DroppedMuted,
			})
		}
	}
	return out, nil
}

// ── 用户端 ──────────────────────────────────────────────────────────────────

// ── 订阅（0017）──

// Subscribe 订阅一条连接：收件权在自己手里，不需要创建者批（跨组共看同一系统通知靠这条）
func (s *Service) Subscribe(ctx context.Context, tenantID int64, userID string, id int64) (*integrationapi.SourceDTO, error) {
	src, err := s.repo.GetSourceByID(ctx, tenantID, id)
	if err != nil {
		return nil, s.wrapSourceErr(err, id, "")
	}
	admin := s.isAdmin(ctx, tenantID, userID)
	mine := src.CreatorUID != "" && src.CreatorUID == userID
	depts, _ := s.deptChain(ctx, tenantID, userID)
	grants, _ := s.repo.ListAudienceGrants(ctx, tenantID, id)
	if !admin && !mine && !src.Subscribable && !visibleTo(src, userID, depts, acceptedDeptsOf(grants)) {
		return nil, errx.New(errx.CodePermPointDenied, "这条连接没有开放订阅："+src.Label())
	}
	if err := s.repo.Subscribe(ctx, tenantID, id, userID, s.opts.Now()); err != nil {
		return nil, err
	}
	dto := toSourceDTO(src)
	dto.Mine, dto.CanManage, dto.Subscribed = mine, admin || mine, true
	return &dto, nil
}

// Unsubscribe 退订（幂等）
func (s *Service) Unsubscribe(ctx context.Context, tenantID int64, userID string, id int64) error {
	return s.repo.Unsubscribe(ctx, tenantID, id, userID)
}

// ── 受众邀请（0017）──

// syncGrants 把受众 refs 同步成邀请行：uid: 直接生效；dept: 创建者在那个部门里
// 就直接生效（自己的部门自己有数），否则记 pending 等被邀请方接受。
func (s *Service) syncGrants(ctx context.Context, tenantID int64, src *integrationrepo.Source, operatorID string) error {
	if src.ID == 0 {
		return nil
	}
	creatorChain, _ := s.deptChain(ctx, tenantID, src.CreatorUID)
	existing := map[string]integrationrepo.AudienceGrant{}
	if rows, err := s.repo.ListAudienceGrants(ctx, tenantID, src.ID); err == nil {
		for _, g := range rows {
			existing[g.Kind+"|"+g.Ref] = g
		}
	}
	want := map[string]bool{}
	for _, raw := range src.AudienceRefs {
		k, r, ok := splitAudienceRef(raw)
		if !ok {
			continue
		}
		key := k + "|" + r
		want[key] = true
		if _, ok := existing[key]; ok {
			continue
		}
		state := integrationrepo.GrantAccepted
		if k == integrationrepo.RefKindDept {
			if id, err := strconv.ParseInt(r, 10, 64); err != nil || !contains(creatorChain, id) {
				state = integrationrepo.GrantPending
			}
		}
		g := &integrationrepo.AudienceGrant{
			TenantID: tenantID, SourceID: src.ID, Kind: k, Ref: r,
			State: state, InvitedBy: operatorID,
		}
		if err := s.repo.UpsertAudienceGrant(ctx, g); err != nil {
			return err
		}
	}
	for key, g := range existing {
		if want[key] {
			continue
		}
		if err := s.repo.DeleteAudienceGrant(ctx, tenantID, src.ID, g.Kind, g.Ref); err != nil {
			return err
		}
	}
	return nil
}

func splitAudienceRef(ref string) (kind, value string, ok bool) {
	switch {
	case strings.HasPrefix(ref, integrationrepo.RefPrefixUser):
		return integrationrepo.RefKindUser, strings.TrimPrefix(ref, integrationrepo.RefPrefixUser), true
	case strings.HasPrefix(ref, integrationrepo.RefPrefixDept):
		return integrationrepo.RefKindDept, strings.TrimPrefix(ref, integrationrepo.RefPrefixDept), true
	}
	return "", "", false
}

func contains(ids []int64, want int64) bool {
	for _, id := range ids {
		if id == want {
			return true
		}
	}
	return false
}

// ListInvites 待处理的受众邀请：管理员看全租户（dept 邀请要有人代表部门点头）；
// 非管理员无待办（uid 受众对他本人直接生效，不需要同意）
func (s *Service) ListInvites(ctx context.Context, tenantID int64, userID string) ([]integrationapi.InviteDTO, error) {
	rows, err := s.repo.ListPendingGrants(ctx, tenantID, 100)
	if err != nil {
		return nil, err
	}
	admin := s.isAdmin(ctx, tenantID, userID)
	out := make([]integrationapi.InviteDTO, 0, len(rows))
	for i := range rows {
		// 普通成员只看得到发往自己部门的邀请（管理员看全量，便于代部门处理）
		if !admin && !s.grantMine(ctx, tenantID, userID, &rows[i]) {
			continue
		}
		out = append(out, s.inviteDTO(ctx, tenantID, &rows[i]))
	}
	return out, nil
}

// grantMine 这条待处理邀请是不是发给我的部门（被邀请方自己就能点头，不用等管理员）
func (s *Service) grantMine(ctx context.Context, tenantID int64, userID string, g *integrationrepo.AudienceGrant) bool {
	if g.Kind != integrationrepo.RefKindDept {
		return false
	}
	deptID, err := strconv.ParseInt(g.Ref, 10, 64)
	if err != nil {
		return false
	}
	chain, _ := s.deptChain(ctx, tenantID, userID)
	return containsInt(chain, deptID)
}

// RespondInvite 接受/拒绝邀请（管理员代部门处置）
func (s *Service) RespondInvite(ctx context.Context, tenantID int64, userID string, grantID int64, accept bool) (*integrationapi.InviteDTO, error) {
	g, err := s.repo.GetAudienceGrant(ctx, tenantID, grantID)
	if err != nil {
		return nil, errx.New(errx.CodeNotFound, "邀请不存在")
	}
	if g.State != integrationrepo.GrantPending {
		return nil, errx.New(errx.CodeIntegrationInviteHandled, "这条邀请已经处理过了")
	}
	if !s.isAdmin(ctx, tenantID, userID) && !s.grantMine(ctx, tenantID, userID, g) {
		return nil, errx.New(errx.CodePermPointDenied, "这条邀请不是发给你的部门")
	}
	state := integrationrepo.GrantRejected
	if accept {
		state = integrationrepo.GrantAccepted
	}
	if err := s.repo.SetGrantState(ctx, tenantID, grantID, state, userID, s.opts.Now()); err != nil {
		return nil, errx.New(errx.CodeNotFound, "邀请不存在")
	}
	s.audit(ctx, tenantID, userID, "integration.grant."+state, "source#"+strconv.FormatInt(g.SourceID, 10), map[string]any{
		"grant": grantID, "kind": g.Kind, "ref": g.Ref,
	})
	dto := s.inviteDTO(ctx, tenantID, g)
	dto.State = state
	return &dto, nil
}

func (s *Service) inviteDTO(ctx context.Context, tenantID int64, g *integrationrepo.AudienceGrant) integrationapi.InviteDTO {
	dto := integrationapi.InviteDTO{
		ID: g.ID, SourceID: g.SourceID, Kind: g.Kind, Ref: g.Ref, State: g.State,
		InvitedBy: g.InvitedBy, CreatedAt: g.CreatedAt.Format(time.RFC3339),
	}
	if src, err := s.repo.GetSourceByID(ctx, tenantID, g.SourceID); err == nil {
		dto.System, dto.UpstreamScope = src.System, src.UpstreamScope
		dto.Label = src.Label()
	}
	if dto.Label == "" {
		dto.Label = "连接 #" + strconv.FormatInt(g.SourceID, 10)
	}
	if s.opts.OrgLabel != nil {
		deptID := int64(0)
		if g.Kind == integrationrepo.RefKindDept {
			deptID, _ = strconv.ParseInt(g.Ref, 10, 64)
		}
		dto.InvitedByName, dto.DeptName = s.opts.OrgLabel(ctx, tenantID, g.InvitedBy, deptID)
	}
	return dto
}

// ListIdentities 我的绑定
func (s *Service) ListIdentities(ctx context.Context, tenantID int64, userID string) ([]integrationapi.IdentityDTO, error) {
	rows, err := s.repo.ListIdentities(ctx, tenantID, userID)
	if err != nil {
		return nil, err
	}
	out := make([]integrationapi.IdentityDTO, 0, len(rows))
	for _, r := range rows {
		out = append(out, integrationapi.IdentityDTO{
			System: r.System, ExternalID: r.ExternalID, ExternalName: r.ExternalName,
			VerifiedAt: r.VerifiedAt.Format(time.RFC3339),
		})
	}
	return out, nil
}

// BindIdentity 绑定外部账号（只能绑自己；外部 id 冲突 9057）
func (s *Service) BindIdentity(ctx context.Context, tenantID int64, userID string, req integrationapi.BindReq) (*integrationapi.IdentityDTO, error) {
	system := strings.ToLower(strings.TrimSpace(req.System))
	name := strings.TrimSpace(strings.TrimPrefix(req.ExternalName, "@"))
	extID := strings.TrimSpace(req.ExternalID)

	if extID == "" {
		if name == "" {
			return nil, errx.New(errx.CodeBadRequest, "external_name 或 external_id 必填")
		}
		if s.opts.LookupExternal == nil {
			return nil, errx.New(errx.CodeIntegrationIdentityNotFound,
				"当前未配置上游查询，请填写 "+system+" 的用户数字 ID（个人资料页可见）")
		}
		src, err := s.firstSource(ctx, tenantID, system)
		if err != nil {
			return nil, s.wrapSourceErr(err, 0, system)
		}
		resolved, err := s.opts.LookupExternal(ctx, system, src.Instance, name)
		if err != nil {
			return nil, errx.New(errx.CodeIntegrationIdentityNotFound, "上游账号查询失败："+err.Error())
		}
		extID = resolved
	}
	id := &integrationrepo.Identity{
		TenantID: tenantID, UserID: userID, System: system, ExternalID: extID, ExternalName: name,
	}
	if err := s.repo.UpsertIdentity(ctx, id); err != nil {
		if errors.Is(err, integrationrepo.ErrConflict) {
			return nil, errx.New(errx.CodeIntegrationIdentityConflict, "该 "+system+" 账号已被其他用户绑定")
		}
		return nil, err
	}
	// 绑定成功即从「未绑定」清单里摘掉，管理端不用人工清理
	_ = s.repo.ClearUnbound(ctx, tenantID, system, id.ExternalID)
	return &integrationapi.IdentityDTO{
		System: id.System, ExternalID: id.ExternalID, ExternalName: id.ExternalName,
		VerifiedAt: id.VerifiedAt.Format(time.RFC3339),
	}, nil
}

// UnbindIdentity 解绑
func (s *Service) UnbindIdentity(ctx context.Context, tenantID int64, userID, system string) error {
	return s.repo.DeleteIdentity(ctx, tenantID, userID, system)
}

// ── 工具 ────────────────────────────────────────────────────────────────────

func toSourceDTO(s *integrationrepo.Source) integrationapi.SourceDTO {
	dto := integrationapi.SourceDTO{
		ID: s.ID, System: s.System, Name: s.Name, Instance: s.Instance, UpstreamScope: s.UpstreamScope,
		Verify: s.Verify, Enabled: s.Enabled, RateLimit: s.RateLimit, SecretMask: secretMask(s.SecretPrefix),
		CreatorUID: s.CreatorUID, AudienceMode: s.AudienceMode,
		Subscribable: s.Subscribable,
	}
	dto.AudienceRefs = append([]string{}, s.AudienceRefs...)
	if s.RotatedAt != nil {
		dto.RotatedAt = s.RotatedAt.Format(time.RFC3339)
	}
	return dto
}

// ── 受众（分享模型）─────────────────────────────────────────────────────

// acceptedDeptsOf 该连接已接受的 dept:<id>（0016/0017：待批的部门受众不显不投）
func acceptedDeptsOf(grants []integrationrepo.AudienceGrant) []int64 {
	out := make([]int64, 0, len(grants))
	for _, g := range grants {
		if g.Kind != integrationrepo.RefKindDept || g.State != integrationrepo.GrantAccepted {
			continue
		}
		if id, err := strconv.ParseInt(g.Ref, 10, 64); err == nil {
			out = append(out, id)
		}
	}
	return out
}

// visibleTo 受众可见性：mode=refs 时只有列名的人（user 或已接受的部门）看得到。
// 只管「这个连接能不能被看到」，不管事件发给谁。
func visibleTo(src *integrationrepo.Source, userID string, deptIDs, acceptedDepts []int64) bool {
	if src.AudienceMode != integrationrepo.AudienceRefs {
		return true
	}
	for _, ref := range src.AudienceRefs {
		switch {
		case strings.HasPrefix(ref, integrationrepo.RefPrefixUser):
			if strings.TrimPrefix(ref, integrationrepo.RefPrefixUser) == userID {
				return true
			}
		case strings.HasPrefix(ref, integrationrepo.RefPrefixDept):
			id, err := strconv.ParseInt(strings.TrimPrefix(ref, integrationrepo.RefPrefixDept), 10, 64)
			if err != nil || !containsInt(acceptedDepts, id) {
				continue // 待批/被拒的部门受众不显
			}
			for _, d := range deptIDs {
				if d == id {
					return true
				}
			}
		}
	}
	return false
}

// normalizeAudience 校验/归一受众（mode 缺省 all；refs 去重保序，只收 uid:/dept: 两种 token）
func normalizeAudience(mode string, refs []string) (string, []string, error) {
	mode = strings.ToLower(strings.TrimSpace(mode))
	if mode == "" {
		if len(refs) > 0 {
			mode = integrationrepo.AudienceRefs
		} else {
			mode = integrationrepo.AudienceAll
		}
	}
	if mode == integrationrepo.AudienceAll {
		return mode, []string{}, nil
	}
	if mode != integrationrepo.AudienceRefs {
		return "", nil, errx.New(errx.CodeBadRequest, "audience_mode 只能是 all 或 refs")
	}
	out := make([]string, 0, len(refs))
	seen := map[string]bool{}
	for _, raw := range refs {
		ref := strings.TrimSpace(raw)
		if ref == "" {
			continue
		}
		switch {
		case strings.HasPrefix(ref, integrationrepo.RefPrefixUser):
			if strings.TrimSpace(strings.TrimPrefix(ref, integrationrepo.RefPrefixUser)) == "" {
				return "", nil, errx.New(errx.CodeBadRequest, "受众 token 不合法："+raw)
			}
		case strings.HasPrefix(ref, integrationrepo.RefPrefixDept):
			id, err := strconv.ParseInt(strings.TrimPrefix(ref, integrationrepo.RefPrefixDept), 10, 64)
			if err != nil || id <= 0 {
				return "", nil, errx.New(errx.CodeBadRequest, "受众 token 不合法："+raw)
			}
		default:
			return "", nil, errx.New(errx.CodeBadRequest, "受众 token 必须是 uid:<uuid> 或 dept:<id>："+raw)
		}
		if seen[ref] {
			continue
		}
		seen[ref] = true
		out = append(out, ref)
	}
	if len(out) > maxAudience {
		return "", nil, errx.New(errx.CodeBadRequest, "受众过多（上限 200）")
	}
	return mode, out, nil
}

// normalizeScope 上游组织范围（去首尾斜杠与空白）
func normalizeScope(scope string) string {
	return strings.Trim(strings.TrimSpace(scope), "/")
}

// sourceTarget 审计目标：「system#scope」或者「system#id」
func sourceTarget(s *integrationrepo.Source) string {
	if s.Name != "" {
		return s.System + "#" + s.Name
	}
	return s.System + "#" + strconv.FormatInt(s.ID, 10)
}

func (s *Service) isAdmin(ctx context.Context, tenantID int64, userID string) bool {
	if s.opts.IsAdmin == nil || userID == "" {
		return false
	}
	return s.opts.IsAdmin(ctx, tenantID, userID)
}

func (s *Service) deptChain(ctx context.Context, tenantID int64, userID string) ([]int64, error) {
	if s.opts.MyDeptChain == nil || userID == "" {
		return nil, nil
	}
	return s.opts.MyDeptChain(ctx, tenantID, userID)
}

// canManage 连接的管理权：创建者或管理员（平台级存量连接 creator 为空 → 只管理员）
func (s *Service) canManage(ctx context.Context, tenantID int64, userID string, src *integrationrepo.Source) bool {
	if src.CreatorUID != "" && src.CreatorUID == userID {
		return true
	}
	return s.isAdmin(ctx, tenantID, userID)
}

// mustManage 取连接并断言管理权
func (s *Service) mustManage(ctx context.Context, tenantID int64, userID string, id int64) (*integrationrepo.Source, error) {
	src, err := s.repo.GetSourceByID(ctx, tenantID, id)
	if err != nil {
		return nil, s.wrapSourceErr(err, id, "")
	}
	if !s.canManage(ctx, tenantID, userID, src) {
		return nil, errx.New(errx.CodePermPointDenied, "只有连接创建者或管理员可以操作："+src.System)
	}
	return src, nil
}

// firstSource 取该系统任意一条连接（仅用于绑定需读 instance 等单值配置的旧路径）
func (s *Service) firstSource(ctx context.Context, tenantID int64, system string) (*integrationrepo.Source, error) {
	rows, err := s.repo.ListSourcesBySystem(ctx, tenantID, system)
	if err != nil {
		return nil, err
	}
	if len(rows) == 0 {
		return nil, integrationrepo.ErrNotFound
	}
	return &rows[0], nil
}

// prefixOf 明文 secret 前 4 位（卡片掩码用；4 个十六进制字符=16 bit，业界通行做法）
func prefixOf(secret string) string {
	if len(secret) < 4 {
		return secret
	}
	return secret[:4]
}

// secretMask 卡片上的掩码：前缀 + ****（与弹层里给出的明文前缀一致，便于核对贴对了没）
func secretMask(prefix string) string {
	if prefix == "" {
		return "****（旧数据，轮换后显示前缀）"
	}
	return prefix + "****"
}

func (s *Service) wrapSourceErr(err error, id int64, system string) error {
	if errors.Is(err, integrationrepo.ErrNotFound) {
		if system != "" {
			return errx.New(errx.CodeIntegrationSourceUnknown, "事件源不存在："+system)
		}
		return errx.New(errx.CodeIntegrationSourceUnknown, "连接不存在：#"+strconv.FormatInt(id, 10))
	}
	return err
}

func (s *Service) audit(ctx context.Context, tenantID int64, operatorID, action, target string, detail map[string]any) {
	if s.opts.Audit == nil {
		return
	}
	_ = s.opts.Audit(ctx, tenantID, operatorID, action, target, detail)
}

// validSystem system 标识：小写字母/数字/中划线，≤32
func validSystem(v string) bool {
	if v == "" || len(v) > 32 {
		return false
	}
	for _, r := range v {
		switch {
		case r >= 'a' && r <= 'z', r >= '0' && r <= '9', r == '-':
		default:
			return false
		}
	}
	return true
}

// hashSecret token 模式只存哈希（明文仅在建源/轮换响应里出现一次）
func hashSecret(secret string) string {
	sum := sha256.Sum256([]byte(secret))
	return hex.EncodeToString(sum[:])
}

// randomSecret 32 字节十六进制
func randomSecret() (string, error) {
	b := make([]byte, 32)
	if _, err := rand.Read(b); err != nil {
		return "", err
	}
	return hex.EncodeToString(b), nil
}

// ── 订阅偏好（D54 §6.3）────────────────────────────────────────────────────

// ListPrefs 列本人系统偏好和当前可见连接的显式覆盖
func (s *Service) ListPrefs(ctx context.Context, tenantID int64, userID string) ([]integrationapi.PrefDTO, error) {
	rows, err := s.repo.ListPrefs(ctx, tenantID, userID)
	if err != nil {
		return nil, err
	}
	out := make([]integrationapi.PrefDTO, 0, len(rows))
	var visible map[int64]string
	for _, p := range rows {
		if p.SourceID != 0 {
			if visible == nil {
				sources, err := s.ListSources(ctx, tenantID, userID)
				if err != nil {
					return nil, err
				}
				visible = make(map[int64]string, len(sources))
				for _, src := range sources {
					visible[src.ID] = src.System
				}
			}
			if visible[p.SourceID] != p.System {
				continue
			}
		}
		out = append(out, integrationapi.PrefDTO{
			SourceID: p.SourceID, System: p.System, Enabled: p.Enabled,
			MutedTypes: nonNilList(p.MutedTypes), MutedScopes: nonNilList(p.MutedScopes),
			TypeStates: nonNilStates(p.TypeStates),
			UpdatedAt:  p.UpdatedAt.Format(time.RFC3339),
		})
	}
	return out, nil
}

// SetPref 写我的偏好（幂等覆盖；muted 列表整表替换，不按项追加）
func (s *Service) SetPref(ctx context.Context, tenantID int64, userID, system string, req integrationapi.SetPrefReq) (*integrationapi.PrefDTO, error) {
	system = strings.ToLower(strings.TrimSpace(system))
	if system == "" {
		return nil, errx.New(errx.CodeBadRequest, "system 必填")
	}
	var sourceID int64
	if req.SourceID != nil {
		sourceID = *req.SourceID
		if sourceID <= 0 {
			return nil, errx.New(errx.CodeBadRequest, "source_id 必须为正整数")
		}
		src, err := s.repo.GetSourceByID(ctx, tenantID, sourceID)
		if err != nil {
			return nil, s.wrapSourceErr(err, sourceID, "")
		}
		if src.CreatorUID != userID && !src.Subscribable && !s.isAdmin(ctx, tenantID, userID) {
			depts, _ := s.deptChain(ctx, tenantID, userID)
			grants, _ := s.repo.ListAudienceGrants(ctx, tenantID, sourceID)
			if !visibleTo(src, userID, depts, acceptedDeptsOf(grants)) {
				return nil, errx.New(errx.CodePermPointDenied, "连接不可见")
			}
		}
		if src.System != system {
			return nil, errx.New(errx.CodeBadRequest, "连接与 system 不匹配")
		}
	}
	states, err := normalizeStates(req.TypeStates)
	if err != nil {
		return nil, err
	}
	pref := &integrationrepo.Pref{
		TenantID: tenantID, UserID: userID, System: system, SourceID: sourceID,
		Enabled: req.Enabled, MutedTypes: normalizeList(req.MutedTypes), MutedScopes: normalizeList(req.MutedScopes),
		TypeStates: states,
		UpdatedAt:  s.opts.Now().UTC(),
	}
	if err := s.repo.UpsertPref(ctx, pref); err != nil {
		return nil, err
	}
	return &integrationapi.PrefDTO{
		SourceID: pref.SourceID, System: pref.System, Enabled: pref.Enabled, MutedTypes: nonNilList(pref.MutedTypes),
		MutedScopes: nonNilList(pref.MutedScopes), TypeStates: nonNilStates(pref.TypeStates),
		UpdatedAt: pref.UpdatedAt.Format(time.RFC3339),
	}, nil
}

// normalizeStates 类型动作表：键须在目录内（目录外键拒收，避免脏键永驻），值须在
// ignore|notify|analyze 内
func normalizeStates(in map[string]string) (map[string]string, error) {
	if len(in) == 0 {
		return map[string]string{}, nil
	}
	out := make(map[string]string, len(in))
	for k, v := range in {
		k = strings.TrimSpace(k)
		if k == "" {
			continue
		}
		if !integrationapi.KnownTypes[k] {
			return nil, errx.New(errx.CodeBadRequest, "未知事件类型: "+k)
		}
		switch v {
		case integrationapi.ActionIgnore, integrationapi.ActionNotify, integrationapi.ActionAnalyze:
		default:
			return nil, errx.New(errx.CodeBadRequest, "事件动作非法："+v)
		}
		out[k] = v
	}
	return out, nil
}

// nonNilStates 空表按 {} 下发（前端「未配置」与「全关」要能区分）
func nonNilStates(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	return m
}

// ListUnbound 管理端：该源下「还没绑账号的人」（按最近命中倒序）
func (s *Service) ListUnbound(ctx context.Context, tenantID int64, userID string, id int64, limit int) ([]integrationapi.UnboundDTO, error) {
	src, err := s.mustManage(ctx, tenantID, userID, id)
	if err != nil {
		return nil, err
	}
	rows, err := s.repo.ListUnbound(ctx, tenantID, src.System, limit)
	if err != nil {
		return nil, err
	}
	out := make([]integrationapi.UnboundDTO, 0, len(rows))
	for _, r := range rows {
		out = append(out, integrationapi.UnboundDTO{
			ExternalID: r.ExternalID, Username: r.Username, Hits: r.Hits,
			LastSeenAt: r.LastSeenAt.Format(time.RFC3339),
		})
	}
	return out, nil
}

// nonNilList 保证 JSON 出 [] 而不是 null（前端直接 .join/.map 会炸）
func nonNilList(in []string) []string {
	if in == nil {
		return []string{}
	}
	return in
}

// normalizeList 去空白/去重/保序（前端可能传逗号分隔的整串）
func normalizeList(in []string) []string {
	seen := map[string]bool{}
	out := make([]string, 0, len(in))
	for _, raw := range in {
		for _, part := range strings.Split(raw, ",") {
			v := strings.TrimSpace(part)
			if v == "" || seen[v] {
				continue
			}
			seen[v] = true
			out = append(out, v)
		}
	}
	return out
}
