// 新用户默认授权（D12 §2.5「普通成员」，2026-12-27）：PG 模式 users.scopes 不落库，
// 角色授权是有效权限点（登录 perms / Agent 票 scope）的唯一来源——建号/导入未指定
// role_id 时必须自动挂普通成员，否则新号权限点恒空、带 scope 的 MCP 工具全 -32002。
package adminservice

import (
	"context"
	"testing"

	adminapi "github.com/baobaochat/server/internal/admin/api"
	adminrepo "github.com/baobaochat/server/internal/admin/repo"
	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
)

// newPGFixture 模拟 PG 形态：users 行内 Scopes 不落库（org 只读通道 scanUser 不填），
// 所以「有效权限点 = 角色授权聚合」——本文件要测的正是这条链（内存夹具的
// newFixture 保留行内 Scopes，会让 im:message:send 从 Scopes 混进来，测不出默认授权）。
func newPGFixture(t *testing.T) (*Service, *orgrepo.Memory, string) {
	t.Helper()
	orgRepo := orgrepo.NewMemory()
	roles := adminrepo.NewMemoryRoles()
	op, err := orgRepo.CreateUser(context.Background(), orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "op", DisplayName: "Op",
		Status: orgapi.UserStatusActive,
	})
	if err != nil {
		t.Fatalf("建操作人失败: %v", err)
	}
	svc := New(orgRepo, orgRepo, adminrepo.NewMemory(), roles, adminrepo.NewMemoryNotices(),
		adminrepo.NewToolPolicyMemory(), Options{
			ScopesOf: roles.PermissionPointsOf, // 与 main 装配同口径（角色聚合）
			CreateUser: func(ctx context.Context, u orgapi.User) (orgapi.User, error) {
				u.Scopes = nil // PG：行内权限点不落库
				return orgRepo.CreateUser(ctx, u)
			},
			MailDomain:   "corp.io",
			HashPassword: func(p string) (string, error) { return "pbkdf2$test$" + p, nil },
		})
	return svc, orgRepo, op.ID
}

func permsOf(t *testing.T, svc *Service, userID string) map[string]bool {
	t.Helper()
	perms, err := svc.MyPermPoints(context.Background(), 1, userID)
	if err != nil {
		t.Fatalf("权限点读取失败: %v", err)
	}
	got := map[string]bool{}
	for _, p := range perms {
		got[p] = true
	}
	return got
}

// TestCreateUserGrantsDefaultMemberRole 单建未指定角色 → 挂普通成员（权限点来自角色）
func TestCreateUserGrantsDefaultMemberRole(t *testing.T) {
	ctx := context.Background()
	svc, _, opID := newPGFixture(t)
	if _, err := svc.CreateRole(ctx, 1, opID, DefaultMemberRoleName, "默认",
		[]string{"im:message:send", "file:upload"}); err != nil {
		t.Fatalf("种子普通成员角色失败: %v", err)
	}
	created, err := svc.CreateUser(ctx, 1, opID, adminapi.CreateUserReq{DisplayName: "Carol"})
	if err != nil {
		t.Fatalf("单建失败: %v", err)
	}
	got := permsOf(t, svc, created.ID)
	if !got["im:message:send"] || !got["file:upload"] {
		t.Fatalf("新号应默认挂普通成员（含 im:message:send/file:upload），得到 %v", got)
	}
	if got["admin"] {
		t.Fatalf("默认授权不该带管理点: %v", got)
	}
}

// TestBatchImportGrantsDefaultMemberRole 批量导入同口径挂普通成员
func TestBatchImportGrantsDefaultMemberRole(t *testing.T) {
	ctx := context.Background()
	svc, _, opID := newPGFixture(t)
	if _, err := svc.CreateRole(ctx, 1, opID, DefaultMemberRoleName, "默认",
		[]string{"im:message:send"}); err != nil {
		t.Fatalf("种子普通成员角色失败: %v", err)
	}
	res, err := svc.BatchImportUsers(ctx, 1, opID, 0, []adminapi.ImportUserRow{{Name: "张三"}})
	if err != nil {
		t.Fatalf("导入失败: %v", err)
	}
	if res.Created != 1 {
		t.Fatalf("应有 1 行建成，得到 %+v", res.Rows)
	}
	got := permsOf(t, svc, mustUserIDByEmpno(t, svc, "zhangsan"))
	if !got["im:message:send"] {
		t.Fatalf("导入账号应默认挂普通成员，得到 %v", got)
	}
}

// TestCreateUserExplicitRoleSkipsDefault 显式指定 role_id 时按指定来，不叠挂默认角色
func TestCreateUserExplicitRoleSkipsDefault(t *testing.T) {
	ctx := context.Background()
	svc, _, opID := newPGFixture(t)
	if _, err := svc.CreateRole(ctx, 1, opID, DefaultMemberRoleName, "默认",
		[]string{"im:message:send"}); err != nil {
		t.Fatalf("种子普通成员角色失败: %v", err)
	}
	boss, err := svc.CreateRole(ctx, 1, opID, "管理员", "管理域全集", []string{"admin:user:manage"})
	if err != nil {
		t.Fatalf("种子管理员角色失败: %v", err)
	}
	created, err := svc.CreateUser(ctx, 1, opID, adminapi.CreateUserReq{DisplayName: "Dave", RoleID: boss.ID})
	if err != nil {
		t.Fatalf("单建失败: %v", err)
	}
	got := permsOf(t, svc, created.ID)
	if got["im:message:send"] {
		t.Fatalf("显式指定角色时不该叠挂普通成员: %v", got)
	}
	if !got["admin:user:manage"] {
		t.Fatalf("应只含指定角色的权限点: %v", got)
	}
}

// mustUserIDByEmpno 按工号取 uid（导入行回执只给工号）
func mustUserIDByEmpno(t *testing.T, svc *Service, empno string) string {
	t.Helper()
	page, err := svc.ListUsers(context.Background(), 1, "", 0, "", 100)
	if err != nil {
		t.Fatalf("用户列表失败: %v", err)
	}
	for _, u := range page.Items {
		if u.EmployeeNo == empno {
			return u.ID
		}
	}
	t.Fatalf("未找到工号 %s", empno)
	return ""
}
