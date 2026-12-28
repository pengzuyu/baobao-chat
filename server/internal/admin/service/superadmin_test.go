// 平台超级管理员测试（2026-12-31：管理员是身份不是账号）：
// 覆盖 超管总览/超管交接（口令二次验证+原子转移+配置锁定）/最后超管守卫（禁用/删除/自助注销）/
// 管理员级角色（含 admin 通配）只允许超管授与收。
package adminservice

import (
	"context"
	"testing"

	adminapi "github.com/baobaochat/server/internal/admin/api"
	adminrepo "github.com/baobaochat/server/internal/admin/repo"
	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	errx "github.com/baobaochat/server/internal/platform/errors"
)

type superAdminFixture struct {
	svc              *Service
	repo             *orgrepo.Memory
	roles            adminrepo.RoleRepo
	aliceID, bobID   string
	notified         []string
	passwordVerified string // 最近一次二次验证的明文口令（VerifyPassword 闭包记录）
}

func newSuperAdminFixture(t *testing.T) *superAdminFixture {
	t.Helper()
	ctx := context.Background()
	orgRepo := orgrepo.NewMemory()
	alice, err := orgRepo.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "alice", DisplayName: "Alice",
		Status: orgapi.UserStatusActive, PasswordHash: "pbkdf2$hash$alice",
	})
	if err != nil {
		t.Fatal(err)
	}
	bob, err := orgRepo.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "bob", DisplayName: "Bob",
		Status: orgapi.UserStatusActive, PasswordHash: "pbkdf2$hash$bob",
	})
	if err != nil {
		t.Fatal(err)
	}
	roles := adminrepo.NewMemoryRoles()
	if _, err := roles.InsertRole(ctx, adminrepo.Role{TenantID: 1, Name: DefaultAdminRoleName, IsBuiltin: true, Permissions: []string{"admin"}}); err != nil {
		t.Fatal(err)
	}
	if _, err := roles.InsertRole(ctx, adminrepo.Role{TenantID: 1, Name: DefaultMemberRoleName, IsBuiltin: true, Permissions: []string{"im:message:send"}}); err != nil {
		t.Fatal(err)
	}
	fx := &superAdminFixture{repo: orgRepo, roles: roles, aliceID: alice.ID, bobID: bob.ID}
	fx.svc = New(orgRepo, orgRepo, adminrepo.NewMemory(), roles, adminrepo.NewMemoryNotices(),
		adminrepo.NewToolPolicyMemory(), Options{
			ScopesOf: roles.PermissionPointsOf,
			ListSuperAdmins: func(ctx context.Context, tenantID int64) ([]orgapi.User, error) {
				return orgRepo.ListSuperAdmins(ctx, tenantID)
			},
			CountActiveSuperAdmins: orgRepo.CountActiveSuperAdmins,
			SetSuperAdmin:          orgRepo.SetSuperAdmin,
			VerifyPassword: func(_ context.Context, userID, password string) bool {
				fx.passwordVerified = password
				u, err := orgRepo.GetUser(context.Background(), userID)
				return err == nil && u != nil && u.PasswordHash == "pbkdf2$hash$"+password
			},
			NotifyUser: func(_ int64, userID, event string, _ map[string]any) {
				fx.notified = append(fx.notified, userID+"|"+event)
			},
		})
	return fx
}

// TestSuperAdminOverviewAndTransfer 总览（超管+管理员授权行）与交接（口令二次验证/原子转移/来源）
func TestSuperAdminOverviewAndTransfer(t *testing.T) {
	ctx := context.Background()
	fx := newSuperAdminFixture(t)
	if err := fx.repo.SetSuperAdmin(ctx, 1, fx.aliceID, true, orgapi.SuperAdminSourceInit); err != nil {
		t.Fatal(err)
	}
	adminRoleID, ok := fx.svc.builtinRoleID(ctx, 1, DefaultAdminRoleName)
	if !ok {
		t.Fatal("应找到内置管理员角色")
	}
	if err := fx.svc.GrantRole(ctx, 1, fx.aliceID, fx.bobID, adminRoleID, 4, 0); err != nil {
		t.Fatalf("超管授予管理员角色失败: %v", err)
	}
	ov, err := fx.svc.AdminsOverview(ctx, 1)
	if err != nil {
		t.Fatal(err)
	}
	if len(ov.SuperAdmins) != 1 || ov.SuperAdmins[0].UserID != fx.aliceID || ov.SuperAdmins[0].Source != orgapi.SuperAdminSourceInit || ov.SuperAdmins[0].ConfigLocked {
		t.Fatalf("超管总览不符: %+v", ov.SuperAdmins)
	}
	if len(ov.Admins) != 1 || ov.Admins[0].UserID != fx.bobID || ov.Admins[0].RoleName != DefaultAdminRoleName {
		t.Fatalf("管理员授权行不符: %+v", ov.Admins)
	}

	// 口令错 → 1001，不改任何身份
	err = fx.svc.TransferSuperAdmin(ctx, 1, fx.aliceID, fx.bobID, "wrong")
	if e := errx.From(err); e == nil || e.Code != errx.CodeAuthPasswordWrong {
		t.Fatalf("口令错应 1001: %v", err)
	}
	if !fx.svc.IsSuperAdmin(ctx, 1, fx.aliceID) || fx.svc.IsSuperAdmin(ctx, 1, fx.bobID) {
		t.Fatal("口令错不应改变超管身份")
	}

	// 正常交接：alice 降普通、bob 成超管（来源 transfer），双方收 perm.changed
	fx.notified = nil
	if err := fx.svc.TransferSuperAdmin(ctx, 1, fx.aliceID, fx.bobID, "alice"); err != nil {
		t.Fatalf("交接失败: %v", err)
	}
	if fx.svc.IsSuperAdmin(ctx, 1, fx.aliceID) || !fx.svc.IsSuperAdmin(ctx, 1, fx.bobID) {
		t.Fatal("交接后身份应互换")
	}
	bob, _ := fx.repo.GetUser(ctx, fx.bobID)
	if bob.SuperAdminSource != orgapi.SuperAdminSourceTransfer {
		t.Fatalf("新超管来源应为 transfer: %q", bob.SuperAdminSource)
	}
	if len(fx.notified) != 2 {
		t.Fatalf("交接应双方推送 perm.changed: %v", fx.notified)
	}

	// 配置指定的超管后台不可转移
	if err := fx.repo.SetSuperAdmin(ctx, 1, fx.bobID, true, orgapi.SuperAdminSourceConfig); err != nil {
		t.Fatal(err)
	}
	if err := fx.svc.TransferSuperAdmin(ctx, 1, fx.bobID, fx.aliceID, "bob"); err == nil {
		t.Fatal("config 来源超管不应允许后台交接")
	}

	// 非超管转移被拒
	if err := fx.svc.TransferSuperAdmin(ctx, 1, fx.aliceID, fx.bobID, "alice"); err == nil || errx.From(err).Code != errx.CodePermPointDenied {
		t.Fatalf("非超管转移应 2001: %v", err)
	}
}

// TestLastSuperAdminGuards 最后一个启用中的超管不可被禁用/删除；有第二个后可操作
func TestLastSuperAdminGuards(t *testing.T) {
	ctx := context.Background()
	fx := newSuperAdminFixture(t)
	if err := fx.repo.SetSuperAdmin(ctx, 1, fx.aliceID, true, orgapi.SuperAdminSourceInit); err != nil {
		t.Fatal(err)
	}
	// 禁用唯一超管（operator 用旁人对齐 admin 行为）
	if _, err := fx.svc.SetUserStatus(ctx, 1, fx.bobID, fx.aliceID, orgapi.UserStatusDisabled); err == nil {
		t.Fatal("唯一超管不应可禁用")
	} else if errx.From(err).Code != errx.CodeBadRequest {
		t.Fatalf("唯一超管禁用应 9001: %v", err)
	}
	// 删除唯一超管：守卫在禁用满 N 天预检之前
	if _, err := fx.svc.DeleteUser(ctx, 1, fx.bobID, fx.aliceID, ""); err == nil {
		t.Fatal("唯一超管不应可删除")
	} else if errx.From(err).Code != errx.CodeBadRequest {
		t.Fatalf("唯一超管删除应 9001: %v", err)
	}
	// 有第二个超管后可禁用原超管（但操作用例：把 alice 禁用，bob 仍启用）
	if err := fx.repo.SetSuperAdmin(ctx, 1, fx.bobID, true, orgapi.SuperAdminSourceTransfer); err != nil {
		t.Fatal(err)
	}
	// SetUserStatus 禁止操作自己，这里 bob 已是超管，用 bob 禁 alice 合法
	if _, err := fx.svc.SetUserStatus(ctx, 1, fx.bobID, fx.aliceID, orgapi.UserStatusDisabled); err != nil {
		t.Fatalf("有两个超管时应可禁用其一: %v", err)
	}
}

// TestAdminRoleAssignRequiresSuperAdmin 含 admin 通配的管理员级角色只允许超管授/收；
// 普通业务角色（不含通配）不受限
func TestAdminRoleAssignRequiresSuperAdmin(t *testing.T) {
	ctx := context.Background()
	fx := newSuperAdminFixture(t)
	adminRoleID, _ := fx.svc.builtinRoleID(ctx, 1, DefaultAdminRoleName)
	// 非超管（bob）授予管理员角色 → 2001
	err := fx.svc.GrantRole(ctx, 1, fx.bobID, fx.aliceID, adminRoleID, 4, 0)
	if err == nil || errx.From(err).Code != errx.CodePermPointDenied {
		t.Fatalf("非超管授予管理员角色应 2001: %v", err)
	}
	// 普通业务角色非超管可授
	opRole, err := fx.svc.CreateRole(ctx, 1, fx.bobID, "运营", "", []string{"admin:user:manage"})
	if err != nil {
		t.Fatal(err)
	}
	if err := fx.svc.GrantRole(ctx, 1, fx.bobID, fx.aliceID, opRole.ID, 4, 0); err != nil {
		t.Fatalf("业务角色不应被超管限制: %v", err)
	}
	// 超管（alice）授予管理员角色成功；非超管收回被拒；超管收回成功
	if err := fx.repo.SetSuperAdmin(ctx, 1, fx.aliceID, true, orgapi.SuperAdminSourceInit); err != nil {
		t.Fatal(err)
	}
	if err := fx.svc.GrantRole(ctx, 1, fx.aliceID, fx.bobID, adminRoleID, 4, 0); err != nil {
		t.Fatalf("超管授予管理员角色失败: %v", err)
	}
	grants, _ := fx.svc.ListUserGrants(ctx, 1, fx.bobID)
	var adminGrantID int64
	for _, g := range grants {
		if g.RoleID == adminRoleID {
			adminGrantID = g.ID
		}
	}
	if adminGrantID == 0 {
		t.Fatal("应拿到管理员角色授权行")
	}
	if err := fx.svc.RevokeRole(ctx, 1, fx.bobID, adminGrantID); err == nil || errx.From(err).Code != errx.CodePermPointDenied {
		t.Fatalf("非超管收回管理员角色应 2001: %v", err)
	}
	if err := fx.svc.RevokeRole(ctx, 1, fx.aliceID, adminGrantID); err != nil {
		t.Fatalf("超管收回管理员角色失败: %v", err)
	}
	_ = adminapi.AdminEntryDTO{} // 保留类型引用（总览 DTO 在 Overview 用例中断言）
}
