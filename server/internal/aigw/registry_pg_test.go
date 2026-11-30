//go:build pg

// aigw 注册表 PG 冒烟（build tag `pg`，默认 go test 不编译；mail 域同款约定）。
// 核心目的：0008 用户列改 uuid 后真库验证——ai_provider.owner_user_id（个人 BYOK
// 直通 / 公司级 NULL+UK COALESCE 兜 Nil）、ai_route_rule.created_by、
// ai_usage_hourly.user_id 均为 uuid 列，SQL 参数须为合法 uuid 形态。
// kms 传 nil：encryptKey 只在 APIKey 非空时触达，故全部用例 APIKey 留空
// （无鉴权上游路径），不触碰 KMS 分支。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:...@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/aigw/ -run TestPGAigwRegistrySmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库：名称带纳秒后缀（前缀
// pgsmoke-aigw-），路由/用量行按本轮 uid 清理，多代理同库防互踩。
package aigw

import (
	"context"
	"os"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"

	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGAigwRegistrySmoke(t *testing.T) {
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

	uid := ids.NewUserID()      // 个人 BYOK 归属（UUIDv7 串）
	other := ids.NewUserID()    // 他人 uid（隔离校验用）
	routeUID := ids.NewUserID() // PutRoutes created_by（uuid 列）
	for i, u := range []string{uid, other, routeUID} {
		if p, perr := uuid.Parse(u); perr != nil || p.Version() != 7 {
			t.Fatalf("测试 uid#%d 应为合法 UUIDv7: %v %s", i, perr, u)
		}
	}
	t.Cleanup(func() { // 清理本轮及历史遗留的冒烟数据
		for _, u := range []string{uid, other, routeUID} {
			_, _ = pool.Exec(ctx, `DELETE FROM ai_usage_hourly WHERE user_id=$1`, u)
			_, _ = pool.Exec(ctx, `DELETE FROM ai_route_rule WHERE created_by=$1`, u)
		}
		_, _ = pool.Exec(ctx, `DELETE FROM ai_provider WHERE name LIKE 'pgsmoke-aigw-%'`)
	})

	router := NewRouter(NewMockProvider(1, "mock-echo"), nil)
	reg := NewRegistry(pool, router, nil, 1) // kms=nil：仅走 APIKey 留空路径
	base := "https://pgsmoke-" + sfx + ".invalid/v1"
	model := "pgsmoke-chat-" + sfx
	in := func(name string) ProviderInput {
		return ProviderInput{Name: name, Kind: "openai_compatible", BaseURL: base,
			APIKey: "", Models: []ModelDef{{ID: model}}}
	}

	// ① 个人 BYOK：ownerID=合法 uuid → owner_user_id 直通
	personal, err := reg.CreateProvider(ctx, in("pgsmoke-aigw-personal-"+sfx), 1, uid)
	if err != nil || personal.ID == 0 {
		t.Fatalf("CreateProvider(个人): %v", err)
	}
	if personal.OwnerID == nil || *personal.OwnerID != uid {
		t.Fatalf("个人档 owner 应回读 uid: %+v", personal.OwnerID)
	}
	if personal.KeyMask != "" || personal.Status != 1 || personal.BaseURL != base {
		t.Fatalf("个人档字段不符: %+v", personal)
	}
	mine, err := reg.ListProviders(ctx, "mine", uid)
	if err != nil {
		t.Fatalf("ListProviders(mine): %v", err)
	}
	found := false
	for _, p := range mine {
		if p.ID == personal.ID {
			found = true
			if p.OwnerID == nil || *p.OwnerID != uid {
				t.Fatalf("mine 回读 owner 不符: %+v", p.OwnerID)
			}
		} else if p.OwnerID != nil {
			t.Fatalf("mine 混入他人档: %d owner=%v", p.ID, p.OwnerID)
		}
	}
	if !found {
		t.Fatal("mine 列表缺个人档")
	}
	if oth, err := reg.ListProviders(ctx, "mine", other); err != nil || len(oth) != 0 {
		t.Fatalf("他人 uid 视角应为空: %v %d", err, len(oth))
	}

	// ② 公司级：ownerID="" → owner_user_id=NULL（UK COALESCE 兜 ids.Nil）
	corp, err := reg.CreateProvider(ctx, in("pgsmoke-aigw-corp-"+sfx), 1, "")
	if err != nil || corp.ID == 0 {
		t.Fatalf("CreateProvider(公司级): %v", err)
	}
	if corp.OwnerID != nil {
		t.Fatalf("公司级 owner 应为 nil: %+v", corp.OwnerID)
	}
	shared, err := reg.ListProviders(ctx, "shared", "")
	if err != nil {
		t.Fatalf("ListProviders(shared): %v", err)
	}
	found = false
	for _, p := range shared {
		if p.ID == corp.ID {
			found = true
			if p.OwnerID != nil || p.Status != 1 {
				t.Fatalf("shared 回读不符: %+v", p)
			}
		}
		if p.OwnerID != nil {
			t.Fatalf("shared 混入个人档: %d", p.ID)
		}
	}
	if !found {
		t.Fatal("shared 列表缺公司级档")
	}

	// ③ 同名 UK 冲突（tenant+COALESCE(owner,Nil)+lower(name)）→「同名供应商已存在」
	if _, err := reg.CreateProvider(ctx, in("pgsmoke-aigw-corp-"+sfx), 1, ""); err == nil {
		t.Fatal("同名公司级应拒")
	} else if e := errx.From(err); e.Code != errx.CodeBadRequest || !strings.Contains(e.Msg, "同名供应商已存在") {
		t.Fatalf("同名错误分支不符: %v", err)
	}
	if _, err := reg.CreateProvider(ctx, in("pgsmoke-aigw-personal-"+sfx), 1, uid); err == nil {
		t.Fatal("同 owner 同名个人档应拒")
	}

	// ④ 路由治理：公司级候选入 default 档（created_by=uuid 列）；个人档不可入
	rules := []RouteRuleDTO{{Tier: TierDefault,
		Candidates: []RouteCandidateDTO{{ProviderID: corp.ID, Model: model, Priority: 1}}}}
	if err := reg.PutRoutes(ctx, rules, 1, routeUID); err != nil {
		t.Fatalf("PutRoutes: %v", err)
	}
	routes, err := reg.GetRoutes(ctx)
	if err != nil {
		t.Fatalf("GetRoutes: %v", err)
	}
	hit := false
	for _, rr := range routes {
		if rr.Tier != TierDefault {
			continue
		}
		for _, c := range rr.Candidates {
			if c.ProviderID == corp.ID && c.Model == model && c.Priority == 1 {
				hit = true
			}
		}
	}
	if !hit {
		t.Fatalf("路由回读缺 default 候选: %+v", routes)
	}
	bad := []RouteRuleDTO{{Tier: TierDefault,
		Candidates: []RouteCandidateDTO{{ProviderID: personal.ID, Model: model, Priority: 1}}}}
	if err := reg.PutRoutes(ctx, bad, 1, routeUID); err == nil ||
		!strings.Contains(errx.From(err).Msg, "个人供应商") {
		t.Fatalf("个人档候选应拒: %v", err)
	}

	// ⑤ ResolveFor（带 uid）：表驱动 default 档别名 + p: 直达（公司级/本人 BYOK）
	cands, err := router.ResolveFor(1, uid, AliasDefault)
	if err != nil || len(cands) != 1 || cands[0].Model != model || cands[0].Provider.ID() != corp.ID {
		t.Fatalf("bbc-default 应解到表驱动公司档: %+v %v", cands, err)
	}
	if cands, err = router.ResolveFor(1, uid, "p:"+strconv.FormatInt(corp.ID, 10)+":"+model); err != nil ||
		cands[0].Provider.ID() != corp.ID {
		t.Fatalf("p: 公司级直达应命中: %+v %v", cands, err)
	}
	if cands, err = router.ResolveFor(1, uid, "p:"+strconv.FormatInt(personal.ID, 10)+":"+model); err != nil ||
		cands[0].Provider.ID() != personal.ID {
		t.Fatalf("p: 本人 BYOK 直达应命中: %+v %v", cands, err)
	}
	if _, err := router.ResolveFor(1, other, "p:"+strconv.FormatInt(personal.ID, 10)+":"+model); err == nil {
		t.Fatal("他人 BYOK 直达应拒")
	}

	// ⑥ 用量小时表：Meter→pgxHourSink upsert，user_id=uuid 落行
	meter := NewMeter(pgxHourSink{pool: pool})
	meter.Invoice(MeterDim{Tenant: 1, User: uid, Scene: "chat", Tier: TierDefault, Provider: corp.ID}, 10, 20, false)
	var requests, total int64
	if err := pool.QueryRow(ctx, `
		SELECT requests, total_tokens FROM ai_usage_hourly
		WHERE tenant_id=1 AND user_id=$1 AND scene='chat' AND tier='default' AND provider_id=$2`, uid, corp.ID).
		Scan(&requests, &total); err != nil {
		t.Fatalf("ai_usage_hourly 应落行: %v", err)
	}
	if requests != 1 || total != 30 {
		t.Fatalf("用量聚合不符: requests=%d total=%d", requests, total)
	}
}
