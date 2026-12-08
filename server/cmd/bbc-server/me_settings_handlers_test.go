package main

import (
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/jackc/pgx/v5/pgxpool"
)

// passThrough 鉴权中间件替身：注册断言只看分发到哪条 pattern，不执行 handler
func passThrough(h http.HandlerFunc) http.Handler { return h }

// TestRegisterMeSettingsRoutes 2026-12-06 服务端 AI 网关退役：个人通用设置的两个路由
// 原先嵌在 `if aigwReg != nil`（AI 供应商路由）块里，整块删除时最容易把它们一起删掉。
// 在真实 ServeMux 上断言：PG 模式两条都在、非 PG 模式不挂；网关时代的供应商路径与
// OpenAI 兼容入口不在这组路由里（main 里已整段移除，全进程层面见启动冒烟）
func TestRegisterMeSettingsRoutes(t *testing.T) {
	patternOf := func(mux *http.ServeMux, method, path string) string {
		_, got := mux.Handler(httptest.NewRequest(method, path, nil))
		return got
	}

	t.Run("非 PG 模式不挂载", func(t *testing.T) {
		mux := http.NewServeMux()
		registerMeSettingsRoutes(mux, nil, passThrough)
		if got := patternOf(mux, http.MethodGet, "/api/v1/me/settings"); got != "" {
			t.Fatalf("非 PG 模式不应挂载，实际命中 %q", got)
		}
	})

	t.Run("PG 模式两条都在", func(t *testing.T) {
		mux := http.NewServeMux()
		registerMeSettingsRoutes(mux, &pgxpool.Pool{}, passThrough)
		for _, c := range []struct{ method, want string }{
			{http.MethodGet, "GET /api/v1/me/settings"},
			{http.MethodPatch, "PATCH /api/v1/me/settings"},
		} {
			if got := patternOf(mux, c.method, "/api/v1/me/settings"); got != c.want {
				t.Fatalf("%s 应命中 %q，实际 %q", c.method, c.want, got)
			}
		}
	})

	t.Run("网关时代路径不在本组", func(t *testing.T) {
		mux := http.NewServeMux()
		registerMeSettingsRoutes(mux, &pgxpool.Pool{}, passThrough)
		for _, p := range []string{
			"/api/v1/me/ai/providers",
			"/api/v1/me/ai/providers/probe",
			"/api/v1/ai/providers/shared",
			"/api/v1/admin/ai/providers",
			"/api/v1/admin/ai/routes",
			"/v1/chat/completions",
		} {
			for _, m := range []string{http.MethodGet, http.MethodPost, http.MethodPatch} {
				if got := patternOf(mux, m, p); got != "" {
					t.Fatalf("%s %s 不应被个人设置路由命中，实际 %q", m, p, got)
				}
			}
		}
	})
}
