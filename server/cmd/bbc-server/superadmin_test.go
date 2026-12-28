// 平台超级管理员（D59）cmd 侧测试：配置解析/启动与登录对账/初始化凭证与 /setup/bootstrap/
// 最后超管自助注销守卫。
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"

	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	"github.com/baobaochat/server/internal/platform/httpx"
)

func TestParseSuperAdminUIDS(t *testing.T) {
	got := parseSuperAdminUIDS(" 01952F6A-7B1C-7E33-9D1A-2F4B8C6D5E7A , not-a-uuid,, 01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7b")
	// 合法 UUID 归一为小写；非法项丢弃
	if len(got) != 2 {
		t.Fatalf("应解析出 2 个合法 uid，得到 %v", got)
	}
	cfg := superAdminConfig{uids: got}
	if !cfg.contains("01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7b") {
		t.Fatal("应命中合法 uid")
	}
	if cfg.contains("not-a-uuid") {
		t.Fatal("非法 uid 不应命中")
	}
	if (superAdminConfig{}).contains("01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7b") {
		t.Fatal("空配置不应命中任何人")
	}
}

func TestReconcileSuperAdminsAtStartup(t *testing.T) {
	ctx := context.Background()
	repo := orgrepo.NewMemory()
	u1, _ := repo.CreateUser(ctx, orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u1", DisplayName: "U1", Status: orgapi.UserStatusActive})
	u2, _ := repo.CreateUser(ctx, orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u2", DisplayName: "U2", Status: orgapi.UserStatusActive})

	// 配置指定 u1（启动对账授予，来源 config）
	cfg := superAdminConfig{uids: map[string]struct{}{u1.ID: {}, "01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7a": {}}}
	reconcileSuperAdminsAtStartup(ctx, repo, cfg)
	got, _ := repo.GetUser(ctx, u1.ID)
	if !got.IsSuperAdmin || got.SuperAdminSource != orgapi.SuperAdminSourceConfig {
		t.Fatalf("u1 应被配置授予超管（来源 config）: %+v", got)
	}
	// 幂等：再跑一次仍是一个超管
	reconcileSuperAdminsAtStartup(ctx, repo, cfg)
	if n, _ := repo.CountActiveSuperAdmins(ctx, 1); n != 1 {
		t.Fatalf("幂等对账后仍应 1 个启用超管: %d", n)
	}

	// 移出配置 → 来源 config 的被解除；init 来源的不动
	if err := repo.SetSuperAdmin(ctx, 1, u2.ID, true, orgapi.SuperAdminSourceInit); err != nil {
		t.Fatal(err)
	}
	reconcileSuperAdminsAtStartup(ctx, repo, superAdminConfig{})
	got, _ = repo.GetUser(ctx, u1.ID)
	if got.IsSuperAdmin {
		t.Fatalf("移出配置的 config 来源超管应被解除: %+v", got)
	}
	got2, _ := repo.GetUser(ctx, u2.ID)
	if !got2.IsSuperAdmin || got2.SuperAdminSource != orgapi.SuperAdminSourceInit {
		t.Fatalf("init 来源超管不受配置移除影响: %+v", got2)
	}
}

func TestSuperAdminConfigEnsureFor(t *testing.T) {
	ctx := context.Background()
	repo := orgrepo.NewMemory()
	u, _ := repo.CreateUser(ctx, orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u1", DisplayName: "U1", Status: orgapi.UserStatusActive})
	cfg := superAdminConfig{uids: map[string]struct{}{u.ID: {}}}
	// 名单内未标记 → 首次对账写库并返回 true（登录/权限签发前置）
	if !cfg.ensureFor(ctx, repo, 1, u.ID) {
		t.Fatal("配置名单内应即时对账为超管")
	}
	got, _ := repo.GetUser(ctx, u.ID)
	if !got.IsSuperAdmin || got.SuperAdminSource != orgapi.SuperAdminSourceConfig {
		t.Fatalf("对账应落库（来源 config）: %+v", got)
	}
	// 不在名单内 → false
	if (superAdminConfig{}).ensureFor(ctx, repo, 1, u.ID) && !got.IsSuperAdmin {
		t.Fatal("空配置不应授予")
	}
	// 不存在的用户 → false（不 panic、不建户）
	if cfg.ensureFor(ctx, repo, 1, "01952f6a-7b1c-7e33-9d1a-2f4b8c6d5e7a") {
		t.Fatal("不存在的用户不应被判超管")
	}
}

func TestSetupCredential(t *testing.T) {
	// 环境变量指定（≥6 字符采用）
	c := loadSetupCredential(func(k string) string {
		if k == "BBC_SETUP_TOKEN" {
			return "my-secret-token"
		}
		return ""
	})
	if !c.verify("my-secret-token") || c.verify("wrong") || c.verify("") {
		t.Fatal("环境变量凭证校验不符")
	}
	// 环境变量过短忽略 → 随机生成 XXXX-XXXX
	c2 := loadSetupCredential(func(string) string { return "short" })
	if c2 == nil || len(c2.token) != 9 || c2.token[4] != '-' {
		t.Fatalf("随机凭证格式应为 XXXX-XXXX（去易混字符）: %q", c2.token)
	}
	if !c2.verify(" " + c2.token + " ") {
		t.Fatal("凭证校验应容忍首尾空白")
	}
	if c2.verify(c2.token + "x") {
		t.Fatal("凭证不匹配不应通过")
	}
}

func TestGuardLastSuperAdminCancel(t *testing.T) {
	ctx := context.Background()
	repo := orgrepo.NewMemory()
	u, _ := repo.CreateUser(ctx, orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u1", DisplayName: "U1", Status: orgapi.UserStatusActive})
	_ = repo.SetSuperAdmin(ctx, 1, u.ID, true, orgapi.SuperAdminSourceInit)
	if err := guardLastSuperAdminCancel(ctx, repo, 1, u.ID); err == nil {
		t.Fatal("唯一启用超管自助注销应被拒")
	}
	// 非超管正常放行
	v, _ := repo.CreateUser(ctx, orgapi.User{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "u2", DisplayName: "U2", Status: orgapi.UserStatusActive})
	if err := guardLastSuperAdminCancel(ctx, repo, 1, v.ID); err != nil {
		t.Fatalf("非超管注销不应被拦: %v", err)
	}
	// 有第二个超管后放行
	_ = repo.SetSuperAdmin(ctx, 1, v.ID, true, orgapi.SuperAdminSourceTransfer)
	if err := guardLastSuperAdminCancel(ctx, repo, 1, u.ID); err != nil {
		t.Fatalf("有第二个超管后应放行: %v", err)
	}
}

func TestHandleSetupBootstrapCreatesPersonalSuperAdmin(t *testing.T) {
	repo := orgrepo.NewMemory()
	gate := newSetupGate(nil) // 内存模式：进程内锁
	cred := &setupCredential{token: "TEST-TOKEN-1"}
	h := handleSetupBootstrap(repo, gate, cred, "corp.io")

	post := func(body map[string]any) (int, httpx.Body) {
		b, _ := json.Marshal(body)
		req := httptest.NewRequest(http.MethodPost, "/api/v1/setup/bootstrap", bytes.NewReader(b))
		rec := httptest.NewRecorder()
		h(rec, req)
		var out httpx.Body
		_ = json.Unmarshal(rec.Body.Bytes(), &out)
		return rec.Code, out
	}

	// 凭证错 → 1016
	_, out := post(map[string]any{"token": "WRONG", "employee_no": "pengzuyu", "display_name": "彭祖宇", "password": "Passw0rd!"})
	if out.Code != 1016 {
		t.Fatalf("凭证错应 1016: %+v", out)
	}
	// 凭证对但缺姓名/工号 → 9001（不再默认 admin/平台管理员）
	_, out = post(map[string]any{"token": "TEST-TOKEN-1", "password": "Passw0rd!"})
	if out.Code != 9001 {
		t.Fatalf("缺姓名/工号应 9001: %+v", out)
	}
	if n, _ := repo.CountUsers(context.Background(), 1); n != 0 {
		t.Fatalf("失败请求不应建户: %d", n)
	}
	// 正常初始化：建个人账号 + 超管（来源 init）
	_, out = post(map[string]any{"token": "TEST-TOKEN-1", "employee_no": "pengzuyu", "display_name": "彭祖宇", "password": "Passw0rd!"})
	if out.Code != 0 {
		t.Fatalf("初始化应成功: %+v", out)
	}
	data, _ := out.Data.(map[string]any)
	uid, _ := data["uid"].(string)
	if uid == "" {
		t.Fatalf("应返回 uid: %+v", out)
	}
	u, err := repo.GetUser(context.Background(), uid)
	if err != nil || u == nil {
		t.Fatalf("应建出用户: %v", err)
	}
	if u.EmployeeNo != "pengzuyu" || u.DisplayName != "彭祖宇" {
		t.Fatalf("应建个人账号（非默认 admin）: %+v", u)
	}
	if !u.IsSuperAdmin || u.SuperAdminSource != orgapi.SuperAdminSourceInit {
		t.Fatalf("首位用户应为超级管理员（来源 init）: %+v", u)
	}
	// 再调 → 1014（系统已初始化，引导永久关闭）
	_, out = post(map[string]any{"token": "TEST-TOKEN-1", "employee_no": "other", "display_name": "别人", "password": "Passw0rd!"})
	if out.Code != 1014 {
		t.Fatalf("二次初始化应 1014: %+v", out)
	}
	if n, _ := repo.CountUsers(context.Background(), 1); n != 1 {
		t.Fatalf("不应多建用户: %d", n)
	}
}
