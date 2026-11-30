// adminrepo PG 实现：admin_audit_action（迁移 0010）+ sensitive_word（迁移 0006）+
// ai_usage_hourly 聚合（aigw 域表，阶段一务实直读，登记见 repo.go UsageReader）。
// RLS：依赖连接池会话级 app.tenant=1 兜底；查询仍显式携带 tenant 条件，双保险。
package adminrepo

import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/baobaochat/server/internal/admin/api"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

// advisory lock 键（表级 ID 分配互斥；org 9101 / message 9102-9108 / file 9109 /
// kb 9110-9113 已占——D10 本域取 9114 起）
const (
	lockKeyAdminAudit int64 = 9114 // admin_audit_action
	lockKeySenseWord  int64 = 9115 // sensitive_word
)

// Postgres PG 实现
type Postgres struct {
	pool *pgxpool.Pool

	// 敏感词缓存（EnabledSensitiveWords 为 message 域每条消息发送路径热更源，
	// 不能逐条打 DB）：进程内首次加载 + 本进程写路径即时失效；多实例热更
	// 经阶段二 policy.updated 事件广播（当前单实例部署，登记）
	wordMu     sync.RWMutex
	wordCache  []string
	wordLoaded bool
}

var _ Repo = (*Postgres)(nil)
var _ UsageReader = (*Postgres)(nil)

// NewPostgres 构造（返回接口类型）
func NewPostgres(pool *pgxpool.Pool) Repo { return &Postgres{pool: pool} }

// ── 审计 ──

// InsertAudit 落库；ID 经 advisory lock 9114 + max+1 分配（雪花占位，13 篇 §1）
func (p *Postgres) InsertAudit(ctx context.Context, a AuditAction) (AuditAction, error) {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return AuditAction{}, err
	}
	defer tx.Rollback(ctx) //nolint:errcheck // 提交后 Rollback 为 no-op
	if a.ID, err = bbcpg.AllocID(ctx, tx, lockKeyAdminAudit, "admin_audit_action"); err != nil {
		return AuditAction{}, err
	}
	detail := a.Detail
	if len(detail) == 0 {
		detail = []byte("{}")
	}
	if _, err := tx.Exec(ctx, `
		INSERT INTO admin_audit_action (id, tenant_id, operator_id, action, target, detail, created_at)
		VALUES ($1,$2,$3,$4,$5,$6,COALESCE($7,now()))`,
		a.ID, a.TenantID, a.OperatorID, a.Action, a.Target, detail, nullTime(a.CreatedAt)); err != nil {
		return AuditAction{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return AuditAction{}, err
	}
	return a, nil
}

// ListAudit id 倒序时间线 + cursor 翻页（limit+1 探测 has_more）
func (p *Postgres) ListAudit(ctx context.Context, tenantID int64, cursor int64, limit int) ([]AuditAction, bool, error) {
	limit = limitOrDefault(limit)
	rows, err := p.pool.Query(ctx, `
		SELECT id, tenant_id, operator_id, action, target, detail::text, created_at
		FROM admin_audit_action
		WHERE tenant_id=$1 AND ($2 = 0 OR id < $2)
		ORDER BY id DESC LIMIT $3`, tenantID, cursor, limit+1)
	if err != nil {
		return nil, false, err
	}
	defer rows.Close()
	out := make([]AuditAction, 0, limit)
	hasMore := false
	for rows.Next() {
		var a AuditAction
		var detail string
		if err := rows.Scan(&a.ID, &a.TenantID, &a.OperatorID, &a.Action, &a.Target, &detail, &a.CreatedAt); err != nil {
			return nil, false, err
		}
		a.Detail = []byte(detail)
		if len(out) >= limit {
			hasMore = true
			break
		}
		out = append(out, a)
	}
	return out, hasMore, rows.Err()
}

// ── 敏感词 ──

// InsertSensitiveWord UK(tenant_id,word) 冲突（23505）→ ErrDupWord
func (p *Postgres) InsertSensitiveWord(ctx context.Context, w SensitiveWord) (SensitiveWord, error) {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return SensitiveWord{}, err
	}
	defer tx.Rollback(ctx) //nolint:errcheck
	if w.ID, err = bbcpg.AllocID(ctx, tx, lockKeySenseWord, "sensitive_word"); err != nil {
		return SensitiveWord{}, err
	}
	_, err = tx.Exec(ctx, `
		INSERT INTO sensitive_word (id, tenant_id, word, mode, category, enabled, created_by)
		VALUES ($1,$2,$3,$4,NULLIF($5,''),$6,$7)`,
		w.ID, w.TenantID, w.Word, w.Mode, w.Category, w.Enabled, w.CreatedBy)
	if err != nil {
		var pgErr *pgconn.PgError
		if errors.As(err, &pgErr) && pgErr.Code == "23505" {
			return SensitiveWord{}, ErrDupWord
		}
		return SensitiveWord{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return SensitiveWord{}, err
	}
	p.invalidateWordCache()
	return w, nil
}

// DeleteSensitiveWord 删除（连带失效缓存）
func (p *Postgres) DeleteSensitiveWord(ctx context.Context, tenantID, id int64) error {
	tag, err := p.pool.Exec(ctx,
		`DELETE FROM sensitive_word WHERE tenant_id=$1 AND id=$2`, tenantID, id)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrWordNotFound
	}
	p.invalidateWordCache()
	return nil
}

// ListSensitiveWords id 倒序 + cursor 翻页
func (p *Postgres) ListSensitiveWords(ctx context.Context, tenantID int64, cursor int64, limit int) ([]SensitiveWord, bool, error) {
	limit = limitOrDefault(limit)
	rows, err := p.pool.Query(ctx, `
		SELECT id, tenant_id, word, mode, COALESCE(category,''), enabled, created_by, created_at
		FROM sensitive_word
		WHERE tenant_id=$1 AND ($2 = 0 OR id < $2)
		ORDER BY id DESC LIMIT $3`, tenantID, cursor, limit+1)
	if err != nil {
		return nil, false, err
	}
	defer rows.Close()
	out := make([]SensitiveWord, 0, limit)
	hasMore := false
	for rows.Next() {
		var w SensitiveWord
		if err := rows.Scan(&w.ID, &w.TenantID, &w.Word, &w.Mode, &w.Category, &w.Enabled, &w.CreatedBy, &w.CreatedAt); err != nil {
			return nil, false, err
		}
		if len(out) >= limit {
			hasMore = true
			break
		}
		out = append(out, w)
	}
	return out, hasMore, rows.Err()
}

// CountSensitiveWords 全量计数
func (p *Postgres) CountSensitiveWords(ctx context.Context, tenantID int64) (int64, error) {
	var n int64
	err := p.pool.QueryRow(ctx,
		`SELECT count(*) FROM sensitive_word WHERE tenant_id=$1`, tenantID).Scan(&n)
	return n, err
}

// EnabledSensitiveWords mode=1 且启用的词（进程内缓存；写路径失效）
func (p *Postgres) EnabledSensitiveWords(ctx context.Context, tenantID int64) ([]string, error) {
	p.wordMu.RLock()
	if p.wordLoaded {
		out := make([]string, len(p.wordCache))
		copy(out, p.wordCache)
		p.wordMu.RUnlock()
		return out, nil
	}
	p.wordMu.RUnlock()

	words, err := p.loadEnabledWords(ctx, tenantID)
	if err != nil {
		return nil, err
	}
	p.wordMu.Lock()
	p.wordCache, p.wordLoaded = words, true
	p.wordMu.Unlock()
	out := make([]string, len(words))
	copy(out, words)
	return out, nil
}

func (p *Postgres) loadEnabledWords(ctx context.Context, tenantID int64) ([]string, error) {
	rows, err := p.pool.Query(ctx,
		`SELECT word FROM sensitive_word WHERE tenant_id=$1 AND enabled AND mode=1`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var w string
		if err := rows.Scan(&w); err != nil {
			return nil, err
		}
		out = append(out, w)
	}
	return out, rows.Err()
}

func (p *Postgres) invalidateWordCache() {
	p.wordMu.Lock()
	p.wordCache, p.wordLoaded = nil, false
	p.wordMu.Unlock()
}

// ── 用量（ai_usage_hourly 聚合；阶段一务实直读 aigw 域表，登记）──

// UsageRows 近 days 日逐 (date,tier,scene) 聚合行
func (p *Postgres) UsageRows(ctx context.Context, tenantID int64, days int) ([]adminapi.UsageRow, error) {
	since := time.Now().UTC().AddDate(0, 0, -(days - 1)).Truncate(24 * time.Hour)
	rows, err := p.pool.Query(ctx, `
		SELECT to_char(date_trunc('day', hour_bucket), 'YYYY-MM-DD') AS d, tier, scene,
			sum(requests), sum(prompt_tokens), sum(completion_tokens), sum(total_tokens)
		FROM ai_usage_hourly
		WHERE tenant_id=$1 AND hour_bucket >= $2
		GROUP BY 1, 2, 3
		ORDER BY 1`, tenantID, since)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []adminapi.UsageRow{}
	for rows.Next() {
		var r adminapi.UsageRow
		if err := rows.Scan(&r.Date, &r.Tier, &r.Scene, &r.Requests, &r.PromptTokens, &r.CompletionTokens, &r.TotalTokens); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// nullTime 零值时间落 NULL（created_at 交库端 now()）
func nullTime(t time.Time) any {
	if t.IsZero() {
		return nil
	}
	return t
}

// ── RoleRepo PG 实现（0001 role/user_role 表） ──

// PostgresRoles 角色 PG 仓储（advisory lock 9122/9123）
type PostgresRoles struct{ pool *pgxpool.Pool }

var _ RoleRepo = (*PostgresRoles)(nil)

// NewPostgresRoles 构造
func NewPostgresRoles(pool *pgxpool.Pool) RoleRepo { return &PostgresRoles{pool: pool} }

func (p *PostgresRoles) InsertRole(ctx context.Context, r Role) (Role, error) {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return Role{}, err
	}
	defer tx.Rollback(ctx)
	if r.ID == 0 {
		if r.ID, err = bbcpg.AllocID(ctx, tx, 9122, "role"); err != nil {
			return Role{}, err
		}
	}
	perms, _ := json.Marshal(r.Permissions)
	if err := tx.QueryRow(ctx, `
		INSERT INTO role (id, tenant_id, name, description, permissions, is_builtin, created_at)
		VALUES ($1,$2,$3,NULLIF($4,''),$5,$6,COALESCE($7, now()))
		RETURNING created_at`,
		r.ID, r.TenantID, r.Name, r.Description, perms, r.IsBuiltin, r.CreatedAt).
		Scan(&r.CreatedAt); err != nil {
		if isDupPGErr(err) {
			return Role{}, ErrDupRole
		}
		return Role{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Role{}, err
	}
	return r, nil
}

func (p *PostgresRoles) UpdateRole(ctx context.Context, tenantID, id int64, name, description string, permissions []string) error {
	perms, _ := json.Marshal(permissions)
	tag, err := p.pool.Exec(ctx, `
		UPDATE role SET
			name = CASE WHEN is_builtin THEN name ELSE $3 END,
			description = CASE WHEN is_builtin THEN description ELSE NULLIF($4,'') END,
			permissions = $5
		WHERE tenant_id=$1 AND id=$2`, tenantID, id, name, description, perms)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrRoleGone
	}
	return nil
}

func (p *PostgresRoles) DeleteRole(ctx context.Context, tenantID, id int64) error {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	var builtin bool
	if err := tx.QueryRow(ctx, `SELECT is_builtin FROM role WHERE tenant_id=$1 AND id=$2`,
		tenantID, id).Scan(&builtin); err != nil {
		return ErrRoleGone
	}
	if builtin {
		return ErrBuiltinRole
	}
	if _, err := tx.Exec(ctx, `DELETE FROM user_role WHERE tenant_id=$1 AND role_id=$2`, tenantID, id); err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `DELETE FROM role WHERE tenant_id=$1 AND id=$2`, tenantID, id); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

func (p *PostgresRoles) ListRoles(ctx context.Context, tenantID int64) ([]Role, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT id, tenant_id, name, COALESCE(description,''), permissions, is_builtin, created_at
		FROM role WHERE tenant_id=$1 ORDER BY id`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Role{}
	for rows.Next() {
		var r Role
		var perms []byte
		if err := rows.Scan(&r.ID, &r.TenantID, &r.Name, &r.Description, &perms, &r.IsBuiltin, &r.CreatedAt); err != nil {
			return nil, err
		}
		_ = json.Unmarshal(perms, &r.Permissions)
		out = append(out, r)
	}
	return out, rows.Err()
}

func (p *PostgresRoles) CountRoleUsers(ctx context.Context, tenantID int64) (map[int64]int64, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT role_id, COUNT(*) FROM user_role WHERE tenant_id=$1 GROUP BY role_id`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	m := map[int64]int64{}
	for rows.Next() {
		var rid, n int64
		if err := rows.Scan(&rid, &n); err != nil {
			return nil, err
		}
		m[rid] = n
	}
	return m, rows.Err()
}

func (p *PostgresRoles) InsertUserRole(ctx context.Context, ur UserRole) error {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	// 显式查重：0001 的 uk_user_role 含 scope_dept_id（NULL）——PG 唯一约束对
	// NULL 不生效，INSERT 冲突不触发 23505（真实联调抓出）。DDL 收紧
	// （NULLS NOT DISTINCT 重建 UK）随 D12 数据范围迁移一并做，登记。
	var exists bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS(SELECT 1 FROM user_role WHERE tenant_id=$1 AND user_id=$2 AND role_id=$3)`,
		ur.TenantID, ur.UserID, ur.RoleID).Scan(&exists); err != nil {
		return err
	}
	if exists {
		return ErrDupGrant
	}
	var id int64
	if id, err = bbcpg.AllocID(ctx, tx, 9123, "user_role"); err != nil {
		return err
	}
	// scope 透传（D10）：缺省 4=全租户（与 v0.1 行为兼容）；2/3 携 scope_dept_id
	scopeType := ur.ScopeType
	if scopeType == 0 {
		scopeType = 4
	}
	var scopeDept any
	if ur.ScopeDeptID > 0 {
		scopeDept = ur.ScopeDeptID
	}
	if _, err = tx.Exec(ctx, `
		INSERT INTO user_role (id, tenant_id, user_id, role_id, scope_type, scope_dept_id, created_at)
		VALUES ($1,$2,$3,$4,$5,$6, now())`,
		id, ur.TenantID, ur.UserID, ur.RoleID, scopeType, scopeDept); err != nil {
		if isDupPGErr(err) {
			return ErrDupGrant
		}
		return err
	}
	return tx.Commit(ctx)
}

func (p *PostgresRoles) DeleteUserRole(ctx context.Context, tenantID, id int64) error {
	tag, err := p.pool.Exec(ctx, `DELETE FROM user_role WHERE tenant_id=$1 AND id=$2`, tenantID, id)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrRoleGone
	}
	return nil
}

func (p *PostgresRoles) ListUserRoles(ctx context.Context, tenantID int64, userID string) ([]UserRole, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT ur.id, ur.tenant_id, ur.user_id, ur.role_id, COALESCE(r.name,''),
			COALESCE(ur.scope_type,4), COALESCE(ur.scope_dept_id,0), ur.created_at
		FROM user_role ur LEFT JOIN role r ON r.id = ur.role_id AND r.tenant_id = ur.tenant_id
		WHERE ur.tenant_id=$1 AND ur.user_id=$2 ORDER BY ur.id`, tenantID, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []UserRole{}
	for rows.Next() {
		var g UserRole
		if err := rows.Scan(&g.ID, &g.TenantID, &g.UserID, &g.RoleID, &g.RoleName,
			&g.ScopeType, &g.ScopeDeptID, &g.CreatedAt); err != nil {
			return nil, err
		}
		out = append(out, g)
	}
	return out, rows.Err()
}

// GetUserRole 按授权主键查单条（收回时定位受影响用户）
func (p *PostgresRoles) GetUserRole(ctx context.Context, tenantID, grantID int64) (UserRole, error) {
	var g UserRole
	err := p.pool.QueryRow(ctx, `
		SELECT ur.id, ur.tenant_id, ur.user_id, ur.role_id FROM user_role ur
		WHERE ur.tenant_id=$1 AND ur.id=$2`, tenantID, grantID).
		Scan(&g.ID, &g.TenantID, &g.UserID, &g.RoleID)
	if err != nil {
		return UserRole{}, ErrRoleGone
	}
	return g, nil
}

// UserIDsOfRole 角色全部持有者（角色权限点变更时推送 perm.changed 用；0008 user_id 已切 uuid）
func (p *PostgresRoles) UserIDsOfRole(ctx context.Context, tenantID, roleID int64) ([]string, error) {
	rows, err := p.pool.Query(ctx,
		`SELECT user_id FROM user_role WHERE tenant_id=$1 AND role_id=$2`, tenantID, roleID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var uid string
		if err := rows.Scan(&uid); err != nil {
			return nil, err
		}
		out = append(out, uid)
	}
	return out, rows.Err()
}

// PermissionPointsOf 用户有效权限点（user_role ⋈ role.permissions 去重并集；
// 03 篇 §4 登录 perms 拼装与守卫判定共用）
func (p *PostgresRoles) PermissionPointsOf(ctx context.Context, tenantID int64, userID string) ([]string, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT DISTINCT je.perm FROM user_role ur
		JOIN role r ON r.id = ur.role_id AND r.tenant_id = ur.tenant_id,
		jsonb_array_elements_text(r.permissions) AS je(perm)
		WHERE ur.tenant_id=$1 AND ur.user_id=$2 ORDER BY je.perm`, tenantID, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var perm string
		if err := rows.Scan(&perm); err != nil {
			return nil, err
		}
		out = append(out, perm)
	}
	return out, rows.Err()
}

// isDupPGErr 23505 判定（与敏感词口径一致，独立命名避免冲突）
func isDupPGErr(err error) bool {
	var pgErr *pgconn.PgError
	return errors.As(err, &pgErr) && pgErr.Code == "23505"
}

// ── NoticeRepo PG 实现（迁移 0015） ──

// PostgresNotices 公告 PG 仓储（advisory lock 9124）
type PostgresNotices struct{ pool *pgxpool.Pool }

var _ NoticeRepo = (*PostgresNotices)(nil)

// NewPostgresNotices 构造
func NewPostgresNotices(pool *pgxpool.Pool) NoticeRepo { return &PostgresNotices{pool: pool} }

func (p *PostgresNotices) InsertNotice(ctx context.Context, n Notice) (Notice, error) {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return Notice{}, err
	}
	defer tx.Rollback(ctx)
	if n.ID == 0 {
		if n.ID, err = bbcpg.AllocID(ctx, tx, 9124, "admin_notice"); err != nil {
			return Notice{}, err
		}
	}
	if err := tx.QueryRow(ctx, `
		INSERT INTO admin_notice (id, tenant_id, title, content, created_by, reach, created_at)
		VALUES ($1,$2,$3,$4,$5,$6,COALESCE($7, now()))
		RETURNING created_at`,
		n.ID, n.TenantID, n.Title, n.Content, n.CreatedBy, n.Reach, n.CreatedAt).
		Scan(&n.CreatedAt); err != nil {
		return Notice{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Notice{}, err
	}
	return n, nil
}

func (p *PostgresNotices) ListNotices(ctx context.Context, tenantID int64, cursor int64, limit int) ([]Notice, bool, error) {
	if limit <= 0 {
		limit = 20
	}
	rows, err := p.pool.Query(ctx, `
		SELECT id, tenant_id, title, content, created_by, reach, created_at
		FROM admin_notice WHERE tenant_id=$1 AND ($2=0 OR id < $2)
		ORDER BY id DESC LIMIT $3+1`, tenantID, cursor, limit)
	if err != nil {
		return nil, false, err
	}
	defer rows.Close()
	out := []Notice{}
	for rows.Next() {
		var n Notice
		if err := rows.Scan(&n.ID, &n.TenantID, &n.Title, &n.Content, &n.CreatedBy, &n.Reach, &n.CreatedAt); err != nil {
			return nil, false, err
		}
		out = append(out, n)
	}
	more := len(out) > limit
	if more {
		out = out[:limit]
	}
	return out, more, rows.Err()
}

// ── Agent 工具策略（0028；PG 版 lock 9133——admin 9114/9115、eco 9131、agentbackup 9132 已占）──

const lockKeyToolPolicy int64 = 9133

// ToolPolicyPostgres 工具策略 PG 仓储
type ToolPolicyPostgres struct{ pool *pgxpool.Pool }

var _ ToolPolicyRepo = (*ToolPolicyPostgres)(nil)

// NewPostgresToolPolicies 构造
func NewPostgresToolPolicies(pool *pgxpool.Pool) ToolPolicyRepo {
	return &ToolPolicyPostgres{pool: pool}
}

// UpsertToolPolicy 插入/更新（UK 冲突=覆盖）
func (p *ToolPolicyPostgres) UpsertToolPolicy(ctx context.Context, tp ToolPolicy) (ToolPolicy, error) {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return ToolPolicy{}, err
	}
	defer tx.Rollback(ctx)
	if tp.ID == 0 {
		if tp.ID, err = bbcpg.AllocID(ctx, tx, lockKeyToolPolicy, "agent_tool_policy"); err != nil {
			return ToolPolicy{}, err
		}
	}
	err = tx.QueryRow(ctx, `
		INSERT INTO agent_tool_policy (id, tenant_id, subject, allowed, risk_override, config, updated_by)
		VALUES ($1,$2,$3,$4,$5,$6,$7)
		ON CONFLICT (tenant_id, subject) DO UPDATE
			SET allowed=$4, risk_override=$5, config=$6, updated_by=$7, updated_at=now()
		RETURNING id, updated_at`,
		tp.ID, tp.TenantID, tp.Subject, tp.Allowed, tp.RiskOverride, tp.Config, tp.UpdatedBy).
		Scan(&tp.ID, &tp.UpdatedAt)
	if err != nil {
		return ToolPolicy{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ToolPolicy{}, err
	}
	return tp, nil
}

// ListToolPolicies 租户全量行
func (p *ToolPolicyPostgres) ListToolPolicies(ctx context.Context, tenantID int64) ([]ToolPolicy, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT id, tenant_id, subject, allowed, risk_override, config, updated_by, updated_at
		FROM agent_tool_policy WHERE tenant_id=$1 ORDER BY subject`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []ToolPolicy{}
	for rows.Next() {
		var tp ToolPolicy
		if err := rows.Scan(&tp.ID, &tp.TenantID, &tp.Subject, &tp.Allowed, &tp.RiskOverride, &tp.Config, &tp.UpdatedBy, &tp.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, tp)
	}
	return out, rows.Err()
}

// DeleteToolPolicy 删行
func (p *ToolPolicyPostgres) DeleteToolPolicy(ctx context.Context, tenantID int64, subject string) error {
	tag, err := p.pool.Exec(ctx,
		`DELETE FROM agent_tool_policy WHERE tenant_id=$1 AND subject=$2`, tenantID, subject)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrToolPolicyNotFound
	}
	return nil
}
