//go:build pg

package orgrepo

import (
	"context"
	"os"
	"strconv"
	"testing"
	"time"

	orgapi "github.com/baobaochat/server/internal/org/api"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

// TestPGMoveUserPrimaryDept 换部门（拖拽调整所属组织）真库验证：目标成主部门、
// 旧主部门挂靠移出、次部门保留、其它 primary 清零（user_dept 无唯一 primary 约束，
// 全靠本方法显式清）、dept_id=0 移出全部、部门不存在/跨租户拒
func TestPGMoveUserPrimaryDept(t *testing.T) {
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
	sfx := strconv.FormatInt(time.Now().UnixNano(), 10)
	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM user_dept WHERE user_id IN
			(SELECT id FROM users WHERE employee_no LIKE 'pgsmoke-move-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM user_dept WHERE dept_id IN
			(SELECT id FROM dept WHERE name LIKE 'pgsmoke-move-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM dept WHERE name LIKE 'pgsmoke-move-%'`)
		_, _ = pool.Exec(ctx, `DELETE FROM users WHERE employee_no LIKE 'pgsmoke-move-%'`)
	})
	r := NewPostgres(pool)
	u, err := r.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: "pgsmoke-move-" + sfx,
		DisplayName: "Move-" + sfx, PasswordHash: "x", Status: orgapi.UserStatusActive,
	})
	if err != nil {
		t.Fatalf("CreateUser: %v", err)
	}
	d1, err := r.CreateDept(ctx, 1, 0, "pgsmoke-move-a-"+sfx, 0)
	if err != nil {
		t.Fatalf("CreateDept#1: %v", err)
	}
	d2, err := r.CreateDept(ctx, 1, 0, "pgsmoke-move-b-"+sfx, 0)
	if err != nil {
		t.Fatalf("CreateDept#2: %v", err)
	}
	d3, err := r.CreateDept(ctx, 1, 0, "pgsmoke-move-c-"+sfx, 0)
	if err != nil {
		t.Fatalf("CreateDept#3: %v", err)
	}
	if err := r.AttachUser(ctx, 1, u.ID, d1.ID, true); err != nil {
		t.Fatal(err)
	}
	if err := r.AttachUser(ctx, 1, u.ID, d2.ID, false); err != nil {
		t.Fatal(err)
	}
	// 调到 d3：d3 primary，d1（旧主）移出，d2 保留为非 primary
	if err := r.MoveUserPrimaryDept(ctx, 1, u.ID, d3.ID); err != nil {
		t.Fatalf("move: %v", err)
	}
	rows, err := r.ListUserDepts(ctx, 1, u.ID)
	if err != nil || len(rows) != 2 {
		t.Fatalf("应剩 d2+d3 两行（旧主 d1 移出）: %v %+v", err, rows)
	}
	for _, row := range rows {
		switch row.DeptID {
		case d2.ID:
			if row.IsPrimary {
				t.Fatalf("次部门不应成 primary: %+v", rows)
			}
		case d3.ID:
			if !row.IsPrimary {
				t.Fatalf("目标部门应 primary: %+v", rows)
			}
		default:
			t.Fatalf("旧主部门未移出: %+v", rows)
		}
	}
	// 部门不存在 → ErrDeptNotFound；跨租户视同不存在
	if err := r.MoveUserPrimaryDept(ctx, 1, u.ID, 999999999); err != orgapi.ErrDeptNotFound {
		t.Fatalf("部门不存在应拒，得到 %v", err)
	}
	if err := r.MoveUserPrimaryDept(ctx, 2, u.ID, d3.ID); err != orgapi.ErrDeptNotFound {
		t.Fatalf("跨租户部门应拒，得到 %v", err)
	}
	// dept_id=0 移出全部
	if err := r.MoveUserPrimaryDept(ctx, 1, u.ID, 0); err != nil {
		t.Fatalf("移出全部: %v", err)
	}
	if rows, _ := r.ListUserDepts(ctx, 1, u.ID); len(rows) != 0 {
		t.Fatalf("移出后应空集: %+v", rows)
	}
}
