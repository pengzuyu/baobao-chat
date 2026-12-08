// 个人通用设置 REST：/api/v1/me/settings（users.settings JSONB，0023 新列）。
// GET 原样回 JSONB；PATCH 顶层浅合并，按键原样合并、无键级语义校验。
//
// 2026-12-06 模型直连：这两个处理器原先与 AI 供应商 REST 同住 ai_handlers.go，路由嵌在
// `if aigwReg != nil` 块里（仅 PG 模式挂载）。服务端 AI 网关与供应商 REST 整域退役后，
// 它们是那段里唯一要保留的东西——通用个人设置通道与模型无关，行为不变（仍仅 PG 模式）。
// 原首个消费者 ai_default 默认模型已于 2026-11-26 单档化时退役。
package main

import (
	"encoding/json"
	"net/http"

	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/httpx"
	"github.com/jackc/pgx/v5/pgxpool"
)

// registerMeSettingsRoutes 挂载个人通用设置路由。仅 PG 模式（users.settings 是 PG
// 列）——原 AI 供应商路由块同样只在 PG 模式挂载，行为保持不变。抽成函数是为了能在
// 真实 ServeMux 上断言注册结果（见 me_settings_handlers_test.go）：go test 全绿证不了
// 「路由还在」——handler 直调测试不经过 mux
func registerMeSettingsRoutes(mux *http.ServeMux, pool *pgxpool.Pool, authed func(http.HandlerFunc) http.Handler) {
	if pool == nil {
		return
	}
	mux.Handle("GET /api/v1/me/settings", authed(handleMeSettingsGet(pool)))
	mux.Handle("PATCH /api/v1/me/settings", authed(handleMeSettingsPatch(pool)))
}

func handleMeSettingsGet(pool *pgxpool.Pool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var settings json.RawMessage
		if err := pool.QueryRow(r.Context(), `SELECT settings FROM users WHERE id=$1`, uid).Scan(&settings); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "读取设置失败"))
			return
		}
		httpx.OK(w, r, settings) // RawMessage 原样嵌入 data
	}
}

// handleMeSettingsPatch PATCH 顶层浅合并（通用个人设置通道；按键原样合并，无键级语义校验）
func handleMeSettingsPatch(pool *pgxpool.Pool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var patch map[string]json.RawMessage
		if err := decodeJSON(r, &patch); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		merged, _ := json.Marshal(patch)
		tag, err := pool.Exec(r.Context(),
			`UPDATE users SET settings = COALESCE(settings,'{}'::jsonb) || $2::jsonb WHERE id=$1`, uid, string(merged))
		if err != nil || tag.RowsAffected() == 0 {
			httpx.Fail(w, r, errx.New(errx.CodeInternal, "保存设置失败"))
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}
