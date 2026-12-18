package integrationapi

// REST 壳（D54 §11）：入站两条不走 authed（验签在 service 内），
// 用户端挂 authed，管理端挂 requirePerm("admin:integration:manage")。
import (
	"encoding/json"
	"io"
	"net/http"
	"strconv"
	"strings"

	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/httpx"
)

const bodyLimit = 1<<20 + 1 // 1MB + 1 字节：用于区分「刚好 1MB」与超限

// RegisterRoutes 注册用户端与入站路由
func RegisterRoutes(mux *http.ServeMux, authed func(http.HandlerFunc) http.Handler, svc Service) {
	// 入站：外部系统直接推，不能挂 authed（它验用户 JWT）
	mux.HandleFunc("POST /api/v1/integrations/events", handleIngest(svc))
	mux.HandleFunc("POST /api/v1/integrations/events/gitlab", handleIngestGitlab(svc))

	// 用户端：自助绑定（integration:bind 由角色授予，路由本身只要求登录）
	mux.Handle("GET /api/v1/integrations/identities", authed(handleListIdentities(svc)))
	mux.Handle("POST /api/v1/integrations/identities", authed(handleBindIdentity(svc)))
	mux.Handle("DELETE /api/v1/integrations/identities/{system}", authed(handleUnbindIdentity(svc)))
	mux.Handle("GET /api/v1/integrations/systems", authed(handleSystemCaps(svc)))
	mux.Handle("GET /api/v1/integrations/prefs", authed(handleListPrefs(svc)))
	mux.Handle("PUT /api/v1/integrations/prefs/{system}", authed(handleSetPref(svc)))

	// 连接管理（D54 分享模型）：所有人可建；列表按受众过滤，改/轮换/试推限创建者或管理员
	mux.Handle("GET /api/v1/integrations/sources", authed(handleListSources(svc)))
	mux.Handle("POST /api/v1/integrations/sources", authed(handleCreateSource(svc)))
	mux.Handle("PUT /api/v1/integrations/sources/{id}/audience", authed(handleSetAudience(svc)))
	mux.Handle("POST /api/v1/integrations/sources/{id}/rotate-secret", authed(handleRotateSecret(svc)))
	mux.Handle("POST /api/v1/integrations/sources/{id}/enabled", authed(handleSetEnabled(svc)))
	mux.Handle("PATCH /api/v1/integrations/sources/{id}", authed(handleRenameSource(svc)))
	mux.Handle("DELETE /api/v1/integrations/sources/{id}", authed(handleDeleteSource(svc)))
	mux.Handle("POST /api/v1/integrations/sources/{id}/test", authed(handleTestEvent(svc)))
	mux.Handle("GET /api/v1/integrations/sources/{id}/stats", authed(handleSourceStats(svc)))
	mux.Handle("GET /api/v1/integrations/sources/{id}/unbound", authed(handleListUnbound(svc)))

	// 订阅与邀请（0017）：订阅是自己同意（跨组共看同一系统通知），邀请是 dept 受众的点头
	mux.Handle("POST /api/v1/integrations/sources/{id}/subscribable", authed(handleSetSubscribable(svc)))
	mux.Handle("POST /api/v1/integrations/sources/{id}/subscribe", authed(handleSubscribe(svc)))
	mux.Handle("DELETE /api/v1/integrations/sources/{id}/subscribe", authed(handleUnsubscribe(svc)))
	mux.Handle("GET /api/v1/integrations/invites", authed(handleListInvites(svc)))
	mux.Handle("POST /api/v1/integrations/invites/{id}", authed(handleRespondInvite(svc)))
}

// ── 入站 ────────────────────────────────────────────────────────────────────

func handleIngest(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		recv(w, r, func(body []byte) (*IngestResult, error) {
			return svc.Ingest(r.Context(), tenantOf(r), body, r.Header)
		})
	}
}

func handleIngestGitlab(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		recv(w, r, func(body []byte) (*IngestResult, error) {
			return svc.IngestGitlab(r.Context(), tenantOf(r), body, r.Header)
		})
	}
}

// recv 读体 + 结果落地（入站响应码按 D54 §5.3：202/200/400/401/404/413/429）
func recv(w http.ResponseWriter, r *http.Request, fn func([]byte) (*IngestResult, error)) {
	body, err := io.ReadAll(io.LimitReader(r.Body, bodyLimit))
	if err != nil {
		ingressWrite(w, http.StatusBadRequest, errx.CodeIntegrationEnvelopeInvalid, "读取请求体失败")
		return
	}
	if len(body) > bodyLimit-1 {
		ingressWrite(w, http.StatusRequestEntityTooLarge, errx.CodeIntegrationBodyTooLarge, "事件体超过 1MB")
		return
	}
	res, err := fn(body)
	if err != nil {
		code := errx.From(err).Code
		status := http.StatusBadRequest
		switch code {
		case errx.CodeIntegrationSignatureInvalid:
			status = http.StatusUnauthorized
		case errx.CodeIntegrationSourceUnknown:
			status = http.StatusNotFound
		case errx.CodeIntegrationRateLimited:
			status = http.StatusTooManyRequests
		case errx.CodeIntegrationBodyTooLarge:
			status = http.StatusRequestEntityTooLarge
		}
		ingressWrite(w, status, code, errx.From(err).Msg)
		return
	}
	status := http.StatusAccepted
	if res.Duplicate {
		status = http.StatusOK
	}
	payload := map[string]any{
		"accepted": res.Accepted, "duplicate": res.Duplicate,
		"delivered": res.Delivered, "dropped_unbound": res.DroppedUnbound,
		"dropped_muted": res.DroppedMuted,
		"type_unknown":  res.TypeUnknown,
	}
	if res.Note != "" {
		payload["note"] = res.Note
	}
	code := errx.CodeOK
	if res.TypeUnknown {
		code = errx.CodeIntegrationTypeUnknown
	}
	ingressWriteData(w, status, code, payload)
}

func ingressWrite(w http.ResponseWriter, status int, code errx.Code, msg string) {
	ingressWriteData(w, status, code, msg)
}

func ingressWriteData(w http.ResponseWriter, status int, code errx.Code, data any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{"code": code, "data": data})
}

// ── 用户端 ──────────────────────────────────────────────────────────────────

func handleListIdentities(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListIdentities(r.Context(), tenantOf(r), actorOf(r))
		respond(w, r, items, err)
	}
}

func handleBindIdentity(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req BindReq
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		item, err := svc.BindIdentity(r.Context(), tenantOf(r), actorOf(r), req)
		respond(w, r, item, err)
	}
}

func handleUnbindIdentity(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		system := strings.TrimSpace(r.PathValue("system"))
		if system == "" {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "system 必填"))
			return
		}
		respond(w, r, map[string]any{"ok": true}, svc.UnbindIdentity(r.Context(), tenantOf(r), actorOf(r), system))
	}
}

// 系统能力描述：客户端渲染新建流程与偏好卡的唯一依据（加系统不发版）
func handleSystemCaps(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.SystemCaps(r.Context(), tenantOf(r))
		respond(w, r, items, err)
	}
}

func handleListPrefs(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListPrefs(r.Context(), tenantOf(r), actorOf(r))
		respond(w, r, items, err)
	}
}

func handleSetPref(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req SetPrefReq
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		out, err := svc.SetPref(r.Context(), tenantOf(r), actorOf(r), strings.TrimSpace(r.PathValue("system")), req)
		respond(w, r, out, err)
	}
}

// ── 管理端 ──────────────────────────────────────────────────────────────────

func handleListSources(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListSources(r.Context(), tenantOf(r), actorOf(r))
		respond(w, r, items, err)
	}
}

func handleCreateSource(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req CreateSourceReq
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		out, err := svc.CreateSource(r.Context(), tenantOf(r), actorOf(r), req)
		respond(w, r, out, err)
	}
}

func handleSetAudience(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req SetAudienceReq
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		out, err := svc.UpdateAudience(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r), req)
		respond(w, r, out, err)
	}
}

func handleRotateSecret(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		out, err := svc.RotateSecret(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r))
		respond(w, r, out, err)
	}
}

func handleSetEnabled(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Enabled bool `json:"enabled"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		err := svc.SetSourceEnabled(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r), req.Enabled)
		respond(w, r, map[string]any{"ok": true}, err)
	}
}

func handleRenameSource(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req RenameSourceReq
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		out, err := svc.RenameSource(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r), req.Name)
		respond(w, r, out, err)
	}
}

func handleDeleteSource(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		err := svc.DeleteSource(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r))
		respond(w, r, map[string]any{"ok": true}, err)
	}
}

func handleSetSubscribable(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req SetSubscribableReq
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		out, err := svc.SetSubscribable(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r), req.Open)
		respond(w, r, out, err)
	}
}

func handleSubscribe(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		out, err := svc.Subscribe(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r))
		respond(w, r, out, err)
	}
}

func handleUnsubscribe(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		err := svc.Unsubscribe(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r))
		respond(w, r, map[string]any{"ok": true}, err)
	}
}

func handleListInvites(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListInvites(r.Context(), tenantOf(r), actorOf(r))
		respond(w, r, items, err)
	}
}

func handleRespondInvite(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Accept bool `json:"accept"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, bodyLimit)).Decode(&req); err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "请求体不是合法 JSON"))
			return
		}
		id, err := strconv.ParseInt(r.PathValue("id"), 10, 64)
		if err != nil {
			httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "邀请 id 不合法"))
			return
		}
		out, err := svc.RespondInvite(r.Context(), tenantOf(r), actorOf(r), id, req.Accept)
		respond(w, r, out, err)
	}
}

func handleTestEvent(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		res, err := svc.TestEvent(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r))
		respond(w, r, res, err)
	}
}

func handleListUnbound(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		items, err := svc.ListUnbound(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r), 50)
		respond(w, r, items, err)
	}
}

func handleSourceStats(svc Service) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		out, err := svc.SourceStats(r.Context(), tenantOf(r), actorOf(r), sourceIDOf(r))
		respond(w, r, out, err)
	}
}

// ── 工具 ────────────────────────────────────────────────────────────────────

func respond(w http.ResponseWriter, r *http.Request, data any, err error) {
	if err != nil {
		httpx.Fail(w, r, err)
		return
	}
	httpx.OK(w, r, data)
}

// actorOf 当前登录用户（uid 是 uuid 串）
func actorOf(r *http.Request) string { return httpx.Claims(r.Context()).Subject }

// sourceIDOf 路径里的连接 id（非数字/缺失 → 0，service 层落 9050「连接不存在」）
func sourceIDOf(r *http.Request) int64 {
	id, _ := strconv.ParseInt(strings.TrimSpace(r.PathValue("id")), 10, 64)
	return id
}

// tenantOf 租户（阶段一单租户恒 1；与 mail 域同口径）
func tenantOf(r *http.Request) int64 {
	if id := httpx.TenantID(r.Context()); id > 0 {
		return id
	}
	return 1
}
