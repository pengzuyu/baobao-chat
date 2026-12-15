//go:build pg

// 真实 PG 冒烟（2026-12-27）：内置角色种子与默认/回填授权在真实 schema 上跑通——
// role UK(tenant,name)、user_role 唯一、AllocID 分配、幂等重启不重复授权。
// 这一条是 -32002 修复的生产形态验证（内存仓储测不出 PG 的约束与不落库差异）。
//
//	BBC_PG_TEST_DSN='postgres://bbc:bbc@127.0.0.1:55440/bbc?sslmode=disable' \
//	  go test -tags pg ./cmd/bbc-server/ -run TestPGRbacDefaultMember -v
package main

import (
	"context"
	"os"
	"testing"
	"time"

	adminrepo "github.com/baobaochat/server/internal/admin/repo"
	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGRbacDefaultMember(t *testing.T) {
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
		t.Fatalf("迁移: %v", err)
	}
	roles := adminrepo.NewPostgresRoles(pool)
	orgs := orgrepo.NewPostgres(pool)

	suffix := time.Now().Format("150405.000000000")
	plainID, bossID := ids.NewUserID(), ids.NewUserID()
	t.Cleanup(func() {
		_, _ = pool.Exec(context.Background(), `DELETE FROM user_role WHERE user_id IN ($1,$2)`, plainID, bossID)
		_, _ = pool.Exec(context.Background(), `DELETE FROM users WHERE id IN ($1,$2)`, plainID, bossID)
		_, _ = pool.Exec(context.Background(), `DELETE FROM role WHERE name IN ('普通成员','临时管理员')`)
	})
	// 库里已有的角色（生产种子）会挡住同名插入——只清理本轮造的临时角色；
	// 普通成员若已存在则直接复用（seedBuiltinRoles 幂等语义）
	_, _ = pool.Exec(ctx, `DELETE FROM role WHERE name='临时管理员' AND is_builtin=false`)

	seedBuiltinRoles(roles)
	seedBuiltinRoles(roles) // 幂等

	for _, u := range []orgapi.User{
		{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "pg-plain-" + suffix, DisplayName: "PG Plain",
			Status: orgapi.UserStatusActive, ID: plainID},
		{TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "pg-boss-" + suffix, DisplayName: "PG Boss",
			Status: orgapi.UserStatusActive, ID: bossID},
	} {
		if _, err := orgs.CreateUser(ctx, u); err != nil {
			t.Fatalf("建用户: %v", err)
		}
	}
	// boss 已有管理员角色（模拟存量账号），plain 零授权（模拟历史遗留）
	if !grantBuiltinRole(ctx, roles, bossID, builtinRoleAdmin) {
		t.Fatal("管理员角色授权失败（种子异常）")
	}

	backfillMemberRole(orgs, roles)

	perms, err := roles.PermissionPointsOf(ctx, 1, plainID)
	if err != nil {
		t.Fatalf("权限点读取: %v", err)
	}
	has := func(list []string, want string) bool {
		for _, p := range list {
			if p == want {
				return true
			}
		}
		return false
	}
	if !has(perms, "im:message:send") {
		t.Fatalf("零授权账号应回填普通成员（im:message:send），得到 %v", perms)
	}
	if has(perms, "doc:file:edit") || has(perms, "im:conv:manage") {
		t.Fatalf("默认授权不该带高危点: %v", perms)
	}
	if gs, _ := roles.ListUserRoles(ctx, 1, bossID); len(gs) != 1 {
		t.Fatalf("已有管理员角色的账号不该被叠挂普通成员，授权数=%d", len(gs))
	}

	// 幂等：再跑一次不新增授权行（PG 上走的是显式查重 + uk 兜底路径）
	before, _ := roles.ListUserRoles(ctx, 1, plainID)
	backfillMemberRole(orgs, roles)
	after, _ := roles.ListUserRoles(ctx, 1, plainID)
	if len(before) != len(after) {
		t.Fatalf("回填应幂等：前 %d 后 %d", len(before), len(after))
	}
}
