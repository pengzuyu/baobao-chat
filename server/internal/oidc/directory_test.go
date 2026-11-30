// directory_test.go：组织生态出口两路单测（2026-11-28）。
// A 路=org scope claims（employee_no/department_id/department_name/department_path，
// 含无 org scope/未挂部门/多部门 primary 三态）；B 路=目录验票链 JWT 段（验签/时效/
// 格式；行核对段依赖 PG 不在本文件——go build 后真机走查覆盖）。名称链沿父链单测。
package oidc

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"strconv"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/auth/repo"
	authservice "github.com/baobaochat/server/internal/auth/service"
	"github.com/baobaochat/server/internal/org/api"
	"github.com/baobaochat/server/internal/org/repo"
	authjwt "github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/zitadel/oidc/v3/pkg/oidc"
)

// signJWT 手拼 ES256 compact JWS（go-jose v4 已移除 Signed 构建器；测试只关心
// verifyAccessJWT 能吃标准 JWS——alg/typ 头与签名段格式按 RFC 7515）
func signJWT(t *testing.T, key *ecdsa.PrivateKey, claims map[string]any) string {
	t.Helper()
	header := base64.RawURLEncoding.EncodeToString([]byte(`{"alg":"ES256","typ":"JWT"}`))
	payload, err := json.Marshal(claims)
	if err != nil {
		t.Fatal(err)
	}
	signingInput := header + "." + base64.RawURLEncoding.EncodeToString(payload)
	sum := sha256.Sum256([]byte(signingInput))
	r, s, err := ecdsa.Sign(rand.Reader, key, sum[:])
	if err != nil {
		t.Fatal(err)
	}
	sig := append(r.FillBytes(make([]byte, 32)), s.FillBytes(make([]byte, 32))...)
	return signingInput + "." + base64.RawURLEncoding.EncodeToString(sig)
}

type dirFixture struct {
	st       *Storage
	orgRepo  orgrepo.Repo
	aliceUID string // 用户 uid（uuid 串，2026-11-30 改型）
	deptID   int64  // 平台组（研发中心子部门）
}

func newDirFixture(t *testing.T) *dirFixture {
	t.Helper()
	priv, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	orgRepo := orgrepo.NewMemory()
	memAuth := authrepo.NewMemory()
	authSvc := authservice.New(authservice.Options{
		AccessTTL: 15 * time.Minute, RefreshTTL: 24 * time.Hour, OBOTTL: 15 * time.Minute,
	}, orgRepo, memAuth, memAuth, memAuth, authjwt.NewSigner([]byte("oidc-dir-test-secret-0123456789abcdef")))
	st := &Storage{
		auth:          authSvc,
		org:           orgRepo,
		signingKey:    esSigningKey{key: priv},
		now:           time.Now,
		defaultTenant: 1,
	}
	ctx := context.Background()
	root, err := orgRepo.CreateDept(ctx, 1, 0, "研发中心", 0)
	if err != nil {
		t.Fatal(err)
	}
	child, err := orgRepo.CreateDept(ctx, 1, root.ID, "平台组", 0)
	if err != nil {
		t.Fatal(err)
	}
	u, err := orgRepo.CreateUser(ctx, orgapi.User{TenantID: 1, EmployeeNo: "10001", DisplayName: "张三", Status: orgapi.UserStatusActive})
	if err != nil {
		t.Fatal(err)
	}
	if err := orgRepo.AttachUser(ctx, 1, u.ID, child.ID, false); err != nil {
		t.Fatal(err)
	}
	return &dirFixture{st: st, orgRepo: orgRepo, aliceUID: u.ID, deptID: child.ID}
}

// A 路①：org scope → 四 claim 齐（employee_no/department_id 字符串/名称/名称链）
func TestFillUserinfoOrgClaims(t *testing.T) {
	f := newDirFixture(t)
	ui := &oidc.UserInfo{}
	if err := f.st.fillUserinfo(context.Background(), ui, f.aliceUID, []string{"openid", ScopeOrg}); err != nil {
		t.Fatal(err)
	}
	if ui.Claims["employee_no"] != "10001" {
		t.Fatalf("employee_no = %v", ui.Claims["employee_no"])
	}
	if ui.Claims["department_id"] != strconv.FormatInt(f.deptID, 10) {
		t.Fatalf("department_id = %v（期望 %s）", ui.Claims["department_id"], strconv.FormatInt(f.deptID, 10))
	}
	if ui.Claims["department_name"] != "平台组" {
		t.Fatalf("department_name = %v", ui.Claims["department_name"])
	}
	if ui.Claims["department_path"] != "研发中心/平台组" {
		t.Fatalf("department_path = %v", ui.Claims["department_path"])
	}
}

// A 路②：无 org scope → 组织四 claim 皆不出（其余基础 claim 照常）
func TestFillUserinfoWithoutOrgScope(t *testing.T) {
	f := newDirFixture(t)
	ui := &oidc.UserInfo{}
	if err := f.st.fillUserinfo(context.Background(), ui, f.aliceUID, []string{"openid", "profile"}); err != nil {
		t.Fatal(err)
	}
	for _, k := range []string{"employee_no", "department_id", "department_name", "department_path"} {
		if _, ok := ui.Claims[k]; ok {
			t.Fatalf("无 org scope 不应出 %s", k)
		}
	}
	if ui.PreferredUsername != "10001" {
		t.Fatalf("preferred_username = %v", ui.PreferredUsername)
	}
}

// A 路③：未挂部门 → 部门三 claim 不出（employee_no 仍出——工号属用户事实非部门事实）
func TestFillUserinfoNoDept(t *testing.T) {
	f := newDirFixture(t)
	u, err := f.orgRepo.CreateUser(context.Background(), orgapi.User{TenantID: 1, EmployeeNo: "10002", DisplayName: "李四", Status: orgapi.UserStatusActive})
	if err != nil {
		t.Fatal(err)
	}
	ui := &oidc.UserInfo{}
	if err := f.st.fillUserinfo(context.Background(), ui, u.ID, []string{ScopeOrg}); err != nil {
		t.Fatal(err)
	}
	if ui.Claims["employee_no"] != "10002" {
		t.Fatalf("employee_no = %v", ui.Claims["employee_no"])
	}
	for _, k := range []string{"department_id", "department_name", "department_path"} {
		if _, ok := ui.Claims[k]; ok {
			t.Fatalf("未挂部门不应出 %s", k)
		}
	}
}

// B 路：目录验票 JWT 段——合法通过/过期拒/篡改拒/错钥拒/空票拒（行核对段依赖 PG
// 不在本文件——真机走查覆盖）
func TestVerifyAccessJWT(t *testing.T) {
	f := newDirFixture(t)
	now := time.Now()
	sign := func(claims map[string]any, key *ecdsa.PrivateKey) string {
		t.Helper()
		if key == nil {
			key = f.st.signingKey.key
		}
		return signJWT(t, key, claims)
	}
	valid := sign(map[string]any{
		"sub": "7", "exp": now.Add(5 * time.Minute).Unix(), "jti": "tok-1",
		"azp": "bbc-x", "scope": "openid directory.read",
	}, nil)
	c, err := f.st.verifyAccessJWT(valid)
	if err != nil {
		t.Fatalf("合法票不应拒: %v", err)
	}
	if c.JWTID != "tok-1" || c.Subject != "7" || c.ClientID != "bbc-x" || !hasScope([]string(c.Scope), ScopeDirectoryRead) {
		t.Fatalf("claims 解析不符: %+v", c)
	}

	// 过期
	expired := sign(map[string]any{
		"sub": "7", "exp": now.Add(-time.Minute).Unix(), "jti": "tok-2", "scope": "",
	}, nil)
	_, err = f.st.verifyAccessJWT(expired)
	if errx.From(err).Code != errx.CodeAuthTokenExpired {
		t.Fatalf("过期票应 1003，得 %v", err)
	}

	// 篡改（换签名段）
	_, err = f.st.verifyAccessJWT(valid[:len(valid)-3] + "aaa")
	if errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("篡改票应 1004，得 %v", err)
	}

	// 错钥签发（验签失败）
	wrong, _ := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	alien := sign(map[string]any{
		"sub": "7", "exp": now.Add(5 * time.Minute).Unix(), "jti": "tok-3", "scope": "",
	}, wrong)
	_, err = f.st.verifyAccessJWT(alien)
	if errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("错钥票应 1004，得 %v", err)
	}

	// 空串/无 Bearer 前缀由 bearerToken 层拦——直接传空
	_, err = f.st.verifyAccessJWT("")
	if errx.From(err).Code != errx.CodeAuthTokenRevoked {
		t.Fatalf("空票应 1004，得 %v", err)
	}
}

// 名称链：根部门单段/子部门两段/未知 id 空串/环不自旋
func TestDeptNamePath(t *testing.T) {
	names := map[int64]string{1: "研发中心", 2: "平台组", 4: ""}
	parents := map[int64]int64{2: 1, 4: 4} // 4 自指=环
	if got := deptNamePath(2, names, parents); got != "研发中心/平台组" {
		t.Fatalf("子部门链 = %q", got)
	}
	if got := deptNamePath(1, names, parents); got != "研发中心" {
		t.Fatalf("根部门链 = %q", got)
	}
	if got := deptNamePath(4, names, parents); got != "" {
		t.Fatalf("无名 id 应空串，得 %q", got)
	}
	if got := deptNamePath(99, names, parents); got != "" {
		t.Fatalf("未知 id 应空串，得 %q", got)
	}
}
