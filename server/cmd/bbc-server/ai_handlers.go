// AI 供应商 REST（0023 表驱动多供应商；19 篇 §6.5 蓝图的 v0.1 子集）：
// 管理端 /api/v1/admin/ai/*（requirePerm admin:policy:manage）：
//
//	provider CRUD + 探活（probe=调上游 /models，兼"拉取模型清单"）+ 默认档路由 PUT（ bbc-default 主备 + embed/rerank 可选档）；
//
// 用户端 /api/v1/me/ai/*（authed）：个人 BYOK CRUD + 探活；/api/v1/ai/providers/shared 公司级只读。
// me/settings（users.settings JSONB，0023 新列）：通用个人设置（原首个消费者 ai_default
// 默认模型已于 2026-11-26 单档化时退役——常用模型改为客户端本地记忆，见 docs/19 修订注记）。
package main

import (
	"encoding/json"
	"net/http"

	"github.com/baobaochat/server/internal/aigw"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/httpx"
	"github.com/jackc/pgx/v5/pgxpool"
)

// ── 供应商 CRUD（管理端 owner=公司级；用户端 owner=本人）──

func handleAIProviderList(reg *aigw.Registry, scope string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		list, err := reg.ListProviders(r.Context(), scope, uid)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": list})
	}
}

func handleAIProviderCreate(reg *aigw.Registry, personal bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var in aigw.ProviderInput
		if err := decodeJSON(r, &in); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		owner := "" // 管理端=公司级（空串→DB 侧 NULL/UK COALESCE uuid.Nil）
		if personal {
			owner = uid
		}
		dto, err := reg.CreateProvider(r.Context(), in, httpx.TenantID(r.Context()), owner)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

func handleAIProviderUpdate(reg *aigw.Registry, personal bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if personal {
			if err := requireOwnedProvider(r, reg, uid, id); err != nil {
				httpx.Fail(w, r, err)
				return
			}
		}
		var in aigw.ProviderInput
		if err := decodeJSON(r, &in); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		dto, err := reg.UpdateProvider(r.Context(), id, in)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, dto)
	}
}

func handleAIProviderDelete(reg *aigw.Registry, personal bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if personal {
			if err := requireOwnedProvider(r, reg, uid, id); err != nil {
				httpx.Fail(w, r, err)
				return
			}
		}
		if err := reg.DeleteProvider(r.Context(), id); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"deleted": true})
	}
}

// ── 探活（表单"测试连通"用 Raw（未落库的 base/key）；已建用 ByID）──

type aiProbeReq struct {
	BaseURL string `json:"baseUrl"`
	APIKey  string `json:"apiKey"`
}

func handleAIProviderProbeRaw() http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req aiProbeReq
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		ids, err := aigw.ProbeRaw(r.Context(), req.BaseURL, req.APIKey)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"models": ids})
	}
}

func handleAIProviderProbeByID(reg *aigw.Registry, personal bool) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		id, err := pathID(r, "id")
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if personal {
			if err := requireOwnedProvider(r, reg, uid, id); err != nil {
				httpx.Fail(w, r, err)
				return
			}
		}
		// body 可选：baseUrl 传入=测表单当前值（编辑未保存场景），缺省=库存值
		var req aiProbeReq
		_ = decodeJSON(r, &req)
		ids, err := reg.ProbeByID(r.Context(), id, req.BaseURL)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"models": ids})
	}
}

// ── 默认路由（对话默认档主备 + embed/rerank 可选档）──

func handleAIRoutesGet(reg *aigw.Registry) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		routes, err := reg.GetRoutes(r.Context())
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": routes})
	}
}

func handleAIRoutesPut(reg *aigw.Registry) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		uid, err := uidFrom(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			Items []aigw.RouteRuleDTO `json:"items"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := reg.PutRoutes(r.Context(), req.Items, httpx.TenantID(r.Context()), uid); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		routes, err := reg.GetRoutes(r.Context())
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"items": routes})
	}
}

// ── me/settings（users.settings JSONB；PATCH 顶层浅合并）──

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

// ── 小工具 ──

// requireOwnedProvider 个人通道归属校验：仅 owner 本人可改/删/探活自己的 provider
func requireOwnedProvider(r *http.Request, reg *aigw.Registry, uid string, id int64) error {
	p, err := reg.GetProvider(r.Context(), id)
	if err != nil {
		return err
	}
	if p.OwnerID == nil || *p.OwnerID != uid {
		return errx.New(errx.CodePermScopeInsufficient, "仅供应商所有者可操作")
	}
	return nil
}
