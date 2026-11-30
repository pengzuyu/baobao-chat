//go:build pg

// sticker 域 PG 仓储冒烟（build tag `pg`，默认 go test 不编译；mail 域同款）。
// 核心目的：0008 owner_id 列改 uuid 后真库验证（个人集 owner=UUIDv7 串直通、
// 公共集 owner=ids.Nil 哨兵 ↔ NULL 双向回填）。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:...@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/sticker/repo/ -run TestPGStickerSmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库：测试数据带纳秒后缀（前缀
// pgsmoke-st-，多代理同库防互踩），结束清理。
package stickerrepo

import (
	"context"
	"os"
	"strconv"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGStickerSmoke(t *testing.T) {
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
	// 迁移幂等：库已预迁移时按版本记录跳过
	if err := bbcpg.Migrate(ctx, pool); err != nil {
		t.Fatalf("迁移: %v", err)
	}
	sfx := strconv.FormatInt(time.Now().UnixNano(), 10)
	t.Cleanup(func() { // 清理本轮及历史遗留的冒烟数据（无外键，先条目后集）
		_, _ = pool.Exec(ctx, `DELETE FROM sticker WHERE set_id IN
			(SELECT id FROM sticker_set WHERE name LIKE 'pgsmoke-st-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM sticker_set WHERE name LIKE 'pgsmoke-st-%'`)
	})

	r := NewPostgres(pool)
	owner := ids.NewUserID() // 个人集归属（UUIDv7 串；0008 owner_id 已切 uuid）

	// ① 个人集：owner=合法 uuid 形态写入 → 单查/列表回读 owner 直通
	priv, err := r.InsertSet(ctx, Set{TenantID: 1, Name: "pgsmoke-st-私有-" + sfx, OwnerID: owner})
	if err != nil || priv.ID == 0 {
		t.Fatalf("InsertSet(个人集): %v id=%d", err, priv.ID)
	}
	if priv.CreatedAt.IsZero() {
		t.Fatal("InsertSet 应回读 created_at")
	}
	got, err := r.GetSet(ctx, priv.ID)
	if err != nil {
		t.Fatalf("GetSet(个人集): %v", err)
	}
	if got.OwnerID != owner || got.Status != 1 || got.TenantID != 1 {
		t.Fatalf("GetSet(个人集) 字段不符: owner=%q status=%d tenant=%d", got.OwnerID, got.Status, got.TenantID)
	}
	sets, err := r.ListSets(ctx, 1)
	if err != nil {
		t.Fatalf("ListSets: %v", err)
	}
	found := false
	for _, s := range sets {
		if s.ID == priv.ID {
			found = true
			if s.OwnerID != owner || s.Name != "pgsmoke-st-私有-"+sfx {
				t.Fatalf("ListSets 回读 owner/name 不符: %+v", s)
			}
		}
	}
	if !found {
		t.Fatal("ListSets 缺个人集")
	}

	// ② 公共集：owner=ids.Nil 哨兵 → 落 NULL → 读侧回填 ids.Nil
	pub, err := r.InsertSet(ctx, Set{TenantID: 1, Name: "pgsmoke-st-公共-" + sfx, OwnerID: ids.Nil})
	if err != nil || pub.ID == 0 {
		t.Fatalf("InsertSet(公共集): %v", err)
	}
	var dbOwner *string
	if err := pool.QueryRow(ctx, `SELECT owner_id FROM sticker_set WHERE id=$1`, pub.ID).Scan(&dbOwner); err != nil {
		t.Fatalf("查库 owner_id: %v", err)
	}
	if dbOwner != nil {
		t.Fatalf("公共集 owner 库里应为 NULL，实际 %q", *dbOwner)
	}
	gotPub, err := r.GetSet(ctx, pub.ID)
	if err != nil || gotPub.OwnerID != ids.Nil {
		t.Fatalf("GetSet(公共集) 应回填 ids.Nil: %v owner=%q", err, gotPub.OwnerID)
	}
	sets, _ = r.ListSets(ctx, 1)
	for _, s := range sets {
		if s.ID == pub.ID && s.OwnerID != ids.Nil {
			t.Fatalf("ListSets(公共集) 应回填 ids.Nil: %+v", s)
		}
	}

	// ③ 条目：AddItem/ListItems/RemoveItem（file_id 引 file 表自增 id，本测试不动 file 表）
	it1, err := r.InsertItem(ctx, Item{TenantID: 1, SetID: priv.ID, FileID: 900001, Name: "pgsmoke-item-1", Sort: 1})
	if err != nil || it1.ID == 0 {
		t.Fatalf("InsertItem: %v", err)
	}
	if _, err := r.InsertItem(ctx, Item{TenantID: 1, SetID: priv.ID, FileID: 900001, Name: "pgsmoke-item-dup", Sort: 2}); err != ErrDupItem {
		t.Fatalf("同集同图应 ErrDupItem: %v", err)
	}
	it2, err := r.InsertItem(ctx, Item{TenantID: 1, SetID: pub.ID, FileID: 900002, Sort: 1})
	if err != nil || it2.ID == 0 {
		t.Fatalf("InsertItem(公共集): %v", err)
	}
	items, err := r.ListItemsOfSets(ctx, []int64{priv.ID, pub.ID})
	if err != nil || len(items) != 2 {
		t.Fatalf("ListItemsOfSets: %v n=%d", err, len(items))
	}
	byID := map[int64]Item{}
	for _, it := range items {
		byID[it.ID] = it
	}
	if it := byID[it1.ID]; it.SetID != priv.ID || it.FileID != 900001 || it.Name != "pgsmoke-item-1" || it.Sort != 1 {
		t.Fatalf("条目①回读不符: %+v", it)
	}
	if it := byID[it2.ID]; it.SetID != pub.ID || it.FileID != 900002 || it.Name != "" {
		t.Fatalf("条目②回读不符（name NULL 应空串）: %+v", it)
	}
	if g, err := r.GetItem(ctx, it1.ID); err != nil || g.FileID != 900001 {
		t.Fatalf("GetItem: %v %+v", err, g)
	}

	// ④ 封面 + 启禁
	if err := r.UpdateSetCover(ctx, priv.ID, 900100); err != nil {
		t.Fatalf("UpdateSetCover: %v", err)
	}
	if g, _ := r.GetSet(ctx, priv.ID); g.CoverFileID != 900100 {
		t.Fatalf("封面未回读: %d", g.CoverFileID)
	}
	if err := r.UpdateSetStatus(ctx, priv.ID, 2); err != nil {
		t.Fatalf("UpdateSetStatus(停用): %v", err)
	}
	if g, _ := r.GetSet(ctx, priv.ID); g.Status != 2 {
		t.Fatalf("停用未生效: %d", g.Status)
	}
	if err := r.UpdateSetStatus(ctx, priv.ID, 1); err != nil {
		t.Fatalf("UpdateSetStatus(启用): %v", err)
	}
	if err := r.UpdateSetStatus(ctx, 0, 1); err != ErrNotFound {
		t.Fatalf("不存在集应 ErrNotFound: %v", err)
	}

	// ⑤ RemoveItem + 删除不存在幂等口径
	if err := r.DeleteItem(ctx, it2.ID); err != nil {
		t.Fatalf("DeleteItem: %v", err)
	}
	if err := r.DeleteItem(ctx, it2.ID); err != ErrNotFound {
		t.Fatalf("重复删条目应 ErrNotFound: %v", err)
	}
	items, _ = r.ListItemsOfSets(ctx, []int64{priv.ID, pub.ID})
	if len(items) != 1 || items[0].ID != it1.ID {
		t.Fatalf("删除后剩 1: %+v", items)
	}

	// ⑥ 删集连带条目
	if err := r.DeleteSet(ctx, priv.ID); err != nil {
		t.Fatalf("DeleteSet: %v", err)
	}
	if _, err := r.GetSet(ctx, priv.ID); err != ErrNotFound {
		t.Fatalf("删集后应 ErrNotFound: %v", err)
	}
	if items, _ := r.ListItemsOfSets(ctx, []int64{priv.ID}); len(items) != 0 {
		t.Fatalf("删集应连带条目: %d", len(items))
	}
}
