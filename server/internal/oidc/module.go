// module.go：OIDC Provider 装配（D28 拍板 8：单体内模块，挂 bbc-server /oauth2/*）。
// zitadel/oidc v3 op.NewProvider + 我们的 Storage；等待页/web-login 同子树先行注册
// （std mux 最长前缀优先，未命中的落 provider——authorize/token/jwks/discovery/userinfo/
// introspection/revoke 全由库路由）。
package oidc

import (
	"context"
	"crypto/ecdsa"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/zitadel/oidc/v3/pkg/op"
	"golang.org/x/text/language"

	authservice "github.com/baobaochat/server/internal/auth/service"
	"github.com/baobaochat/server/internal/platform/agentjwt"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

type Module struct {
	storage        *Storage
	auth           *authservice.Service
	provider       *op.Provider
	callbackURL    func(context.Context, string) string
	defaultTenant  int64
	insecure       bool   // issuer 为 http（本地联调）时 cookie 不加 Secure
	brandName      string // 品牌显示名（D31；等待页文案）
	deepLinkScheme string // 深链 scheme（D31；与客户端 brand.json 对齐，默认 bbc）
	issuer         string // OP issuer（web.go withLibIssuer：转交库 handler 前注入请求上下文）
}

// New 装配 OIDC 模块。signingKey 为单源装载的签名私钥（D38 批2：main 经
// agentjwt.LoadKey 注入，未配置=开发态临时密钥+警告——agent 票与 OIDC 登录票
// 同一把密钥，生态应用经 jwks 验 agent 票，双密钥即验签失配，不再各自兜底）。
// brandName/deepLinkScheme 为 D31 白标参数（空回落 BaobaoChat/bbc）。
// org 为组织只读面（orgRepo——org claims 出口 + 目录 API 消费；nil=跳过 org 面）。
func New(db *pgxpool.Pool, auth *authservice.Service, issuer string, signingKey *ecdsa.PrivateKey, brandName, deepLinkScheme string, defaultTenant int64, org DeptReader) (*Module, error) {
	if brandName == "" {
		brandName = "BaobaoChat"
	}
	if deepLinkScheme == "" {
		deepLinkScheme = "bbc"
	}
	if signingKey == nil {
		return nil, errors.New("oidc: 签名密钥未装载（单源入口 agentjwt.LoadKey）")
	}
	key := signingKey
	insecure := strings.HasPrefix(issuer, "http://")
	stor := newStorage(db, auth, key, defaultTenant, org)

	// DefaultLogoutRedirectURI=end_session 的默认落点：已登出提示页（web.go）。此前指向
	// 等待页 /oauth2/wait，不带 id 直接 400
	cfg := &op.Config{
		CryptoKey:                deriveCryptoKey(key),
		CryptoKeyId:              agentjwt.KidFor(&key.PublicKey),
		CodeMethodS256:           true, // PKCE S256 强制（public client）
		AuthMethodPost:           true,
		GrantTypeRefreshToken:    true,
		DefaultLogoutRedirectURI: "/oauth2/logged-out",
		SupportedUILocales:       []language.Tag{language.Chinese, language.English},
	}
	opts := []op.Option{
		// 库默认 token/introspection 路径含 /oauth 前缀，与挂载点 /oauth2 叠加成
		// /oauth2/oauth/token——拍平为 /oauth2/token 与 /oauth2/introspection
		op.WithCustomTokenEndpoint(op.NewEndpoint("token")),
		op.WithCustomIntrospectionEndpoint(op.NewEndpoint("introspection")),
	}
	if insecure {
		opts = append(opts, op.WithAllowInsecure())
	}
	provider, err := op.NewProvider(cfg, stor, op.StaticIssuer(issuer), opts...)
	if err != nil {
		return nil, fmt.Errorf("oidc: 构建 Provider: %w", err)
	}
	// 回跳绝对地址直拼 issuer（op.AuthCallbackURL 依赖请求上下文注入 issuer——
	// 我们的等待页处理器不在 provider 管辖内，上下文缺 issuer 时返回相对路径，
	// 浏览器跟跳会落到挂载点外 404；单 issuer 静态直拼最稳）
	callbackBase := strings.TrimSuffix(issuer, "/") + "/authorize/callback?id="
	return &Module{
		storage:        stor,
		auth:           auth,
		provider:       provider,
		callbackURL:    func(_ context.Context, id string) string { return callbackBase + url.QueryEscape(id) },
		defaultTenant:  defaultTenant,
		insecure:       insecure,
		brandName:      brandName,
		deepLinkScheme: deepLinkScheme,
		issuer:         issuer,
	}, nil
}

// Handler /oauth2 子树：等待页/web-login + provider（authorize/token/jwks/discovery/...）。
func (m *Module) Handler() http.Handler {
	sub := http.NewServeMux()
	m.registerWebRoutes(sub)
	sub.Handle("/", m.provider) // 库默认相对路径：/authorize /token /.well-known/... /keys 等
	return sub
}

// SetAudit 注入管理写操作审计回调（main 在管理路由段调用；adminSvc 装配于 OIDC
// 模块构造之后，故走 setter 而非 New 参数——与 integration 域 Options.Audit 同一时序）
func (m *Module) SetAudit(fn AuditFn) { m.storage.audit = fn }

// ── oidc_client CRUD 存储（admin 面）─────────────────────────────────────────

// createClient 建应用（createdBy=操作者 uid uuid 串直通；oidc_client.created_by 已切 uuid）
func (s *Storage) createClient(r *http.Request, name string, redirectURIs, scopes []string, createdBy string) (*clientDTO, error) {
	ctx := r.Context()
	// client_id：bbc- + 8 位随机（一期 public client=PKCE-only，不签 secret——D28 §9-4）
	suffix := make([]byte, 6)
	if _, err := rand.Read(suffix); err != nil {
		return nil, err
	}
	clientID := "bbc-" + hex.EncodeToString(suffix)
	tx, err := s.db.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback(ctx)
	id, err := bbcpg.AllocID(ctx, tx, lockKeyOIDCClient, "oidc_client")
	if err != nil {
		return nil, err
	}
	_, err = tx.Exec(ctx, `
		INSERT INTO oidc_client (id, tenant_id, client_id, name, redirect_uris, scopes, created_by)
		VALUES ($1,$2,$3,$4,$5,$6,$7)`,
		id, s.defaultTenant, clientID, name, mustJSON(redirectURIs), mustJSON(scopes), createdBy)
	if err != nil {
		return nil, err
	}
	if err = tx.Commit(ctx); err != nil {
		return nil, err
	}
	return &clientDTO{ID: id, ClientID: clientID, Name: name, RedirectURIs: redirectURIs, Scopes: scopes, Status: "active"}, nil
}

func (s *Storage) listClients(r *http.Request) []clientDTO {
	ctx := r.Context()
	rows, err := s.db.Query(ctx, `
		SELECT id, client_id, name, redirect_uris, scopes, status, created_at
		FROM oidc_client WHERE tenant_id=$1 ORDER BY id DESC`, s.defaultTenant)
	if err != nil {
		return nil
	}
	defer rows.Close()
	var out []clientDTO
	for rows.Next() {
		var dto clientDTO
		var redirect, scopes []byte
		var created time.Time
		if err := rows.Scan(&dto.ID, &dto.ClientID, &dto.Name, &redirect, &scopes, &dto.Status, &created); err != nil {
			continue
		}
		_ = json.Unmarshal(redirect, &dto.RedirectURIs)
		_ = json.Unmarshal(scopes, &dto.Scopes)
		dto.CreatedAt = created.Format(time.RFC3339)
		out = append(out, dto)
	}
	return out
}

// setClientStatus 启用/停用。停用=拒新授权 + 即时吊销该应用全部存量凭证（授权记录/refresh/
// access）——此前只拦新授权，已签发的 refresh token 可以无限续期下去，与「存量靠过期收敛」
// 的口径不符（2026-11-30 修）。重新启用不恢复任何授权，用户需重新登录。
func (s *Storage) setClientStatus(r *http.Request, id int64, status string) error {
	ctx := r.Context()
	tx, err := s.db.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	var clientID string
	err = tx.QueryRow(ctx, `UPDATE oidc_client SET status=$3, updated_at=now() WHERE id=$1 AND tenant_id=$2 RETURNING client_id`,
		id, s.defaultTenant, status).Scan(&clientID)
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return errors.New("客户端不存在")
		}
		return err
	}
	if status == "disabled" {
		if _, err := tx.Exec(ctx, `UPDATE oidc_grant SET revoked_at=now() WHERE client_id=$1 AND revoked_at IS NULL`, clientID); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `UPDATE oidc_refresh_token SET status='revoked' WHERE client_id=$1 AND status='active'`, clientID); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `UPDATE oidc_access_token SET revoked=true WHERE client_id=$1 AND NOT revoked`, clientID); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// updateClient 编辑（name/redirect_uris/scopes 全量覆盖；client_id 恒定不可改）。
// GetClientByClientID 每次查库（clientRow），改动即时生效无缓存失效问题。
func (s *Storage) updateClient(r *http.Request, id int64, name string, redirectURIs, scopes []string) (*clientDTO, error) {
	ctx := r.Context()
	tag, err := s.db.Exec(ctx, `UPDATE oidc_client SET name=$2, redirect_uris=$3, scopes=$4, updated_at=now() WHERE id=$1 AND tenant_id=$5`,
		id, name, mustJSON(redirectURIs), mustJSON(scopes), s.defaultTenant)
	if err != nil {
		return nil, err
	}
	if tag.RowsAffected() == 0 {
		return nil, errors.New("客户端不存在")
	}
	var dto clientDTO
	var redirect, scopesB []byte
	var created time.Time
	err = s.db.QueryRow(ctx, `
		SELECT id, client_id, name, redirect_uris, scopes, status, created_at
		FROM oidc_client WHERE id=$1 AND tenant_id=$2`, id, s.defaultTenant).
		Scan(&dto.ID, &dto.ClientID, &dto.Name, &redirect, &scopesB, &dto.Status, &created)
	if err != nil {
		return nil, err
	}
	_ = json.Unmarshal(redirect, &dto.RedirectURIs)
	_ = json.Unmarshal(scopesB, &dto.Scopes)
	dto.CreatedAt = created.Format(time.RFC3339)
	return &dto, nil
}

// deleteClient 删除（硬删+级联）：单事务删 oidc_client 主行 + 该 client_id 的授权请求/
// 授权记录/refresh/access 四表关联行（六表间无外键，必须显式级联——只删主行会留孤儿
// 数据，且用户侧「已授权应用」LEFT JOIN 主行取应用名，会显无名脏行）。删除后应用立即
// 无法登录、全部用户授权与已签发令牌清除，不可恢复；client_id 随机生成不复用，无撞键
// 问题。与停用（setClientStatus）同范围但真删。
func (s *Storage) deleteClient(r *http.Request, id int64, operatorID string) error {
	ctx := r.Context()
	tx, err := s.db.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	var clientID, name string
	if err := tx.QueryRow(ctx, `DELETE FROM oidc_client WHERE id=$1 AND tenant_id=$2 RETURNING client_id, name`,
		id, s.defaultTenant).Scan(&clientID, &name); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return errors.New("客户端不存在")
		}
		return err
	}
	for _, table := range []string{"oidc_auth_request", "oidc_grant", "oidc_refresh_token", "oidc_access_token"} {
		if _, err := tx.Exec(ctx, `DELETE FROM `+table+` WHERE tenant_id=$1 AND client_id=$2`, s.defaultTenant, clientID); err != nil {
			return fmt.Errorf("oidc: 清理 %s: %w", table, err)
		}
	}
	if err := tx.Commit(ctx); err != nil {
		return err
	}
	// 审计 best-effort（同 integration 域口径：失败不影响删除结果）
	if s.audit != nil {
		_ = s.audit(ctx, s.defaultTenant, operatorID, "oidc.client.delete", "app#"+name,
			map[string]any{"id": id, "client_id": clientID})
	}
	return nil
}
