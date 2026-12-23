// web.go：授权等待页 + web 兜底账密登录 + IdP 浏览器会话 + desktop 确认链端点
// （D28 §5.1-§5.3，批次 Q1/Q2）。服务端 html/template 单页（零前端工程依赖——
// 「仅桌面端」拍板不冲突口径 §5.2）。
// 2026-11-30 增：userinfo / end_session 两个前置把关 handler（库默认实现不查令牌吊销、
// 不动平台浏览器会话）+ 已登出落地页。
package oidc

import (
	"encoding/json"
	"errors"
	"html/template"
	"net/http"
	"strings"
	"time"

	errx "github.com/baobaochat/server/internal/platform/errors"
	"github.com/baobaochat/server/internal/platform/httpx"
	"github.com/zitadel/oidc/v3/pkg/op"
)

const sessionCookie = "bbc_oidc_session"

var pageTpl = template.Must(template.New("wait").Parse(`<!DOCTYPE html>
<html lang="zh">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{{.BrandName}} · 统一登录</title>
<style>
  :root { color-scheme: dark; }
  body { margin:0; min-height:100vh; display:flex; align-items:center; justify-content:center;
         background:#000; color:#fff; font-family:-apple-system,"PingFang SC","Microsoft YaHei",sans-serif; }
  .card { width:340px; padding:32px; border:1px solid #333; border-radius:12px; background:#0a0a0a; }
  h1 { font-size:18px; margin:0 0 6px; }
  p.sub { color:#888; font-size:13px; margin:0 0 18px; }
  .code-box { border:1px dashed #444; border-radius:8px; padding:12px; text-align:center; margin-bottom:14px; }
  .code-box .label { font-size:12px; color:#999; }
  .code-box .code { font-size:32px; letter-spacing:8px; font-weight:700; font-variant-numeric:tabular-nums; }
  #hint { font-size:13px; color:#999; line-height:1.6; margin-bottom:14px; min-height:20px; }
  #hint a { color:#fff; }
  #dl { font-size:12px; color:#888; line-height:1.6; margin:0 0 14px; }
  #dl a { color:#fff; }
  #dl.warn { color:#e0b05a; background:#1a1408; border:1px solid #4a3a18;
         border-radius:8px; padding:10px 12px; }
  details { border-top:1px solid #222; padding-top:14px; }
  summary { font-size:13px; color:#888; cursor:pointer; margin-bottom:4px; }
  label { display:block; font-size:12px; color:#999; margin:12px 0 6px; }
  input[type=text], input[type=password] { width:100%; box-sizing:border-box; padding:10px 12px;
         border:1px solid #333; border-radius:8px; background:#000; color:#fff; font-size:14px; }
  button { width:100%; margin-top:18px; padding:10px; border:0; border-radius:8px;
         background:#fff; color:#000; font-size:14px; font-weight:600; cursor:pointer; }
  .err { color:#e06c5a; font-size:13px; margin-top:12px; min-height:18px; }
</style>
</head>
<body>
<div class="card">
  <h1>使用 {{.BrandName}} 账号登录</h1>
  <p class="sub">{{.AppName}}</p>
  <div class="code-box">
    <div class="label">桌面端确认码（双端核对一致再确认）</div>
    <div class="code">{{.Code6}}</div>
  </div>
  <div id="hint">正在等待桌面端确认…若未弹出，<a href="{{.Scheme}}://auth?req={{.ID}}">点此唤起 {{.BrandName}}</a>；核对上方确认码与桌面端卡片一致后再点头像。</div>
  <p id="dl">这台电脑还没安装 {{.BrandName}}？<a href="/" target="_blank" rel="noopener">去官网下载桌面端</a>；也可以展开下方用工号密码登录。</p>
  <details>
    <summary>桌面端不在身边？使用工号密码登录</summary>
    <form method="POST" action="/oauth2/web-login">
      <input type="hidden" name="id" value="{{.ID}}">
      <label>工号</label>
      <input type="text" name="account" autocomplete="username" required>
      <label>密码</label>
      <input type="password" name="password" autocomplete="current-password" required>
      <button type="submit">登录并授权</button>
      <div class="err">{{.Error}}</div>
    </form>
  </details>
</div>
<script>
  // 唤起无响应判定：浏览器无法探测自定义协议是否可用，只能看「发起深链后页面有没有失焦」。
  // 3s 内始终停在前台 → 基本可判定本机没有可唤起的桌面端，把下载入口升级为醒目提示。
  var leftPage = false;
  window.addEventListener('blur', function () { leftPage = true; });
  document.addEventListener('visibilitychange', function () { if (document.hidden) leftPage = true; });
  // 深链唤起（无 desktop 的浏览器静默无动作，400ms 后回落密码表单可见）
  setTimeout(function(){ try { window.location.href = '{{.Scheme}}://auth?req={{.ID}}'; } catch (e) {} }, 400);
  setTimeout(function () {
    if (leftPage) return;
    var dl = document.getElementById('dl');
    if (!dl) return;
    dl.className = 'warn';
    dl.innerHTML = '没有自动唤起 {{.BrandName}}？这台电脑可能还没安装桌面端 → <a href="/" target="_blank" rel="noopener">下载桌面端</a>；也可以展开下方用工号密码登录。';
  }, 3000);
  // 状态轮询（desktop 确认卡完成认领 → 回跳 authorize callback 签 code）
  var timer = setInterval(function () {
    fetch('/oauth2/wait/status?id={{.ID}}').then(function (r) { return r.json(); }).then(function (d) {
      var hint = document.getElementById('hint');
      if (d.status === 'approved') {
        clearInterval(timer);
        location.href = '/oauth2/authorize/callback?id={{.ID}}';
      } else if (d.status === 'denied') {
        clearInterval(timer); hint.textContent = '授权已被拒绝。';
      } else if (d.status === 'expired' || d.status === 'missing' || d.status === 'consumed') {
        clearInterval(timer); hint.textContent = '请求已过期，请回到应用重新发起登录。';
      }
    }).catch(function () {});
  }, 2000);
</script>
</body>
</html>`))

// loggedOutTpl 已登出落地页（end_session 默认落点；视觉与等待页同系）
var loggedOutTpl = template.Must(template.New("logged-out").Parse(`<!DOCTYPE html>
<html lang="zh">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{{.BrandName}} · 已退出登录</title>
<style>
  :root { color-scheme: dark; }
  body { margin:0; min-height:100vh; display:flex; align-items:center; justify-content:center;
         background:#000; color:#fff; font-family:-apple-system,"PingFang SC","Microsoft YaHei",sans-serif; }
  .card { width:340px; padding:32px; border:1px solid #333; border-radius:12px; background:#0a0a0a; }
  h1 { font-size:18px; margin:0 0 12px; }
  p { color:#888; font-size:13px; line-height:1.7; margin:0 0 10px; }
</style>
</head>
<body>
<div class="card">
  <h1>已退出 {{.BrandName}} 登录</h1>
  <p>这台浏览器上的统一登录状态已清除。再次登录任何接入应用时，都需要重新验证身份。</p>
  <p>你刚才使用的那个应用自身的登录状态不受影响；如需一并退出，请回到该应用内操作。</p>
  <p>现在可以关闭此页。</p>
</div>
</body>
</html>`))

type waitPageData struct {
	ID        string
	AppName   string // 接入应用名（per-app，非产品品牌）
	Code6     string
	Error     string
	BrandName string // 产品品牌（D31，BBC_BRAND_NAME）
	Scheme    string // 深链 scheme（D31，BBC_DEEP_LINK_SCHEME）
}

// registerWebRoutes 等待页/兜底登录/desktop 确认端点（挂 /oauth2 子树）。
// 精确路径先于 sub.Handle("/", provider) 命中——同名端点以此覆盖库的默认 handler。
func (m *Module) registerWebRoutes(sub *http.ServeMux) {
	sub.HandleFunc("/wait", m.handleWait)
	sub.HandleFunc("/wait/status", m.handleWaitStatus)
	sub.HandleFunc("/web-login", m.handleWebLogin)
	sub.HandleFunc("/logged-out", m.handleLoggedOut)
	// userinfo 前置把关（2026-11-30）：库默认 handler 只验签名+exp、不查签发行是否已吊销。
	// 两者转交库之前都要经 withLibIssuer 补注入 issuer（见其注释）
	sub.HandleFunc("/userinfo", m.withLibIssuer(m.handleUserinfo))
	// end_session（RP-initiated logout，2026-11-30）：库的 EndSession 只吊销
	// id_token_hint 所属用户在该 client 下的 refresh token，不动平台浏览器登录态；落点原为
	// 等待页（不带 id 直接 400）。见 handleEndSession
	sub.HandleFunc("/end_session", m.withLibIssuer(m.handleEndSession))
	// desktop 确认链（Q2）：desktop access token 鉴权——服务端由此得知确认的是谁
	authed := httpx.Auth(m.auth.Verify)
	sub.Handle("/confirm/info", authed(http.HandlerFunc(m.handleConfirmInfo)))
	sub.Handle("/confirm", authed(http.HandlerFunc(m.handleConfirm)))
}

// handleWait GET /oauth2/wait?id=：有效 web 会话 → 直接认领+回跳（SSO 免密，v0.2 拍板 7）；
// 否则渲染确认码+深链+密码兜底表单。
func (m *Module) handleWait(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	if id == "" {
		http.Error(w, "缺少 id", http.StatusBadRequest)
		return
	}
	data := waitPageData{ID: id, AppName: "应用", Code6: "—— ——", BrandName: m.brandName, Scheme: m.deepLinkScheme}
	if info, err := m.storage.confirmInfo(r.Context(), id); err == nil {
		data.AppName = info.AppName
		if info.Status == "pending" && info.Age <= confirmTTL {
			data.Code6 = info.Code6
		} else if info.Status != "pending" {
			http.Error(w, "授权请求已过期或已处理", http.StatusBadRequest)
			return
		}
	}
	if uid := m.storage.webSessionUser(r.Context(), sessionToken(r)); uid != "" {
		m.approveAndRedirect(w, r, id, uid)
		return
	}
	_ = pageTpl.Execute(w, data)
}

// handleWaitStatus GET /oauth2/wait/status?id=：等待页轮询（public，只回状态不回身份）。
func (m *Module) handleWaitStatus(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(map[string]string{"status": m.storage.waitStatus(r.Context(), id)})
}

// handleConfirmInfo GET /oauth2/confirm/info?id=：desktop 确认卡数据（Bearer=desktop 登录态）。
// 含 covered_by_grant——已有授权覆盖时卡降级轻量形态（免 6 位码，D28 §5.1）。
func (m *Module) handleConfirmInfo(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	info, err := m.storage.confirmInfo(r.Context(), id)
	if err != nil || info.Status != "pending" || info.Age > confirmTTL {
		httpx.Fail(w, r, errx.New(errx.CodeAuthBrowserLoginExpired, "确认请求不存在或已过期"))
		return
	}
	uid := httpx.Claims(r.Context()).Subject // sub=用户 uid（uuid 串）直通
	httpx.OK(w, r, map[string]any{
		"app_name":         info.AppName,
		"client_id":        info.ClientID,
		"scopes":           info.Scopes,
		"code":             info.Code6,
		"covered_by_grant": m.storage.grantCovered(r.Context(), uid, info.ClientID, info.Scopes),
		"expires_in_sec":   int((confirmTTL - info.Age).Seconds()),
	})
}

// handleConfirm POST /oauth2/confirm {id, code}：desktop 确认卡点头像提交。
// 1010=请求过期 · 1012=码不匹配（错 3 次作废）。
func (m *Module) handleConfirm(w http.ResponseWriter, r *http.Request) {
	var req struct {
		ID   string `json:"id"`
		Code string `json:"code"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil || req.ID == "" {
		httpx.Fail(w, r, errx.New(errx.CodeBadRequest, "id 必填"))
		return
	}
	uid := httpx.Claims(r.Context()).Subject // sub=用户 uid（uuid 串）直通
	left, err := m.storage.tryConfirm(r.Context(), req.ID, req.Code, uid)
	if err != nil {
		switch {
		case errors.Is(err, errExpiredReq):
			httpx.Fail(w, r, errx.New(errx.CodeAuthBrowserLoginExpired, err.Error()))
		case errors.Is(err, errCodeInvalidated):
			httpx.Fail(w, r, errx.NewWithDetails(errx.CodeAuthConfirmMismatch, err.Error(),
				map[string]int{"attempts_left": 0}))
		case errors.Is(err, errCodeMismatch):
			httpx.Fail(w, r, errx.NewWithDetails(errx.CodeAuthConfirmMismatch, err.Error(),
				map[string]int{"attempts_left": left}))
		default:
			httpx.Fail(w, r, err)
		}
		return
	}
	httpx.OK(w, r, map[string]bool{"ok": true})
}

// handleWebLogin POST /oauth2/web-login：账密校验（复用 auth 防爆破）→ 建 7 天滑动
// web 会话（HttpOnly cookie）→ 认领授权请求 → 回跳 authorize callback。
func (m *Module) handleWebLogin(w http.ResponseWriter, r *http.Request) {
	if err := r.ParseForm(); err != nil {
		http.Error(w, "表单解析失败", http.StatusBadRequest)
		return
	}
	id := r.PostFormValue("id")
	account := strings.TrimSpace(r.PostFormValue("account"))
	password := r.PostFormValue("password")

	renderErr := func(msg string) {
		data := waitPageData{ID: id, AppName: "应用", Error: msg, BrandName: m.brandName, Scheme: m.deepLinkScheme}
		if info, err := m.storage.confirmInfo(r.Context(), id); err == nil {
			data.AppName = info.AppName
			data.Code6 = info.Code6
		}
		_ = pageTpl.Execute(w, data)
	}
	if id == "" || account == "" || password == "" {
		renderErr("请填写工号与密码")
		return
	}
	u, err := m.auth.VerifyOIDCWebLogin(r.Context(), m.defaultTenant, account, password)
	if err != nil {
		renderErr("账号或密码错误")
		return
	}
	token, err := m.storage.createWebSession(r.Context(), u.ID, r.UserAgent(), clientIP(r))
	if err == nil {
		http.SetCookie(w, &http.Cookie{
			Name:     sessionCookie,
			Value:    token,
			Path:     "/oauth2",
			MaxAge:   int((7 * 24 * time.Hour).Seconds()),
			HttpOnly: true,
			SameSite: http.SameSiteLaxMode,
			Secure:   !m.insecure,
		})
	}
	m.approveAndRedirect(w, r, id, u.ID)
}

// approveAndRedirect 认领授权请求并 302 回 op 的 authorize callback（签 code → RP）。
func (m *Module) approveAndRedirect(w http.ResponseWriter, r *http.Request, id string, uid string) {
	if err := m.storage.completeAuthRequest(r.Context(), id, uid, []string{"pwd"}); err != nil {
		http.Error(w, "授权请求不存在或已过期", http.StatusBadRequest)
		return
	}
	http.Redirect(w, r, m.callbackURL(r.Context(), id), http.StatusFound)
}

func sessionToken(r *http.Request) string {
	c, err := r.Cookie(sessionCookie)
	if err != nil {
		return ""
	}
	return c.Value
}

func clientIP(r *http.Request) string {
	host := r.RemoteAddr
	if i := strings.LastIndex(host, ":"); i > 0 {
		host = host[:i]
	}
	return host
}

// withLibIssuer 把 issuer 注入请求上下文后再交给被包装的 handler。库的 Userinfo（验 access
// token）与 EndSession（验 id_token_hint）都从请求上下文取 issuer——provider 的中间件链负责
// 注入；这两个端点被 sub mux 的自有 handler 接管后不再经过那条链，不补注入则 issuer 为空、
// **有效令牌也会被判无效**（2026-11-30 端到端实测抓出；单测走不到库内验签故此前未暴露）。
func (m *Module) withLibIssuer(next http.HandlerFunc) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		next(w, r.WithContext(op.ContextWithIssuer(r.Context(), m.issuer)))
	}
}

// handleUserinfo GET/POST /userinfo：access token 活性核对（验签+签发行未吊销）通过后交给
// 库的 Userinfo；不通过一律 401（与目录 API 的吊销语义对齐——此前撤销授权/改密后的
// access token 在过期前仍能取到用户信息）
func (m *Module) handleUserinfo(w http.ResponseWriter, r *http.Request) {
	raw, err := op.ParseUserinfoRequest(r, m.provider.Decoder())
	if err != nil || m.storage.accessTokenAlive(r.Context(), raw) != nil {
		http.Error(w, "access token invalid", http.StatusUnauthorized)
		return
	}
	op.Userinfo(w, r, m.provider)
}

// handleLoggedOut GET /oauth2/logged-out：已登出提示页（end_session 默认落点）
func (m *Module) handleLoggedOut(w http.ResponseWriter, r *http.Request) {
	_ = loggedOutTpl.Execute(w, loggedOutPageData{BrandName: m.brandName})
}

type loggedOutPageData struct {
	BrandName string // 产品品牌（D31）
}

// handleEndSession GET/POST /end_session（RP-initiated logout）：
//
//  1. 请求至少带 client_id 或 id_token_hint 之一，否则 400——不带任何参数的登出链接意味着
//     任何页面都能把人登出（登出 CSRF，危害仅限被迫重新登录，但不该白送）；
//  2. 结束当前浏览器的 web 会话（行作废 + 清 cookie）。清的是「这台浏览器上」的登录态，
//     与 id_token_hint 指向的用户无关——共享电脑上残留的他人会话一并清掉，只会更安全；
//  3. 交给库：吊销 id_token_hint 所属用户在该 client 下的 refresh token，302 到落点——
//     带 post_logout_redirect_uri 时回跳该地址（须逐字符命中该应用已登记的回调白名单，
//     见 client.PostLogoutRedirectURIs；state 原样追加），否则到已登出提示页。
//
// post_logout_redirect_uri 未登记时按库行为返回 400。此时第 2 步已生效（登录态已清），
// 属可接受的非原子。
func (m *Module) handleEndSession(w http.ResponseWriter, r *http.Request) {
	if err := r.ParseForm(); err != nil || (r.Form.Get("client_id") == "" && r.Form.Get("id_token_hint") == "") {
		http.Error(w, "缺少 client_id 或 id_token_hint", http.StatusBadRequest)
		return
	}
	m.storage.endWebSession(r.Context(), sessionToken(r))
	http.SetCookie(w, &http.Cookie{
		Name:     sessionCookie,
		Value:    "",
		Path:     "/oauth2",
		MaxAge:   -1,
		HttpOnly: true,
		SameSite: http.SameSiteLaxMode,
		Secure:   !m.insecure,
	})
	op.EndSession(w, r, m.provider)
}
