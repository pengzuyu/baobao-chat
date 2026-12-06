// 接入层（docs/19 §4.1/§6.1/§6.2/§6.3）：
// /v1/chat/completions（SSE 流式+非流式）与 /v1/embeddings；
// 鉴权（用户 JWT / OBO / 开发令牌）→ 限流 8050 → 配额 8005 → 路由 → 供应商 →
// SSE 透传 + X-BBC-Usage 终帧 + [DONE] → 计量开票。
package aigw

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/google/uuid"

	"github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/ids"
)

// Claims 入口身份（JWT 或开发令牌降级形态）
type Claims struct {
	Subject  string
	TenantID int64
	IsOBO    bool
	IsSvc    bool // sub 前缀 svc:
}

// Gateway HTTP 接入层
type Gateway struct {
	verify   func(token string) (*authjwt.Claims, error)
	router   *Router
	limiter  *Limiter
	quota    *Quota
	meter    *Meter
	devToken string // BBC_AIGW_DEV_TOKEN：开发/联调通道（空=禁用）
	// agentKillOn 平台总闸（D9：on → OBO 请求 503 拒；nil=未装配）
	agentKillOn func() bool
}

// NewGateway 装配（module.go 调用）
func NewGateway(verify func(token string) (*authjwt.Claims, error), router *Router, limiter *Limiter, quota *Quota, meter *Meter, devToken string, agentKillOn func() bool) *Gateway {
	return &Gateway{verify: verify, router: router, limiter: limiter, quota: quota, meter: meter, devToken: devToken, agentKillOn: agentKillOn}
}

// oboGate OBO 请求总闸（D9）：killswitch on → 503（非 OBO 请求不受影响）
func (g *Gateway) oboGate(who *Claims) error {
	if who.IsOBO && g.agentKillOn != nil && g.agentKillOn() {
		return errx.New(errx.CodeAuthOBOKillswitch, "Agent 平台总闸已拉下（紧急停止）")
	}
	return nil
}

// auth 提取并校验身份（§6.1：Bearer；开发令牌映射 dev 身份）
func (g *Gateway) auth(r *http.Request) (*Claims, error) {
	h := r.Header.Get("Authorization")
	token := strings.TrimSpace(strings.TrimPrefix(h, "Bearer"))
	if token == "" {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "缺少 Bearer 令牌")
	}
	if g.devToken != "" && token == g.devToken {
		return &Claims{Subject: "dev-agent", TenantID: 1}, nil
	}
	if g.verify == nil {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "网关未配置鉴权")
	}
	c, err := g.verify(token)
	if err != nil {
		return nil, err
	}
	return &Claims{Subject: c.Subject, TenantID: uid2Tenant(c.TenantID), IsOBO: c.IsOBO(), IsSvc: strings.HasPrefix(c.Subject, "svc:")}, nil
}

func uid2Tenant(t int64) int64 {
	if t <= 0 {
		return 1
	}
	return t
}

// uidOf 计量/归属判定用用户 uid：sub 即用户 uid（uuid 串）直通，不再 int64 解析；
// 非用户主体（svc: 服务票/dev 开发令牌）回落 ids.Nil 哨兵（旧 int64 0 同语义——
// ai_usage_hourly.user_id 已切 uuid，非法串直插会炸列约束）
func uidOf(c *Claims) string {
	if uuid.Validate(c.Subject) != nil {
		return ids.Nil
	}
	return c.Subject
}

// authFailure 验票失败的错误码与文案（2026-12-02：此前 errx.From(裸 error) 把所有
// 验票错误映射成兜底 9004「服务内部错误」——客户端卡片只见「code=9004（鉴权失败）」，
// 既分不清过期还是无效，客户端也无从据码触发续签）。与 httpx.Auth / WS rejectAuth
// 同口径：过期 1003，其余无效 1004；errx 包装过的保留原码原文
func authFailure(err error) (errx.Code, string) {
	var e *errx.E
	if errors.As(err, &e) {
		return e.Code, e.Msg
	}
	if errors.Is(err, authjwt.ErrExpired) {
		return errx.CodeAuthTokenExpired, "鉴权失败（令牌已过期）"
	}
	return errx.CodeAuthTokenRevoked, "鉴权失败（令牌无效）"
}

// writeErr OpenAI 风格错误体 + 本篇 8xxx code（§6.2）
func writeErr(w http.ResponseWriter, status int, code int, msg string, retryAfter int) {
	w.Header().Set("Content-Type", "application/json")
	if retryAfter > 0 {
		w.Header().Set("Retry-After", strconv.Itoa(retryAfter))
	}
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{
		"error": map[string]any{"code": code, "message": msg, "type": "bbc_ai_gateway"},
	})
}

// HandleChat POST /v1/chat/completions
func (g *Gateway) HandleChat(w http.ResponseWriter, r *http.Request) {
	who, err := g.auth(r)
	if err != nil {
		code, msg := authFailure(err)
		writeErr(w, http.StatusUnauthorized, int(code), msg, 0)
		return
	}
	if gerr := g.oboGate(who); gerr != nil {
		writeErr(w, http.StatusServiceUnavailable, int(errx.From(gerr).Code), gerr.Error(), 30)
		return
	}
	var req ChatRequest
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8<<20)).Decode(&req); err != nil {
		writeErr(w, http.StatusBadRequest, 9001, "请求体非法", 0)
		return
	}
	// Runtime 旧版的工具结果归属带工具名前缀：归一成裸调用 id 再上行（严格
	// 上游要求与 assistant.tool_calls[].id 逐字相等，见 normalizeToolCallIDs）
	normalizeToolCallIDs(req.Messages)
	// model 解析（§3.2 引用扩展，0023；2026-11-26 对话单档化）：默认档别名
	// bbc-default（兼容 bbc-fast/bbc-strong；表驱动路由，env/mock 兜底）或
	// p:<id>:<model> 直达引用（公司级或本人供应商 + 清单内校验，8053/8054/8055）。
	// embed/rerank 等其它 bbc- 别名不在对话白名单，ResolveFor 回 8052
	candidates, rerr := g.router.ResolveFor(who.TenantID, uidOf(who), req.Model)
	if rerr != nil {
		e := errx.From(rerr)
		writeErr(w, resolveStatus(e.Code), int(e.Code), e.Msg, 0)
		return
	}
	// 限流（8050 + Retry-After）
	if ok, wait := g.limiter.Allow(who.Subject); !ok {
		writeErr(w, http.StatusTooManyRequests, 8050, "网关限流", wait)
		return
	}
	// 配额（8005；subject=tenant:user 月度 token）
	quotaKey := fmt.Sprintf("%d:%s", who.TenantID, who.Subject)
	if !g.quota.Check(quotaKey) {
		writeErr(w, http.StatusForbidden, int(errx.CodeAgentModelQuota), "模型配额超限", 0)
		return
	}

	scene := headerOr(r, "X-BBC-Scene", "chat")
	session := r.Header.Get("X-BBC-Agent-Session")
	dim := MeterDim{Tenant: who.TenantID, User: uidOf(who), Svc: svcSubject(who), Session: session, Scene: scene, Tier: tierLabel(req.Model)}

	// 供应商链（§4.4：逐候选降级——以「首帧产出或错误」为选定依据：StreamChat 异步，
	// 连接失败/上游 5xx 在首帧前经 Err+close 暴露，此时切下一候选；全尽 8051(503)。
	// 候选命中后将具体模型名注入请求。
	// 2026-12-02 回合韧性（见 sse.go）：候选级 TTFB 超时取消并降级；首帧等待超过
	// 宽限期即先写响应头 + 心跳保活；宽限期内的失败照旧 HTTP 4xx/5xx + JSON，
	// 响应头已发之后才发生的失败以流中错误帧收束
	out := &sseWriter{
		w:         w,
		requestId: r.Header.Get("Idempotency-Key"),
		every:     sseHeartbeat,
	}
	stopHeartbeat := make(chan struct{})
	defer close(stopHeartbeat)
	lead := time.AfterFunc(sseLead, func() {
		select {
		case <-stopHeartbeat:
			return // handler 已走快失败路径返回（或客户端断开）：不再碰响应头
		default:
		}
		if out.start() {
			go out.heartbeat(stopHeartbeat)
		}
	})
	defer lead.Stop()

	var res *ProviderResult
	var replay string
	hasReplay := false
	var release context.CancelFunc
	for _, c := range candidates {
		creq := req
		if c.Model != "" {
			creq.Model = c.Model
		}
		cctx, cancel := context.WithCancel(r.Context())
		r2 := c.Provider.StreamChat(cctx, &creq)
		var (
			f  string
			ok bool
		)
		select {
		case f, ok = <-r2.Frames: // 阻塞至首帧/关闭（goroutine 内先置 Err 再 close，happens-before）
		case <-time.After(candTTFB):
			// 候选 hang 住：取消其上游请求并降级（drain 防其 goroutine 阻塞在已满的帧缓冲上）
			cancel()
			go drain(r2.Frames)
			log.Printf("[aigw] 候选首字超时降级 provider=%d model=%s ttfb=%s", c.Provider.ID(), creq.Model, candTTFB)
			continue
		case <-r.Context().Done():
			// 客户端已断开：无需再选
			cancel()
			return
		}
		dim.Provider = c.Provider.ID()
		if !ok && r2.Err != nil {
			cancel()
			log.Printf("[aigw] 候选降级 provider=%d model=%s err=%v", c.Provider.ID(), creq.Model, r2.Err)
			continue // 本候选失败 → 降级下一候选
		}
		res = r2
		if ok {
			replay, hasReplay = f, true
		}
		// 选定候选：其上游请求随本 handler 结束/客户端断开而取消
		release = cancel
		break
	}
	if res == nil && !out.hasStarted() {
		writeErr(w, http.StatusServiceUnavailable, 8051, "供应商不可用（全部候选失败）", 0)
		return
	}
	if release != nil {
		defer release()
	}
	lead.Stop()
	out.start()

	var usage *UsageOpenAI
	failed := res == nil
	emit := func(frame string) {
		if frame == "[DONE]" {
			return // 终止符由网关统一补发
		}
		if u := usageOfFrame(frame); u != nil {
			usage = u
		}
		out.frame(frame)
	}
	if failed {
		// 响应头已发（慢路径）才轮到这里：以错误帧收束（调用方按 8051 语义处理）
		out.errorFrame(8051, "供应商不可用（全部候选失败）")
	} else {
		if hasReplay {
			emit(replay) // 选定候选时已取出的首帧
		}
		for frame := range res.Frames {
			emit(frame)
		}
		if res.Err != nil {
			// 流中失败：状态码已 200 不可改——以错误帧收束（调用方按断流/8051 语义处理）
			failed = true
			out.errorFrame(8051, res.Err.Error())
		}
	}
	if usage == nil {
		usage = &UsageOpenAI{PromptTokens: estimateTokens(req.Messages), CompletionTokens: 0}
	}
	// 终帧（§6.2 X-BBC-Usage；request_id 对账口径）
	usageFrame, _ := json.Marshal(map[string]any{
		"request_id":        r.Header.Get("Idempotency-Key"),
		"prompt_tokens":     usage.PromptTokens,
		"completion_tokens": usage.CompletionTokens,
		"tier":              tierLabel(req.Model),
	})
	out.raw(fmt.Sprintf("data: %s\n\ndata: [DONE]\n\n", usageFrame))
	// 计量开票 + 配额回填
	g.meter.Invoice(dim, int64(usage.PromptTokens), int64(usage.CompletionTokens), failed)
	g.quota.Add(quotaKey, int64(usage.Total()))
}

// HandleEmbeddings POST /v1/embeddings（§6.3：bbc-embed，1024 维）
func (g *Gateway) HandleEmbeddings(w http.ResponseWriter, r *http.Request) {
	who, err := g.auth(r)
	if err != nil {
		code, msg := authFailure(err)
		writeErr(w, http.StatusUnauthorized, int(code), msg, 0)
		return
	}
	if gerr := g.oboGate(who); gerr != nil {
		writeErr(w, http.StatusServiceUnavailable, int(errx.From(gerr).Code), gerr.Error(), 30)
		return
	}
	var req struct {
		Model string          `json:"model"`
		Input json.RawMessage `json:"input"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 8<<20)).Decode(&req); err != nil {
		writeErr(w, http.StatusBadRequest, 9001, "请求体非法", 0)
		return
	}
	if req.Model != AliasEmbed {
		writeErr(w, http.StatusNotFound, 8052, "路由档位未配置: "+req.Model, 0)
		return
	}
	var inputs []string
	if len(req.Input) > 0 && req.Input[0] == '"' {
		var one string
		_ = json.Unmarshal(req.Input, &one)
		inputs = []string{one}
	} else {
		_ = json.Unmarshal(req.Input, &inputs)
	}
	if len(inputs) == 0 || len(inputs) > 64 {
		writeErr(w, http.StatusBadRequest, 9001, "input 1-64 条", 0)
		return
	}
	if ok, wait := g.limiter.Allow(who.Subject); !ok {
		writeErr(w, http.StatusTooManyRequests, 8050, "网关限流", wait)
		return
	}
	candidates, ok := g.router.Route(TierEmbed)
	if !ok || len(candidates) == 0 {
		writeErr(w, http.StatusNotFound, 8052, "路由档位未配置: embed", 0)
		return
	}
	vecs, usage, err := candidates[0].Provider.Embed(r.Context(), candidates[0].Model, inputs)
	if err != nil {
		writeErr(w, http.StatusServiceUnavailable, 8051, "供应商不可用: "+err.Error(), 0)
		return
	}
	dim := MeterDim{Tenant: who.TenantID, User: uidOf(who), Svc: svcSubject(who), Scene: "embed", Tier: "embed", Provider: candidates[0].Provider.ID()}
	g.meter.Invoice(dim, int64(usage.PromptTokens), 0, false)
	data := make([]map[string]any, len(vecs))
	for i, v := range vecs {
		data[i] = map[string]any{"embedding": v, "index": i}
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("X-BBC-Request-Id", r.Header.Get("Idempotency-Key"))
	_ = json.NewEncoder(w).Encode(map[string]any{"data": data, "usage": usage, "model": AliasEmbed})
}

// Total usage 汇总
func (u *UsageOpenAI) Total() int {
	if u.TotalTokens > 0 {
		return u.TotalTokens
	}
	return u.PromptTokens + u.CompletionTokens
}

// HandleRerank POST /v1/rerank（D24 N3a：bbc-rerank；kb Query RRF 候选重排消费）。
// 结构同 HandleEmbeddings：鉴权→OBO 闸→解码→限流→路由→调用→计量开票
func (g *Gateway) HandleRerank(w http.ResponseWriter, r *http.Request) {
	who, err := g.auth(r)
	if err != nil {
		code, msg := authFailure(err)
		writeErr(w, http.StatusUnauthorized, int(code), msg, 0)
		return
	}
	if gerr := g.oboGate(who); gerr != nil {
		writeErr(w, http.StatusServiceUnavailable, int(errx.From(gerr).Code), gerr.Error(), 30)
		return
	}
	var req struct {
		Model     string   `json:"model"`
		Query     string   `json:"query"`
		Documents []string `json:"documents"`
		TopN      int      `json:"top_n"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 16<<20)).Decode(&req); err != nil {
		writeErr(w, http.StatusBadRequest, 9001, "请求体非法", 0)
		return
	}
	if req.Model != AliasRerank {
		writeErr(w, http.StatusNotFound, 8052, "路由档位未配置: "+req.Model, 0)
		return
	}
	if strings.TrimSpace(req.Query) == "" {
		writeErr(w, http.StatusBadRequest, 9001, "query 必填", 0)
		return
	}
	if len(req.Documents) == 0 || len(req.Documents) > 64 {
		writeErr(w, http.StatusBadRequest, 9001, "documents 1-64 条", 0)
		return
	}
	if ok, wait := g.limiter.Allow(who.Subject); !ok {
		writeErr(w, http.StatusTooManyRequests, 8050, "网关限流", wait)
		return
	}
	candidates, ok := g.router.Route(TierRerank)
	if !ok || len(candidates) == 0 {
		writeErr(w, http.StatusNotFound, 8052, "路由档位未配置: rerank", 0)
		return
	}
	hits, usage, err := candidates[0].Provider.Rerank(r.Context(), candidates[0].Model, req.Query, req.Documents, req.TopN)
	if err != nil {
		writeErr(w, http.StatusServiceUnavailable, 8051, "供应商不可用: "+err.Error(), 0)
		return
	}
	dim := MeterDim{Tenant: who.TenantID, User: uidOf(who), Svc: svcSubject(who), Scene: "rerank", Tier: "rerank", Provider: candidates[0].Provider.ID()}
	g.meter.Invoice(dim, int64(usage.PromptTokens), 0, false)
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("X-BBC-Request-Id", r.Header.Get("Idempotency-Key"))
	_ = json.NewEncoder(w).Encode(map[string]any{"results": hits, "usage": usage, "model": AliasRerank})
}

func headerOr(r *http.Request, k, def string) string {
	if v := r.Header.Get(k); v != "" {
		return v
	}
	return def
}

// resolveStatus 网关解析类错误码 → HTTP 状态（8053 不存在 404 · 8054 越权 403 · 8055/9001 参数 400 · 8052 路由 404）
func resolveStatus(code errx.Code) int {
	switch code {
	case errx.CodeAIGWProviderForbidden:
		return http.StatusForbidden
	case errx.CodeAIGWProviderNotFound, errx.CodeAIGWRouteNotDefined:
		return http.StatusNotFound
	default:
		return http.StatusBadRequest
	}
}

// tierLabel 计量/终帧的档位标注：对话别名（含兼容别名）→default；p: 直达引用→direct
func tierLabel(model string) string {
	if strings.HasPrefix(model, RefPrefix) {
		return "direct"
	}
	return TierDefault
}

func svcSubject(c *Claims) string {
	if c.IsSvc {
		return c.Subject
	}
	return ""
}
