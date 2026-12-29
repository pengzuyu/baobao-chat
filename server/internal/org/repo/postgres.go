// PG 实现（阶段二）：满足 Repo 接口，替换 NewMemory() 即可，service 无感知（D02 §3）。
// RLS：依赖连接池会话级 app.tenant=1 兜底（见 internal/platform/pgxpool 包注释）；
// 查询仍显式携带 tenant 条件，双保险——切换 NOBYPASSRLS 应用账号后行为不变。
package orgrepo

import (
	"context"
	"errors"
	"strconv"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/baobaochat/server/internal/org/api"
	"github.com/baobaochat/server/internal/platform/ids"
	bbcpg "github.com/baobaochat/server/internal/platform/pgxpool"
)

// Postgres users 表仓储
type Postgres struct{ pool *pgxpool.Pool }

// compile-time 接口断言
var _ Repo = (*Postgres)(nil)

// NewPostgres 构造（返回接口类型）
func NewPostgres(pool *pgxpool.Pool) Repo { return &Postgres{pool: pool} }

// userCols 列清单（可空列 COALESCE 兜底，避免扫描 NULL 报错）
const userCols = `id, tenant_id, type, employee_no, display_name,
	COALESCE(email,''), COALESCE(phone,''), COALESCE(password_hash,''), status, must_change_password,
	COALESCE(signature,''), COALESCE(disabled_at, to_timestamp(0)), COALESCE(pending_cancel_at, to_timestamp(0)),
	is_super_admin, super_admin_source`

func scanUser(row pgx.Row) (*orgapi.User, error) {
	var u orgapi.User
	if err := row.Scan(&u.ID, &u.TenantID, &u.Type, &u.EmployeeNo, &u.DisplayName,
		&u.Email, &u.Phone, &u.PasswordHash, &u.Status, &u.MustChangePassword, &u.Signature, &u.DisabledAt, &u.PendingCancelAt,
		&u.IsSuperAdmin, &u.SuperAdminSource); err != nil {
		return nil, err
	}
	// Scopes 不落库：权限点归属 role/user_role 表（03 篇 §4），阶段二接 RBAC 查询拼装（TODO）
	return &u, nil
}

// CreateUser 落库；ID 为空串时分配 UUIDv7（应用侧生成、无锁，2026-11-30 拍板）。
// 与内存版一致：登录名索引由 DB 查询承担（employee_no/email/phone 任一可登录，03 篇 §2.1）。
func (p *Postgres) CreateUser(ctx context.Context, u orgapi.User) (orgapi.User, error) {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return orgapi.User{}, err
	}
	defer tx.Rollback(ctx) //nolint:errcheck // 提交后 Rollback 为 no-op
	if u.ID == "" {
		u.ID = ids.NewUserID()
	}
	if _, err := tx.Exec(ctx, `
		INSERT INTO users (id, tenant_id, type, employee_no, display_name, signature, email, phone, password_hash, status, must_change_password, disabled_at)
		VALUES ($1,$2,$3,$4,$5,$6,NULLIF($7,''),NULLIF($8,''),$9,$10,$11,$12)`,
		u.ID, u.TenantID, u.Type, u.EmployeeNo, u.DisplayName, u.Signature, u.Email, u.Phone, u.PasswordHash, u.Status, u.MustChangePassword, u.DisabledAt); err != nil {
		return orgapi.User{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return orgapi.User{}, err
	}
	return u, nil
}

// GetUser 按 ID 查
func (p *Postgres) GetUser(ctx context.Context, id string) (*orgapi.User, error) {
	u, err := scanUser(p.pool.QueryRow(ctx, `SELECT `+userCols+` FROM users WHERE id=$1`, id))
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, orgapi.ErrUserNotFound
	}
	if err != nil {
		return nil, err
	}
	return u, nil
}

// GetUserByLogin 登录名查（工号/邮箱/手机号任一命中，03 篇 §2.1）。
// 已注销（status=3）行不可登录也不可被占用检查命中——工号释放口径（0010）
func (p *Postgres) GetUserByLogin(ctx context.Context, tenantID int64, username string) (*orgapi.User, error) {
	u, err := scanUser(p.pool.QueryRow(ctx, `
		SELECT `+userCols+` FROM users
		WHERE tenant_id=$1 AND status<>$3 AND (employee_no=$2 OR email=$2 OR phone=$2)
		LIMIT 1`, tenantID, username, orgapi.UserStatusDeleted))
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, orgapi.ErrUserNotFound
	}
	if err != nil {
		return nil, err
	}
	return u, nil
}

// listUsersSQL 管理端列表查询（keyword ILIKE 工号/姓名/邮箱 + status + cursor 翻页；
// cursor uuid 二进制序=时间序，$4 NULL=首页）
const listUsersSQL = `
	SELECT ` + userCols + ` FROM users
	WHERE tenant_id=$1 AND ($2 = '' OR employee_no ILIKE '%'||$2||'%'
		OR display_name ILIKE '%'||$2||'%' OR COALESCE(email,'') ILIKE '%'||$2||'%')
	AND ($3 = 0 OR status = $3) AND ($4::uuid IS NULL OR id > $4)
	ORDER BY id ASC LIMIT $5`

// ListUsers 用户列表（D10 阶段一：keyword/status/cursor；RLS app.tenant 兜底双保险）
func (p *Postgres) ListUsers(ctx context.Context, f orgapi.UserListFilter) ([]orgapi.User, bool, error) {
	var cursor any // 空串=首页 → NULL
	if f.Cursor != "" {
		cursor = f.Cursor
	}
	rows, err := p.pool.Query(ctx, listUsersSQL,
		f.TenantID, f.Keyword, f.Status, cursor, f.LimitOrDefault()+1)
	if err != nil {
		return nil, false, err
	}
	defer rows.Close()
	limit := f.LimitOrDefault()
	out := make([]orgapi.User, 0, limit)
	hasMore := false
	for rows.Next() {
		u, err := scanUser(rows)
		if err != nil {
			return nil, false, err
		}
		if len(out) >= limit { // 取 limit+1 探测还有下一页，多出的一条丢弃
			hasMore = true
			break
		}
		out = append(out, *u)
	}
	return out, hasMore, rows.Err()
}

// CountUsers 用户总数
func (p *Postgres) CountUsers(ctx context.Context, tenantID int64) (int64, error) {
	var n int64
	if err := p.pool.QueryRow(ctx,
		`SELECT count(*) FROM users WHERE tenant_id=$1`, tenantID).Scan(&n); err != nil {
		return 0, err
	}
	return n, nil
}

// SetUserStatus 状态变更（启用/禁用；updated_at 一并刷新）。进入禁用态记 disabled_at
// （删除前置「禁用满 N 天」基准；启用不清，再次禁用覆盖）
func (p *Postgres) SetUserStatus(ctx context.Context, id string, status int) error {
	tag, err := p.pool.Exec(ctx,
		`UPDATE users SET status=$2::smallint, updated_at=now(),
			disabled_at=CASE WHEN $2::smallint=$3::smallint THEN now() ELSE disabled_at END
		WHERE id=$1`, id, status, orgapi.UserStatusDisabled)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// DeleteUser 删除/注销终态（0010）：status=3 + cancelled_* 落库 + 凭证/PII 擦除；
// 只对非终态行生效（RowsAffected=0 → 调用方按「已终态/不存在」区分，接口语义为幂等）
func (p *Postgres) DeleteUser(ctx context.Context, tenantID int64, id, byUserID string) error {
	if byUserID == "" {
		byUserID = ids.Nil
	}
	tag, err := p.pool.Exec(ctx, `
		UPDATE users SET status=$3, cancelled_at=now(), cancelled_by=$4,
			password_hash='', mfa_secret_enc=NULL, phone='', avatar_file_id=NULL, must_change_password=FALSE,
			updated_at=now()
		WHERE tenant_id=$1 AND id=$2 AND status<>$3`, tenantID, id, orgapi.UserStatusDeleted, byUserID)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		// 区分「不存在」与「已终态」：幂等口径下已终态视为成功
		var exists bool
		if err := p.pool.QueryRow(ctx, `SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND status=$2)`,
			id, orgapi.UserStatusDeleted).Scan(&exists); err == nil && exists {
			return nil
		}
		return orgapi.ErrUserNotFound
	}
	return nil
}

// RestoreUser 恢复已删除用户（管理端显式动作）：回禁用态 + 清 cancelled_*；
// 非终态/不存在返回 ErrUserNotFound。口令已擦除——恢复后须经 SetPassword 重置才能登录
func (p *Postgres) RestoreUser(ctx context.Context, tenantID int64, id string) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE users SET status=$3::smallint, cancelled_at=NULL, cancelled_by=NULL, pending_cancel_at=NULL, updated_at=now()
		WHERE tenant_id=$1 AND id=$2 AND status=$4::smallint`, tenantID, id, orgapi.UserStatusDisabled, orgapi.UserStatusDeleted)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// SetPendingCancel 自助注销冷静期标记（at=冷静期截止；仅 active 行生效）
func (p *Postgres) SetPendingCancel(ctx context.Context, tenantID int64, id string, at time.Time) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE users SET pending_cancel_at=$3, updated_at=now()
		WHERE tenant_id=$1 AND id=$2 AND status=$4::smallint`, tenantID, id, at, orgapi.UserStatusActive)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// ExpirePendingCancels 冷静期到期未撤销 → 批量转终态（擦除同 DeleteUser）；返回 uid 列表
func (p *Postgres) ExpirePendingCancels(ctx context.Context) ([]string, error) {
	tag, err := p.pool.Exec(ctx, `
		UPDATE users SET status=$1::smallint, cancelled_at=now(), cancelled_by=$2,
			pending_cancel_at=NULL, password_hash='', mfa_secret_enc=NULL, phone='', avatar_file_id=NULL,
			must_change_password=FALSE, updated_at=now()
		WHERE status=$1::smallint AND pending_cancel_at IS NOT NULL AND pending_cancel_at < now()`,
		orgapi.UserStatusDeleted, ids.Nil)
	if err != nil {
		return nil, err
	}
	if tag.RowsAffected() == 0 {
		return []string{}, nil
	}
	rows, err := p.pool.Query(ctx, `
		SELECT id FROM users WHERE cancelled_by=$1 AND cancelled_at >= now() - interval '5 seconds'`, ids.Nil)
	if err != nil {
		return []string{}, nil // 断链清单尽力而为：取不到就让下轮 TTL 兜底
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err == nil {
			out = append(out, id)
		}
	}
	return out, rows.Err()
}

// SetUserSignature 个人签名更新（长度校验在 service；updated_at 一并刷新）
func (p *Postgres) SetUserSignature(ctx context.Context, id string, signature string) error {
	tag, err := p.pool.Exec(ctx,
		`UPDATE users SET signature=$2, updated_at=now() WHERE id=$1`, id, signature)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// RenameUser 改名并重置登录账号（工号/邮箱联动重生成，值由 admin 域按注册
// 规则生成；updated_at 一并刷新）
func (p *Postgres) RenameUser(ctx context.Context, tenantID int64, id, displayName, employeeNo, email string) error {
	tag, err := p.pool.Exec(ctx,
		`UPDATE users SET display_name=$3, employee_no=$4, email=$5, updated_at=now()
		WHERE tenant_id=$1 AND id=$2`, tenantID, id, displayName, employeeNo, email)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// ── 组织树 PG 实现（0001 dept 表；物化路径随建随算） ──

const lockKeyDept int64 = 9125

func (p *Postgres) CreateDept(ctx context.Context, tenantID, parentID int64, name string, sort int) (*orgapi.DeptNode, error) {
	name = strings.TrimSpace(name)
	if name == "" || len([]rune(name)) > 50 {
		return nil, orgapi.ErrDeptName
	}
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback(ctx)
	var parentPath string
	if parentID > 0 {
		if err := tx.QueryRow(ctx, `SELECT path FROM dept WHERE tenant_id=$1 AND id=$2`,
			tenantID, parentID).Scan(&parentPath); err != nil {
			return nil, orgapi.ErrDeptNotFound
		}
	}
	id, err := bbcpg.AllocID(ctx, tx, lockKeyDept, "dept")
	if err != nil {
		return nil, err
	}
	d := orgapi.Dept{ID: id, TenantID: tenantID, ParentID: parentID, Name: name, Sort: sort,
		Path: parentPath + strconv.FormatInt(id, 10) + "/"}
	if _, err := tx.Exec(ctx, `
		INSERT INTO dept (id, tenant_id, parent_id, name, path, sort) VALUES ($1,$3,NULLIF($2,0),$4,$5,$6)`,
		d.ID, parentID, tenantID, name, d.Path, sort); err != nil {
		return nil, err
	}
	if err := tx.Commit(ctx); err != nil {
		return nil, err
	}
	n := toNode(d)
	return &n, nil
}

func (p *Postgres) ListTree(ctx context.Context, tenantID int64) ([]orgapi.DeptNode, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT id, COALESCE(parent_id,0), name, path, sort FROM dept
		WHERE tenant_id=$1 ORDER BY sort, id`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	nodes := map[int64]*orgapi.DeptNode{}
	order := []int64{}
	parents := map[int64]int64{}
	for rows.Next() {
		var n orgapi.DeptNode
		if err := rows.Scan(&n.ID, &n.ParentID, &n.Name, &n.Path, &n.Sort); err != nil {
			return nil, err
		}
		nodes[n.ID] = &n
		order = append(order, n.ID)
		parents[n.ID] = n.ParentID
	}
	// 倒序装配（子先于父）：塞给父时自身 children 已完整——避免自顶向下副本链丢深层
	roots := []int64{}
	for i := len(order) - 1; i >= 0; i-- {
		id := order[i]
		if pID := parents[id]; pID > 0 {
			if pn, ok := nodes[pID]; ok {
				pn.Children = append([]orgapi.DeptNode{*nodes[id]}, pn.Children...)
				continue
			}
		}
		roots = append([]int64{id}, roots...)
	}
	out := make([]orgapi.DeptNode, 0, len(roots))
	for _, id := range roots {
		out = append(out, *nodes[id])
	}
	return out, rows.Err()
}

func (p *Postgres) RenameDept(ctx context.Context, tenantID, deptID int64, name string) error {
	name = strings.TrimSpace(name)
	if name == "" || len([]rune(name)) > 50 {
		return orgapi.ErrDeptName
	}
	tag, err := p.pool.Exec(ctx, `UPDATE dept SET name=$1, updated_at=now() WHERE tenant_id=$2 AND id=$3`,
		name, tenantID, deptID)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrDeptNotFound
	}
	return nil
}

func (p *Postgres) DeleteDept(ctx context.Context, tenantID, deptID int64) error {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	var child, members int
	if err := tx.QueryRow(ctx, `SELECT COUNT(*) FROM dept WHERE tenant_id=$1 AND parent_id=$2`,
		tenantID, deptID).Scan(&child); err != nil {
		return err
	}
	if err := tx.QueryRow(ctx, `SELECT COUNT(*) FROM user_dept WHERE tenant_id=$1 AND dept_id=$2`,
		tenantID, deptID).Scan(&members); err != nil {
		return err
	}
	if child > 0 || members > 0 {
		return orgapi.ErrDeptNotEmpty
	}
	tag, err := tx.Exec(ctx, `DELETE FROM dept WHERE tenant_id=$1 AND id=$2`, tenantID, deptID)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrDeptNotFound
	}
	return tx.Commit(ctx)
}

// AttachUser 挂部门（UK 幂等；首挂自动 primary）。
// tenant_id NOT NULL 且无默认值，必须显式落（缺了即 23502 违例）
func (p *Postgres) AttachUser(ctx context.Context, tenantID int64, userID string, deptID int64, isPrimary bool) error {
	_, err := p.pool.Exec(ctx, `
		INSERT INTO user_dept (user_id, dept_id, tenant_id, is_primary)
		VALUES ($1,$2,$3,$4)
		ON CONFLICT (user_id, dept_id) DO NOTHING`,
		userID, deptID, tenantID, isPrimary)
	return err
}

// ListUserDepts 用户部门集
func (p *Postgres) ListUserDepts(ctx context.Context, tenantID int64, userID string) ([]orgapi.UserDeptRow, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT user_id, dept_id, is_primary FROM user_dept WHERE user_id=$1 ORDER BY dept_id`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []orgapi.UserDeptRow{}
	for rows.Next() {
		var r orgapi.UserDeptRow
		if err := rows.Scan(&r.UserID, &r.DeptID, &r.IsPrimary); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// DetachUser 卸挂（D10；primary 卸载 → 剩余最小 dept_id 接任，与 Memory 语义一致）
func (p *Postgres) DetachUser(ctx context.Context, tenantID int64, userID string, deptID int64) error {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	var wasPrimary bool
	err = tx.QueryRow(ctx,
		`SELECT is_primary FROM user_dept WHERE user_id=$1 AND dept_id=$2`, userID, deptID).
		Scan(&wasPrimary)
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return tx.Commit(ctx) // 幂等：未挂载
		}
		return err
	}
	if _, err := tx.Exec(ctx, `DELETE FROM user_dept WHERE user_id=$1 AND dept_id=$2`, userID, deptID); err != nil {
		return err
	}
	if wasPrimary {
		if _, err := tx.Exec(ctx, `
			UPDATE user_dept SET is_primary=true
			WHERE user_id=$1 AND dept_id=(SELECT MIN(dept_id) FROM user_dept WHERE user_id=$1)`,
			userID); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// MoveUserPrimaryDept 换部门（拖拽调整所属组织）：目标设为主部门、旧主部门挂靠移出
// （其余次部门保留），其余 primary 标记清零——user_dept 无「每用户唯一 primary」
// 约束（PK 只有 user_id+dept_id），不清会出现多个主部门（通讯录取主部门随遍历随机）；
// deptID=0 移出全部部门（未分组）
func (p *Postgres) MoveUserPrimaryDept(ctx context.Context, tenantID int64, userID string, deptID int64) error {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx)
	if deptID > 0 {
		var one int
		err := tx.QueryRow(ctx, `SELECT 1 FROM dept WHERE id=$1 AND tenant_id=$2`, deptID, tenantID).Scan(&one)
		if errors.Is(err, pgx.ErrNoRows) {
			return orgapi.ErrDeptNotFound
		}
		if err != nil {
			return err
		}
	}
	rows, err := tx.Query(ctx,
		`SELECT dept_id, is_primary FROM user_dept WHERE user_id=$1 AND tenant_id=$2 ORDER BY dept_id`, userID, tenantID)
	if err != nil {
		return err
	}
	oldPrimary := int64(0)
	for rows.Next() {
		var cur int64
		var primary bool
		if err := rows.Scan(&cur, &primary); err != nil {
			rows.Close()
			return err
		}
		if primary && oldPrimary == 0 {
			oldPrimary = cur // 多 primary 脏数据取最小 dept_id（确定性）
		}
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return err
	}
	if deptID == 0 {
		if _, err := tx.Exec(ctx, `DELETE FROM user_dept WHERE user_id=$1 AND tenant_id=$2`, userID, tenantID); err != nil {
			return err
		}
		return tx.Commit(ctx)
	}
	if _, err := tx.Exec(ctx, `UPDATE user_dept SET is_primary=false WHERE user_id=$1 AND tenant_id=$2`, userID, tenantID); err != nil {
		return err
	}
	if oldPrimary != 0 && oldPrimary != deptID {
		if _, err := tx.Exec(ctx, `DELETE FROM user_dept WHERE user_id=$1 AND tenant_id=$2 AND dept_id=$3`,
			userID, tenantID, oldPrimary); err != nil {
			return err
		}
	}
	if _, err := tx.Exec(ctx, `
		INSERT INTO user_dept (user_id, dept_id, tenant_id, is_primary)
		VALUES ($1,$2,$3,true)
		ON CONFLICT (user_id, dept_id) DO UPDATE SET is_primary=true`,
		userID, deptID, tenantID); err != nil {
		return err
	}
	return tx.Commit(ctx)
}

// ListDeptUsers 部门成员集（含 primary 标记，D10）
func (p *Postgres) ListDeptUsers(ctx context.Context, tenantID, deptID int64) ([]orgapi.UserDeptRow, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT user_id, dept_id, is_primary FROM user_dept WHERE dept_id=$1 ORDER BY user_id`, deptID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []orgapi.UserDeptRow{}
	for rows.Next() {
		var r orgapi.UserDeptRow
		if err := rows.Scan(&r.UserID, &r.DeptID, &r.IsPrimary); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// SetPassword 改密+清首登标志（D11；0029）
func (p *Postgres) SetPassword(ctx context.Context, tenantID int64, userID string, passwordHash string) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE users SET password_hash=$3, must_change_password=FALSE, updated_at=now()
		WHERE tenant_id=$1 AND id=$2`, tenantID, userID, passwordHash)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// SetSuperAdmin 设置/解除平台超级管理员身份（source: init|config|cli|transfer；off 落空）
func (p *Postgres) SetSuperAdmin(ctx context.Context, tenantID int64, userID string, on bool, source string) error {
	if !on {
		source = ""
	}
	tag, err := p.pool.Exec(ctx, `
		UPDATE users SET is_super_admin=$3, super_admin_source=$4, updated_at=now()
		WHERE tenant_id=$1 AND id=$2`, tenantID, userID, on, source)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return orgapi.ErrUserNotFound
	}
	return nil
}

// ListSuperAdmins 当前超级管理员行（含禁用/注销态；id 升序）
func (p *Postgres) ListSuperAdmins(ctx context.Context, tenantID int64) ([]orgapi.User, error) {
	rows, err := p.pool.Query(ctx,
		`SELECT `+userCols+` FROM users WHERE tenant_id=$1 AND is_super_admin ORDER BY id ASC`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []orgapi.User{}
	for rows.Next() {
		u, err := scanUser(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *u)
	}
	return out, rows.Err()
}

// CountActiveSuperAdmins 启用中的超级管理员数（最后超管守卫基准）
func (p *Postgres) CountActiveSuperAdmins(ctx context.Context, tenantID int64) (int64, error) {
	var n int64
	err := p.pool.QueryRow(ctx, `
		SELECT count(*) FROM users WHERE tenant_id=$1 AND is_super_admin AND status=$2`,
		tenantID, orgapi.UserStatusActive).Scan(&n)
	return n, err
}
