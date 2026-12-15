// 内置角色种子与默认/回填授权（2026-12-27）：PG 模式 users.scopes 不落库，
// 内置「普通成员」此前从未种子、新号也不挂角色 → 有效权限点恒空 → Agent 票（bbc-corp、
// scope 缺省=用户全量）不带任何 scope → 带 scope 的 MCP 工具全报 -32002。
// 本测试锁三段：种子权限集、按名授权幂等、存量回填只补零授权账号。
package main

import (
	"context"
	"testing"

	adminrepo "github.com/baobaochat/server/internal/admin/repo"
	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
)

func TestSeedBuiltinRolesMembership(t *testing.T) {
	ctx := context.Background()
	roles := adminrepo.NewMemoryRoles()
	seedBuiltinRoles(roles)
	seedBuiltinRoles(roles) // 幂等：重复启动不报错、不重复建角色

	list, err := roles.ListRoles(ctx, 1)
	if err != nil {
		t.Fatalf("角色列表失败: %v", err)
	}
	var member *adminrepo.Role
	for i := range list {
		if list[i].Name == builtinRoleMember {
			member = &list[i]
		}
	}
	if member == nil {
		t.Fatalf("应种子内置「%s」角色，得到 %d 个角色", builtinRoleMember, len(list))
	}
	points := map[string]bool{}
	for _, p := range member.Permissions {
		points[p] = true
	}
	// Agent 票的基础 scope（带 scope 的 MCP 工具全走这里）：日常读写基本项
	for _, want := range []string{"im:message:send", "file:upload", "doc:file:view", "kb:query:use"} {
		if !points[want] {
			t.Fatalf("普通成员缺基础权限点 %q: %v", want, member.Permissions)
		}
	}
	// 高危项不默认给（09 篇：写知识库/建群拉人/邮件工具仍须显式授权）
	for _, unwanted := range []string{"doc:file:edit", "im:conv:manage", "mail:agent_tool", "admin"} {
		if points[unwanted] {
			t.Fatalf("普通成员不该含高危点 %q: %v", unwanted, member.Permissions)
		}
	}
}

func TestBackfillMemberRoleOnlyForRolelessUsers(t *testing.T) {
	ctx := context.Background()
	roles := adminrepo.NewMemoryRoles()
	seedBuiltinRoles(roles)
	orgs := orgrepo.NewMemory()
	plain, _ := orgs.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "plain", DisplayName: "Plain",
		Status: orgapi.UserStatusActive,
	})
	boss, _ := orgs.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "boss", DisplayName: "Boss",
		Status: orgapi.UserStatusActive,
	})
	if !grantBuiltinRole(ctx, roles, boss.ID, builtinRoleAdmin) {
		t.Fatal("管理员角色授权失败（种子异常）")
	}

	backfillMemberRole(orgs, roles)

	perms, err := roles.PermissionPointsOf(ctx, 1, plain.ID)
	if err != nil {
		t.Fatalf("权限点读取失败: %v", err)
	}
	got := map[string]bool{}
	for _, p := range perms {
		got[p] = true
	}
	if !got["im:message:send"] {
		t.Fatalf("零授权账号应回填普通成员（im:message:send），得到 %v", perms)
	}
	if gs, _ := roles.ListUserRoles(ctx, 1, boss.ID); len(gs) != 1 {
		t.Fatalf("已有管理员角色的账号不该被叠挂普通成员，授权数=%d", len(gs))
	}

	// 幂等：再跑一次不新增授权行
	before, _ := roles.ListUserRoles(ctx, 1, plain.ID)
	backfillMemberRole(orgs, roles)
	after, _ := roles.ListUserRoles(ctx, 1, plain.ID)
	if len(before) != len(after) {
		t.Fatalf("回填应幂等：前 %d 后 %d", len(before), len(after))
	}
}
