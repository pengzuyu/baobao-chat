//go:build pg

// integration 域 PG 仓储 + notify 聚合真库冒烟（build tag `pg`，默认不编译）。
// 目的：单测只覆盖内存仓，而本域 SQL 用到 jsonb（scope/cursor/meta）、uuid（user_id）、
// ON CONFLICT 与 IS NOT DISTINCT FROM——只有真库能验。同域既有约定见 workday/mail 的
// *_pg_test.go：未设 BBC_PG_TEST_DSN 即 skip；库已预迁移，严禁 DROP SCHEMA；
// 用一次性随机租户号隔离行，结束清理。
//
//	BBC_PG_TEST_DSN='postgres://pg:pg@127.0.0.1:55432/bbc?sslmode=disable' \
//	  go test -tags pg -p 1 ./internal/integration/repo/ ./internal/message/repo/ -v
package integrationrepo

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

const sysGitlab = "gitlab"

func TestPGIntegrationRepoSmoke(t *testing.T) {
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
		t.Fatalf("迁移（应幂等）: %v", err)
	}
	tenantID := 9_100_000_000 + time.Now().UnixNano()%1_000_000_000
	t.Cleanup(func() {
		for _, q := range []string{
			`DELETE FROM public.integration_events WHERE tenant_id=$1`,
			`DELETE FROM public.integration_identities WHERE tenant_id=$1`,
			`DELETE FROM public.integration_sources WHERE tenant_id=$1`,
		} {
			_, _ = pool.Exec(ctx, q, tenantID)
		}
	})

	r := NewPostgres(pool)
	now := time.Now().UTC().Truncate(time.Second)

	// ── 源：upsert / 读取 / 轮换 / 启停 ──
	src := &Source{TenantID: tenantID, System: sysGitlab, Instance: "http://gitlab.corp",
		Verify: VerifyToken, SecretHash: "hash-v1", Enabled: true, RateLimit: 600,
		CreatedAt: now, UpdatedAt: now}
	if err := r.UpsertSource(ctx, src); err != nil {
		t.Fatalf("建源: %v", err)
	}
	got, err := r.GetSource(ctx, tenantID, sysGitlab)
	if err != nil {
		t.Fatalf("读源: %v", err)
	}
	if got.SecretHash != "hash-v1" || !got.Enabled || got.RateLimit != 600 || got.Instance != "http://gitlab.corp" {
		t.Fatalf("源字段不符: %+v", got)
	}

	// upsert 幂等：同 (tenant,system) 再写应更新而非新建
	src.SecretHash, src.RateLimit = "hash-v1", 900
	if err := r.UpsertSource(ctx, src); err != nil {
		t.Fatalf("重写源: %v", err)
	}
	list, err := r.ListSources(ctx, tenantID)
	if err != nil || len(list) != 1 {
		t.Fatalf("源应仍 1 条: %d %v", len(list), err)
	}
	if list[0].RateLimit != 900 {
		t.Fatalf("upsert 未更新: %+v", list[0])
	}

	if err := r.RotateSecret(ctx, tenantID, sysGitlab, "hash-v2", "", now.Add(time.Minute)); err != nil {
		t.Fatalf("轮换: %v", err)
	}
	got, _ = r.GetSource(ctx, tenantID, sysGitlab)
	if got.SecretHash != "hash-v2" || got.PrevSecretHash != "hash-v1" || got.RotatedAt == nil {
		t.Fatalf("轮换后应保留旧哈希双窗口: %+v", got)
	}

	if err := r.SetSourceEnabled(ctx, tenantID, sysGitlab, false); err != nil {
		t.Fatalf("停用: %v", err)
	}
	if got, _ = r.GetSource(ctx, tenantID, sysGitlab); got.Enabled {
		t.Fatalf("应已停用: %+v", got)
	}

	// ── 身份映射：uuid 列 + 反向名查找 + 唯一约束 ──
	lisi, wangwu := ids.NewUserID(), ids.NewUserID()
	if err := r.UpsertIdentity(ctx, &Identity{TenantID: tenantID, UserID: lisi, System: sysGitlab,
		ExternalID: "5678", ExternalName: "lisi", CreatedAt: now, UpdatedAt: now}); err != nil {
		t.Fatalf("绑定李四: %v", err)
	}
	if err := r.UpsertIdentity(ctx, &Identity{TenantID: tenantID, UserID: wangwu, System: sysGitlab,
		ExternalID: "2222", ExternalName: "wangwu", CreatedAt: now, UpdatedAt: now}); err != nil {
		t.Fatalf("绑定王五: %v", err)
	}
	if id, err := r.GetIdentityByExternal(ctx, tenantID, sysGitlab, "5678"); err != nil || id.UserID != lisi {
		t.Fatalf("按外部 id 反查失败: %+v %v", id, err)
	}
	if id, err := r.GetIdentityByName(ctx, tenantID, sysGitlab, "wangwu"); err != nil || id.ExternalID != "2222" {
		t.Fatalf("按用户名反查失败: %+v %v", id, err)
	}
	if mine, err := r.ListIdentities(ctx, tenantID, lisi); err != nil || len(mine) != 1 {
		t.Fatalf("列本人绑定失败: %d %v", len(mine), err)
	}
	// 同一外部账号绑第二人 → 唯一约束拒
	if err := r.UpsertIdentity(ctx, &Identity{TenantID: tenantID, UserID: wangwu, System: sysGitlab,
		ExternalID: "5678", CreatedAt: now, UpdatedAt: now}); err == nil {
		t.Fatalf("外部账号撞绑应报错")
	}
	if err := r.DeleteIdentity(ctx, tenantID, lisi, sysGitlab); err != nil {
		t.Fatalf("解绑: %v", err)
	}
	if _, err := r.GetIdentityByExternal(ctx, tenantID, sysGitlab, "5678"); err == nil {
		t.Fatalf("解绑后仍查得到")
	}

	// ── 事件幂等（ON CONFLICT DO NOTHING）+ 投递计数 ──
	ev := &Event{TenantID: tenantID, SourceSystem: sysGitlab, EventID: "gitlab:mr:88:42:review",
		Type: "review_requested", Scope: []byte(`{"project":"team-a/backend"}`), ReceivedAt: now}
	first, err := r.ClaimEvent(ctx, ev)
	if err != nil || !first {
		t.Fatalf("首次认领应成功: %v %v", first, err)
	}
	second, err := r.ClaimEvent(ctx, ev)
	if err != nil || second {
		t.Fatalf("重投应幂等命中: %v %v", second, err)
	}
	if err := r.BumpEventStats(ctx, tenantID, sysGitlab, ev.EventID, 2, 1, 0); err != nil {
		t.Fatalf("计数: %v", err)
	}
	st, err := r.Stats(ctx, tenantID, sysGitlab)
	if err != nil {
		t.Fatalf("统计: %v", err)
	}
	if st.Events != 1 || st.Delivered != 2 || st.DroppedUnbound != 1 {
		t.Fatalf("统计不符: %+v", st)
	}
	if evs, err := r.ListEvents(ctx, tenantID, sysGitlab, 10); err != nil || len(evs) != 1 || evs[0].Type != "review_requested" {
		t.Fatalf("事件列表不符: %+v %v", evs, err)
	}

	// 清理：7 天窗口外的事件应被删掉
	if n, err := r.PurgeEvents(ctx, now.Add(8*24*time.Hour)); err != nil || n != 1 {
		t.Fatalf("过期清理应删 1 行: %d %v", n, err)
	}
}
