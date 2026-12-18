package authservice

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/auth/api"
	"github.com/baobaochat/server/internal/auth/repo"
	"github.com/baobaochat/server/internal/org/api"
	"github.com/baobaochat/server/internal/org/repo"
	"github.com/baobaochat/server/internal/platform/agentjwt"
	"github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
)

// sha256Hex 与实现同算法的测试辅助
func sha256Hex(s string) string {
	h := sha256.Sum256([]byte(s))
	return hex.EncodeToString(h[:])
}

// PBKDF2-HMAC-SHA256 标准测试向量（RFC 7914 §11）
func TestPBKDF2Vectors(t *testing.T) {
	cases := []struct {
		pw     string
		salt   string
		iter   int
		keyLen int
		want   string
	}{
		{"password", "salt", 1, 32, "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"},
		{"password", "salt", 2, 32, "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"},
		{"password", "salt", 4096, 32, "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"},
	}
	for _, c := range cases {
		got := pbkdf2SHA256([]byte(c.pw), []byte(c.salt), c.iter, c.keyLen)
		if hex.EncodeToString(got) != c.want {
			t.Fatalf("iter=%d: %s != %s", c.iter, hex.EncodeToString(got), c.want)
		}
	}
}

func TestPasswordHashVerify(t *testing.T) {
	h, err := hashWithIter("s3cret!", 1000)
	if err != nil {
		t.Fatal(err)
	}
	if !VerifyPassword(h, "s3cret!") {
		t.Fatal("正确口令应通过")
	}
	if VerifyPassword(h, "wrong") {
		t.Fatal("错误口令应拒绝")
	}
	// 破损哈希不 panic、一律拒绝
	for _, bad := range []string{"", "x", "pbkdf2-sha256$abc$", "argon2id$1$xx$yy", "pbkdf2-sha256$1000$!!$??"} {
		if VerifyPassword(bad, "s3cret!") {
			t.Fatalf("非法哈希应拒绝: %q", bad)
		}
	}
}

// ---- 测试脚手架 ----

type fixture struct {
	svc           *Service
	signer        *authjwt.Signer
	agentSigner   *agentjwt.Issuer   // agent 票签发（D38 批2：ES256）
	agentVerifier *agentjwt.Verifier // agent 票验签（测试断言用）
	org           *orgrepo.Memory
	tokens        *authrepo.Memory
	now           func() time.Time
	aliceID, bobID string // CreateUser 现生成 UUIDv7，断言引用随fixture捕获
}

func newFixture(t *testing.T, mutate func(o *Options)) *fixture {
	t.Helper()
	base := time.Unix(1760000000, 0)
	cur := base
	now := func() time.Time { return cur }
	orgMem := orgrepo.NewMemory()
	hash, err := hashWithIter("right-pass", 1000)
	if err != nil {
		t.Fatal(err)
	}
	u1, err := orgMem.CreateUser(context.Background(), orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "alice",
		DisplayName: "Alice", Email: "alice@bbc.io", PasswordHash: hash,
		Status: orgapi.UserStatusActive,
		Scopes: []string{"im:message:send", "im:group:create", "agent:session:use"},
	})
	if err != nil {
		t.Fatal(err)
	}
	u2, err := orgMem.CreateUser(context.Background(), orgapi.User{
		TenantID: 1, EmployeeNo: "bob", DisplayName: "Bob", PasswordHash: hash,
		Status: orgapi.UserStatusDisabled, Scopes: []string{"im:message:send"},
	})
	if err != nil {
		t.Fatal(err)
	}

	signer := authjwt.NewSigner([]byte("0123456789abcdef0123456789abcdef"))
	signer.SetClock(now) // 签发与校验共用同一假时钟
	tokMem := authrepo.NewMemory()

	// agent 票签发/验签（D38 批2）：随机 P-256 + 同一假时钟；测试 issuer 固定测试域
	agentKey, err := agentjwt.GenDevKey()
	if err != nil {
		t.Fatal(err)
	}
	agentSigner := agentjwt.NewIssuerWithKey("https://bbc.test/oauth2", agentKey)
	agentSigner.SetClock(now)
	agentVerifier := agentjwt.NewVerifierWithKey("https://bbc.test/oauth2", agentKey)
	agentVerifier.SetClock(now)

	opts := Options{Now: now, AgentSigner: agentSigner,
		UserSetPassword: func(ctx context.Context, tenantID int64, userID string, hash string) error {
			return orgMem.SetPassword(ctx, tenantID, userID, hash)
		},
		// 自助注销标记通道统一注入（2026-12-19 批3；开关闭包由各测试经 mutate 补）
		SelfCancelMarkPending: func(ctx context.Context, tenantID int64, userID string, at time.Time) error {
			return orgMem.SetPendingCancel(ctx, tenantID, userID, at)
		}}
	if mutate != nil {
		mutate(&opts)
	}
	opts.fillDefaults()
	svc := New(opts, orgMem, tokMem, tokMem, tokMem, signer)
	return &fixture{svc: svc, signer: signer, agentSigner: agentSigner, agentVerifier: agentVerifier,
		org: orgMem, tokens: tokMem, now: now, aliceID: u1.ID, bobID: u2.ID}
}

func loginReq() authapi.LoginReq {
	return authapi.LoginReq{TenantID: 1, Username: "alice", Password: "right-pass",
		DID: "did-1", DeviceName: "MacBook", OS: "darwin"}
}

func TestLoginSuccess(t *testing.T) {
	f := newFixture(t, nil)
	pair, err := f.svc.Login(context.Background(), loginReq())
	if err != nil {
		t.Fatalf("Login: %v", err)
	}
	if pair.AccessToken == "" || pair.RefreshToken == "" || pair.AccessToken == pair.RefreshToken {
		t.Fatal("令牌对不完整")
	}
	claims, err := f.signer.Parse(pair.AccessToken)
	if err != nil {
		t.Fatalf("access 应可解析: %v", err)
	}
	if claims.Subject != f.aliceID || claims.TenantID != 1 || claims.DeviceID != "did-1" { // uid=UUIDv7，随 fixture 捕获
		t.Fatalf("claims 不符: %+v", claims)
	}
	if len(claims.Scope) != 3 {
		t.Fatalf("scope 应为用户权限摘要: %v", claims.Scope)
	}
}

// 表驱动：登录失败路径
func TestLoginFailures(t *testing.T) {
	cases := []struct {
		name     string
		mutate   func(o *Options)
		req      func() authapi.LoginReq
		wantCode errx.Code
	}{
		{
			"未知用户（防枚举→1001）", nil,
			func() authapi.LoginReq { r := loginReq(); r.Username = "nobody"; return r },
			errx.CodeAuthPasswordWrong,
		},
		{
			"禁用用户", nil,
			func() authapi.LoginReq { r := loginReq(); r.Username = "bob"; return r },
			errx.CodeUserDisabled,
		},
		{
			"口令错误", nil,
			func() authapi.LoginReq { r := loginReq(); r.Password = "wrong"; return r },
			errx.CodeAuthPasswordWrong,
		},
		// 注：原"缺 did→9001"用例已随 web 端免 did 登录（兜底设备号）移除——见 Login 内注释
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := newFixture(t, c.mutate)
			_, err := f.svc.Login(context.Background(), c.req())
			e := errx.From(err)
			if e.Code != c.wantCode {
				t.Fatalf("code=%d(%s) want=%d", e.Code, e.Msg, c.wantCode)
			}
		})
	}
}

func TestLoginLockout(t *testing.T) {
	f := newFixture(t, func(o *Options) { o.MaxLoginFails = 3; o.LockTTL = 10 * time.Minute })
	bad := loginReq()
	bad.Password = "wrong"

	// 两次失败：1001 且剩余次数递减
	for i, wantRemaining := range []int{2, 1} {
		_, err := f.svc.Login(context.Background(), bad)
		e := errx.From(err)
		if e.Code != errx.CodeAuthPasswordWrong {
			t.Fatalf("第 %d 次: code=%d", i+1, e.Code)
		}
		if d, ok := e.Details.(map[string]int); !ok || d["remaining_attempts"] != wantRemaining {
			t.Fatalf("剩余次数不符: %+v", e.Details)
		}
	}
	// 第三次触发锁定：1007
	if _, err := f.svc.Login(context.Background(), bad); errx.From(err).Code != errx.CodeAuthLoginLocked {
		t.Fatalf("应锁定: %v", err)
	}
	// 锁定期内即使口令正确也 1007
	if _, err := f.svc.Login(context.Background(), loginReq()); errx.From(err).Code != errx.CodeAuthLoginLocked {
		t.Fatalf("锁定期应拒绝: %v", err)
	}
}

// 一次性轮换链：旧值重放 → 全设备下线（03 篇 §2.2 核心不变量）
func TestRefreshRotationChain(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()
	p1, err := f.svc.Login(ctx, loginReq())
	if err != nil {
		t.Fatal(err)
	}
	p2, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p1.RefreshToken, DID: "did-1"})
	if err != nil {
		t.Fatalf("首次刷新: %v", err)
	}
	// rotated_from 链：新 token 指向旧 token
	rt2, _ := f.tokens.FindByTokenHash(ctx, sha256Hex(p2.RefreshToken))
	if rt2 == nil || rt2.RotatedFrom == nil {
		t.Fatal("轮换链断裂：rotated_from 为空")
	}
	old, _ := f.tokens.FindByTokenHash(ctx, sha256Hex(p1.RefreshToken))
	if old == nil || *rt2.RotatedFrom != old.ID {
		t.Fatal("rotated_from 未指向旧 token")
	}
	// 旧值重放：1004 + 全设备吊销
	if _, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p1.RefreshToken, DID: "did-1"}); errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("重放应 1004: %v", err)
	}
	// 连坐：重放后新 token 也已被吊销
	if _, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p2.RefreshToken, DID: "did-1"}); errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("重放后全设备应下线: %v", err)
	}
}

func TestRefreshWrongDevice(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()
	p1, _ := f.svc.Login(ctx, loginReq())
	if _, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p1.RefreshToken, DID: "did-other"}); errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("设备不匹配应 1004: %v", err)
	}
}

// 单设备在线（产品拍板：一个账号同一时间只有一台设备在线）：B 设备登录后 A 设备的 refresh
// 被吊销、WS 被踢（回调带保留设备）；同设备重复登录不动旧 token；吊销先于踢线
func TestLoginSingleDevice(t *testing.T) {
	type kick struct{ uid, keepDID string }
	var kicks []kick
	f := newFixture(t, func(o *Options) {
		o.KickOtherDevices = func(userID, keepDID string) int {
			kicks = append(kicks, kick{userID, keepDID})
			return 1
		}
	})
	ctx := context.Background()
	a := loginReq() // did-1
	b := loginReq()
	b.DID = "did-2"
	pa, err := f.svc.Login(ctx, a)
	if err != nil {
		t.Fatal(err)
	}
	pb, err := f.svc.Login(ctx, b) // 其它设备登录 → did-1 下线
	if err != nil {
		t.Fatal(err)
	}
	pc, err := f.svc.Login(ctx, b) // 同设备重复登录 → did-2 两条 token 都保留
	if err != nil {
		t.Fatal(err)
	}
	if len(kicks) != 3 || kicks[0] != (kick{f.aliceID, "did-1"}) || kicks[1] != (kick{f.aliceID, "did-2"}) || kicks[2] != (kick{f.aliceID, "did-2"}) {
		t.Fatalf("每次登录都应踢「保留设备之外」的连接: %+v", kicks)
	}
	// A 设备：refresh 已吊销（1004）
	if _, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: pa.RefreshToken, DID: "did-1"}); errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("被踢设备的 refresh 应 1004: %v", err)
	}
	// B 设备：两条 token 都照常轮换
	for i, p := range []*authapi.TokenPair{pb, pc} {
		if _, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p.RefreshToken, DID: "did-2"}); err != nil {
			t.Fatalf("同设备 token %d 不应受影响: %v", i, err)
		}
	}
	// 设备会话查询：did-2 有 active token、did-1 没有（网关 WS 闸的依据）
	devA, _ := f.tokens.FindByDID(ctx, f.aliceID, "did-1")
	devB, _ := f.tokens.FindByDID(ctx, f.aliceID, "did-2")
	if ok, _ := f.tokens.HasActiveForDevice(ctx, f.aliceID, devA.ID); ok {
		t.Fatal("did-1 不应再有活跃会话")
	}
	if ok, _ := f.tokens.HasActiveForDevice(ctx, f.aliceID, devB.ID); !ok {
		t.Fatal("did-2 应仍有活跃会话")
	}
}

func TestLogout(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()
	p1, _ := f.svc.Login(ctx, loginReq())
	if err := f.svc.Logout(ctx, f.aliceID, "did-1", false); err != nil {
		t.Fatal(err)
	}
	if _, err := f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p1.RefreshToken, DID: "did-1"}); errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("登出后刷新应 1004: %v", err)
	}
}

// OBO 批量签发（D38 §3.3）：act 声明/子集放行/缺省全量/保留名受众/票据代同 TTL
func TestIssueOBO(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()

	tickets, err := f.svc.IssueOBO(ctx, f.aliceID, authapi.OBOReq{
		AgentSessionID: "as-77",
		Audiences: []authapi.OBOTarget{
			{Audience: "https://oa.company.internal/mcp", Scope: []string{"im:message:send"}},
			{Audience: agentjwt.AudCorp}, // scope 缺省=用户权限全量（拍板 4）
			{Audience: "http://phebs.internal:30700/api/mcp"}, // 2026-11-26 拍板修订：http 目的地放行（内网明文为主流形态）
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(tickets) != 3 {
		t.Fatalf("应逐受众三张票: %d", len(tickets))
	}

	// 票3（内网 http 受众）：同批可签（修订后格式闸放行）
	if tickets[2].Audience != "http://phebs.internal:30700/api/mcp" {
		t.Fatalf("http 受众票缺失: %+v", tickets[2])
	}
	if _, err := f.agentVerifier.Verify(tickets[2].Token, "http://phebs.internal:30700/api/mcp"); err != nil {
		t.Fatal(err)
	}

	// 票1（生态受众）：验签→act/子集/sub；audience 字段保真
	c1, err := f.agentVerifier.Verify(tickets[0].Token, "https://oa.company.internal/mcp")
	if err != nil {
		t.Fatal(err)
	}
	if !c1.IsOBO() || c1.Actor.AgentSessionID != "as-77" {
		t.Fatalf("act 声明缺失: %+v", c1)
	}
	if len(c1.Scope) != 1 || c1.Scope[0] != "im:message:send" {
		t.Fatalf("OBO scope 应为申请子集: %v", c1.Scope)
	}
	if c1.Subject != f.aliceID {
		t.Fatalf("sub 必须是用户本人: %s", c1.Subject)
	}
	if tickets[0].Audience != "https://oa.company.internal/mcp" || tickets[0].Exp != c1.ExpiresAt {
		t.Fatalf("票元数据失真: %+v", tickets[0])
	}

	// 票2（保留名受众）：缺省全量（alice=3 权限点）
	c2, err := f.agentVerifier.Verify(tickets[1].Token, agentjwt.AudCorp)
	if err != nil {
		t.Fatal(err)
	}
	if len(c2.Scope) != 3 {
		t.Fatalf("缺省 scope 应为用户全量(3): %v", c2.Scope)
	}

	// 票据代：同批同 TTL（齐进齐出，D38 拍板 9）
	if tickets[0].Exp != tickets[1].Exp {
		t.Fatalf("同批票应同 TTL: %d vs %d", tickets[0].Exp, tickets[1].Exp)
	}
}

func TestIssueOBOFailures(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()

	many := make([]authapi.OBOTarget, agentjwt.MaxAudiences+1)
	for i := range many {
		many[i] = authapi.OBOTarget{Audience: "https://x" + itoa(i) + ".internal/mcp"}
	}
	cases := []struct {
		name     string
		uid      string
		req      authapi.OBOReq
		wantCode errx.Code
	}{
		{"scope 超集", f.aliceID, authapi.OBOReq{AgentSessionID: "a", Audiences: []authapi.OBOTarget{
			{Audience: "https://oa.internal/mcp", Scope: []string{"admin:org:manage"}}}}, errx.CodeAuthOBOScopeExceeded},
		{"缺会话 ID", f.aliceID, authapi.OBOReq{Audiences: []authapi.OBOTarget{{Audience: agentjwt.AudCorp}}}, errx.CodeBadRequest},
		{"缺 audiences", f.aliceID, authapi.OBOReq{AgentSessionID: "a"}, errx.CodeBadRequest},
		{"audience ftp 拒", f.aliceID, authapi.OBOReq{AgentSessionID: "a", Audiences: []authapi.OBOTarget{
			{Audience: "ftp://oa.internal/mcp"}}}, errx.CodeAuthAudienceInvalid},
		{"audience 非保留名字串拒", f.aliceID, authapi.OBOReq{AgentSessionID: "a", Audiences: []authapi.OBOTarget{
			{Audience: "corp"}}}, errx.CodeAuthAudienceInvalid},
		{"audience 重复拒", f.aliceID, authapi.OBOReq{AgentSessionID: "a", Audiences: []authapi.OBOTarget{
			{Audience: agentjwt.AudCorp}, {Audience: agentjwt.AudCorp}}}, errx.CodeAuthAudienceInvalid},
		{"audience 超上限拒", f.aliceID, authapi.OBOReq{AgentSessionID: "a", Audiences: many}, errx.CodeAuthAudienceInvalid},
		{"用户不存在", "no-such-user", authapi.OBOReq{AgentSessionID: "a", Audiences: []authapi.OBOTarget{{Audience: agentjwt.AudCorp}}}, errx.CodeNotFound},
		{"用户禁用", f.bobID, authapi.OBOReq{AgentSessionID: "a", Audiences: []authapi.OBOTarget{{Audience: agentjwt.AudCorp}}}, errx.CodeUserDisabled},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			_, err := f.svc.IssueOBO(ctx, c.uid, c.req)
			if errx.From(err).Code != c.wantCode {
				t.Fatalf("code=%d(%v) want=%d", errx.From(err).Code, err, c.wantCode)
			}
		})
	}
}

func TestVerify(t *testing.T) {
	f := newFixture(t, nil)
	pair, _ := f.svc.Login(context.Background(), loginReq())
	if _, err := f.svc.Verify(context.Background(), pair.AccessToken); err != nil {
		t.Fatalf("Verify: %v", err)
	}
	if _, err := f.svc.Verify(context.Background(), "junk"); err == nil {
		t.Fatal("垃圾令牌应拒绝")
	}
}

// OBO 平台总闸（D9）：killswitch on → 1013 拒签；off 正常
func TestIssueOBOKillswitch(t *testing.T) {
	kill := false
	f := newFixture(t, func(o *Options) {
		o.AgentKillOn = func() bool { return kill }
	})
	ctx := context.Background()

	kill = true
	if _, err := f.svc.IssueOBO(ctx, f.aliceID, authapi.OBOReq{AgentSessionID: "as-k",
		Audiences: []authapi.OBOTarget{{Audience: agentjwt.AudCorp}}}); errx.From(err).Code != errx.CodeAuthOBOKillswitch {
		t.Fatalf("总闸 on 应 1013: %v", err)
	}
	kill = false
	if _, err := f.svc.IssueOBO(ctx, f.aliceID, authapi.OBOReq{AgentSessionID: "as-k",
		Audiences: []authapi.OBOTarget{{Audience: agentjwt.AudCorp}}}); err != nil {
		t.Fatalf("总闸 off 应正常签发: %v", err)
	}
}

// itoa 测试辅助（fmt 足够但避免为它引入；n<1000）
func itoa(n int) string {
	if n == 0 {
		return "0"
	}
	var b [8]byte
	i := len(b)
	for n > 0 {
		i--
		b[i] = byte('0' + n%10)
		n /= 10
	}
	return string(b[i:])
}

// TestChangePassword D11：旧密码错 1001/规则校验/成功清 must_change
func TestChangePassword(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()

	// alice 初始密码 right-pass（fixture 种子；uid=UUIDv7 随 fixture 捕获）
	// 旧密码错 → 1001
	if err := f.svc.ChangePassword(ctx, 1, f.aliceID, "wrong", "NewPass123"); errx.From(err).Code != errx.CodeAuthPasswordWrong {
		t.Fatalf("旧密码错应 1001: %v", err)
	}
	// 规则：短密码 9001
	if err := f.svc.ChangePassword(ctx, 1, f.aliceID, "right-pass", "Ab1"); errx.From(err).Code != errx.CodeBadRequest {
		t.Fatalf("短密码应 9001: %v", err)
	}
	// 规则：与旧相同 9001
	if err := f.svc.ChangePassword(ctx, 1, f.aliceID, "right-pass", "right-pass"); errx.From(err).Code != errx.CodeBadRequest {
		t.Fatalf("同旧密码应 9001: %v", err)
	}
	// 成功：改密后新密码可登录、旧密码不可
	if err := f.svc.ChangePassword(ctx, 1, f.aliceID, "right-pass", "NewPass123"); err != nil {
		t.Fatalf("改密: %v", err)
	}
	if _, err := f.svc.Login(ctx, authapi.LoginReq{TenantID: 1, Username: "alice", Password: "right-pass"}); err == nil {
		t.Fatal("旧密码不应再可登录")
	}
	pair, err := f.svc.Login(ctx, authapi.LoginReq{TenantID: 1, Username: "alice", Password: "NewPass123"})
	if err != nil {
		t.Fatalf("新密码登录: %v", err)
	}
	_ = pair
}

// 已注销用户（status=3）refresh 拒 2008（2026-12-19 用户删除功能：区别于禁用 2005）
func TestRefreshDeletedUser(t *testing.T) {
	f := newFixture(t, nil)
	ctx := context.Background()
	p1, err := f.svc.Login(ctx, loginReq())
	if err != nil {
		t.Fatal(err)
	}
	if err := f.org.SetUserStatus(ctx, f.aliceID, orgapi.UserStatusDeleted); err != nil {
		t.Fatal(err)
	}
	_, err = f.svc.Refresh(ctx, authapi.RefreshReq{RefreshToken: p1.RefreshToken, DID: "did-1"})
	if errx.From(err).Code != errx.CodeUserDeleted {
		t.Fatalf("已注销应 2008: code=%d msg=%s", errx.From(err).Code, errx.From(err).Msg)
	}
}

// ── 自助注销（2026-12-19 批3：开关默认关 + 冷静期；期内登录=撤销）──

// selfCancelFixture 开关注入（mutate 在 newFixture 的 Options 上追加自助注销闭包）
func selfCancelOpts(enabled bool, cooldown time.Duration) func(o *Options) {
	return func(o *Options) {
		o.SelfCancelEnabled = func() bool { return enabled }
		o.SelfCancelCooldown = cooldown
	}
}

func TestSelfCancelDisabled(t *testing.T) {
	f := newFixture(t, selfCancelOpts(false, 48*time.Hour))
	err := f.svc.SelfCancel(context.Background(), 1, f.aliceID, "right-pass")
	if errx.From(err).Code != errx.CodeBadRequest {
		t.Fatalf("开关关闭应拒: %v", err)
	}
}

func TestSelfCancelFlow(t *testing.T) {
	f := newFixture(t, selfCancelOpts(true, 48*time.Hour))
	// 口令错 → 1001
	if errx.From(f.svc.SelfCancel(context.Background(), 1, f.aliceID, "wrong")).Code != errx.CodeAuthPasswordWrong {
		t.Fatal("口令错应 1001")
	}
	// 正常提交：挂冷静期 + active 保持（GetUserByLogin 仍可命中=冷静期内可登录撤销）
	if err := f.svc.SelfCancel(context.Background(), 1, f.aliceID, "right-pass"); err != nil {
		t.Fatalf("提交失败: %v", err)
	}
	u, err := f.org.GetUser(context.Background(), f.aliceID)
	if err != nil || u.Status != orgapi.UserStatusActive || u.PendingCancelAt.IsZero() {
		t.Fatalf("应 active+冷静期标记: %+v err=%v", u, err)
	}
	// 冷静期内登录=撤销注销（标记清零、照常签发）
	pair, err := f.svc.Login(context.Background(), loginReq())
	if err != nil {
		t.Fatalf("冷静期内登录应成功: %v", err)
	}
	if pair.User == nil || pair.User.UID != f.aliceID {
		t.Fatal("应签发给本人")
	}
	u, _ = f.org.GetUser(context.Background(), f.aliceID)
	if !u.PendingCancelAt.IsZero() {
		t.Fatalf("登录应撤销冷静期标记: %+v", u)
	}
	// 恢复后再提交、时间推过冷静期 → Login 不得再命中（到期扫描已转终态语义下
	// 这里直接验证 Expire 语义：手动把标记拨到过去再扫）
	if err := f.svc.SelfCancel(context.Background(), 1, f.aliceID, "right-pass"); err != nil {
		t.Fatal(err)
	}
	if err := f.org.SetPendingCancel(context.Background(), 1, f.aliceID, f.now().Add(-time.Minute)); err != nil {
		t.Fatal(err)
	}
	expired, err := f.org.ExpirePendingCancels(context.Background())
	if err != nil || len(expired) != 1 || expired[0] != f.aliceID {
		t.Fatalf("到期应转终态: %v %v", expired, err)
	}
	u, _ = f.org.GetUser(context.Background(), f.aliceID)
	if u.Status != orgapi.UserStatusDeleted || u.PasswordHash != "" {
		t.Fatalf("终态+凭证擦除: %+v", u)
	}
	if _, err := f.svc.Login(context.Background(), loginReq()); errx.From(err).Code != errx.CodeAuthPasswordWrong {
		t.Fatalf("终态后登录应不可命中（工号已释放）: %v", err)
	}
}
