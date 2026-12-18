//go:build pg

// auth 域 PG 仓储冒烟（build tag `pg`，默认 go test 不编译；mail 域同款约定）。
// 核心目的：真库验证 uuid 列 SQL（2026-11-30 users.id/refresh_token.user_id/device.user_id
// 切 uuid 后，INSERT…SELECT FROM users 与回读路径的类型匹配）。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:...@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/auth/repo/ -run TestPGAuthSmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库（已预迁移，严禁 DROP SCHEMA）：
// 数据带纳秒后缀（前缀 pgsmoke-auth-，与他包冒烟互不干扰），结束清理。
package authrepo

import (
	"context"
	"fmt"
	"os"
	"strconv"
	"testing"
	"time"

	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGAuthSmoke(t *testing.T) {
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
		_, _ = pool.Exec(ctx, `DELETE FROM refresh_token WHERE user_id IN
			(SELECT id FROM users WHERE employee_no LIKE 'pgsmoke-auth-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM device WHERE user_id IN
			(SELECT id FROM users WHERE employee_no LIKE 'pgsmoke-auth-%')`)
		_, _ = pool.Exec(ctx, `DELETE FROM users WHERE employee_no LIKE 'pgsmoke-auth-%'`)
	})

	// 裸 SQL 种一行 users：refresh_token/device 的 INSERT 是
	// `INSERT…SELECT FROM users WHERE u.id=$N`——无用户行=静默 0 行。
	// id 用合法 uuid 形态（v7/8111 变体段），末段编码纳秒后缀防多代理同库撞主键。
	uid := "32111111-1111-7111-8111-" + fmt.Sprintf("%012x", time.Now().UnixNano()&(1<<48-1))
	if _, err := pool.Exec(ctx, `
		INSERT INTO users (id, tenant_id, type, employee_no, display_name, password_hash, status)
		VALUES ($1, 1, 1, $2, 'pgsmoke-auth', 'x', 1)`,
		uid, "pgsmoke-auth-"+sfx); err != nil {
		t.Fatalf("seed users(uuid=%s): %v", uid, err)
	}

	tr := NewPostgresTokens(pool)
	dr := NewPostgresDevices(pool)

	// ① 设备：Upsert 新设备分配 ID；同 did 再写=更新（UK 幂等）
	dev, err := dr.Upsert(ctx, Device{UserID: uid, DID: "pgsmoke-auth-did-a-" + sfx,
		DeviceName: "mac", OS: "darwin", LastActiveAt: time.Now()})
	if err != nil || dev.ID == 0 {
		t.Fatalf("Device Upsert: %v %+v", err, dev)
	}
	dev2, err := dr.Upsert(ctx, Device{UserID: uid, DID: "pgsmoke-auth-did-a-" + sfx,
		DeviceName: "mac-pro", OS: "darwin", LastActiveAt: time.Now()})
	if err != nil || dev2.ID != dev.ID || dev2.DeviceName != "mac-pro" {
		t.Fatalf("Device Upsert(同 did 应更新而非新增): %v %+v vs %+v", err, dev2, dev)
	}
	if got, err := dr.FindByDID(ctx, uid, "pgsmoke-auth-did-a-"+sfx); err != nil || got == nil ||
		got.ID != dev.ID || got.UserID != uid {
		t.Fatalf("FindByDID: %v %+v", err, got)
	}
	if miss, err := dr.FindByDID(ctx, uid, "pgsmoke-auth-did-miss-"+sfx); err != nil || miss != nil {
		t.Fatalf("FindByDID(未命中) 应 nil,nil: %v %+v", err, miss)
	}
	devB, err := dr.Upsert(ctx, Device{UserID: uid, DID: "pgsmoke-auth-did-b-" + sfx,
		DeviceName: "phone", OS: "ios", LastActiveAt: time.Now()})
	if err != nil || devB.ID == dev.ID {
		t.Fatalf("Device Upsert#2: %v %+v", err, devB)
	}

	// ② 幽灵用户：INSERT…SELECT 命中 0 行不报错也不落行（静默语义）
	if _, err := tr.Create(ctx, RefreshToken{
		UserID: "32111111-1111-7111-8111-ffffffffffff", DeviceID: dev.ID,
		TokenHash: "pgsmoke-auth-hash-ghost-" + sfx,
		ExpiresAt: time.Now().Add(time.Hour), Status: RefreshActive, CreatedAt: time.Now(),
	}); err != nil {
		t.Fatalf("Create(幽灵用户) 不应报错: %v", err)
	}
	if gotG, err := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-ghost-"+sfx); err != nil || gotG != nil {
		t.Fatalf("幽灵用户 token 不得落行: %v %+v", err, gotG)
	}

	// ③ Create → FindByTokenHash 回读（UserID 应为种子的 uuid；uuid 列双向类型验证）
	tk1, err := tr.Create(ctx, RefreshToken{
		UserID: uid, DeviceID: dev.ID, TokenHash: "pgsmoke-auth-hash-a-" + sfx,
		ExpiresAt: time.Now().Add(time.Hour), Status: RefreshActive, CreatedAt: time.Now(),
	})
	if err != nil || tk1.ID == 0 {
		t.Fatalf("Token Create: %v %+v", err, tk1)
	}
	got1, err := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-a-"+sfx)
	if err != nil || got1 == nil {
		t.Fatalf("FindByTokenHash: %v %+v", err, got1)
	}
	if got1.ID != tk1.ID || got1.UserID != uid || got1.DeviceID != dev.ID ||
		got1.Status != RefreshActive || got1.RotatedFrom != nil {
		t.Fatalf("FindByTokenHash 回读不符: %+v", got1)
	}

	// ④ 轮换链：UpdateStatus rotated；后继 token RotatedFrom 回读前驱 ID
	if err := tr.UpdateStatus(ctx, tk1.ID, RefreshRotated); err != nil {
		t.Fatalf("UpdateStatus(rotated): %v", err)
	}
	if got1b, _ := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-a-"+sfx); got1b == nil || got1b.Status != RefreshRotated {
		t.Fatalf("轮换后状态应为 rotated: %+v", got1b)
	}
	prev := tk1.ID
	tk2, err := tr.Create(ctx, RefreshToken{
		UserID: uid, DeviceID: devB.ID, TokenHash: "pgsmoke-auth-hash-b-" + sfx,
		ExpiresAt: time.Now().Add(time.Hour), RotatedFrom: &prev,
		Status: RefreshActive, CreatedAt: time.Now(),
	})
	if err != nil || tk2.ID == 0 || tk2.ID == tk1.ID {
		t.Fatalf("Token Create#2: %v %+v", err, tk2)
	}
	if got2, _ := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-b-"+sfx); got2 == nil ||
		got2.RotatedFrom == nil || *got2.RotatedFrom != tk1.ID {
		t.Fatalf("RotatedFrom 回读应指向前驱 %d: %+v", tk1.ID, got2)
	}

	// ⑤ RevokeForUser 过滤语义：all=false 仅吊指定设备；all=true 全设备
	if err := tr.RevokeForUser(ctx, uid, dev.ID, false); err != nil {
		t.Fatalf("RevokeForUser(device): %v", err)
	}
	if got, _ := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-a-"+sfx); got == nil || got.Status != RefreshRevoked {
		t.Fatalf("指定设备 token 应 revoked: %+v", got)
	}
	if got, _ := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-b-"+sfx); got == nil || got.Status != RefreshActive {
		t.Fatalf("他设备 token 应不受 device-only 吊销影响: %+v", got)
	}
	if err := tr.RevokeForUser(ctx, uid, 0, true); err != nil {
		t.Fatalf("RevokeForUser(all): %v", err)
	}
	if got, _ := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-b-"+sfx); got == nil || got.Status != RefreshRevoked {
		t.Fatalf("all=true 应吊销全部设备: %+v", got)
	}

	// ⑥ 单设备在线：HasActiveForDevice 看设备有无 active token；RevokeOtherDevices 只吊其它设备的
	// active token（本设备不动、rotated/revoked 不改写）
	newTok := func(devID int64, tag string) RefreshToken {
		tk, err := tr.Create(ctx, RefreshToken{
			UserID: uid, DeviceID: devID, TokenHash: "pgsmoke-auth-hash-" + tag + "-" + sfx,
			ExpiresAt: time.Now().Add(time.Hour), Status: RefreshActive, CreatedAt: time.Now(),
		})
		if err != nil || tk.ID == 0 {
			t.Fatalf("Token Create(%s): %v %+v", tag, err, tk)
		}
		return tk
	}
	newTok(dev.ID, "keep-a")
	newTok(dev.ID, "keep-b")
	other := newTok(devB.ID, "other")
	rot := newTok(devB.ID, "rotated") // 同在「其它设备」上但已轮换：不应被改写
	if err := tr.UpdateStatus(ctx, rot.ID, RefreshRotated); err != nil {
		t.Fatalf("UpdateStatus(rotated#2): %v", err)
	}
	if ok, err := tr.HasActiveForDevice(ctx, uid, dev.ID); err != nil || !ok {
		t.Fatalf("dev 应有活跃会话: %v %v", ok, err)
	}
	if ok, err := tr.HasActiveForDevice(ctx, uid, 1<<50); err != nil || ok {
		t.Fatalf("无 token 的设备不应有活跃会话: %v %v", ok, err)
	}
	if err := tr.RevokeOtherDevices(ctx, uid, dev.ID); err != nil {
		t.Fatalf("RevokeOtherDevices: %v", err)
	}
	for _, tag := range []string{"keep-a", "keep-b"} {
		if got, _ := tr.FindByTokenHash(ctx, "pgsmoke-auth-hash-"+tag+"-"+sfx); got == nil || got.Status != RefreshActive {
			t.Fatalf("本设备 token %s 不应被动: %+v", tag, got)
		}
	}
	if got, _ := tr.FindByTokenHash(ctx, other.TokenHash); got == nil || got.Status != RefreshRevoked {
		t.Fatalf("其它设备 active token 应被吊销: %+v", got)
	}
	if ok, _ := tr.HasActiveForDevice(ctx, uid, devB.ID); ok {
		t.Fatal("被踢设备不应再有活跃会话")
	}
	if ok, _ := tr.HasActiveForDevice(ctx, uid, dev.ID); !ok {
		t.Fatal("保留设备应仍有活跃会话")
	}
	if got, _ := tr.FindByTokenHash(ctx, rot.TokenHash); got == nil || got.Status != RefreshRotated {
		t.Fatalf("rotated 行不应被改写: %+v", got)
	}
}
