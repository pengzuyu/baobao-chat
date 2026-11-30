//go:build pg

// agentbackup 仓储 PG 冒烟（build tag `pg`，默认 go test 不编译）。
//
//	本地：BBC_PG_TEST_DSN='postgres://bbc:test@127.0.0.1:55434/bbc?sslmode=disable' \
//	      go test -tags pg ./internal/agentbackup/repo/ -run TestPGAgentBackupSmoke -v
//
// 未设置 BBC_PG_TEST_DSN 即 skip。直接用库：按本轮 user uuid 只删自己的行。
// 核心目的：2026-11-30 agent_session_backup.user_id 切 uuid 后，真库过一遍
// Insert/幂等冲突（23505→ErrDuplicateIdem）/查询/删除全链路 SQL。
package agentbackuprepo

import (
	"context"
	"errors"
	"os"
	"strconv"
	"testing"
	"time"

	"github.com/google/uuid"

	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGAgentBackupSmoke(t *testing.T) {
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
		t.Fatalf("迁移（应含 agent_session_backup 表）: %v", err)
	}
	sfx := strconv.FormatInt(time.Now().UnixNano(), 10)
	uid := uuid.NewString() // 用户 uid（uuid 形态直通 user_id uuid 列）
	t.Cleanup(func() {
		_, _ = pool.Exec(ctx, `DELETE FROM agent_session_backup WHERE user_id=$1`, uid)
	})

	r := NewPostgres(pool)

	// ① Insert 落行（user_id=uuid 形态；advisory lock 分配 id）→ ListByUser 回读
	in := Row{
		TenantID: 1, UserID: uid, LocalSessionID: "pgsmoke-ab-" + sfx,
		Title: "pgsmoke 会话备份", EncAlg: "AES-256-GCM",
		KeyEnvelope: `{"wrapped":"pgsmoke"}`, Size: 65536,
		IdempotencyKey: "pgsmoke-ab-idem-" + sfx,
	}
	out, err := r.Insert(ctx, in)
	if err != nil || out.ID == 0 || out.CreatedAt.IsZero() {
		t.Fatalf("Insert: %v %+v", err, out)
	}
	if in.ID != 0 { // 入参 ID=0 时应新分配并回填到返回值
		t.Fatalf("入参 ID 应保持 0: %d", in.ID)
	}
	list, err := r.ListByUser(ctx, 1, uid)
	if err != nil || len(list) != 1 {
		t.Fatalf("ListByUser: %v %d", err, len(list))
	}
	if got := list[0]; got.ID != out.ID || got.TenantID != 1 || got.UserID != uid ||
		got.LocalSessionID != in.LocalSessionID || got.Title != in.Title ||
		got.EncAlg != in.EncAlg || got.KeyEnvelope != in.KeyEnvelope ||
		got.Size != in.Size || got.IdempotencyKey != in.IdempotencyKey {
		t.Fatalf("ListByUser 回读不匹配: %+v", got)
	}

	// ② GetByIdempotency：命中 / 他人不命中 / 空 key nil
	// （PG 版未命中=ErrNotFound——与内存版 (nil,nil) 有实现差异，此处照实断言 PG 行为；
	// 空 key 两侧同为 nil,nil）
	hit, err := r.GetByIdempotency(ctx, uid, in.IdempotencyKey)
	if err != nil || hit == nil || hit.ID != out.ID {
		t.Fatalf("GetByIdempotency 命中: %v %+v", err, hit)
	}
	if miss, err := r.GetByIdempotency(ctx, uuid.NewString(), in.IdempotencyKey); !errors.Is(err, ErrNotFound) || miss != nil {
		t.Fatalf("他人 idem 应 ErrNotFound: %v %+v", err, miss)
	}
	if miss, err := r.GetByIdempotency(ctx, uid, ""); err != nil || miss != nil {
		t.Fatalf("空 key 应返回 nil,nil: %v %+v", err, miss)
	}

	// ③ Get 详情 + 不存在 → ErrNotFound
	if got, err := r.Get(ctx, out.ID); err != nil || got == nil || got.UserID != uid {
		t.Fatalf("Get: %v %+v", err, got)
	}
	if _, err := r.Get(ctx, 9_000_000_000_000); !errors.Is(err, ErrNotFound) {
		t.Fatalf("Get(不存在) 应 ErrNotFound: %v", err)
	}

	// ④ 同 (user_id, idempotency_key) 再存 → uq_agent_backup_idem 23505 → ErrDuplicateIdem
	dup := in
	if _, err := r.Insert(ctx, dup); !errors.Is(err, ErrDuplicateIdem) {
		t.Fatalf("同 idem 再存应 ErrDuplicateIdem: %v", err)
	}
	if list, err := r.ListByUser(ctx, 1, uid); err != nil || len(list) != 1 {
		t.Fatalf("冲突行不应落库: %v %d", err, len(list))
	}

	// ⑤ 无幂等键可重复存（多行；倒序=新行在前）
	noIdem := in
	noIdem.IdempotencyKey, noIdem.LocalSessionID, noIdem.Title = "", "pgsmoke-ab2-"+sfx, "pgsmoke 无幂等键"
	second, err := r.Insert(ctx, noIdem)
	if err != nil || second.ID == 0 || second.ID == out.ID {
		t.Fatalf("无 idem 第二行: %v id=%d", err, second.ID)
	}
	list, err = r.ListByUser(ctx, 1, uid)
	if err != nil || len(list) != 2 || list[0].ID != second.ID {
		t.Fatalf("ListByUser 两行且新行在前: %v %+v", err, list)
	}

	// ⑥ Delete 删行（Repo 接口无 owner 维度，越权校验在 service 层；不存在 → ErrNotFound）
	if err := r.Delete(ctx, second.ID); err != nil {
		t.Fatalf("Delete: %v", err)
	}
	if err := r.Delete(ctx, second.ID); !errors.Is(err, ErrNotFound) {
		t.Fatalf("重复删除应 ErrNotFound: %v", err)
	}
	if list, err := r.ListByUser(ctx, 1, uid); err != nil || len(list) != 1 || list[0].ID != out.ID {
		t.Fatalf("删除后应剩 1 行: %v %+v", err, list)
	}
}
