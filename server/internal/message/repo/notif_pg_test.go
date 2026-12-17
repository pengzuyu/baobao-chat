//go:build pg

// 通知聚合（InsertMergedNotification）真库冒烟：验证 conv-less 通知（agent_done/announcement，
// conv_id=0 落 NULL）在 PG 下也能命中聚合窗口——旧实现用 conv_id=$3 比较，NULL = 0 恒假，
// 线上这两类通知从未聚合成 ×N（2026-12-16 D54 顺带修）。同时验 dedup_group 作为独立聚合维度。
//
//	BBC_PG_TEST_DSN='postgres://pg:pg@127.0.0.1:55432/bbc?sslmode=disable' \
//	  go test -tags pg -p 1 ./internal/message/repo/ -run TestPGNotificationMerge -v
package messagerepo

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

func TestPGNotificationMerge(t *testing.T) {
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
	userID := ids.NewUserID()
	t.Cleanup(func() { _, _ = pool.Exec(ctx, `DELETE FROM public.user_notification WHERE user_id=$1`, userID) })

	r := NewPostgres(pool)
	now := time.Now().UTC().Truncate(time.Second)
	window := 10 * time.Second

	newNotif := func(kind string, convID int64, group, title string, at time.Time) Notification {
		return Notification{UserID: userID, Kind: kind, ConvID: convID, DedupGroup: group,
			Title: title, Digest: title + "-digest", Count: 1, CreatedAt: at}
	}

	// ① conv-less（agent_done）：首条新行，10s 内第二条应合并 → count=2
	first, merged, err := r.InsertMergedNotification(ctx, newNotif("agent_done", 0, "", "任务完成", now), window)
	if err != nil || merged {
		t.Fatalf("首条应新建: merged=%v err=%v", merged, err)
	}
	second, merged, err := r.InsertMergedNotification(ctx, newNotif("agent_done", 0, "", "任务又完成", now.Add(3*time.Second)), window)
	if err != nil {
		t.Fatalf("第二条: %v", err)
	}
	if !merged || second.ID != first.ID || second.Count != 2 {
		t.Fatalf("conv-less 通知应聚合成 ×2（旧实现此处不合并）: %+v merged=%v", second, merged)
	}
	if second.Digest != "任务又完成-digest" {
		t.Fatalf("合并应覆盖最新 digest: %q", second.Digest)
	}

	// ② 窗口外不合并
	if _, merged, _ := r.InsertMergedNotification(ctx, newNotif("agent_done", 0, "", "任务三", now.Add(30*time.Second)), window); merged {
		t.Fatalf("窗口外不应合并")
	}

	// ③ dedup_group 独立维度：同 kind 不同 group 不合并，同 group 合并
	a, merged, err := r.InsertMergedNotification(ctx, newNotif("integration", 0, "gitlab:merge_request:88:42", "请你检视 !42", now), window)
	if err != nil || merged {
		t.Fatalf("integration 首条应新建: %v %v", merged, err)
	}
	if _, merged, _ := r.InsertMergedNotification(ctx, newNotif("integration", 0, "gitlab:merge_request:88:43", "请你检视 !43", now), window); merged {
		t.Fatalf("不同 dedup_group 不应合并")
	}
	c, merged, err := r.InsertMergedNotification(ctx, newNotif("integration", 0, "gitlab:merge_request:88:42", "又请你检视 !42", now.Add(time.Second)), window)
	if err != nil || !merged || c.ID != a.ID || c.Count != 2 {
		t.Fatalf("同 dedup_group 应合并: %+v merged=%v err=%v", c, merged, err)
	}

	// ④ 列表 + kind 过滤（integration 分组 tab 数据源）
	rows, err := r.ListNotifications(ctx, NotificationFilter{UserID: userID, Kind: "integration", Limit: 20})
	if err != nil {
		t.Fatalf("列表: %v", err)
	}
	if len(rows) != 2 {
		t.Fatalf("integration 应有 2 行（!42 合并 + !43）: %d", len(rows))
	}
	if rows[0].Meta != nil && len(rows[0].Meta) != 0 {
		t.Fatalf("本用例未写 meta: %s", string(rows[0].Meta))
	}
}
