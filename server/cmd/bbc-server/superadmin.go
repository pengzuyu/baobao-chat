// superadmin.go —— 平台超级管理员（2026-12-31 拍板「管理员是身份不是账号」）：
// 部署配置指定（BBC_SUPER_ADMIN_UIDS）、启动/登录幂等对账、首次初始化一次性凭证、
// 最后超管守卫与恢复通道。
//
// 设计口径（docs/detail/D59-平台超级管理员设计.md）：
//   - 平台不存在一个「必须有」的共享 admin 账号；管理员是真人账号上的受保护身份；
//   - 超管来源可追溯（users.super_admin_source：init|config|cli|transfer）；
//   - 部署配置名单（config）说了算：在名单=启动/登录对账授予，移出名单=启动对账解除；
//     来源不是 config 的超管（初始化/CLI/交接）不受配置移除影响；
//   - 配置为空或写错绝不 fallback 到「首登即超管」——没人超管时只提示恢复通道；
//   - 空库期初始化需要一次性凭证（BBC_SETUP_TOKEN 或启动日志打印），证明操作者是
//     部署者，不是先到的人。
package main

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"log"
	"strings"

	"github.com/google/uuid"

	orgapi "github.com/baobaochat/server/internal/org/api"
	orgrepo "github.com/baobaochat/server/internal/org/repo"
	errx "github.com/baobaochat/server/internal/platform/errors"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
	"net/http"

	adminapi "github.com/baobaochat/server/internal/admin/api"
	"github.com/baobaochat/server/internal/platform/httpx"
)

// ── 部署配置：BBC_SUPER_ADMIN_UIDS ──

// parseSuperAdminUIDS 解析 BBC_SUPER_ADMIN_UIDS（uid 逗号分隔；非 UUID 项记日志丢弃）。
// uid 取自用户 id（UUIDv7 串，登录返回体 uid / 目录接口 users/search 的 uid）。
func parseSuperAdminUIDS(raw string) map[string]struct{} {
	out := map[string]struct{}{}
	for _, s := range strings.Split(raw, ",") {
		s = strings.TrimSpace(s)
		if s == "" {
			continue
		}
		u, err := uuid.Parse(s)
		if err != nil {
			log.Printf("[superadmin] 忽略 BBC_SUPER_ADMIN_UIDS 中非法 uid（不是 UUID）：%q", s)
			continue
		}
		out[u.String()] = struct{}{}
	}
	return out
}

// superAdminConfig 部署配置指定的超管名单（uid 集合）
type superAdminConfig struct {
	uids map[string]struct{}
}

func (c superAdminConfig) contains(uid string) bool {
	if len(c.uids) == 0 {
		return false
	}
	_, ok := c.uids[strings.ToLower(uid)]
	return ok
}

// ensureFor 幂等对账单用户（登录/权限签发前的 scopesOf 闭包消费）：
// 已落库超管 → true；在配置名单内且尚未标记 → 写库（来源 config）→ true；否则 false。
func (c superAdminConfig) ensureFor(ctx context.Context, repo orgrepo.Repo, tenantID int64, userID string) bool {
	if repo == nil || userID == "" {
		return false
	}
	u, err := repo.GetUser(ctx, userID)
	if err != nil || u == nil || u.TenantID != tenantID {
		return false
	}
	if u.IsSuperAdmin {
		return true
	}
	if !c.contains(userID) {
		return false
	}
	if err := repo.SetSuperAdmin(ctx, tenantID, userID, true, orgapi.SuperAdminSourceConfig); err != nil {
		log.Printf("[superadmin] 配置对账写入失败 uid=%s: %v", userID, err)
		return false
	}
	log.Printf("[superadmin] 部署配置指定 → 超级管理员就绪（uid=%s 工号=%s）", u.ID, u.EmployeeNo)
	return true
}

// reconcileSuperAdminsAtStartup 启动对账（幂等）：
//  1. 来源=config 但已不在配置名单的 → 解除（配置说了算；init/cli/transfer 来源的不动）；
//  2. 配置名单内已建户的 → 确保超管（来源 config）；尚未建户只提示等首登对账；
//  3. 结束后没有任何启用中的超管 → 大日志提示恢复通道（绝不 fallback 首登）。
func reconcileSuperAdminsAtStartup(ctx context.Context, repo orgrepo.Repo, cfg superAdminConfig) {
	tenant := int64(bbcpg.DefaultTenantID)
	if existing, err := repo.ListSuperAdmins(ctx, tenant); err == nil {
		for _, u := range existing {
			if u.SuperAdminSource != orgapi.SuperAdminSourceConfig || cfg.contains(u.ID) {
				continue
			}
			if err := repo.SetSuperAdmin(ctx, tenant, u.ID, false, ""); err != nil {
				log.Printf("[superadmin] 配置移除后解除失败 uid=%s: %v", u.ID, err)
				continue
			}
			log.Printf("[superadmin] 已移出部署配置 → 解除超级管理员（uid=%s 工号=%s）", u.ID, u.EmployeeNo)
		}
	} else {
		log.Printf("[superadmin] 超管清单读取失败（跳过启动对账）: %v", err)
	}
	for uid := range cfg.uids {
		u, err := repo.GetUser(ctx, uid)
		if err != nil || u == nil || u.TenantID != tenant {
			log.Printf("[superadmin] 部署配置的 uid 尚未建户或不存在（该用户首次登录时自动对账；也请检查是否写错）：%s", uid)
			continue
		}
		if u.IsSuperAdmin {
			continue
		}
		if err := repo.SetSuperAdmin(ctx, tenant, uid, true, orgapi.SuperAdminSourceConfig); err != nil {
			log.Printf("[superadmin] 配置超管对账写入失败 uid=%s: %v", uid, err)
			continue
		}
		log.Printf("[superadmin] 部署配置指定 → 超级管理员就绪（uid=%s 工号=%s）", u.ID, u.EmployeeNo)
	}
	if n, err := repo.CountActiveSuperAdmins(ctx, tenant); err == nil && n == 0 {
		log.Printf("[superadmin] 警告：当前没有任何启用中的超级管理员——配置 BBC_SUPER_ADMIN_UIDS=<uid>，或运维执行 bbc-server admin grant --uid <uid> / bbc-server admin bootstrap --empno <工号> --admin-password …")
	}
}

// guardLastSuperAdminCancel 自助注销前置守卫（main 注 auth 域 SelfCancelGuard）：
// 平台唯一启用中的超管不可自助注销（防锁死；先交接或走 CLI 恢复）。
func guardLastSuperAdminCancel(ctx context.Context, repo orgrepo.Repo, tenantID int64, userID string) error {
	u, err := repo.GetUser(ctx, userID)
	if err != nil || u == nil || !u.IsSuperAdmin || u.Status != orgapi.UserStatusActive {
		return nil
	}
	n, err := repo.CountActiveSuperAdmins(ctx, tenantID)
	if err != nil {
		return errx.New(errx.CodeInternal, "超管计数失败")
	}
	if n <= 1 {
		return errx.New(errx.CodeBadRequest, "您是平台唯一启用的超级管理员，不可注销账号；请先完成超管交接")
	}
	return nil
}

// ── 首次初始化一次性凭证 ──

// setupCredential 首次初始化一次性凭证（仅空库期有效；内存态，重启重新生成）：
// 部署完成后只有能读到服务端日志（kubectl logs / docker compose logs）或持有
// BBC_SETUP_TOKEN 环境变量的运维/负责人才能完成初始化——证明操作者是部署者，
// 而不是「先到的人」。
type setupCredential struct {
	token   string
	fromEnv bool // true=来自 BBC_SETUP_TOKEN（日志只提示来源，不打印明文）
}

// loadSetupCredential 生成初始化凭证：优先环境变量 BBC_SETUP_TOKEN（≥6 字符，不打印），
// 否则随机 XXXX-XXXX（字符集去掉易混 0/O/1/I/L）。
func loadSetupCredential(getenv func(string) string) *setupCredential {
	if t := strings.TrimSpace(getenv("BBC_SETUP_TOKEN")); t != "" {
		if len(t) < 6 {
			log.Printf("[setup] 忽略 BBC_SETUP_TOKEN（长度须 ≥6）")
		} else {
			log.Printf("[setup] 初始化凭证取自环境变量 BBC_SETUP_TOKEN（不打印明文）")
			return &setupCredential{token: t, fromEnv: true}
		}
	}
	const alphabet = "23456789ABCDEFGHJKMNPQRSTUVWXYZ"
	b := make([]byte, 8)
	if _, err := rand.Read(b); err != nil {
		log.Fatalf("[setup] 初始化凭证生成失败: %v", err)
	}
	var sb strings.Builder
	for i, v := range b {
		if i == 4 {
			sb.WriteByte('-')
		}
		sb.WriteByte(alphabet[int(v)%len(alphabet)])
	}
	return &setupCredential{token: sb.String()}
}

// verify 校验用户输入的凭证（恒时比较）
func (c *setupCredential) verify(input string) bool {
	if c == nil || c.token == "" {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(strings.TrimSpace(input)), []byte(c.token)) == 1
}

// logBanner 空库期启动日志横幅（运维从日志里取凭证交给负责初始化的人）
func (c *setupCredential) logBanner() {
	if c == nil {
		return
	}
	log.Printf("==============================================================")
	if c.fromEnv {
		log.Printf("  系统尚未初始化。初始化凭证取自环境变量 BBC_SETUP_TOKEN（不在日志打印）。")
	} else {
		log.Printf("  系统尚未初始化。请在客户端初始化向导中填入一次性初始化凭证：")
		log.Printf("      %s", c.token)
	}
	log.Printf("  凭证仅用于创建首位超级管理员（个人账号），用完即失效；")
	log.Printf("  亦可用环境变量 BBC_SETUP_TOKEN 指定（此时不在日志打印）。")
	log.Printf("==============================================================")
}

// ── 管理员管理 REST ──

// handleAdminAdmins GET /api/v1/admin/admins（任何管理员可读；变更操作只对超管开放）：
// 管理员总览——超管（来源可追溯）+ 持有内置「管理员」角色的授权行
func handleAdminAdmins(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		out, err := svc.AdminsOverview(r.Context(), httpx.TenantID(r.Context()))
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, out)
	}
}

// handleSuperAdminTransfer POST /api/v1/admin/super-admins/transfer（仅超管）：
// 超管交接——body {to_uid, password}；口令二次验证后原子转移（原超管降为普通）
func handleSuperAdminTransfer(svc adminapi.AdminService) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		op, err := adminActor(r)
		if err != nil {
			httpx.Fail(w, r, err)
			return
		}
		var req struct {
			ToUID    string `json:"to_uid"`
			Password string `json:"password"`
		}
		if err := decodeJSON(r, &req); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		if err := svc.TransferSuperAdmin(r.Context(), httpx.TenantID(r.Context()), op, req.ToUID, req.Password); err != nil {
			httpx.Fail(w, r, err)
			return
		}
		httpx.OK(w, r, map[string]any{"ok": true})
	}
}
