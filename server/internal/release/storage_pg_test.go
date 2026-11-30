//go:build pg

// release 存储层 PG 冒烟（build tag `pg`，默认 go test 不编译）。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:test@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/release/ -run TestPGReleaseStoreSmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库：租户号/版本号带纳秒尾防多代理互踩，
// 结束只删本轮行。核心目的：2026-11-30 client_release.created_by 切 uuid 后，真库
// 过一遍 upsert(draft 可编辑)/publish(不可变)/revoke(可再发布)/清单快照读全链路 SQL。
package release

import (
	"context"
	"errors"
	"os"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"

	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGReleaseStoreSmoke(t *testing.T) {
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
		t.Fatalf("迁移（应含 client_release 表）: %v", err)
	}
	sfx := strconv.FormatInt(time.Now().UnixNano(), 10)
	tail, _ := strconv.ParseInt(sfx[len(sfx)-9:], 10, 64)
	tenant := 9_000_000_000 + tail // 独占租户号：通道级读全隔离，不受库内存量干扰
	createdBy := uuid.NewString()                     // 操作者 uid（uuid 形态直通 created_by）
	ver := "0.0." + sfx[len(sfx)-9:]                  // 版本段纳秒尾，天然唯一
	platform, filename := "darwin-aarch64", "bbc-"+sfx+".app.tar.gz"
	sig := "minisign-pgsmoke-" + sfx
	storageKey := StorageKeyFor(ver, platform, filename)

	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM client_release WHERE tenant_id=$1`, tenant)
	})

	st := NewStore(pool)
	m := NewModule(pool, Options{PublicBase: "http://pgsmoke.local"}, nil, nil, nil)

	in := &Record{
		Version: ver, Channel: ChannelStable, Platform: platform, Filename: filename,
		Size: 1 << 20, SHA256: strings.Repeat("ab", 32), StorageKey: storageKey,
		Signature: sig, Notes: "pgsmoke 发布冒烟",
	}

	// ① 登记 draft（created_by=uuid 形态直通 uuid 列）
	rec, err := st.Upsert(ctx, tenant, in, createdBy)
	if err != nil || rec == nil || rec.ID == 0 || rec.Status != StatusDraft {
		t.Fatalf("Upsert draft: %v %+v", err, rec)
	}
	var gotBy string
	if err := pool.QueryRow(ctx, `SELECT created_by::text FROM client_release WHERE id=$1`, rec.ID).
		Scan(&gotBy); err != nil || gotBy != createdBy {
		t.Fatalf("created_by uuid 落库: %v %q", err, gotBy)
	}

	// ② 同键再 Upsert = draft 可编辑覆盖（同 ID、内容更新）
	chg := *in
	chg.Size = 2 << 20
	chg.SHA256 = strings.Repeat("cd", 32)
	rec2, err := st.Upsert(ctx, tenant, &chg, createdBy)
	if err != nil || rec2.ID != rec.ID || rec2.Size != chg.Size || rec2.SHA256 != chg.SHA256 {
		t.Fatalf("draft 二次 Upsert 应可编辑: %v %+v vs %+v", err, rec2, rec)
	}

	// ③ 通道列表（独占租户：恰 1 行）
	items, err := st.ListByChannel(ctx, tenant, ChannelStable)
	if err != nil || len(items) != 1 || items[0].ID != rec.ID {
		t.Fatalf("ListByChannel: %v %d", err, len(items))
	}

	// ④ 发布 → 同键 Upsert 应 ErrNotEditable（制品不可变）
	if n, err := st.PublishVersion(ctx, tenant, ChannelStable, ver, ""); err != nil || n != 1 {
		t.Fatalf("PublishVersion: %v n=%d", err, n)
	}
	if _, err := st.Upsert(ctx, tenant, &chg, createdBy); !errors.Is(err, ErrNotEditable) {
		t.Fatalf("已发布后 Upsert 应 ErrNotEditable: %v", err)
	}
	pub, err := st.PublishedByChannel(ctx, tenant, ChannelStable)
	if err != nil || len(pub) != 1 || pub[0].ID != rec.ID ||
		pub[0].Status != StatusPublished || pub[0].PublishedAt.IsZero() {
		t.Fatalf("PublishedByChannel: %v %+v", err, pub)
	}

	// ⑤ 发布快照读：updater 清单（版本+签名载荷）+ 官网下载信息
	mf, err := m.LatestManifest(ctx, tenant, ChannelStable, "http://pgsmoke.local")
	if err != nil || mf.Version != ver || mf.Platforms[platform].Signature != sig ||
		mf.Platforms[platform].URL == "" {
		t.Fatalf("LatestManifest: %v %+v", err, mf)
	}
	if !strings.Contains(mf.Platforms[platform].URL, storageKey) {
		t.Fatalf("清单载荷直链应含 storage_key: %+v", mf.Platforms[platform])
	}
	info, err := m.Info(ctx, tenant, ChannelStable, "http://pgsmoke.local")
	if err != nil || len(info.Downloads) != 1 || info.Downloads[0].SHA256 != chg.SHA256 ||
		!strings.Contains(info.Downloads[0].URL, storageKey) {
		t.Fatalf("Info: %v %+v", err, info.Downloads)
	}

	// ⑥ 撤回 → 清单消失 → 可重新发布（0.1.6 修：revoked 也是「已登记未分发」可再发布）
	if n, err := st.RevokeVersion(ctx, tenant, ChannelStable, ver, ""); err != nil || n != 1 {
		t.Fatalf("RevokeVersion: %v n=%d", err, n)
	}
	if pub, err := st.PublishedByChannel(ctx, tenant, ChannelStable); err != nil || len(pub) != 0 {
		t.Fatalf("撤回后 published 应空: %v %d", err, len(pub))
	}
	if mf, err := m.LatestManifest(ctx, tenant, ChannelStable, "http://pgsmoke.local"); err != nil || mf.Version != "" {
		t.Fatalf("撤回后清单应空: %v version=%q", err, mf.Version)
	}
	if n, err := st.PublishVersion(ctx, tenant, ChannelStable, ver, ""); err != nil || n != 1 {
		t.Fatalf("撤回后重发布: %v n=%d", err, n)
	}
	if n, err := st.TouchVersion(ctx, tenant, ChannelStable, ver, platform); err != nil || n != 1 {
		t.Fatalf("TouchVersion 回滚指针: %v n=%d", err, n)
	}

	// ⑦ published 不可删；撤回后可删
	if err := st.DeleteDraft(ctx, tenant, rec.ID); !errors.Is(err, ErrNotEditable) {
		t.Fatalf("published 删除应 ErrNotEditable: %v", err)
	}
	if n, err := st.RevokeVersion(ctx, tenant, ChannelStable, ver, ""); err != nil || n != 1 {
		t.Fatalf("再撤回: %v n=%d", err, n)
	}
	if err := st.DeleteDraft(ctx, tenant, rec.ID); err != nil {
		t.Fatalf("revoked 删除: %v", err)
	}
	if items, err := st.ListByChannel(ctx, tenant, ChannelStable); err != nil || len(items) != 0 {
		t.Fatalf("删除后应无残留: %v %d", err, len(items))
	}
}
