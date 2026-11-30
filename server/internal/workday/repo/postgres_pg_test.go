//go:build pg

// workday 域 PG 仓储冒烟（build tag `pg`，默认 go test 不编译；mail 域同款约定）。
// 核心目的：真库验证 uuid 列 SQL（2026-11-30 workday_calendar.updated_by 切 uuid 后，
// upsert 写入合法 uuid 与 ids.Nil 哨兵的路径；0 哨兵列 DEFAULT 即 ids.Nil）。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:...@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/workday/repo/ -run TestPGWorkdaySmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库（已预迁移，严禁 DROP SCHEMA）。
// 主键=(tenant_id,day)：用一次性随机租户号隔离，多代理同库互不踩行，结束清理。
package workdayrepo

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGWorkdaySmoke(t *testing.T) {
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
	tenantID := 9_000_000_000 + time.Now().UnixNano()%1_000_000_000 // 无 FK，仅冒烟隔离用
	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM public.workday_calendar WHERE tenant_id=$1`, tenantID)
	})

	r := NewPostgres(pool)
	operator := ids.NewUserID() // 合法 uuid 形态（v7）

	d1 := time.Date(2026, 12, 25, 0, 0, 0, 0, time.UTC)
	d2 := time.Date(2026, 12, 26, 0, 0, 0, 0, time.UTC)
	from := time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)
	to := time.Date(2027, 1, 1, 0, 0, 0, 0, time.UTC)

	// ① UpsertDays → Year 回读（updated_by=合法 uuid 走 uuid 列）
	if err := r.UpsertMany(ctx, []Override{{
		TenantID: tenantID, Day: d1, DayType: 3, Name: "pgsmoke-假", Source: "manual", UpdatedBy: operator,
	}}); err != nil {
		t.Fatalf("UpsertMany: %v", err)
	}
	list, err := r.ListYear(ctx, tenantID, from, to)
	if err != nil || len(list) != 1 {
		t.Fatalf("ListYear 应 1 行: %v %d", err, len(list))
	}
	if got := list[0]; got.Day.Format("2006-01-02") != "2026-12-25" || got.DayType != 3 ||
		got.Name != "pgsmoke-假" || got.Source != "manual" || got.UpdatedBy != operator {
		t.Fatalf("回读不符: %+v (want updated_by=%s)", got, operator)
	}

	// ② 同日再写 = 覆盖（PK 冲突走 ON CONFLICT DO UPDATE）
	if err := r.UpsertMany(ctx, []Override{{
		TenantID: tenantID, Day: d1, DayType: 1, Name: "pgsmoke-调休", Source: "import", UpdatedBy: operator,
	}}); err != nil {
		t.Fatalf("UpsertMany(覆盖): %v", err)
	}
	list, err = r.ListYear(ctx, tenantID, from, to)
	if err != nil || len(list) != 1 || list[0].DayType != 1 ||
		list[0].Name != "pgsmoke-调休" || list[0].Source != "import" {
		t.Fatalf("同日再写应覆盖且不增行: %v %+v", err, list)
	}

	// ③ updated_by=ids.Nil（"00000000-…"哨兵）写入不炸，回读保持哨兵
	if err := r.UpsertMany(ctx, []Override{{
		TenantID: tenantID, Day: d2, DayType: 2, Name: "", Source: "default", UpdatedBy: ids.Nil,
	}}); err != nil {
		t.Fatalf("UpsertMany(updated_by=ids.Nil): %v", err)
	}
	list, err = r.ListYear(ctx, tenantID, from, to)
	if err != nil || len(list) != 2 {
		t.Fatalf("ListYear 应 2 行: %v %d", err, len(list))
	}
	var nilRow *Override
	for i := range list {
		if list[i].Day.Format("2006-01-02") == "2026-12-26" {
			nilRow = &list[i]
		}
	}
	if nilRow == nil || nilRow.UpdatedBy != ids.Nil || nilRow.DayType != 2 || nilRow.Name != "" {
		t.Fatalf("ids.Nil 哨兵行回读不符: %+v", nilRow)
	}

	// ④ DeleteMany 后 Year 空
	if err := r.DeleteMany(ctx, tenantID, []time.Time{d1, d2}); err != nil {
		t.Fatalf("DeleteMany: %v", err)
	}
	if list, err = r.ListYear(ctx, tenantID, from, to); err != nil || len(list) != 0 {
		t.Fatalf("DeleteMany 后应空: %v %d", err, len(list))
	}
}
