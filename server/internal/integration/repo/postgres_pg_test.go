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
	"github.com/baobaochat/server/migrations"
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
			`DELETE FROM public.integration_audience_grants WHERE tenant_id=$1`,
			`DELETE FROM public.integration_subscriptions WHERE tenant_id=$1`,
			`DELETE FROM public.integration_events WHERE tenant_id=$1`,
			`DELETE FROM public.integration_prefs WHERE tenant_id=$1`,
			`DELETE FROM public.integration_unbound WHERE tenant_id=$1`,
			`DELETE FROM public.integration_identities WHERE tenant_id=$1`,
			`DELETE FROM public.integration_sources WHERE tenant_id=$1`,
		} {
			_, _ = pool.Exec(ctx, q, tenantID)
		}
	})

	r := NewPostgres(pool)
	now := time.Now().UTC().Truncate(time.Second)

	// ── 源：同系统多条连接 / 各自 secret / 受众（0016 分享模型）──
	lisiUID := ids.NewUserID()
	newSrc := func(scope, hash string, mode string, refs []string) *Source {
		s := &Source{TenantID: tenantID, System: sysGitlab, Instance: "http://gitlab.corp",
			UpstreamScope: scope, CreatorUID: lisiUID, AudienceMode: mode, AudienceRefs: refs,
			Verify: VerifyToken, SecretHash: hash, Enabled: true, RateLimit: 600,
			CreatedAt: now, UpdatedAt: now}
		if err := r.UpsertSource(ctx, s); err != nil {
			t.Fatalf("建源(%s): %v", scope, err)
		}
		return s
	}
	grpA := newSrc("team-a", "hash-v1", AudienceRefs, []string{"uid:" + ids.NewUserID(), "dept:7"})
	grpB := newSrc("team-b", "hash-v2", AudienceAll, nil)
	if grpA.ID == 0 || grpB.ID == 0 || grpA.ID == grpB.ID {
		t.Fatalf("同系统两条连接应各自成行: %d %d", grpA.ID, grpB.ID)
	}

	got, err := r.GetSourceByID(ctx, tenantID, grpA.ID)
	if err != nil {
		t.Fatalf("按 id 读源: %v", err)
	}
	if got.SecretHash != "hash-v1" || !got.Enabled || got.RateLimit != 600 || got.Instance != "http://gitlab.corp" {
		t.Fatalf("源字段不符: %+v", got)
	}
	if got.UpstreamScope != "team-a" || got.CreatorUID != lisiUID || got.AudienceMode != AudienceRefs || len(got.AudienceRefs) != 2 {
		t.Fatalf("受众/创建者未回读: %+v", got)
	}

	// upsert 幂等：同 (system, scope, creator) 再写应更新而非新建
	again := newSrc("team-a", "hash-v1", AudienceAll, nil)
	if again.ID != grpA.ID {
		t.Fatalf("同键 upsert 应命中同一行: %d != %d", again.ID, grpA.ID)
	}
	again.RateLimit = 900
	if err := r.UpsertSource(ctx, again); err != nil {
		t.Fatalf("重写源: %v", err)
	}
	if got, _ = r.GetSourceByID(ctx, tenantID, grpA.ID); got.RateLimit != 900 {
		t.Fatalf("upsert 未更新: %+v", got)
	}

	// 平台级连接（creator 为空）也允许，且不与上面两条撞键
	plat := &Source{TenantID: tenantID, System: sysGitlab, Verify: VerifyToken,
		SecretHash: "hash-v0", Enabled: true, RateLimit: 20, AudienceMode: AudienceAll,
		CreatedAt: now, UpdatedAt: now}
	if err := r.UpsertSource(ctx, plat); err != nil {
		t.Fatalf("建平台级源: %v", err)
	}
	bySys, err := r.ListSourcesBySystem(ctx, tenantID, sysGitlab)
	if err != nil || len(bySys) != 3 {
		t.Fatalf("同系统应 3 条连接: %d %v", len(bySys), err)
	}
	if list, err := r.ListSources(ctx, tenantID); err != nil || len(list) != 3 {
		t.Fatalf("列源应 3 条: %d %v", len(list), err)
	}

	// 受众维护（整体替换）+ 轮换（按 id，旧哈希双窗口）+ 启停（按 id）
	if err := r.UpdateSourceAudience(ctx, tenantID, grpB.ID, AudienceRefs,
		[]string{"dept:8"}, now.Add(time.Minute)); err != nil {
		t.Fatalf("改受众: %v", err)
	}
	if got, _ = r.GetSourceByID(ctx, tenantID, grpB.ID); got.AudienceMode != AudienceRefs ||
		len(got.AudienceRefs) != 1 || got.AudienceRefs[0] != "dept:8" {
		t.Fatalf("受众未落库: %+v", got)
	}
	if err := r.UpdateSourceAudience(ctx, tenantID, 0, AudienceAll, nil, now); err != ErrNotFound {
		t.Fatalf("不存在的 id 应 ErrNotFound: %v", err)
	}

	if err := r.RotateSecret(ctx, tenantID, grpA.ID, "hash-v1b", "ab12", "", now.Add(time.Minute)); err != nil {
		t.Fatalf("轮换: %v", err)
	}
	got, _ = r.GetSourceByID(ctx, tenantID, grpA.ID)
	if got.SecretHash != "hash-v1b" || got.PrevSecretHash != "hash-v1" || got.RotatedAt == nil {
		t.Fatalf("轮换后应保留旧哈希双窗口: %+v", got)
	}
	if got.SecretPrefix != "ab12" {
		t.Fatalf("轮换应写入明文前缀（卡片掩码要与弹层一致）: %+v", got)
	}

	if err := r.SetSourceEnabled(ctx, tenantID, grpA.ID, false); err != nil {
		t.Fatalf("停用: %v", err)
	}
	if got, _ = r.GetSourceByID(ctx, tenantID, grpA.ID); got.Enabled {
		t.Fatalf("应已停用: %+v", got)
	}
	if got, _ = r.GetSourceByID(ctx, tenantID, grpB.ID); !got.Enabled {
		t.Fatalf("停一条不该连带另一条: %+v", got)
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

	// ── 事件幂等（ON CONFLICT DO NOTHING）+ 投递计数：0017 起幂等键带连接维度 ──
	ev := &Event{TenantID: tenantID, SourceID: grpA.ID, SourceSystem: sysGitlab, EventID: "gitlab:mr:88:42:review",
		Type: "review_requested", Scope: []byte(`{"project":"team-a/backend"}`), ReceivedAt: now}
	first, err := r.ClaimEvent(ctx, ev)
	if err != nil || !first {
		t.Fatalf("首次认领应成功: %v %v", first, err)
	}
	second, err := r.ClaimEvent(ctx, ev)
	if err != nil || second {
		t.Fatalf("重投应幂等命中: %v %v", second, err)
	}
	// 同 event_id 落在另一条连接上不算重复（0017 修的就是这里）
	other := &Event{TenantID: tenantID, SourceID: grpB.ID, SourceSystem: sysGitlab, EventID: ev.EventID,
		Type: "review_requested", ReceivedAt: now}
	if fresh, err := r.ClaimEvent(ctx, other); err != nil || !fresh {
		t.Fatalf("同 event_id 不同连接应各自认领: %v %v", fresh, err)
	}
	if err := r.BumpEventStats(ctx, tenantID, grpA.ID, ev.EventID, 2, 1, 0); err != nil {
		t.Fatalf("计数: %v", err)
	}
	st, err := r.Stats(ctx, tenantID, grpA.ID)
	if err != nil {
		t.Fatalf("统计: %v", err)
	}
	if st.Events != 1 || st.Delivered != 2 || st.DroppedUnbound != 1 {
		t.Fatalf("统计不符: %+v", st)
	}
	if evs, err := r.ListEvents(ctx, tenantID, grpA.ID, 10); err != nil || len(evs) != 1 || evs[0].Type != "review_requested" {
		t.Fatalf("事件列表不符: %+v %v", evs, err)
	}
	// 另一条连接的统计与列表互不相干
	if stB, err := r.Stats(ctx, tenantID, grpB.ID); err != nil || stB.Events != 1 || stB.Delivered != 0 {
		t.Fatalf("按连接统计串味: %+v %v", stB, err)
	}

	// 清理：7 天窗口外的事件应被删掉（两条连接各一行）
	if n, err := r.PurgeEvents(ctx, now.Add(8*24*time.Hour)); err != nil || n != 2 {
		t.Fatalf("过期清理应删 1 行: %d %v", n, err)
	}

	// ── 订阅偏好（jsonb 数组 + 覆盖式 upsert）──
	pref := &Pref{TenantID: tenantID, UserID: lisi, System: sysGitlab, Enabled: false,
		MutedTypes: []string{"merged", "closed"}, MutedScopes: []string{"team-a"},
		TypeStates: map[string]string{"merged": "notify", "mention": "ignore"}, UpdatedAt: now}
	if err := r.UpsertPref(ctx, pref); err != nil {
		t.Fatalf("写偏好: %v", err)
	}
	gotPref, err := r.GetPref(ctx, tenantID, lisi, sysGitlab)
	if err != nil {
		t.Fatalf("读偏好: %v", err)
	}
	if gotPref.Enabled || len(gotPref.MutedTypes) != 2 || gotPref.MutedScopes[0] != "team-a" {
		t.Fatalf("偏好内容不符: %+v", gotPref)
	}
	// 类型动作三态走 jsonb（0015/0020）：notify 与 ignore 都要原样回读
	if gotPref.TypeStates["merged"] != "notify" || gotPref.TypeStates["mention"] != "ignore" {
		t.Fatalf("type_states 未往返: %+v", gotPref.TypeStates)
	}
	// 覆盖式：muted 列表整表替换
	pref.Enabled, pref.MutedTypes = true, []string{"mention"}
	if err := r.UpsertPref(ctx, pref); err != nil {
		t.Fatalf("重写偏好: %v", err)
	}
	gotPref, _ = r.GetPref(ctx, tenantID, lisi, sysGitlab)
	if !gotPref.Enabled || len(gotPref.MutedTypes) != 1 || gotPref.MutedTypes[0] != "mention" {
		t.Fatalf("覆盖式 upsert 不符: %+v", gotPref)
	}
	if list, err := r.ListPrefs(ctx, tenantID, lisi); err != nil || len(list) != 1 {
		t.Fatalf("列偏好不符: %+v %v", list, err)
	}
	// 缺行 → ErrNotFound（service 按「全收」处理）
	if _, err := r.GetPref(ctx, tenantID, wangwu, sysGitlab); err == nil {
		t.Fatalf("缺行应报 ErrNotFound")
	}
	// 连接级偏好（0018）：主键带 source_id——同系统另一条连接各自成行；缺行继承系统偏好
	srcPref := &Pref{TenantID: tenantID, UserID: lisi, System: sysGitlab, SourceID: grpA.ID, Enabled: true,
		TypeStates: map[string]string{"merged": "ignore"}, UpdatedAt: now}
	if err := r.UpsertPref(ctx, srcPref); err != nil {
		t.Fatalf("写连接偏好: %v", err)
	}
	if got, err := r.GetEffectivePref(ctx, tenantID, lisi, sysGitlab, grpA.ID); err != nil || !got.Enabled || got.SourceID != grpA.ID || got.TypeStates["merged"] != "ignore" {
		t.Fatalf("连接偏好应优先且原样回读: %+v %v", got, err)
	}
	if got, err := r.GetEffectivePref(ctx, tenantID, lisi, sysGitlab, grpB.ID); err != nil || !got.Enabled || got.SourceID != 0 || len(got.TypeStates) != 2 {
		t.Fatalf("另一条连接应继承系统偏好: %+v %v", got, err)
	}
	if list, err := r.ListPrefs(ctx, tenantID, lisi); err != nil || len(list) != 2 {
		t.Fatalf("系统行 + 连接行应各一条: %+v %v", list, err)
	}
	// 覆盖式：同连接重写不新增行
	srcPref.TypeStates = map[string]string{"mention": "analyze"}
	if err := r.UpsertPref(ctx, srcPref); err != nil {
		t.Fatalf("重写连接偏好: %v", err)
	}
	list, err := r.ListPrefs(ctx, tenantID, lisi)
	if err != nil || len(list) != 2 {
		t.Fatalf("同连接重写不应新增行: %+v %v", list, err)
	}
	// 按 (source_id, system) 排序：[0]=系统行、[1]=连接行
	if list[1].SourceID != grpA.ID || list[1].TypeStates["mention"] != "analyze" {
		t.Fatalf("连接行 analyze 动作应原样回读: %+v", list[1].TypeStates)
	}

	// ── 0020 存量翻译：布尔值 true→notify / false→ignore，已是字符串的键不动，重放安全 ──
	// 模拟升级前存量行：裸 SQL 写布尔 jsonb（新代码不再产出这种形态），再重放 0020 的 SQL
	if _, err := pool.Exec(ctx, `
		INSERT INTO public.integration_prefs (tenant_id, user_id, system, enabled, muted_types, muted_scopes, type_states, updated_at, source_id)
		VALUES ($1, $2::uuid, $3, true, '[]', '[]',
			'{"merged": true, "closed": false, "failed": "analyze", "review_requested": true}'::jsonb, $4, $5)`,
		tenantID, wangwu, sysGitlab, now, grpB.ID); err != nil {
		t.Fatalf("种存量布尔偏好: %v", err)
	}
	var mig0020 string
	for _, m := range migrations.List {
		if m.Version == 20 {
			mig0020 = m.SQL
		}
	}
	if mig0020 == "" {
		t.Fatal("embed 清单未登记 0020")
	}
	converted := func() map[string]string {
		t.Helper()
		got, err := r.GetEffectivePref(ctx, tenantID, wangwu, sysGitlab, grpB.ID)
		if err != nil {
			t.Fatalf("读存量偏好: %v", err)
		}
		return got.TypeStates
	}
	for run := 1; run <= 2; run++ { // 第二遍=重放，结果必须不变
		if _, err := pool.Exec(ctx, mig0020); err != nil {
			t.Fatalf("重放 0020（第 %d 遍）: %v", run, err)
		}
		st := converted()
		if st["merged"] != "notify" || st["review_requested"] != "notify" || st["closed"] != "ignore" || st["failed"] != "analyze" || len(st) != 4 {
			t.Fatalf("0020 第 %d 遍后翻译不符: %+v", run, st)
		}
	}

	// ── 未绑定登记（累加 + 用户名补写 + 清除）──
	if err := r.BumpUnbound(ctx, tenantID, sysGitlab, []Unbound{
		{ExternalID: "9999", Username: "wangwu", Hits: 1},
	}, now); err != nil {
		t.Fatalf("登记未绑定: %v", err)
	}
	if err := r.BumpUnbound(ctx, tenantID, sysGitlab, []Unbound{
		{ExternalID: "9999", Hits: 2},
	}, now.Add(time.Minute)); err != nil {
		t.Fatalf("再次登记: %v", err)
	}
	unb, err := r.ListUnbound(ctx, tenantID, sysGitlab, 10)
	if err != nil || len(unb) != 1 || unb[0].Hits != 3 || unb[0].Username != "wangwu" {
		t.Fatalf("未绑定累加不符: %+v %v", unb, err)
	}
	if err := r.ClearUnbound(ctx, tenantID, sysGitlab, "9999"); err != nil {
		t.Fatalf("清除未绑定: %v", err)
	}
	if unb, _ = r.ListUnbound(ctx, tenantID, sysGitlab, 10); len(unb) != 0 {
		t.Fatalf("清除后应为空: %+v", unb)
	}
}

// TestPGIntegrationSubscriptionRepo 0017：订阅表 + 受众邀请状态（dept 待批 / uid 直接生效）
func TestPGIntegrationSubscriptionRepo(t *testing.T) {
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
	tenantID := 9_200_000_000 + time.Now().UnixNano()%1_000_000_000
	t.Cleanup(func() {
		for _, q := range []string{
			`DELETE FROM public.integration_audience_grants WHERE tenant_id=$1`,
			`DELETE FROM public.integration_subscriptions WHERE tenant_id=$1`,
			`DELETE FROM public.integration_sources WHERE tenant_id=$1`,
		} {
			_, _ = pool.Exec(ctx, q, tenantID)
		}
	})

	r := NewPostgres(pool)
	now := time.Now().UTC().Truncate(time.Second)
	creator, fan := ids.NewUserID(), ids.NewUserID()

	src := &Source{TenantID: tenantID, System: "jenkins", UpstreamScope: "deploy",
		CreatorUID: creator, AudienceMode: AudienceRefs, AudienceRefs: []string{"dept:7"},
		Verify: VerifyToken, SecretHash: "h-sub", Enabled: true, RateLimit: 600, CreatedAt: now, UpdatedAt: now}
	if err := r.UpsertSource(ctx, src); err != nil {
		t.Fatalf("建源: %v", err)
	}

	// 订阅：幂等、可退订、可按人反查
	if err := r.Subscribe(ctx, tenantID, src.ID, fan, now); err != nil {
		t.Fatalf("订阅: %v", err)
	}
	if err := r.Subscribe(ctx, tenantID, src.ID, fan, now); err != nil {
		t.Fatalf("重复订阅应幂等: %v", err)
	}
	if subs, err := r.ListSubscribers(ctx, tenantID, src.ID); err != nil || len(subs) != 1 || subs[0] != fan {
		t.Fatalf("订阅者不符: %+v %v", subs, err)
	}
	if idsOf, err := r.ListSubscriptionsOf(ctx, tenantID, fan); err != nil || len(idsOf) != 1 || idsOf[0] != src.ID {
		t.Fatalf("我的订阅不符: %+v %v", idsOf, err)
	}

	// subscribable 开关
	if err := r.SetSubscribable(ctx, tenantID, src.ID, true); err != nil {
		t.Fatalf("开放订阅: %v", err)
	}
	if got, _ := r.GetSourceByID(ctx, tenantID, src.ID); !got.Subscribable {
		t.Fatalf("subscribable 未回读: %+v", got)
	}
	if err := r.SetSubscribable(ctx, tenantID, src.ID+999999, true); err != ErrNotFound {
		t.Fatalf("不存在的连接应 ErrNotFound: %v", err)
	}

	// 受众邀请：dept 待批 → accept；uid 直接生效；重设受众不把已拒绝冲回待批
	g := &AudienceGrant{TenantID: tenantID, SourceID: src.ID, Kind: RefKindDept, Ref: "7", InvitedBy: creator}
	if err := r.UpsertAudienceGrant(ctx, g); err != nil {
		t.Fatalf("建邀请: %v", err)
	}
	if g.ID == 0 || g.State != GrantPending {
		t.Fatalf("邀请初态应为 pending: %+v", g)
	}
	dup := &AudienceGrant{TenantID: tenantID, SourceID: src.ID, Kind: RefKindDept, Ref: "7", State: GrantPending}
	if err := r.UpsertAudienceGrant(ctx, dup); err != nil {
		t.Fatalf("重设受众: %v", err)
	}
	if dup.ID != g.ID {
		t.Fatalf("同 (source,kind,ref) 应命中同一行: %d != %d", dup.ID, g.ID)
	}
	if err := r.SetGrantState(ctx, tenantID, g.ID, GrantRejected, creator, now.Add(time.Minute)); err != nil {
		t.Fatalf("拒绝: %v", err)
	}
	again := &AudienceGrant{TenantID: tenantID, SourceID: src.ID, Kind: RefKindDept, Ref: "7", State: GrantPending}
	if err := r.UpsertAudienceGrant(ctx, again); err != nil {
		t.Fatalf("再重设受众: %v", err)
	}
	if again.State != GrantRejected {
		t.Fatalf("重设受众不该把已拒绝冲回待批: %+v", again)
	}

	uidGrant := &AudienceGrant{TenantID: tenantID, SourceID: src.ID, Kind: RefKindUser, Ref: fan, State: GrantAccepted, InvitedBy: creator}
	if err := r.UpsertAudienceGrant(ctx, uidGrant); err != nil {
		t.Fatalf("uid 受众: %v", err)
	}
	grants, err := r.ListAudienceGrants(ctx, tenantID, src.ID)
	if err != nil || len(grants) != 2 {
		t.Fatalf("受众状态应 2 条: %+v %v", grants, err)
	}
	if pending, err := r.ListPendingGrants(ctx, tenantID, 10); err != nil || len(pending) != 0 {
		t.Fatalf("无待处理邀请时应为空: %+v %v", pending, err)
	}
	if err := r.SetGrantState(ctx, tenantID, g.ID, GrantPending, "", now); err != nil {
		t.Fatalf("复活邀请: %v", err)
	}
	if pending, err := r.ListPendingGrants(ctx, tenantID, 10); err != nil || len(pending) != 1 || pending[0].ID != g.ID {
		t.Fatalf("待处理邀请不符: %+v %v", pending, err)
	}

	// 受众被移除 → 行删；退订 → 反查为空
	if err := r.DeleteAudienceGrant(ctx, tenantID, src.ID, RefKindDept, "7"); err != nil {
		t.Fatalf("删受众: %v", err)
	}
	if grants, _ = r.ListAudienceGrants(ctx, tenantID, src.ID); len(grants) != 1 {
		t.Fatalf("删后应剩 1 条: %+v", grants)
	}
	if err := r.Unsubscribe(ctx, tenantID, src.ID, fan); err != nil {
		t.Fatalf("退订: %v", err)
	}
	if subs, _ := r.ListSubscribers(ctx, tenantID, src.ID); len(subs) != 0 {
		t.Fatalf("退订后应为空: %+v", subs)
	}
	if _, err := r.GetAudienceGrant(ctx, tenantID, 987654321); err != ErrNotFound {
		t.Fatalf("不存在的邀请应 ErrNotFound: %v", err)
	}
}

// 删除连接的真库路径：单事务级联清四张关联表；兄弟连接与系统级偏好不受影响；再删 ErrNotFound
func TestPGIntegrationDeleteSourceCascade(t *testing.T) {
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
	tenantID := 9_300_000_000 + time.Now().UnixNano()%1_000_000_000
	t.Cleanup(func() {
		for _, q := range []string{
			`DELETE FROM public.integration_audience_grants WHERE tenant_id=$1`,
			`DELETE FROM public.integration_subscriptions WHERE tenant_id=$1`,
			`DELETE FROM public.integration_events WHERE tenant_id=$1`,
			`DELETE FROM public.integration_prefs WHERE tenant_id=$1`,
			`DELETE FROM public.integration_sources WHERE tenant_id=$1`,
		} {
			_, _ = pool.Exec(ctx, q, tenantID)
		}
	})

	r := NewPostgres(pool)
	now := time.Now().UTC().Truncate(time.Second)
	creator, fan := ids.NewUserID(), ids.NewUserID()
	mk := func(scope string) *Source {
		s := &Source{TenantID: tenantID, System: "gitlab", UpstreamScope: scope, CreatorUID: creator,
			Verify: VerifyToken, SecretHash: "h-" + scope, Enabled: true, RateLimit: 600, CreatedAt: now, UpdatedAt: now}
		if err := r.UpsertSource(ctx, s); err != nil {
			t.Fatalf("建源 %s: %v", scope, err)
		}
		return s
	}
	victim, sib := mk("victim"), mk("sibling")

	// 受害者连接上挂满四类关联：订阅 / 邀请 / 连接级偏好 / 事件行；兄弟连接上各挂一份作对照
	if err := r.Subscribe(ctx, tenantID, victim.ID, fan, now); err != nil {
		t.Fatalf("订阅: %v", err)
	}
	if err := r.Subscribe(ctx, tenantID, sib.ID, fan, now); err != nil {
		t.Fatalf("兄弟订阅: %v", err)
	}
	for _, sid := range []int64{victim.ID, sib.ID} {
		if err := r.UpsertAudienceGrant(ctx, &AudienceGrant{TenantID: tenantID, SourceID: sid, Kind: "dept", Ref: "7", State: GrantPending, InvitedBy: creator}); err != nil {
			t.Fatalf("受众邀请: %v", err)
		}
	}
	for _, p := range []*Pref{
		{TenantID: tenantID, UserID: fan, System: "gitlab", SourceID: victim.ID, Enabled: false, UpdatedAt: now},
		{TenantID: tenantID, UserID: fan, System: "gitlab", SourceID: sib.ID, Enabled: false, UpdatedAt: now},
		{TenantID: tenantID, UserID: fan, System: "gitlab", SourceID: 0, Enabled: true, UpdatedAt: now}, // 系统级
	} {
		if err := r.UpsertPref(ctx, p); err != nil {
			t.Fatalf("偏好: %v", err)
		}
	}
	for _, e := range []*Event{
		{TenantID: tenantID, SourceID: victim.ID, SourceSystem: "gitlab", EventID: "evt-v", Type: "pushed"},
		{TenantID: tenantID, SourceID: sib.ID, SourceSystem: "gitlab", EventID: "evt-s", Type: "pushed"},
	} {
		if ok, err := r.ClaimEvent(ctx, e); err != nil || !ok {
			t.Fatalf("事件行: ok=%v %v", ok, err)
		}
	}

	if err := r.DeleteSource(ctx, tenantID, victim.ID); err != nil {
		t.Fatalf("删除: %v", err)
	}
	if _, err := r.GetSourceByID(ctx, tenantID, victim.ID); err != ErrNotFound {
		t.Fatalf("主行应已删: %v", err)
	}
	if subs, err := r.ListSubscribers(ctx, tenantID, victim.ID); err != nil || len(subs) != 0 {
		t.Fatalf("订阅应清空: %+v %v", subs, err)
	}
	if g, err := r.ListAudienceGrants(ctx, tenantID, victim.ID); err != nil || len(g) != 0 {
		t.Fatalf("邀请应清空: %+v %v", g, err)
	}
	if st, err := r.Stats(ctx, tenantID, victim.ID); err != nil || st.Events != 0 {
		t.Fatalf("事件行应清空: %+v %v", st, err)
	}
	prefs, err := r.ListPrefs(ctx, tenantID, fan)
	if err != nil {
		t.Fatalf("列偏好: %v", err)
	}
	for _, p := range prefs {
		if p.SourceID == victim.ID {
			t.Fatalf("连接级偏好应清空: %+v", p)
		}
	}
	if len(prefs) != 2 { // 兄弟的 + 系统级
		t.Fatalf("兄弟偏好与系统级偏好应保留，得 %d 条: %+v", len(prefs), prefs)
	}
	// 兄弟连接及其关联原样
	if got, err := r.GetSourceByID(ctx, tenantID, sib.ID); err != nil || !got.Enabled {
		t.Fatalf("兄弟连接应完好: %+v %v", got, err)
	}
	if subs, err := r.ListSubscribers(ctx, tenantID, sib.ID); err != nil || len(subs) != 1 {
		t.Fatalf("兄弟订阅应保留: %+v %v", subs, err)
	}
	if err := r.DeleteSource(ctx, tenantID, victim.ID); err != ErrNotFound {
		t.Fatalf("再删应 ErrNotFound: %v", err)
	}
	// 跨租户删不到
	if err := r.DeleteSource(ctx, tenantID+1, sib.ID); err != ErrNotFound {
		t.Fatalf("跨租户应 ErrNotFound: %v", err)
	}
}

// 0019 连接显示名的真库路径：改名落库回读、同系统同创建者重名 → ErrConflict、
// 不同创建者同名可共存、改名后同 scope 还能再建（唯一键已不看 scope）
func TestPGIntegrationSourceRename(t *testing.T) {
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
	tenantID := 9_400_000_000 + time.Now().UnixNano()%1_000_000_000
	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM public.integration_sources WHERE tenant_id=$1`, tenantID)
	})
	r := NewPostgres(pool)
	now := time.Now().UTC().Truncate(time.Second)
	a, b := ids.NewUserID(), ids.NewUserID()
	mk := func(name, scope, creator string) *Source {
		s := &Source{TenantID: tenantID, System: "gitlab", Name: name, UpstreamScope: scope, CreatorUID: creator,
			Verify: VerifyToken, SecretHash: "h-" + name + scope, Enabled: true, RateLimit: 600, CreatedAt: now, UpdatedAt: now}
		if err := r.UpsertSource(ctx, s); err != nil {
			t.Fatalf("建源 %q: %v", name, err)
		}
		return s
	}
	// 不给 name 的存量形态：UpsertSource 内回落 system · scope
	legacy := mk("", "team-a", a)
	if legacy.Name != "gitlab · team-a" {
		t.Fatalf("无 name 应回落 gitlab · team-a: %q", legacy.Name)
	}
	named := mk("订单中心 GitLab", "team-a", a) // 同 scope 不同名可共存
	_ = named

	// 改名回读
	if err := r.RenameSource(ctx, tenantID, legacy.ID, "结算平台 GitLab", now); err != nil {
		t.Fatalf("改名: %v", err)
	}
	if got, _ := r.GetSourceByID(ctx, tenantID, legacy.ID); got == nil || got.Name != "结算平台 GitLab" || got.Label() != "结算平台 GitLab" {
		t.Fatalf("改名应回读: %+v", got)
	}
	// 同系统同创建者重名 → ErrConflict
	if err := r.RenameSource(ctx, tenantID, legacy.ID, "订单中心 GitLab", now); err != ErrConflict {
		t.Fatalf("重名应 ErrConflict: %v", err)
	}
	// 不同创建者同名可共存
	if err := r.UpsertSource(ctx, &Source{TenantID: tenantID, System: "gitlab", Name: "订单中心 GitLab", CreatorUID: b,
		Verify: VerifyToken, SecretHash: "h-b", Enabled: true, RateLimit: 600, CreatedAt: now, UpdatedAt: now}); err != nil {
		t.Fatalf("不同创建者同名应可建: %v", err)
	}
	// 不存在 → ErrNotFound
	if err := r.RenameSource(ctx, tenantID, legacy.ID+999999, "x", now); err != ErrNotFound {
		t.Fatalf("不存在应 ErrNotFound: %v", err)
	}
	// 跨租户改名碰不到
	if err := r.RenameSource(ctx, tenantID+1, legacy.ID, "x", now); err != ErrNotFound {
		t.Fatalf("跨租户应 ErrNotFound: %v", err)
	}
}
