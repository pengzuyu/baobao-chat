//go:build pg

// org 域 PG 仓储冒烟（build tag `pg`，默认 go test 不编译；mail 域同款约定）。
// 核心目的：真库验证 uuid 列 SQL（2026-11-30 users.id 切 UUIDv7 后，
// CreateUser 库端落 uuid、GetUser/ListUsers cursor（uuid 二进制序）与
// user_dept/user_id 全链路类型匹配）。uuid 用例口径同 message 域冒烟。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:...@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/org/repo/ -run TestPGOrgSmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库（已预迁移，严禁 DROP SCHEMA）：
// 数据带纳秒后缀（前缀 pgsmoke-org-，与他包冒烟互不干扰），结束清理。
package orgrepo

import (
	"context"
	"os"
	"strconv"
	"testing"
	"time"

	"github.com/google/uuid"

	orgapi "github.com/baobaochat/server/internal/org/api"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGOrgSmoke(t *testing.T) {
	dsn := os.Getenv("BBC_PG_TEST_DSN")
	if dsn == "" {
		t.Skip("BBC_PG_TEST_DSN 未设置，跳过 PG 集成测试")
	}
	ctx := context.Background()
	pool, err := bbcpg.New(ctx, dsn)
	if err != nil {
		t.Fatalf("建池: %v", err)
	}
	// t.Cleanup LIFO：先注册 pool.Close（最后执行），数据清理在连接存活期间执行
	t.Cleanup(pool.Close)
	if err := bbcpg.Migrate(ctx, pool); err != nil {
		t.Fatalf("迁移（应幂等，库已预迁移）: %v", err)
	}
	sfx := strconv.FormatInt(time.Now().UnixNano(), 10)
	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM user_dept WHERE user_id IN
			(SELECT id FROM users WHERE employee_no LIKE 'pgsmoke-org-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM user_dept WHERE dept_id IN
			(SELECT id FROM dept WHERE name LIKE 'pgsmoke-org-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM dept WHERE name LIKE 'pgsmoke-org-%'`)
		_, _ = pool.Exec(ctx, `DELETE FROM users WHERE employee_no LIKE 'pgsmoke-org-%'`)
	})

	r := NewPostgres(pool)

	// ① CreateUser（ID 留空 → 库端应落 UUIDv7 形态）
	mk := func(no string) orgapi.User {
		return orgapi.User{
			TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: no,
			DisplayName: "Smoke-" + no, Email: no + "@bbc.io",
			PasswordHash: "x", Status: orgapi.UserStatusActive,
			MustChangePassword: true, // 供 SetPassword 断言清位
		}
	}
	u1, err := r.CreateUser(ctx, mk("pgsmoke-org-"+sfx+"-u1"))
	if err != nil || u1.ID == "" {
		t.Fatalf("CreateUser: %v %+v", err, u1)
	}
	pid, err := uuid.Parse(u1.ID)
	if err != nil {
		t.Fatalf("用户 id 应为合法 uuid 形态: %v %q", err, u1.ID)
	}
	if v := pid.Version(); v != 7 {
		t.Fatalf("用户 id 应为 UUIDv7，得到 v%d: %q", v, u1.ID)
	}
	u2, err := r.CreateUser(ctx, mk("pgsmoke-org-"+sfx+"-u2"))
	if err != nil || u2.ID == u1.ID {
		t.Fatalf("CreateUser#2: %v %+v", err, u2)
	}
	u3, err := r.CreateUser(ctx, mk("pgsmoke-org-"+sfx+"-u3"))
	if err != nil || u3.ID == u1.ID || u3.ID == u2.ID {
		t.Fatalf("CreateUser#3: %v %+v", err, u3)
	}

	// ② GetUser / GetUserByLogin 回读（工号/邮箱任一可登录）
	got, err := r.GetUser(ctx, u1.ID)
	if err != nil || got == nil || got.DisplayName != "Smoke-pgsmoke-org-"+sfx+"-u1" ||
		got.Status != orgapi.UserStatusActive || !got.MustChangePassword || got.Email != "pgsmoke-org-"+sfx+"-u1@bbc.io" {
		t.Fatalf("GetUser: %v %+v", err, got)
	}
	byEmp, err := r.GetUserByLogin(ctx, 1, "pgsmoke-org-"+sfx+"-u1")
	if err != nil || byEmp == nil || byEmp.ID != u1.ID {
		t.Fatalf("GetUserByLogin(工号): %v %+v", err, byEmp)
	}
	byMail, err := r.GetUserByLogin(ctx, 1, "pgsmoke-org-"+sfx+"-u1@bbc.io")
	if err != nil || byMail == nil || byMail.ID != u1.ID {
		t.Fatalf("GetUserByLogin(邮箱): %v %+v", err, byMail)
	}
	if _, err := r.GetUser(ctx, "11111111-1111-7111-8111-999999999999"); err != orgapi.ErrUserNotFound {
		t.Fatalf("GetUser(不存在) 应 ErrUserNotFound，得到 %v", err)
	}

	// ③ ListUsers：keyword 匹配 + cursor 翻页（uuid 二进制序=时间序，升序）
	page1, more, err := r.ListUsers(ctx, orgapi.UserListFilter{
		TenantID: 1, Keyword: "pgsmoke-org-" + sfx, Limit: 2,
	})
	if err != nil || len(page1) != 2 || !more {
		t.Fatalf("ListUsers 首页应 2 条 has_more=true: %v %d more=%v", err, len(page1), more)
	}
	if page1[0].ID >= page1[1].ID { // 升序 = uuid 序
		t.Fatalf("首页应按 uuid 升序: %q %q", page1[0].ID, page1[1].ID)
	}
	cursor := page1[1].ID
	page2, more2, err := r.ListUsers(ctx, orgapi.UserListFilter{
		TenantID: 1, Keyword: "pgsmoke-org-" + sfx, Cursor: cursor, Limit: 2,
	})
	if err != nil || len(page2) != 1 || more2 {
		t.Fatalf("ListUsers 次页应 1 条 has_more=false: %v %d more=%v", err, len(page2), more2)
	}
	if page2[0].ID <= cursor {
		t.Fatalf("cursor 翻页应严格大于游标: %q <= %q", page2[0].ID, cursor)
	}
	all := map[string]bool{u1.ID: false, u2.ID: false, u3.ID: false}
	for _, u := range [][]orgapi.User{page1, page2} {
		for _, x := range u {
			if _, ok := all[x.ID]; !ok {
				t.Fatalf("翻页混入他人用户: %q", x.ID)
			}
			all[x.ID] = true
		}
	}
	for id, seen := range all {
		if !seen {
			t.Fatalf("翻页漏用户: %q", id)
		}
	}

	// ④ SetUserStatus / SetPassword（清首登标志）/ SetUserSignature 生效
	if err := r.SetUserStatus(ctx, u1.ID, orgapi.UserStatusDisabled); err != nil {
		t.Fatalf("SetUserStatus: %v", err)
	}
	if got, _ := r.GetUser(ctx, u1.ID); got.Status != orgapi.UserStatusDisabled {
		t.Fatalf("禁用未生效: %+v", got)
	}
	if err := r.SetUserStatus(ctx, "11111111-1111-7111-8111-999999999999", 2); err != orgapi.ErrUserNotFound {
		t.Fatalf("SetUserStatus(不存在) 应 ErrUserNotFound，得到 %v", err)
	}
	if err := r.SetPassword(ctx, 1, u1.ID, "pgsmoke-newhash"); err != nil {
		t.Fatalf("SetPassword: %v", err)
	}
	if got, _ := r.GetUser(ctx, u1.ID); got.PasswordHash != "pgsmoke-newhash" || got.MustChangePassword {
		t.Fatalf("SetPassword 改密/清首登标志未生效: %+v", got)
	}
	sig := "pgsmoke-签名-" + sfx
	if err := r.SetUserSignature(ctx, u1.ID, sig); err != nil {
		t.Fatalf("SetUserSignature: %v", err)
	}
	if got, _ := r.GetUser(ctx, u1.ID); got.Signature != sig {
		t.Fatalf("签名未生效: %+v", got)
	}

	// ⑤ 部门挂/卸：AttachUser×2 → ListUserDepts → DetachUser primary → 剩余接任
	d1, err := r.CreateDept(ctx, 1, 0, "pgsmoke-org-dept-a-"+sfx, 0)
	if err != nil || d1.ID == 0 {
		t.Fatalf("CreateDept#1: %v %+v", err, d1)
	}
	d2, err := r.CreateDept(ctx, 1, 0, "pgsmoke-org-dept-b-"+sfx, 0)
	if err != nil || d2.ID == 0 || d2.ID == d1.ID {
		t.Fatalf("CreateDept#2: %v %+v", err, d2)
	}
	if err := r.AttachUser(ctx, 1, u1.ID, d1.ID, true); err != nil {
		t.Fatalf("AttachUser(d1 primary): %v", err)
	}
	if err := r.AttachUser(ctx, 1, u1.ID, d2.ID, false); err != nil {
		t.Fatalf("AttachUser(d2): %v", err)
	}
	if err := r.AttachUser(ctx, 1, u1.ID, d2.ID, false); err != nil { // UK 幂等
		t.Fatalf("AttachUser(重复应幂等): %v", err)
	}
	rows, err := r.ListUserDepts(ctx, 1, u1.ID)
	if err != nil || len(rows) != 2 {
		t.Fatalf("ListUserDepts 应 2 行: %v %+v", err, rows)
	}
	primaryAt := map[int64]bool{}
	for _, row := range rows {
		primaryAt[row.DeptID] = row.IsPrimary
	}
	if !primaryAt[d1.ID] || primaryAt[d2.ID] {
		t.Fatalf("primary 应为 d1: %+v", rows)
	}
	if err := r.DetachUser(ctx, 1, u1.ID, d1.ID); err != nil {
		t.Fatalf("DetachUser(primary): %v", err)
	}
	rows, err = r.ListUserDepts(ctx, 1, u1.ID)
	if err != nil || len(rows) != 1 || rows[0].DeptID != d2.ID || !rows[0].IsPrimary {
		t.Fatalf("卸 primary 后剩余部门应接任: %v %+v", err, rows)
	}
	if err := r.DetachUser(ctx, 1, u1.ID, d2.ID); err != nil {
		t.Fatalf("DetachUser#2: %v", err)
	}
	if rows, _ = r.ListUserDepts(ctx, 1, u1.ID); len(rows) != 0 {
		t.Fatalf("卸尽应空: %+v", rows)
	}
	if err := r.DetachUser(ctx, 1, u1.ID, d1.ID); err != nil { // 未挂载幂等
		t.Fatalf("DetachUser(幂等): %v", err)
	}
}

// 用户删除/恢复终态链（2026-12-19 用户删除功能）：disabled_at 落库/终态擦除/
// 工号释放（部分唯一索引 status<>3）/ 恢复回禁用态。须真库验证——
// uk_users_tenant_empno_live 部分唯一索引与 UPDATE ... status<>3 语义在内存版无法覆盖
func TestPGUserDeleteRestore(t *testing.T) {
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
	base := "pgsmoke-org-" + sfx
	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM users WHERE employee_no LIKE $1`, base+"%")
	})
	r := NewPostgres(pool)

	empno := base + "-del"
	u, err := r.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: empno,
		DisplayName: "Del-" + sfx, PasswordHash: "x",
		Status: orgapi.UserStatusActive, DisabledAt: time.Now().Add(-8 * 24 * time.Hour), // 导入即禁用（8 天前）
	})
	if err != nil {
		t.Fatalf("CreateUser(带 disabled_at): %v", err)
	}
	if got, _ := r.GetUser(ctx, u.ID); got.DisabledAt.IsZero() {
		t.Fatalf("disabled_at 应回读非零: %+v", got)
	}
	// 删除：终态 + 凭证/PII 擦除
	if err := r.DeleteUser(ctx, 1, u.ID, u.ID); err != nil {
		t.Fatalf("DeleteUser: %v", err)
	}
	got, err := r.GetUser(ctx, u.ID)
	if err != nil || got.Status != orgapi.UserStatusDeleted {
		t.Fatalf("应终态 3: %v %+v", err, got)
	}
	if got.PasswordHash != "" || got.Phone != "" {
		t.Fatalf("凭证/PII 应擦除: %+v", got)
	}
	// 工号释放：GetUserByLogin 查不到；同工号新用户可建（部分唯一索引放行）
	if dup, err := r.GetUserByLogin(ctx, 1, empno); err == nil && dup != nil {
		t.Fatalf("已注销行不应被登录名命中: %+v", dup)
	}
	u2, err := r.CreateUser(ctx, orgapi.User{
		TenantID: 1, Type: orgapi.UserTypeHuman, EmployeeNo: empno,
		DisplayName: "Reuse-" + sfx, PasswordHash: "y", Status: orgapi.UserStatusActive,
	})
	if err != nil {
		t.Fatalf("注销后同工号应可复用（部分唯一索引）: %v", err)
	}
	if u2.ID == u.ID {
		t.Fatal("新用户应为新 uid")
	}
	// 上面已建同工号新账号：此时恢复 u 必须失败（uk_users_tenant_empno_live 守卫）
	if err := r.RestoreUser(ctx, 1, u.ID); err == nil {
		t.Fatal("工号已被复用时恢复应失败")
	}
	// 工号未复用场景：临时让位（删 u2 的占用行不可行——删行非本功能语义；改用新工号
	// 验证恢复主路径）：把 u2 改到独立工号后 u 恢复应成功
	if err := r.RenameUser(ctx, 1, u2.ID, "Reuse2-"+sfx, base+"-reuse2", base+"-reuse2@bbc.io"); err != nil {
		t.Fatalf("RenameUser(腾工号): %v", err)
	}
	if err := r.RestoreUser(ctx, 1, u.ID); err != nil {
		t.Fatalf("RestoreUser(工号空闲): %v", err)
	}
	if got, _ := r.GetUser(ctx, u.ID); got.Status != orgapi.UserStatusDisabled {
		t.Fatalf("恢复应回禁用态: %+v", got)
	}
	if err := r.DeleteUser(ctx, 1, u.ID, u.ID); err != nil {
		t.Fatalf("二次删除: %v", err)
	}
	if err := r.DeleteUser(ctx, 1, u.ID, u.ID); err != nil {
		t.Fatalf("重复删除应幂等: %v", err)
	}
	if err := r.DeleteUser(ctx, 1, "11111111-1111-7111-8111-999999999999", u.ID); err != orgapi.ErrUserNotFound {
		t.Fatalf("不存在应 ErrUserNotFound: %v", err)
	}
}
