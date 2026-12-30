//go:build pg

// oidc 存储层 PG 冒烟（build tag `pg`，默认 go test 不编译）。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:test@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/oidc/ -run TestPGOIDCStorageSmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库：client 名带纳秒后缀防多代理互踩，
// 结束只删本轮行。核心目的：2026-11-30 用户 id 切 uuid 后，真库过一遍六表 uuid 列
// SQL（oidc_client.created_by、auth_request/grant/refresh_token/access_token/
// web_session.user_id）——auth 依赖用内存实现，不落 users 表。
package oidc

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"strconv"
	"testing"
	"time"

	"github.com/zitadel/oidc/v3/pkg/oidc"

	authrepo "github.com/baobaochat/server/internal/auth/repo"
	authservice "github.com/baobaochat/server/internal/auth/service"
	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	authjwt "github.com/baobaochat/server/internal/platform/authjwt"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGOIDCStorageSmoke(t *testing.T) {
	dsn := os.Getenv("BBC_PG_TEST_DSN")
	if dsn == "" {
		t.Skip("BBC_PG_TEST_DSN 未设置，跳过 PG 集成测试")
	}
	ctx := context.Background()
	pool, err := bbcpg.New(ctx, dsn)
	if err != nil {
		t.Fatalf("建池: %v", err)
	}
	t.Cleanup(pool.Close)
	if err := bbcpg.Migrate(ctx, pool); err != nil {
		t.Fatalf("迁移（应含 oidc 六表）: %v", err)
	}
	sfx := strconv.FormatInt(time.Now().UnixNano(), 10)

	// auth 依赖=内存实现（orgrepo/authrepo Memory；存储层只消费 UserByID/
	// EffectiveScopesForUser 两个读面），org=nil 跳过组织 claims 面
	orgR := orgrepo.NewMemory()
	memAuth := authrepo.NewMemory()
	authSvc := authservice.New(authservice.Options{
		AccessTTL: 15 * time.Minute, RefreshTTL: 24 * time.Hour, OBOTTL: 15 * time.Minute,
	}, orgR, memAuth, memAuth, memAuth, authjwt.NewSigner([]byte("pg-smoke-oidc-secret-0123456789abcdef")))
	smokeUser, err := orgR.CreateUser(ctx, orgapi.User{
		TenantID: 1, EmployeeNo: "pgsmoke-oidc-" + sfx, DisplayName: "PGSmoke",
		Status: orgapi.UserStatusActive,
	})
	if err != nil {
		t.Fatalf("内存建用户: %v", err)
	}
	uid := smokeUser.ID // 用户 uid（uuid 串，2026-11-30 改型）

	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatalf("生成签名私钥: %v", err)
	}
	mod, err := New(pool, authSvc, "http://pgsmoke.local", key, "", "", 1, nil)
	if err != nil {
		t.Fatalf("装配 OIDC 模块: %v", err)
	}
	st := mod.storage

	t.Cleanup(func() { // 只删本轮行（client 名含纳秒 sfx、user uuid 唯一）
		_, _ = pool.Exec(ctx, `DELETE FROM oidc_access_token WHERE user_id=$1 OR client_id IN (SELECT client_id FROM oidc_client WHERE name LIKE $2)`, uid, "pgsmoke-oidc-"+sfx+"%")
		_, _ = pool.Exec(ctx, `DELETE FROM oidc_refresh_token WHERE user_id=$1 OR client_id IN (SELECT client_id FROM oidc_client WHERE name LIKE $2)`, uid, "pgsmoke-oidc-"+sfx+"%")
		_, _ = pool.Exec(ctx, `DELETE FROM oidc_grant WHERE user_id=$1 OR client_id IN (SELECT client_id FROM oidc_client WHERE name LIKE $2)`, uid, "pgsmoke-oidc-"+sfx+"%")
		_, _ = pool.Exec(ctx, `DELETE FROM oidc_auth_request WHERE user_id=$1 OR client_id IN (SELECT client_id FROM oidc_client WHERE name LIKE $2)`, uid, "pgsmoke-oidc-"+sfx+"%")
		_, _ = pool.Exec(ctx, `DELETE FROM oidc_web_session WHERE user_id=$1`, uid)
		_, _ = pool.Exec(ctx, `DELETE FROM oidc_client WHERE name LIKE $1`, "pgsmoke-oidc-"+sfx+"%")
	})

	// ① 应用登记（created_by=uuid 形态直通 oidc_client.created_by）→ 列表/读回/编辑。
	// 名字统一以 pgsmoke-oidc-<sfx>- 开头：updateClient 改名后 cleanup 的 LIKE 前缀仍能命中
	req := httptest.NewRequest("POST", "/api/v1/admin/oidc/clients", nil)
	created, err := st.createClient(req, "pgsmoke-oidc-"+sfx+"-app",
		[]string{"http://localhost:18080/callback"}, []string{"openid", "profile"}, uid)
	if err != nil || created.ClientID == "" || created.Status != "active" {
		t.Fatalf("createClient: %v %+v", err, created)
	}
	inList := false
	for _, c := range st.listClients(req) {
		if c.ID == created.ID && c.Status == "active" {
			inList = true
		}
	}
	if !inList {
		t.Fatal("listClients 缺新建应用")
	}
	if cl, err := st.GetClientByClientID(ctx, created.ClientID); err != nil || cl.GetID() != created.ClientID {
		t.Fatalf("GetClientByClientID: %v", err)
	}
	if updated, err := st.updateClient(req, created.ID, "pgsmoke-oidc-"+sfx+"-app2",
		[]string{"http://localhost:18080/callback2"},
		[]string{"openid", "profile", "offline_access"}); err != nil || updated.Name != "pgsmoke-oidc-"+sfx+"-app2" {
		t.Fatalf("updateClient: %v %+v", err, updated)
	}

	// ② 授权请求落库（oidc_auth_request pending，snapshot JSONB）
	authReq := &oidc.AuthRequest{
		ClientID:            created.ClientID,
		RedirectURI:         "http://localhost:18080/callback2",
		State:               "pgsmoke-state",
		Nonce:               "pgsmoke-nonce-" + sfx,
		ResponseType:        oidc.ResponseTypeCode,
		Scopes:              oidc.SpaceDelimitedArray{"openid", "profile", "offline_access"},
		CodeChallenge:       "pgsmoke-challenge",
		CodeChallengeMethod: oidc.CodeChallengeMethodS256,
	}
	ar, err := st.CreateAuthRequest(ctx, authReq, uid)
	if err != nil {
		t.Fatalf("CreateAuthRequest: %v", err)
	}
	arID := ar.GetID()

	// ③ approve 链（completeAuthRequest）：user_id=uuid 形态落 oidc_auth_request.user_id；
	// approved_at 回填后授权码才在时效内（生产序：认领→签码）
	if err := st.completeAuthRequest(ctx, arID, "not-a-uuid", []string{"pwd"}); err == nil {
		t.Fatal("非 uuid sub 应被 validUID 拒（2026-11-30 改型守卫）")
	}
	if err := st.completeAuthRequest(ctx, arID, uid, []string{"pwd"}); err != nil {
		t.Fatalf("completeAuthRequest: %v", err)
	}
	code := "pgsmoke-code-" + sfx
	if err := st.SaveAuthCode(ctx, arID, code); err != nil {
		t.Fatalf("SaveAuthCode: %v", err)
	}
	byCode, err := st.AuthRequestByCode(ctx, code)
	if err != nil || byCode.GetID() != arID {
		t.Fatalf("AuthRequestByCode: %v", err)
	}
	var gotUID string
	if err := pool.QueryRow(ctx, `SELECT user_id::text FROM oidc_auth_request WHERE id=$1`, arID).
		Scan(&gotUID); err != nil || gotUID != uid {
		t.Fatalf("auth_request.user_id uuid 落库: %v %q", err, gotUID)
	}
	ar2, err := st.AuthRequestByID(ctx, arID)
	if err != nil {
		t.Fatalf("AuthRequestByID: %v", err)
	}
	if !ar2.Done() || ar2.GetSubject() != uid {
		t.Fatalf("approve 后应 done+sub 回填: done=%v sub=%q", ar2.Done(), ar2.GetSubject())
	}

	// ④ grant 落库 + UK upsert（uk_oidc_grant(user_id, client_id)）
	var grants int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM oidc_grant WHERE user_id=$1 AND client_id=$2`,
		uid, created.ClientID).Scan(&grants); err != nil || grants != 1 {
		t.Fatalf("grant 应恰 1 行: %v %d", err, grants)
	}

	// ⑤ 授权码首签：refresh+access INSERT（user_id uuid 列）
	accessID, refreshValue, exp, err := st.CreateAccessAndRefreshTokens(ctx, ar2.(*authRequest), "")
	if err != nil || accessID == "" || refreshValue == "" || !exp.After(time.Now()) {
		t.Fatalf("首签: %v access=%q refresh=%q", err, accessID, refreshValue)
	}
	var refID int64
	var refUID, refStatus string
	if err := pool.QueryRow(ctx,
		`SELECT id, user_id::text, status FROM oidc_refresh_token WHERE token_hash=$1`,
		sha256hex(refreshValue)).Scan(&refID, &refUID, &refStatus); err != nil || refUID != uid || refStatus != "active" {
		t.Fatalf("refresh 行: %v uid=%q status=%q", err, refUID, refStatus)
	}
	var accUID string
	var accRevoked bool
	if err := pool.QueryRow(ctx,
		`SELECT user_id::text, revoked FROM oidc_access_token WHERE id=$1`,
		accessID).Scan(&accUID, &accRevoked); err != nil || accUID != uid || accRevoked {
		t.Fatalf("access 行: %v uid=%q revoked=%v", err, accUID, accRevoked)
	}
	// 首签路径也 upsert grant → UK 生效仍 1 行
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM oidc_grant WHERE user_id=$1 AND client_id=$2`,
		uid, created.ClientID).Scan(&grants); err != nil || grants != 1 {
		t.Fatalf("grant upsert 后应仍 1 行: %v %d", err, grants)
	}

	// ⑥ refresh 轮换（一次性）+ GetRefreshTokenInfo
	if gotUser, gotID, err := st.GetRefreshTokenInfo(ctx, created.ClientID, refreshValue); err != nil ||
		gotUser != uid || gotID != strconv.FormatInt(refID, 10) {
		t.Fatalf("GetRefreshTokenInfo: %v %q %q", err, gotUser, gotID)
	}
	rr, err := st.TokenRequestByRefreshToken(ctx, refreshValue)
	if err != nil {
		t.Fatalf("TokenRequestByRefreshToken: %v", err)
	}
	if _, newRefresh, _, err := st.CreateAccessAndRefreshTokens(ctx, rr, refreshValue); err != nil ||
		newRefresh == "" || newRefresh == refreshValue {
		t.Fatalf("refresh 轮换: %v", err)
	}
	if err := pool.QueryRow(ctx, `SELECT status FROM oidc_refresh_token WHERE id=$1`, refID).
		Scan(&refStatus); err != nil || refStatus != "rotated" {
		t.Fatalf("旧 refresh 应 rotated: %v %q", err, refStatus)
	}
	if err := pool.QueryRow(ctx,
		`SELECT user_id::text FROM oidc_refresh_token WHERE token_hash=$1 AND status='active'`,
		sha256hex(refreshValue)).Scan(&refUID); err == nil {
		t.Fatalf("旧 refresh 值不应再命中 active 行: uid=%q", refUID)
	}

	// ⑦ web 会话落库 + 按 token 读回（hash 侧比对）+ end
	sess, err := st.createWebSession(ctx, uid, "pgsmoke-agent", "127.0.0.1")
	if err != nil || sess == "" {
		t.Fatalf("createWebSession: %v", err)
	}
	if got := st.webSessionUser(ctx, sess); got != uid {
		t.Fatalf("webSessionUser 读回: %q", got)
	}
	if got := st.webSessionUser(ctx, "bogus-token-"+sfx); got != "" {
		t.Fatalf("伪造 token 应空: %q", got)
	}
	st.endWebSession(ctx, sess)
	if got := st.webSessionUser(ctx, sess); got != "" {
		t.Fatalf("endWebSession 后应空: %q", got)
	}

	// ⑧ RevokeAllForUser 全吊销（改密/禁用语义）：web 会话/refresh/access/grant 四表全灭
	var activeCnt int
	if err := pool.QueryRow(ctx,
		`SELECT count(*) FROM oidc_refresh_token WHERE user_id=$1 AND status='active'`, uid).
		Scan(&activeCnt); err != nil || activeCnt != 1 {
		t.Fatalf("全吊销前应恰 1 条 active refresh: %v %d", err, activeCnt)
	}
	mod.RevokeAllForUser(ctx, uid)
	if err := pool.QueryRow(ctx, `SELECT bool_and(revoked) FROM oidc_access_token WHERE user_id=$1`, uid).
		Scan(&accRevoked); err != nil || !accRevoked {
		t.Fatalf("access 应全吊销: %v %v", err, accRevoked)
	}
	if err := pool.QueryRow(ctx,
		`SELECT count(*) FROM oidc_refresh_token WHERE user_id=$1 AND status='active'`, uid).
		Scan(&activeCnt); err != nil || activeCnt != 0 {
		t.Fatalf("active refresh 应全 revoked（rotated 旧行本已失效不受影响）: %v %d", err, activeCnt)
	}
	if err := pool.QueryRow(ctx,
		`SELECT count(*) FROM oidc_web_session WHERE user_id=$1 AND status='revoked'`, uid).
		Scan(&activeCnt); err != nil || activeCnt != 1 {
		t.Fatalf("web 会话应全 revoked: %v %d", err, activeCnt)
	}
	if err := pool.QueryRow(ctx,
		`SELECT count(*) FROM oidc_grant WHERE user_id=$1 AND revoked_at IS NOT NULL`, uid).
		Scan(&activeCnt); err != nil || activeCnt != 1 {
		t.Fatalf("grant 应置 revoked_at: %v %d", err, activeCnt)
	}

	// ⑨ 停用应用门禁：disabled 后拒新授权
	req2 := httptest.NewRequest("PATCH", "/api/v1/admin/oidc/clients/0/status", nil)
	c2, err := st.createClient(req2, "pgsmoke-oidc-"+sfx+"-off",
		[]string{"http://localhost/cb"}, []string{"openid"}, uid)
	if err != nil {
		t.Fatalf("createClient#2: %v", err)
	}
	if err := st.setClientStatus(req2, c2.ID, "disabled"); err != nil {
		t.Fatalf("setClientStatus: %v", err)
	}
	if _, err := st.CreateAuthRequest(ctx, &oidc.AuthRequest{
		ClientID: c2.ClientID, RedirectURI: "http://localhost/cb",
	}, uid); err == nil {
		t.Fatal("停用应用应拒新授权")
	}

	// ⑩ end_session 端到端（登出回跳，2026-12-08）：走真实 Handler → 库 op.EndSession。
	// 回跳白名单=已登记回调地址（client.PostLogoutRedirectURIs 复用 redirect_uris）。
	sess2, err := st.createWebSession(ctx, uid, "pgsmoke-agent", "127.0.0.1")
	if err != nil {
		t.Fatalf("createWebSession#2: %v", err)
	}
	do := func(target string, cookie *http.Cookie) *httptest.ResponseRecorder {
		req := httptest.NewRequest("GET", target, nil)
		if cookie != nil {
			req.AddCookie(cookie)
		}
		req.Host = "pgsmoke.local"
		rec := httptest.NewRecorder()
		mod.Handler().ServeHTTP(rec, req)
		return rec
	}
	sessCookie := &http.Cookie{Name: sessionCookie, Value: sess2}
	// 未登记回跳地址 → 400（任意站点不得借登出链接带走用户），且浏览器登录态照常清除
	rec := do("/end_session?client_id="+created.ClientID+
		"&post_logout_redirect_uri="+url.QueryEscape("https://evil.example.com/"), sessCookie)
	if rec.Code != http.StatusBadRequest {
		t.Fatalf("未登记 post_logout_redirect_uri 应 400: %d body=%s", rec.Code, rec.Body.String())
	}
	if got := st.webSessionUser(ctx, sess2); got != "" {
		t.Fatalf("end_session 应已清浏览器登录态（即便回跳被拒）: uid=%q", got)
	}
	for _, c := range rec.Result().Cookies() {
		if c.Name == sessionCookie && c.MaxAge >= 0 {
			t.Fatalf("应下发清 cookie 指令: %+v", c)
		}
	}
	// 已登记回调地址 → 302 回跳，state 原样追加
	rec = do("/end_session?client_id="+created.ClientID+
		"&post_logout_redirect_uri="+url.QueryEscape("http://localhost:18080/callback2")+
		"&state=pgsmoke-logout-state", nil)
	if rec.Code != http.StatusFound {
		t.Fatalf("已登记 post_logout_redirect_uri 应 302: %d body=%s", rec.Code, rec.Body.String())
	}
	if loc := rec.Header().Get("Location"); loc != "http://localhost:18080/callback2?state=pgsmoke-logout-state" {
		t.Fatalf("应回跳已登记回调并透传 state, got %q", loc)
	}
	// 不带回跳 → 302 已登出提示页（默认落点）
	rec = do("/end_session?client_id="+created.ClientID, nil)
	if rec.Code != http.StatusFound || rec.Header().Get("Location") != "/oauth2/logged-out" {
		t.Fatalf("默认落点应为已登出页: %d %q", rec.Code, rec.Header().Get("Location"))
	}

	// ⑪ 删除应用（硬删+级联）：建第三个应用→走完授权/首签→删→五表 0 行、client 不可读、
	// refresh 失效、审计恰一行、重复删报「客户端不存在」
	var auditCalls []string
	var auditDetail map[string]any
	mod.SetAudit(func(ctx context.Context, tenantID int64, operatorID, action, target string, detail map[string]any) error {
		auditCalls = append(auditCalls, action+" "+target)
		auditDetail = detail
		return nil
	})
	req3 := httptest.NewRequest("DELETE", "/api/v1/admin/oidc/clients/0", nil)
	c3, err := st.createClient(req3, "pgsmoke-oidc-"+sfx+"-del",
		[]string{"http://localhost:18080/cb3"}, []string{"openid", "offline_access"}, uid)
	if err != nil {
		t.Fatalf("createClient#3: %v", err)
	}
	arD, err := st.CreateAuthRequest(ctx, &oidc.AuthRequest{
		ClientID: c3.ClientID, RedirectURI: "http://localhost:18080/cb3",
		Scopes: oidc.SpaceDelimitedArray{"openid", "offline_access"},
	}, uid)
	if err != nil {
		t.Fatalf("CreateAuthRequest#3: %v", err)
	}
	if err := st.completeAuthRequest(ctx, arD.GetID(), uid, []string{"pwd"}); err != nil {
		t.Fatalf("completeAuthRequest#3: %v", err)
	}
	arD2, err := st.AuthRequestByID(ctx, arD.GetID())
	if err != nil {
		t.Fatalf("AuthRequestByID#3: %v", err)
	}
	_, refreshD, _, err := st.CreateAccessAndRefreshTokens(ctx, arD2.(*authRequest), "")
	if err != nil || refreshD == "" {
		t.Fatalf("首签#3: %v refresh=%q", err, refreshD)
	}
	if err := st.deleteClient(req3, c3.ID, uid); err != nil {
		t.Fatalf("deleteClient: %v", err)
	}
	if _, err := st.GetClientByClientID(ctx, c3.ClientID); err == nil {
		t.Fatal("删除后 GetClientByClientID 应报错")
	}
	for _, table := range []string{"oidc_auth_request", "oidc_grant", "oidc_refresh_token", "oidc_access_token"} {
		var n int
		if err := pool.QueryRow(ctx, `SELECT count(*) FROM `+table+` WHERE tenant_id=1 AND client_id=$1`,
			c3.ClientID).Scan(&n); err != nil || n != 0 {
			t.Fatalf("删除后 %s 应 0 行: %v %d", table, err, n)
		}
	}
	if _, err := st.TokenRequestByRefreshToken(ctx, refreshD); err == nil {
		t.Fatal("删除后 refresh 应已失效")
	}
	if len(auditCalls) != 1 || auditCalls[0] != "oidc.client.delete app#pgsmoke-oidc-"+sfx+"-del" {
		t.Fatalf("审计应恰一行 oidc.client.delete: %v", auditCalls)
	}
	if auditDetail["client_id"] != c3.ClientID {
		t.Fatalf("审计 detail 应带 client_id: %v", auditDetail)
	}
	if err := st.deleteClient(req3, c3.ID, uid); err == nil {
		t.Fatal("重复删除应报「客户端不存在」")
	}
}
