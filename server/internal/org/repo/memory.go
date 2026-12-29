// Package orgrepo 组织域数据访问（D02 §3：repo 是唯一允许写 SQL 的层；本文件为内存实现）。
package orgrepo

import (
	"context"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/baobaochat/server/internal/org/api"
	"github.com/baobaochat/server/internal/platform/ids"
)

// PG 实现占位（阶段二接入 pgx + sqlc）：
//   type Postgres struct{ pool *pgxpool.Pool }  // 实现 Repo 接口
//   查询强制走 RLS 会话变量 app.tenant（migrations/0001_init.sql 策略）。
// 替换 NewMemory() → NewPostgres(pool) 即可，service 无感知。

// Repo 组织域仓储接口（先内存后 PG，接口不变）
type Repo interface {
	orgapi.DeptTreeReaderWriter // 组织树（PAD-04；Memory/Postgres 均实现）
	CreateUser(ctx context.Context, u orgapi.User) (orgapi.User, error)
	GetUser(ctx context.Context, id string) (*orgapi.User, error)
	GetUserByLogin(ctx context.Context, tenantID int64, username string) (*orgapi.User, error)

	// ── 管理端扩展（D10 阶段一务实版）──
	// ListUsers 用户列表（keyword 工号/姓名/邮箱模糊 + status + id 升序 cursor 翻页）；
	// 返回当页行 + has_more（多取一行探测）
	ListUsers(ctx context.Context, f orgapi.UserListFilter) ([]orgapi.User, bool, error)
	// CountUsers 用户总数（仪表盘指标）
	CountUsers(ctx context.Context, tenantID int64) (int64, error)
	// SetUserStatus 启用/禁用（orgapi.UserStatus*）；行不存在返回 ErrUserNotFound
	SetUserStatus(ctx context.Context, id string, status int) error
	// SetUserSignature 个人签名自助更新（长度校验在 service；行不存在返回 ErrUserNotFound）
	SetUserSignature(ctx context.Context, id string, signature string) error
	// RenameUser 改名并重置登录账号（工号/邮箱联动重生成，值由 admin 域按注册
	// 规则生成）；行不存在返回 ErrUserNotFound
	RenameUser(ctx context.Context, tenantID int64, id, displayName, employeeNo, email string) error
	// DeleteUser 删除/注销终态（orgapi.UserStatusDeleted）：凭证/PII 擦除，行保留墓碑；
	// 已终态幂等 no-op；不存在返回 ErrUserNotFound
	DeleteUser(ctx context.Context, tenantID int64, id, byUserID string) error
	// RestoreUser 恢复已删除用户：回禁用态；非终态/不存在返回 ErrUserNotFound
	RestoreUser(ctx context.Context, tenantID int64, id string) error
	// SetPendingCancel 自助注销冷静期标记（at=冷静期截止时间；零值=撤销标记）。
	// 仅对 active 行生效（终态/禁用行走 DeleteUser/SetUserStatus 链）
	SetPendingCancel(ctx context.Context, tenantID int64, id string, at time.Time) error
	// ExpirePendingCancels 冷静期到期未撤销的用户批量转终态（凭证/PII 擦除同 DeleteUser，
	// cancelled_by=Nil 哨兵=本人自助）；返回转终态的用户 id 列表（调用方做断链）
	ExpirePendingCancels(ctx context.Context) ([]string, error)
	// SetPassword 改密+清首登标志（D11；hash 由 auth 域闭包生成）
	SetPassword(ctx context.Context, tenantID int64, userID string, passwordHash string) error
	// ── 平台超级管理员身份（orgapi.SuperAdminStore；2026-12-31）──
	SetSuperAdmin(ctx context.Context, tenantID int64, userID string, on bool, source string) error
	ListSuperAdmins(ctx context.Context, tenantID int64) ([]orgapi.User, error)
	CountActiveSuperAdmins(ctx context.Context, tenantID int64) (int64, error)

	// ── user_dept 最小读写（03 §5；写侧管理面随 PAD-07 交接阶段二——
	// 本组方法供 ACL dept 展开/resource_acl 判定链接线）──
	// AttachUser 挂部门（is_primary 首挂自动置真；重复挂=幂等 no-op）
	AttachUser(ctx context.Context, tenantID int64, userID string, deptID int64, isPrimary bool) error
	// ListUserDepts 用户部门集（含 primary 标记；无挂载=空集）
	ListUserDepts(ctx context.Context, tenantID int64, userID string) ([]orgapi.UserDeptRow, error)
	// DetachUser 卸挂（卸 primary → 剩余最小 dept_id 接任；D10）
	DetachUser(ctx context.Context, tenantID int64, userID string, deptID int64) error
	// MoveUserPrimaryDept 换部门（拖拽调整所属组织；deptID=0 移出全部部门）
	MoveUserPrimaryDept(ctx context.Context, tenantID int64, userID string, deptID int64) error
	// ListDeptUsers 部门成员集（D10；组织树页面成员区）
	ListDeptUsers(ctx context.Context, tenantID, deptID int64) ([]orgapi.UserDeptRow, error)
}

// Memory 内存实现（阶段一：无 PG 依赖跑通全链路）
type Memory struct {
	mu      sync.RWMutex
	byID    map[string]*orgapi.User
	byLogin map[string]string // key: tenantID + "|" + username（工号/邮箱/手机号统一登录名）→ 用户 id

	deptMu  sync.RWMutex
	depts   map[int64]deptRow // dept 主键 → 行（含成员计数占位）
	deptSeq int64

	udMu      sync.RWMutex
	userDept  map[udKey]bool   // (userID,deptID) → isPrimary 由另一 map 承载
	udPrimary map[string]int64 // userID → primary deptID
}

type udKey struct {
	UserID string
	DeptID int64
}

// NewMemory 构造
func NewMemory() *Memory {
	return &Memory{
		depts: map[int64]deptRow{}, byID: map[string]*orgapi.User{}, byLogin: map[string]string{},
		userDept: map[udKey]bool{}, udPrimary: map[string]int64{}}
}

func loginKey(tenantID int64, username string) string {
	return strconv.FormatInt(tenantID, 10) + "|" + username
}

// CreateUser 落库；ID 为空串时分配 UUIDv7（应用侧生成、无锁，2026-11-30 拍板）
func (m *Memory) CreateUser(_ context.Context, u orgapi.User) (orgapi.User, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if u.ID == "" {
		u.ID = ids.NewUserID()
	}
	cp := u
	m.byID[u.ID] = &cp
	// 登录名索引：工号 + 邮箱 + 手机号（03 篇 §2.1 任一可登录）
	for _, name := range []string{u.EmployeeNo, u.Email, u.Phone} {
		if name != "" {
			m.byLogin[loginKey(u.TenantID, name)] = u.ID
		}
	}
	return cp, nil
}

// GetUser 按 ID 查
func (m *Memory) GetUser(_ context.Context, id string) (*orgapi.User, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if u, ok := m.byID[id]; ok {
		cp := *u
		return &cp, nil
	}
	return nil, orgapi.ErrUserNotFound
}

// GetUserByLogin 登录名查（工号/邮箱/手机号）。已注销行不可登录也不可被占用检查命中——
// 索引摘除在 DeleteUser 内完成（工号释放口径，0010）
func (m *Memory) GetUserByLogin(_ context.Context, tenantID int64, username string) (*orgapi.User, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if id, ok := m.byLogin[loginKey(tenantID, username)]; ok {
		if u, ok2 := m.byID[id]; ok2 && u.Status != orgapi.UserStatusDeleted {
			cp := *u
			return &cp, nil
		}
	}
	return nil, orgapi.ErrUserNotFound
}

// ListUsers 用户列表：keyword 子串匹配（大小写不敏感，对齐 PG ILIKE）+ status 过滤 +
// id 升序翻页（uuid v7 字典序=时间序，对齐 PG uuid 二进制序口径）
func (m *Memory) ListUsers(_ context.Context, f orgapi.UserListFilter) ([]orgapi.User, bool, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	ids := make([]string, 0, len(m.byID))
	for id := range m.byID {
		ids = append(ids, id)
	}
	sort.Slice(ids, func(i, j int) bool { return ids[i] < ids[j] })
	kw := strings.ToLower(f.Keyword)
	limit := f.LimitOrDefault()
	out := make([]orgapi.User, 0, limit)
	hasMore := false
	for _, id := range ids {
		u := m.byID[id]
		if f.TenantID != 0 && u.TenantID != f.TenantID {
			continue
		}
		if f.Cursor != "" && id <= f.Cursor {
			continue
		}
		if f.Status != 0 && u.Status != f.Status {
			continue
		}
		if kw != "" && !strings.Contains(strings.ToLower(u.EmployeeNo), kw) &&
			!strings.Contains(strings.ToLower(u.DisplayName), kw) &&
			!strings.Contains(strings.ToLower(u.Email), kw) {
			continue
		}
		if len(out) >= limit { // 命中数已满仍继续标志位（无需真取下一行）
			hasMore = true
			break
		}
		cp := *u
		out = append(out, cp)
	}
	return out, hasMore, nil
}

// CountUsers 用户总数
func (m *Memory) CountUsers(_ context.Context, tenantID int64) (int64, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	var n int64
	for _, u := range m.byID {
		if tenantID == 0 || u.TenantID == tenantID {
			n++
		}
	}
	return n, nil
}

// SetUserStatus 状态变更（启用/禁用）；进入禁用态记 disabled_at
func (m *Memory) SetUserStatus(_ context.Context, id string, status int) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[id]
	if !ok {
		return orgapi.ErrUserNotFound
	}
	u.Status = status
	if status == orgapi.UserStatusDisabled {
		u.DisabledAt = time.Now()
	}
	return nil
}

// DeleteUser 删除/注销终态：status=3 + cancelled_* + 凭证/PII 擦除；幂等（已终态 no-op）
func (m *Memory) DeleteUser(_ context.Context, _ int64, id, byUserID string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[id]
	if !ok {
		return orgapi.ErrUserNotFound
	}
	if u.Status == orgapi.UserStatusDeleted {
		return nil
	}
	if byUserID == "" {
		byUserID = ids.Nil
	}
	u.Status = orgapi.UserStatusDeleted
	u.PasswordHash = ""
	u.Phone = ""
	u.MustChangePassword = false
	// 内存版无 cancelled_at/by 字段（User 不透出）——byUserID 仅 PG 落库；此处保留参数对齐接口
	_ = byUserID
	return nil
}

// RestoreUser 恢复已删除用户：回禁用态；非终态/不存在返回 ErrUserNotFound
func (m *Memory) RestoreUser(_ context.Context, _ int64, id string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[id]
	if !ok || u.Status != orgapi.UserStatusDeleted {
		return orgapi.ErrUserNotFound
	}
	u.Status = orgapi.UserStatusDisabled
	return nil
}

// SetPendingCancel 自助注销冷静期标记（零值 at=撤销）
func (m *Memory) SetPendingCancel(_ context.Context, _ int64, id string, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[id]
	if !ok {
		return orgapi.ErrUserNotFound
	}
	if u.Status != orgapi.UserStatusActive {
		return orgapi.ErrUserNotFound
	}
	u.PendingCancelAt = at
	return nil
}

// ExpirePendingCancels 冷静期到期未撤销 → 转终态（擦除同 DeleteUser）；返回 uid 列表
func (m *Memory) ExpirePendingCancels(_ context.Context) ([]string, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	now := time.Now()
	out := []string{}
	for id, u := range m.byID {
		if u.Status == orgapi.UserStatusActive && !u.PendingCancelAt.IsZero() && u.PendingCancelAt.Before(now) {
			u.Status = orgapi.UserStatusDeleted
			u.PendingCancelAt = time.Time{}
			u.PasswordHash = ""
			u.Phone = ""
			u.MustChangePassword = false
			out = append(out, id)
		}
	}
	return out, nil
}

// SetUserSignature 个人签名更新
func (m *Memory) SetUserSignature(_ context.Context, id string, signature string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[id]
	if !ok {
		return orgapi.ErrUserNotFound
	}
	u.Signature = signature
	return nil
}

// RenameUser 改名并重置登录账号（工号/邮箱联动；byLogin 索引同步迁移）
func (m *Memory) RenameUser(_ context.Context, tenantID int64, id, displayName, employeeNo, email string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[id]
	if !ok {
		return orgapi.ErrUserNotFound
	}
	// 旧登录名（工号/邮箱/手机号）先摘除再按新值回填（与 CreateUser 同一索引口径）
	for _, name := range []string{u.EmployeeNo, u.Email, u.Phone} {
		if name != "" {
			delete(m.byLogin, loginKey(u.TenantID, name))
		}
	}
	u.DisplayName = displayName
	u.EmployeeNo = employeeNo
	u.Email = email
	for _, name := range []string{u.EmployeeNo, u.Email, u.Phone} {
		if name != "" {
			m.byLogin[loginKey(u.TenantID, name)] = id
		}
	}
	return nil
}

// ── 组织树内存实现（物化路径 /1/7/23/） ──

type deptRow struct {
	D           orgapi.Dept
	memberCount int
}

// Memory 组织树（嵌于既有 Memory——独立方法集）
func (m *Memory) CreateDept(_ context.Context, tenantID, parentID int64, name string, sort int) (*orgapi.DeptNode, error) {
	name = strings.TrimSpace(name)
	if name == "" || len([]rune(name)) > 50 {
		return nil, orgapi.ErrDeptName
	}
	m.deptMu.Lock()
	defer m.deptMu.Unlock()
	if parentID > 0 {
		p, ok := m.depts[parentID]
		if !ok || p.D.TenantID != tenantID {
			return nil, orgapi.ErrDeptNotFound
		}
	}
	m.deptSeq++
	d := orgapi.Dept{ID: m.deptSeq, TenantID: tenantID, ParentID: parentID, Name: name, Sort: sort}
	path := "/" + strconv.FormatInt(d.ID, 10) + "/"
	if parentID > 0 {
		path = m.depts[parentID].D.Path + strconv.FormatInt(d.ID, 10) + "/"
	}
	d.Path = path
	m.depts[d.ID] = deptRow{D: d}
	node := toNode(d)
	return &node, nil
}

func (m *Memory) ListTree(_ context.Context, tenantID int64) ([]orgapi.DeptNode, error) {
	m.deptMu.RLock()
	defer m.deptMu.RUnlock()
	nodes := map[int64]*orgapi.DeptNode{}
	roots := []orgapi.DeptNode{}
	order := []int64{}
	for id, d := range m.depts {
		if d.D.TenantID != tenantID {
			continue
		}
		n := toNode(d.D)
		nodes[id] = &n
		order = append(order, id)
	}
	sort.Slice(order, func(i, j int) bool { return order[i] < order[j] })
	// 倒序装配（子先于父）：塞给父时自身 children 已完整——避免自顶向下副本链丢深层
	rootIDs := []int64{}
	for i := len(order) - 1; i >= 0; i-- {
		id := order[i]
		p := m.depts[id].D.ParentID
		if p > 0 {
			if pn, ok := nodes[p]; ok {
				pn.Children = append([]orgapi.DeptNode{*nodes[id]}, pn.Children...)
				continue
			}
		}
		rootIDs = append([]int64{id}, rootIDs...)
	}
	roots = make([]orgapi.DeptNode, 0, len(rootIDs))
	for _, id := range rootIDs {
		roots = append(roots, *nodes[id])
	}
	return roots, nil
}

func (m *Memory) RenameDept(_ context.Context, tenantID, deptID int64, name string) error {
	name = strings.TrimSpace(name)
	if name == "" || len([]rune(name)) > 50 {
		return orgapi.ErrDeptName
	}
	m.deptMu.Lock()
	defer m.deptMu.Unlock()
	d, ok := m.depts[deptID]
	if !ok || d.D.TenantID != tenantID {
		return orgapi.ErrDeptNotFound
	}
	d.D.Name = name
	m.depts[deptID] = d
	return nil
}

func (m *Memory) DeleteDept(_ context.Context, tenantID, deptID int64) error {
	m.deptMu.Lock()
	defer m.deptMu.Unlock()
	d, ok := m.depts[deptID]
	if !ok || d.D.TenantID != tenantID {
		return orgapi.ErrDeptNotFound
	}
	// 有子部门或有挂人拒（user_dept 写侧阶段二接 PAD-07 交接——v0.1 成员计数恒 0）
	for _, c := range m.depts {
		if c.D.ParentID == deptID {
			return orgapi.ErrDeptNotEmpty
		}
	}
	delete(m.depts, deptID)
	_ = d
	return nil
}

func toNode(d orgapi.Dept) orgapi.DeptNode {
	return orgapi.DeptNode{ID: d.ID, ParentID: d.ParentID, Name: d.Name, Sort: d.Sort, Path: d.Path}
}

// AttachUser 挂部门（幂等；首挂自动 primary）
func (m *Memory) AttachUser(_ context.Context, _ int64, userID string, deptID int64, isPrimary bool) error {
	m.udMu.Lock()
	defer m.udMu.Unlock()
	m.userDept[udKey{userID, deptID}] = true
	if isPrimary {
		m.udPrimary[userID] = deptID
	} else if _, ok := m.udPrimary[userID]; !ok {
		m.udPrimary[userID] = deptID // 首挂兜底
	}
	return nil
}

// DetachUser 卸挂（D10；primary 卸载 → 剩余最小 dept_id 接任）
func (m *Memory) DetachUser(_ context.Context, _ int64, userID string, deptID int64) error {
	m.udMu.Lock()
	defer m.udMu.Unlock()
	if _, ok := m.userDept[udKey{userID, deptID}]; !ok {
		return nil // 幂等
	}
	delete(m.userDept, udKey{userID, deptID})
	if m.udPrimary[userID] == deptID {
		delete(m.udPrimary, userID)
		next := int64(0)
		for k := range m.userDept {
			if k.UserID == userID && (next == 0 || k.DeptID < next) {
				next = k.DeptID
			}
		}
		if next != 0 {
			m.udPrimary[userID] = next
		}
	}
	return nil
}

// MoveUserPrimaryDept 换部门（拖拽调整所属组织）：目标设为主部门，旧主部门挂靠移出
// （其余次部门保留）；deptID=0 移出全部部门（未分组）
func (m *Memory) MoveUserPrimaryDept(_ context.Context, tenantID int64, userID string, deptID int64) error {
	if deptID > 0 {
		m.deptMu.RLock()
		d, ok := m.depts[deptID]
		m.deptMu.RUnlock()
		if !ok || d.D.TenantID != tenantID {
			return orgapi.ErrDeptNotFound
		}
	}
	m.udMu.Lock()
	defer m.udMu.Unlock()
	if deptID == 0 {
		for k := range m.userDept {
			if k.UserID == userID {
				delete(m.userDept, k)
			}
		}
		delete(m.udPrimary, userID)
		return nil
	}
	if old := m.udPrimary[userID]; old != 0 && old != deptID {
		delete(m.userDept, udKey{userID, old})
	}
	m.userDept[udKey{userID, deptID}] = true
	m.udPrimary[userID] = deptID
	return nil
}

// ListDeptUsers 部门成员集（D10）
func (m *Memory) ListDeptUsers(_ context.Context, _, deptID int64) ([]orgapi.UserDeptRow, error) {
	m.udMu.RLock()
	defer m.udMu.RUnlock()
	out := []orgapi.UserDeptRow{}
	for k := range m.userDept {
		if k.DeptID == deptID {
			out = append(out, orgapi.UserDeptRow{
				UserID: k.UserID, DeptID: deptID, IsPrimary: m.udPrimary[k.UserID] == deptID,
			})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].UserID < out[j].UserID })
	return out, nil
}

// ListUserDepts 用户部门集
func (m *Memory) ListUserDepts(_ context.Context, _ int64, userID string) ([]orgapi.UserDeptRow, error) {
	m.udMu.RLock()
	defer m.udMu.RUnlock()
	out := []orgapi.UserDeptRow{}
	for k := range m.userDept {
		if k.UserID == userID {
			out = append(out, orgapi.UserDeptRow{
				UserID: userID, DeptID: k.DeptID, IsPrimary: m.udPrimary[userID] == k.DeptID,
			})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].DeptID < out[j].DeptID })
	return out, nil
}

// SetPassword 改密+清首登标志（D11）
func (m *Memory) SetPassword(_ context.Context, _ int64, userID string, passwordHash string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[userID]
	if !ok {
		return orgapi.ErrUserNotFound
	}
	u.PasswordHash = passwordHash
	u.MustChangePassword = false
	return nil
}

// SetSuperAdmin 设置/解除平台超级管理员身份（source: init|config|cli|transfer；off 落空）
func (m *Memory) SetSuperAdmin(_ context.Context, tenantID int64, userID string, on bool, source string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	u, ok := m.byID[userID]
	if !ok || (tenantID != 0 && u.TenantID != tenantID) {
		return orgapi.ErrUserNotFound
	}
	u.IsSuperAdmin = on
	if on {
		u.SuperAdminSource = source
	} else {
		u.SuperAdminSource = ""
	}
	return nil
}

// ListSuperAdmins 当前超级管理员行（含禁用/注销态；id 升序）
func (m *Memory) ListSuperAdmins(_ context.Context, tenantID int64) ([]orgapi.User, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []orgapi.User{}
	for _, u := range m.byID {
		if u.TenantID == tenantID && u.IsSuperAdmin {
			out = append(out, *u)
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out, nil
}

// CountActiveSuperAdmins 启用中的超级管理员数（最后超管守卫基准）
func (m *Memory) CountActiveSuperAdmins(_ context.Context, tenantID int64) (int64, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	var n int64
	for _, u := range m.byID {
		if u.TenantID == tenantID && u.IsSuperAdmin && u.Status == orgapi.UserStatusActive {
			n++
		}
	}
	return n, nil
}
