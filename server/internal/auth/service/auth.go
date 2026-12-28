// Package authservice 认证业务逻辑。
// 核心链路：登录 → access(JWT)+refresh（一次性轮换链）→ OBO 签发（scope 子集）。
// 文档：docs/03-身份认证与权限体系.md §2/§6。
package authservice

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"strconv"
	"time"

	"github.com/baobaochat/server/internal/auth/api"
	"github.com/baobaochat/server/internal/auth/repo"
	"github.com/baobaochat/server/internal/org/api"
	"github.com/baobaochat/server/internal/platform/agentjwt"
	"github.com/baobaochat/server/internal/platform/authjwt"
	errx "github.com/baobaochat/server/internal/platform/errors"
	"unicode"
)

// Options 可调参数（装配期注入，测试可覆盖时钟）
type Options struct {
	AccessTTL     time.Duration // access token：15min（03 篇 §2.2）
	OBOTTL        time.Duration // OBO：≤15min
	RefreshTTL    time.Duration // refresh：30 天滑动
	MaxLoginFails int           // 口令错误锁定阈值（默认 5）
	LockTTL       time.Duration // 锁定时长（默认 10min）
	DefaultTenant int64         // 登录未带 tenant_id 时的默认租户（阶段一单租户开发态；多租户阶段二改门户域名映射，D12 §2.1）
	// ScopesOf RBAC 权限聚合（03 篇 §4：user_role ⋈ role.permissions 并集；main 以
	// admin 域 roleStore 装配注入——auth 不反向依赖 admin 包，D02 §4）。nil 时退回
	// users 行内 Scopes（内存种子/最小装配）；聚合失败同样退回不阻断登录（登记）。
	ScopesOf func(ctx context.Context, tenantID int64, userID string) ([]string, error)
	Now      func() time.Time
	// AgentKillOn 平台总闸读（D9；main 注入 admin 域 AgentKillOn——nil=闸门未装配，
	// killswitch on 时 OBO 签发拒 1013；网关侧每请求同闸，双点拦截）
	AgentKillOn func() bool
	// UserSetPassword 改密落库（D11；main 注 orgRepo.SetPassword——users 为只读
	// UserReader 接口，写通道经闭包避免拓宽 New 签名）
	UserSetPassword func(ctx context.Context, tenantID int64, userID string, passwordHash string) error
	// OnPasswordChanged 改密成功后回调（D28 批3/Q3：oidc 模块挂全吊销——浏览器会话
	// +全部应用 refresh/access/grant；main 经闭包注入，auth 不反向依赖 oidc）
	OnPasswordChanged func(ctx context.Context, userID string)
	// ── 自助注销（2026-12-19 批3：租户开关默认关；提交即断链，冷静期内登录=撤销）──
	// SelfCancelMarkPending 冷静期标记落库（main 注 orgRepo.SetPendingCancel；at=截止时刻）
	SelfCancelMarkPending func(ctx context.Context, tenantID int64, userID string, at time.Time) error
	// SelfCancelBreakLinks 提交后断链（main 注 admin 域同款编排闭包：踢线+双吊销+退群）
	SelfCancelBreakLinks func(ctx context.Context, userID string)
	// SelfCancelEnabled 开关读数（main 注 cfg.SelfCancelEnabled；false=端点 4003 拒）
	SelfCancelEnabled func() bool
	// SelfCancelCooldown 冷静期时长（main 注 cfg.SelfCancelCooldown；≤0 用默认 48h）
	SelfCancelCooldown time.Duration
	// SelfCancelGuard 自助注销前置守卫（main 注入：平台唯一启用超管不可自助注销；
	// nil=不拦——单测/降级形态）
	SelfCancelGuard func(ctx context.Context, tenantID int64, userID string) error
	// AgentSigner agent 票签发器（D38 批2：ES256 单票制——platform/agentjwt 装配注入，
	// 与 OIDC 登录票同一把签名密钥；nil=未装配 → IssueOBO 报内部错误）
	AgentSigner *agentjwt.Issuer
	// KickOtherDevices 单设备在线（产品拍板：一个账号同一时间只有一台设备在线）：登录成功后
	// 踢掉该用户其它设备的 WS 连接（main 注 hub.KickUserExcept，先推 force.logout 再关）；
	// 返回被断开的连接数。best-effort——nil 或失败不阻断登录；refresh token 的吊销在
	// tokens.RevokeOtherDevices 里先行完成，重连会被网关按 401 拒绝
	KickOtherDevices func(userID, keepDID string) int
}

func (o *Options) fillDefaults() {
	if o.AccessTTL == 0 {
		o.AccessTTL = 15 * time.Minute
	}
	if o.OBOTTL == 0 {
		o.OBOTTL = 15 * time.Minute
	}
	if o.RefreshTTL == 0 {
		o.RefreshTTL = 30 * 24 * time.Hour
	}
	if o.MaxLoginFails == 0 {
		o.MaxLoginFails = 5
	}
	if o.LockTTL == 0 {
		o.LockTTL = 10 * time.Minute
	}
	if o.DefaultTenant == 0 {
		o.DefaultTenant = 1 // 种子租户（D12：阶段二由门户域名映射租户）
	}
	if o.Now == nil {
		o.Now = time.Now
	}
}

// Service 实现 authapi.AuthService
type Service struct {
	users    orgapi.UserReader // 口令与状态归属 org 域（表归属 13 篇 §3.1）
	tokens   authrepo.RefreshTokenRepo
	devices  authrepo.DeviceRepo
	attempts authrepo.LoginAttemptStore
	signer   *authjwt.Signer
	opts     Options
}

// New 构造（依赖注入，D02 §3）
func New(opts Options, users orgapi.UserReader, tokens authrepo.RefreshTokenRepo,
	devices authrepo.DeviceRepo, attempts authrepo.LoginAttemptStore, signer *authjwt.Signer) *Service {
	opts.fillDefaults()
	return &Service{users: users, tokens: tokens, devices: devices, attempts: attempts, signer: signer, opts: opts}
}

var _ authapi.AuthService = (*Service)(nil)

func sha256hex(s string) string {
	h := sha256.Sum256([]byte(s))
	return hex.EncodeToString(h[:])
}

func newRefreshToken() (raw, hash string) {
	b := make([]byte, 32)
	if _, err := rand.Read(b); err != nil {
		panic("authservice: rand: " + err.Error())
	}
	raw = base64.RawURLEncoding.EncodeToString(b)
	return raw, sha256hex(raw)
}

// Login 口令登录：防爆破 → 状态校验 → 口令校验 → 签发对。
// 冷静期撤销：自助注销冷静期内的账号正常登录=撤销注销（Telegram 口径）——清
// pending_cancel_at，不进终态
func (s *Service) Login(ctx context.Context, req authapi.LoginReq) (*authapi.TokenPair, error) {
	// 客户端登录表单无租户概念：缺省走默认租户（阶段二换域名映射，D12）
	if req.TenantID == 0 {
		req.TenantID = s.opts.DefaultTenant
	}
	// 阶段一 web 端未上报设备号：兜底命名（阶段二客户端经 Rust 层生成稳定 did，D12）
	if req.DID == "" {
		req.DID = "web-default-" + req.LoginAccount()
	}
	if req.LoginAccount() == "" || req.Password == "" {
		return nil, errx.New(errx.CodeBadRequest, "account/password/did 必填")
	}
	u, err := s.users.GetUserByLogin(ctx, req.TenantID, req.LoginAccount())
	if err != nil {
		// 不变量：不暴露"用户是否存在"，防账号枚举
		return nil, errx.New(errx.CodeAuthPasswordWrong, "账号或口令错误")
	}
	if u.Status == orgapi.UserStatusDeleted {
		return nil, errx.New(errx.CodeUserDeleted, "账号已注销")
	}
	if u.Status != orgapi.UserStatusActive {
		return nil, errx.New(errx.CodeUserDisabled, "用户已禁用")
	}
	// 冷静期内登录=撤销注销（口令已验对——GetUserByLogin 在防爆破之后，见下方锁检查；
	// 撤销幂等，失败不阻断登录——下轮过期扫描兜底，登记）
	if !u.PendingCancelAt.IsZero() && s.opts.SelfCancelMarkPending != nil {
		_ = s.opts.SelfCancelMarkPending(ctx, u.TenantID, u.ID, time.Time{})
	}

	lockKey := strconv.FormatInt(req.TenantID, 10) + "|" + req.LoginAccount()
	if locked, retry := s.attempts.IsLocked(ctx, lockKey); locked {
		return nil, errx.NewWithDetails(errx.CodeAuthLoginLocked, "失败次数过多已锁定",
			map[string]int{"retry_after_seconds": int(retry.Seconds()) + 1})
	}
	if !VerifyPassword(u.PasswordHash, req.Password) {
		n := s.attempts.RecordFailure(ctx, lockKey, s.opts.MaxLoginFails, s.opts.LockTTL)
		if n >= s.opts.MaxLoginFails {
			return nil, errx.NewWithDetails(errx.CodeAuthLoginLocked, "失败次数过多已锁定",
				map[string]int{"retry_after_seconds": int(s.opts.LockTTL.Seconds())})
		}
		return nil, errx.NewWithDetails(errx.CodeAuthPasswordWrong, "账号或口令错误",
			map[string]int{"remaining_attempts": s.opts.MaxLoginFails - n})
	}
	s.attempts.Reset(ctx, lockKey)

	dev, err := s.devices.Upsert(ctx, authrepo.Device{
		UserID: u.ID, DID: req.DID, DeviceName: req.DeviceName, OS: req.OS,
		LastActiveAt: s.opts.Now(),
	})
	if err != nil {
		return nil, errx.From(err)
	}
	// 单设备在线：先吊销其它设备的 refresh（落库失败即登录失败——静默放行会让「单设备」
	// 失效），再踢它们的 WS（best-effort）；顺序不能反——先踢后吊销，被踢端在吊销落库前
	// 重连会通过网关的设备会话检查
	if err := s.tokens.RevokeOtherDevices(ctx, u.ID, dev.ID); err != nil {
		return nil, errx.From(err)
	}
	if s.opts.KickOtherDevices != nil {
		s.opts.KickOtherDevices(u.ID, req.DID)
	}
	return s.issuePair(ctx, u, dev.ID, req.DID)
}

// effectiveScopes 用户有效权限点 = users 行内 Scopes ∪ RBAC 角色聚合（03 篇 §4）。
// 登录/续签/OBO 子集校验统一经此口径——角色授权后无需重登录即随下次签发生效。
// 行内值不落库恒 nil（org repo postgres.go「Scopes 不落库」），回退须兜非 nil 空切片，
// 防 perms 字段序列化成 JSON null 穿透前端（2026-11-12 用户管理白屏同根）。
func (s *Service) effectiveScopes(ctx context.Context, u *orgapi.User) []string {
	if s.opts.ScopesOf == nil {
		return nonNilScopes(u.Scopes)
	}
	extra, err := s.opts.ScopesOf(ctx, u.TenantID, u.ID)
	if err != nil || len(extra) == 0 {
		return nonNilScopes(u.Scopes) // 聚合失败不阻断登录，退回行内值（登记）
	}
	seen := make(map[string]struct{}, len(u.Scopes)+len(extra))
	out := make([]string, 0, len(u.Scopes)+len(extra))
	for _, p := range u.Scopes {
		if _, dup := seen[p]; !dup {
			seen[p] = struct{}{}
			out = append(out, p)
		}
	}
	for _, p := range extra {
		if _, dup := seen[p]; !dup {
			seen[p] = struct{}{}
			out = append(out, p)
		}
	}
	return out
}

// nonNilScopes nil → 空切片（防 JSON null 穿透；与 admin service 同口径）
func nonNilScopes(s []string) []string {
	if s == nil {
		return []string{}
	}
	return s
}

// issuePair 签发 access + refresh；refresh 只存哈希，rotated_from 首签为 nil
func (s *Service) issuePair(ctx context.Context, u *orgapi.User, deviceID int64, did string) (*authapi.TokenPair, error) {
	now := s.opts.Now()
	scopes := s.effectiveScopes(ctx, u)
	access, err := s.signer.Sign(authjwt.Claims{
		Subject:   u.ID, // UUIDv7（2026-11-30 用户 id 切 uuid，对外不再裸序号）
		TenantID:  u.TenantID,
		Scope:     scopes,
		DeviceID:  did,
		JWTID:     authjwt.NewJTI(),
		IssuedAt:  now.Unix(),
		ExpiresAt: now.Add(s.opts.AccessTTL).Unix(),
	})
	if err != nil {
		return nil, errx.From(err)
	}
	raw, hash := newRefreshToken()
	if _, err := s.tokens.Create(context.Background(), authrepo.RefreshToken{
		UserID: u.ID, DeviceID: deviceID, TokenHash: hash,
		ExpiresAt: now.Add(s.opts.RefreshTTL), Status: authrepo.RefreshActive, CreatedAt: now,
	}); err != nil {
		return nil, errx.From(err)
	}
	return &authapi.TokenPair{AccessToken: access, RefreshToken: raw, ExpiresIn: int64(s.opts.AccessTTL / time.Second), ExpiresAt: now.Add(s.opts.AccessTTL).UnixMilli(), User: toLoginUser(u, scopes)}, nil
}

// toLoginUser org 用户 → 登录返回体（uid 字符串化；perms=有效权限点口径）
func toLoginUser(u *orgapi.User, scopes []string) *authapi.LoginUser {
	return &authapi.LoginUser{UID: u.ID, Name: u.DisplayName, Perms: scopes, MustChangePwd: u.MustChangePassword, Signature: u.Signature}
}

// Refresh 一次性轮换：旧值换新值；旧值再现=疑似被盗 → 全设备下线（03 篇 §2.2）
func (s *Service) Refresh(ctx context.Context, req authapi.RefreshReq) (*authapi.TokenPair, error) {
	if req.RefreshToken == "" || req.DID == "" {
		return nil, errx.New(errx.CodeBadRequest, "refresh_token/did 必填")
	}
	rt, _ := s.tokens.FindByTokenHash(ctx, sha256hex(req.RefreshToken))
	if rt == nil {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "refresh token 无效")
	}
	if rt.Status == authrepo.RefreshRotated {
		// 不变量：轮换过的旧值再次出现即重放信号——宁可误杀（全下线+重新登录）不可放行
		_ = s.tokens.RevokeForUser(ctx, rt.UserID, 0, true)
		return nil, errx.New(errx.CodeAuthTokenRevoked, "检测到令牌重放，已下线全部设备")
	}
	if rt.Status != authrepo.RefreshActive {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "refresh token 已吊销")
	}
	now := s.opts.Now()
	if rt.ExpiresAt.Before(now) {
		return nil, errx.New(errx.CodeAuthTokenExpired, "refresh token 过期，请重新登录")
	}
	// 设备绑定：did 与签发设备不一致即拒绝（03 篇 §2.2）
	dev, _ := s.devices.FindByDID(ctx, rt.UserID, req.DID)
	if dev == nil || dev.ID != rt.DeviceID {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "设备不匹配")
	}
	u, err := s.users.GetUser(ctx, rt.UserID)
	if err != nil {
		return nil, errx.New(errx.CodeAuthTokenRevoked, "用户不存在")
	}
	if u.Status == orgapi.UserStatusDeleted {
		return nil, errx.New(errx.CodeUserDeleted, "账号已注销")
	}
	if u.Status != orgapi.UserStatusActive {
		return nil, errx.New(errx.CodeUserDisabled, "用户已禁用")
	}

	// 轮换：旧 → rotated；新 token.rotated_from 指向旧 ID（链式审计）
	if err := s.tokens.UpdateStatus(ctx, rt.ID, authrepo.RefreshRotated); err != nil {
		return nil, errx.From(err)
	}
	oldID := rt.ID
	scopes := s.effectiveScopes(ctx, u)
	access, err := s.signer.Sign(authjwt.Claims{
		Subject:   u.ID, // UUIDv7（2026-11-30 用户 id 切 uuid，对外不再裸序号）
		TenantID:  u.TenantID,
		Scope:     scopes,
		DeviceID:  req.DID,
		JWTID:     authjwt.NewJTI(),
		IssuedAt:  now.Unix(),
		ExpiresAt: now.Add(s.opts.AccessTTL).Unix(),
	})
	if err != nil {
		return nil, errx.From(err)
	}
	raw, hash := newRefreshToken()
	if _, err := s.tokens.Create(ctx, authrepo.RefreshToken{
		UserID: u.ID, DeviceID: rt.DeviceID, TokenHash: hash,
		ExpiresAt: now.Add(s.opts.RefreshTTL), RotatedFrom: &oldID,
		Status: authrepo.RefreshActive, CreatedAt: now,
	}); err != nil {
		return nil, errx.From(err)
	}
	return &authapi.TokenPair{AccessToken: access, RefreshToken: raw, ExpiresIn: int64(s.opts.AccessTTL / time.Second), ExpiresAt: now.Add(s.opts.AccessTTL).UnixMilli(), User: toLoginUser(u, scopes)}, nil
}

// Logout 吊销 refresh（all=true 全端下线）
func (s *Service) Logout(ctx context.Context, userID string, did string, all bool) error {
	if all {
		return s.tokens.RevokeForUser(ctx, userID, 0, true)
	}
	dev, _ := s.devices.FindByDID(ctx, userID, did)
	if dev == nil {
		return nil // 设备未知视为已登出
	}
	return s.tokens.RevokeForUser(ctx, userID, dev.ID, false)
}

// IssueOBO 批量签发 agent 票（D38 §3.3，ES256 单票制）：每受众一张、同批同 TTL
// （票据代齐进齐出）。aud 格式闸 1015（仅 https:// URL 或保留逻辑名）；target.Scope
// 缺省 = 用户权限全量（D38 拍板 4），声明时必须为用户权限子集，超出即拒（1006，
// 不静默降级，03 篇 §6.2 原则 2）。
func (s *Service) IssueOBO(ctx context.Context, actorUserID string, req authapi.OBOReq) ([]authapi.AgentTicket, error) {
	if req.AgentSessionID == "" {
		return nil, errx.New(errx.CodeBadRequest, "agent_session_id 必填")
	}
	if len(req.Audiences) == 0 {
		return nil, errx.New(errx.CodeBadRequest, "audiences 必填")
	}
	if len(req.Audiences) > agentjwt.MaxAudiences {
		return nil, errx.New(errx.CodeAuthAudienceInvalid, "audiences 超上限（≤32）")
	}
	// 格式闸 + 去重（D38 §3.3；签发方对 aud 只做格式校验，不查任何登记表）
	seen := make(map[string]struct{}, len(req.Audiences))
	for _, t := range req.Audiences {
		if !agentjwt.ValidAudience(t.Audience) {
			return nil, errx.NewWithDetails(errx.CodeAuthAudienceInvalid,
				"audience 非法（仅 https:// URL 或保留逻辑名 bbc-corp/bbc-aigw）",
				map[string]any{"aud": t.Audience})
		}
		if _, dup := seen[t.Audience]; dup {
			return nil, errx.NewWithDetails(errx.CodeAuthAudienceInvalid, "audience 重复",
				map[string]any{"aud": t.Audience})
		}
		seen[t.Audience] = struct{}{}
	}
	// 平台总闸（D9）：killswitch on → 拒新签发（1013；网关侧对存量 OBO 同拦）
	if s.opts.AgentKillOn != nil && s.opts.AgentKillOn() {
		return nil, errx.New(errx.CodeAuthOBOKillswitch, "Agent 平台总闸已拉下（紧急停止）")
	}
	u, err := s.users.GetUser(ctx, actorUserID)
	if err != nil {
		return nil, errx.New(errx.CodeNotFound, "用户不存在")
	}
	if u.Status != orgapi.UserStatusActive {
		return nil, errx.New(errx.CodeUserDisabled, "用户已禁用")
	}
	eff := s.effectiveScopes(ctx, u) // 子集校验与全量默认同用有效权限点口径（角色授权同样生效）
	owned := make(map[string]struct{}, len(eff))
	for _, sc := range eff {
		owned[sc] = struct{}{}
	}
	if s.opts.AgentSigner == nil {
		return nil, errx.New(errx.CodeInternal, "agent 票签发器未装配")
	}
	now := s.opts.Now()
	exp := now.Add(s.opts.OBOTTL)
	tickets := make([]authapi.AgentTicket, 0, len(req.Audiences))
	for _, t := range req.Audiences {
		scope := t.Scope
		if len(scope) == 0 {
			scope = eff // D38 拍板 4：缺省全量（生态应用权限以 sub 为准，scope 仅可选收窄）
		}
		for _, sc := range scope {
			if _, ok := owned[sc]; !ok {
				// 1006：申请权限 > 用户权限 → 签发失败（03 篇 §6.2 原则 2）
				return nil, errx.NewWithDetails(errx.CodeAuthOBOScopeExceeded, "OBO scope 超出用户权限",
					map[string]any{"aud": t.Audience, "scope": sc})
			}
		}
		tok, err := s.opts.AgentSigner.Sign(agentjwt.Claims{
			Subject:   u.ID, // UUIDv7（2026-11-30 用户 id 切 uuid，对外不再裸序号）
			TenantID:  u.TenantID,
			Audience:  []string{t.Audience},
			Scope:     scope,
			Actor:     &agentjwt.Act{Sub: req.AgentSessionID}, // act：动作可归因（设备级，D38 拍板 11）
			JWTID:     authjwt.NewJTI(),
			IssuedAt:  now.Unix(),
			ExpiresAt: exp.Unix(),
		})
		if err != nil {
			return nil, errx.From(err)
		}
		tickets = append(tickets, authapi.AgentTicket{
			Audience: t.Audience, Token: tok, Exp: exp.Unix(), Scopes: scope,
		})
	}
	return tickets, nil
}

// Verify 令牌校验（gateway/中间件装配）
func (s *Service) Verify(_ context.Context, token string) (*authjwt.Claims, error) {
	return s.signer.Parse(token)
}

// ── OIDC web 兜底登录用的三个导出面（D28 §5.3，批次 Q1）──────────────────────
// oidc 模块经这三个方法复用 auth 域的防爆破/口令校验/用户与权限读取，
// 不重复实现也不签发内部 token（web 会话归 oidc_web_session 自管）。

// VerifyOIDCWebLogin 等待页账密校验：复用登录锁定计数与状态校验，不签发 token
func (s *Service) VerifyOIDCWebLogin(ctx context.Context, tenantID int64, account, password string) (*orgapi.User, error) {
	lockKey := strconv.FormatInt(tenantID, 10) + "|" + account
	if locked, retry := s.attempts.IsLocked(ctx, lockKey); locked {
		return nil, errx.NewWithDetails(errx.CodeAuthLoginLocked, "失败次数过多已锁定",
			map[string]int{"retry_after_seconds": int(retry.Seconds()) + 1})
	}
	u, err := s.users.GetUserByLogin(ctx, tenantID, account)
	// 不变量：不暴露"用户是否存在"（与 Login 同口径）
	if err != nil || !VerifyPassword(u.PasswordHash, password) {
		n := s.attempts.RecordFailure(ctx, lockKey, s.opts.MaxLoginFails, s.opts.LockTTL)
		if n >= s.opts.MaxLoginFails {
			return nil, errx.NewWithDetails(errx.CodeAuthLoginLocked, "失败次数过多已锁定",
				map[string]int{"retry_after_seconds": int(s.opts.LockTTL.Seconds())})
		}
		return nil, errx.New(errx.CodeAuthPasswordWrong, "账号或口令错误")
	}
	if u.Status != orgapi.UserStatusActive {
		return nil, errx.New(errx.CodeUserDisabled, "用户已禁用")
	}
	s.attempts.Reset(ctx, lockKey)
	return u, nil
}

// UserByID oidc 侧按用户 ID 取用户（userinfo/introspection/private claims 用）
func (s *Service) UserByID(ctx context.Context, id string) (*orgapi.User, error) {
	return s.users.GetUser(ctx, id)
}

// EffectiveScopesForUser 用户有效权限点（OIDC scope 子集校验/claims 注入用）
func (s *Service) EffectiveScopesForUser(ctx context.Context, u *orgapi.User) []string {
	return s.effectiveScopes(ctx, u)
}

// ChangePassword 改密（D11：旧密码校验 → 新密码规则 → 更新 hash + 清首登标志）
func (s *Service) ChangePassword(ctx context.Context, tenantID int64, userID string, oldPwd, newPwd string) error {
	if oldPwd == "" || newPwd == "" {
		return errx.New(errx.CodeBadRequest, "新旧密码必填")
	}
	// 新密码规则（03 篇 §5：≥8 位且含字母与数字；不得与旧密码相同）
	if len(newPwd) < 8 || newPwd == oldPwd {
		return errx.New(errx.CodeBadRequest, "新密码至少 8 位且不得与旧密码相同")
	}
	hasLetter, hasDigit := false, false
	for _, r := range newPwd {
		if unicode.IsLetter(r) {
			hasLetter = true
		}
		if unicode.IsDigit(r) {
			hasDigit = true
		}
	}
	if !hasLetter || !hasDigit {
		return errx.New(errx.CodeBadRequest, "新密码须同时包含字母与数字")
	}
	u, err := s.users.GetUser(ctx, userID)
	if err != nil || u == nil || u.TenantID != tenantID {
		return errx.New(errx.CodeNotFound, "用户不存在")
	}
	if !VerifyPassword(u.PasswordHash, oldPwd) {
		return errx.New(errx.CodeAuthPasswordWrong, "旧密码错误")
	}
	hash, err := HashPassword(newPwd)
	if err != nil {
		return errx.New(errx.CodeInternal, "密码哈希失败")
	}
	if s.opts.UserSetPassword == nil {
		return errx.New(errx.CodeInternal, "改密通道未装配")
	}
	if err := s.opts.UserSetPassword(ctx, tenantID, userID, hash); err != nil {
		return errx.From(err)
	}
	// 改密即吊销全部 refresh（D28 批0：旧凭证不得在改密后续期；本会话 access 靠 15min 自然过期）
	if err := s.tokens.RevokeForUser(ctx, userID, 0, true); err != nil {
		return errx.From(err)
	}
	// OIDC 面全吊销（D28 v0.2 拍板 7：浏览器会话+应用 refresh/access/grant；失败不阻断改密）
	if s.opts.OnPasswordChanged != nil {
		s.opts.OnPasswordChanged(ctx, userID)
	}
	return nil
}

// SelfCancel 自助注销（2026-12-19 批3：租户开关默认关；Telegram 式冷静期）：
// ① 开关闸（关闭 4003 拒）② 口令校验（防误触/借机）③ 冷静期标记（now+Cooldown）④
// 立即断链（踢线+双吊销+退全部群——提交即下线，期内登录=撤销注销恢复原状；到点
// 未撤销由 ExpirePendingCancels 扫描转终态）。管理端删除链 DeleteUser 不走这里。
func (s *Service) SelfCancel(ctx context.Context, tenantID int64, userID, password string) error {
	if s.opts.SelfCancelEnabled == nil || !s.opts.SelfCancelEnabled() {
		return errx.New(errx.CodeBadRequest, "自助注销未开放")
	}
	if password == "" {
		return errx.New(errx.CodeBadRequest, "password 必填")
	}
	u, err := s.users.GetUser(ctx, userID)
	if err != nil || u == nil || u.TenantID != tenantID {
		return errx.New(errx.CodeNotFound, "用户不存在")
	}
	if u.Status == orgapi.UserStatusDeleted {
		return errx.New(errx.CodeUserDeleted, "账号已注销")
	}
	if u.Status != orgapi.UserStatusActive {
		return errx.New(errx.CodeUserDisabled, "用户已禁用")
	}
	if !VerifyPassword(u.PasswordHash, password) {
		return errx.New(errx.CodeAuthPasswordWrong, "口令错误")
	}
	if s.opts.SelfCancelGuard != nil {
		if gerr := s.opts.SelfCancelGuard(ctx, tenantID, userID); gerr != nil {
			return gerr
		}
	}
	cooldown := s.opts.SelfCancelCooldown
	if cooldown <= 0 {
		cooldown = 48 * time.Hour
	}
	if s.opts.SelfCancelMarkPending == nil {
		return errx.New(errx.CodeInternal, "注销通道未装配")
	}
	if err := s.opts.SelfCancelMarkPending(ctx, tenantID, userID, s.opts.Now().Add(cooldown)); err != nil {
		return errx.From(err)
	}
	if s.opts.SelfCancelBreakLinks != nil {
		s.opts.SelfCancelBreakLinks(ctx, userID) // best-effort：踢线+双吊销+退群（失败过期扫描兜底）
	}
	return nil
}
