package oidc

import (
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"

	"github.com/zitadel/oidc/v3/pkg/op"
)

// 回归：接管 userinfo / end_session 的自有 handler 在转交库之前必须把 issuer 注入请求上下文。
// 库内验 access token、验 id_token_hint 都从上下文取 issuer——漏注入时有效令牌也会被判无效
//（2026-11-30 端到端实测抓出；库内验签需要真实签发的令牌，单测此前走不到）。
func TestWithLibIssuerInjectsIssuer(t *testing.T) {
	mod := newWebTestModule(t)
	got := "<未调用>"
	mod.withLibIssuer(func(_ http.ResponseWriter, r *http.Request) {
		got = op.IssuerFromContext(r.Context())
	}).ServeHTTP(httptest.NewRecorder(), httptest.NewRequest("GET", "/userinfo", nil))
	if got != "https://bbc.example.com/oauth2" {
		t.Fatalf("被包装的 handler 应从上下文读到模块 issuer, got %q", got)
	}
	// 对照：不经包装时上下文里没有 issuer（正是漏注入时的状态）
	got = "<未调用>"
	http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
		got = op.IssuerFromContext(r.Context())
	}).ServeHTTP(httptest.NewRecorder(), httptest.NewRequest("GET", "/userinfo", nil))
	if got != "" {
		t.Fatalf("不经包装时上下文里不应有 issuer, got %q", got)
	}
}

// newWebTestModule 构造带真实 Provider 的模块（不接数据库）——只用于走到库 handler
// 之前就应返回的分支；进入库流程后会触库，不在本文件覆盖范围。
func newWebTestModule(t *testing.T) *Module {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("生成私钥失败: %v", err)
	}
	mod, err := New(nil, nil, "https://bbc.example.com/oauth2", key, "TestBrand", "", 1, nil)
	if err != nil {
		t.Fatalf("构建模块失败: %v", err)
	}
	return mod
}

// 已登出落地页：end_session 的默认落点。此前落点是等待页 /oauth2/wait，不带 id 直接 400。
func TestLoggedOutPage(t *testing.T) {
	rec := httptest.NewRecorder()
	newWebTestModule(t).handleLoggedOut(rec, httptest.NewRequest("GET", "/logged-out", nil))
	if rec.Code != http.StatusOK {
		t.Fatalf("status=%d, want 200; body=%s", rec.Code, rec.Body.String())
	}
	if body := rec.Body.String(); !strings.Contains(body, "已退出 TestBrand 登录") {
		t.Fatalf("落地页应提示已退出登录并带品牌名, body=%s", body)
	}
}

// 登出请求至少带 client_id / id_token_hint 之一：不带任何参数的登出链接意味着任何页面都能
// 把人登出。这些分支在触库之前返回。
func TestEndSessionRequiresClient(t *testing.T) {
	cases := []struct {
		name  string
		query url.Values
	}{
		{"完全无参", url.Values{}},
		{"只带 post_logout_redirect_uri", url.Values{"post_logout_redirect_uri": {"https://app.example.com/"}}},
		{"只带 state", url.Values{"state": {"s1"}}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			rec := httptest.NewRecorder()
			newWebTestModule(t).handleEndSession(rec, httptest.NewRequest("GET", "/end_session?"+c.query.Encode(), nil))
			if rec.Code != http.StatusBadRequest {
				t.Fatalf("status=%d, want 400; body=%s", rec.Code, rec.Body.String())
			}
		})
	}
}

// 登出回跳白名单 = 已登记的回调地址（复用回调白名单，不另设登记项）。库侧按逐字符精确匹配
// 校验 post_logout_redirect_uri；未登记地址必须拒绝——否则任意站点可借登出链接把用户带走。
func TestEndSessionPostLogoutRedirectUsesRedirectWhitelist(t *testing.T) {
	const cb = "https://app.example.com/callback"
	c := clientFromRow(&clientRow{ClientID: "bbc-test", Redirect: []string{cb}})
	if err := op.ValidateEndSessionPostLogoutRedirectURI(cb, c); err != nil {
		t.Fatalf("已登记回调地址应可作登出回跳, err=%v", err)
	}
	if err := op.ValidateEndSessionPostLogoutRedirectURI("https://app.example.com/", c); err == nil {
		t.Fatal("未登记的回跳地址应被拒绝")
	}
	if err := op.ValidateEndSessionPostLogoutRedirectURI("https://evil.example.com/callback", c); err == nil {
		t.Fatal("他人域名不得借登出回跳带走用户")
	}
}

// 回归：end_session 只带 client_id（不带 id_token_hint）是接入指南推荐的形态，库解析不出
// 用户、UserID 为空串——此前空串灌进 uuid 列报 22P02 → 500。无 hint 即无可吊销对象，须静默。
func TestTerminateSessionWithoutUserIsNoop(t *testing.T) {
	// s.db 为 nil：userID 非空才会触库；空 userID 必须在触库前返回，否则 nil 指针 panic
	s := &Storage{}
	if err := s.TerminateSession(context.Background(), "", "bbc-test"); err != nil {
		t.Fatalf("无 id_token_hint 时不应报错: %v", err)
	}
}

// userinfo 前置把关：缺失/伪造的 access token 一律 401（库默认 handler 对缺失令牌的文案与
// 状态不完全一致，且不查吊销——吊销分支需库，另行端到端验证）。这些分支在触库之前返回。
func TestUserinfoRejectsInvalidToken(t *testing.T) {
	do := func(build func(*http.Request)) *httptest.ResponseRecorder {
		req := httptest.NewRequest("GET", "/userinfo", nil)
		build(req)
		rec := httptest.NewRecorder()
		newWebTestModule(t).handleUserinfo(rec, req)
		return rec
	}
	cases := []struct {
		name  string
		build func(*http.Request)
	}{
		{"无 Authorization 头", func(*http.Request) {}},
		{"Bearer 值为空", func(r *http.Request) { r.Header.Set("Authorization", "Bearer ") }},
		{"非 JWT 形态", func(r *http.Request) { r.Header.Set("Authorization", "Bearer not-a-jwt") }},
		{"三段式但未签名的伪造 JWT", func(r *http.Request) {
			r.Header.Set("Authorization", "Bearer eyJhbGciOiJFUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln")
		}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if rec := do(c.build); rec.Code != http.StatusUnauthorized {
				t.Fatalf("status=%d, want 401; body=%s", rec.Code, rec.Body.String())
			}
		})
	}
}

// 等待页的下载引导（2026-12-30）：浏览器无法探测自定义协议是否可用——本机没装桌面端时
// 深链静默无动作，页面只能干等「正在等待桌面端确认」。页面因此常备一行「去官网下载」
// （相对 / = 同入口官网的下载区，白标换域自动跟随），并在发起深链 3s 内页面始终未失焦
// 时升级为醒目提示。锁两处：常驻链接 + 升级脚本判据，防止改版把这条路径删掉。
func TestWaitPageOffersDownloadWhenDesktopMissing(t *testing.T) {
	mod := newWebTestModule(t)
	var buf bytes.Buffer
	data := waitPageData{ID: "req-1", AppName: "测试应用", Code6: "123456",
		BrandName: mod.brandName, Scheme: mod.deepLinkScheme}
	if err := pageTpl.Execute(&buf, data); err != nil {
		t.Fatalf("渲染等待页失败: %v", err)
	}
	body := buf.String()
	for _, want := range []string{
		`id="dl"`,  // 常驻下载入口
		`href="/"`, // 相对根：接入层 location / 即官网
		"去官网下载桌面端",
		"leftPage", // 唤起无响应判据（失焦跟踪）
		"用工号密码登录",  // 兜底路径仍在（下载不是唯一出路）
	} {
		if !strings.Contains(body, want) {
			t.Fatalf("等待页应包含 %q（本机没装桌面端时的下载引导），body=%s", want, body)
		}
	}
}
