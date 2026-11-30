// presence 快照 REST 壳（GET /api/v1/presences，04 篇 §5.3 配套）：
// 登录/重连后首拉种子，此后靠 presence.changed 推送增量维持。
// uid 字符串口径（uuid，2026-11-30 改型）对齐 presence.changed；uid 升序稳定输出。
package gateway

import (
	"net/http"
	"sort"

	"github.com/baobaochat/server/internal/platform/httpx"
)

// HandlePresences 在线状态快照（观察者口径：invisible→offline；v0.1 单租户全量）
func (g *Gateway) HandlePresences() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		httpx.OK(w, r, map[string]any{"items": PresenceItems(g.presence.Snapshot())})
	}
}

// PresenceSnapshot 原始快照（mcpgw presences 工具闭包消费；REST 壳与 Agent 工具
// 共用同一观察者口径数据源）
func (g *Gateway) PresenceSnapshot() map[string]string {
	return g.presence.Snapshot()
}

// PresenceItems 快照 → 稳定排序条目（uid 字符串口径对齐 presence.changed）
func PresenceItems(snap map[string]string) []map[string]string {
	uids := make([]string, 0, len(snap))
	for uid := range snap {
		uids = append(uids, uid)
	}
	sort.Strings(uids)
	items := make([]map[string]string, 0, len(uids))
	for _, uid := range uids {
		items = append(items, map[string]string{"uid": uid, "status": snap[uid]})
	}
	return items
}
