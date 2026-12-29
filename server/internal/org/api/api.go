// Package orgapi 组织域对外接口与 DTO（D02 §3：api = Go interface + DTO，跨模块只允许 import 本包）。
// 模型来源：docs/03-身份认证与权限体系.md §3/§8。
package orgapi

import (
	"context"
	"errors"
	"time"
)

// ErrUserNotFound 用户不存在（服务内 sentinel；对外映射 9002/2005 由调用方决定）
var ErrUserNotFound = errors.New("orgapi: user not found")

// 用户状态（03 篇 §8 user.status）
const (
	UserStatusActive   = 1
	UserStatusDisabled = 2
	// UserStatusDeleted 已注销终态（2026-12-19 拍板）：行保留墓碑供审计与历史消息署名
	// 解析，不物理删；工号释放可复用（GetUserByLogin 查不到本态），凭证/PII 已擦除
	UserStatusDeleted = 3
)

// 用户类型（users.type 预埋列：v0.1 仅 human）
const (
	UserTypeHuman = 1
)

// 平台超级管理员来源（users.super_admin_source；2026-12-31）
//   - init：/setup 初始化向导建首位超管
//   - config：部署配置 BBC_SUPER_ADMIN_UIDS 指定（后台不可转移；启动对账）
//   - cli：运维 bbc-server admin grant / admin bootstrap（恢复通道）
//   - transfer：管理后台超管交接
//   - legacy：存量迁移（0021 回填：升级前持有「管理员级角色」的启用账号自动视同超管）
const (
	SuperAdminSourceInit     = "init"
	SuperAdminSourceConfig   = "config"
	SuperAdminSourceCLI      = "cli"
	SuperAdminSourceTransfer = "transfer"
	SuperAdminSourceLegacy   = "legacy"
)

// User 用户实体（口令哈希仅 auth 域消费；其余模块不得读取）。
// ID = UUIDv7 字符串（2026-11-30 拍板：用户身份单标识打穿 DB/sub/uid，防序号枚举）
type User struct {
	ID          string `json:"id"`
	TenantID    int64  `json:"tenant_id"`
	Type        int    `json:"type"`
	EmployeeNo  string `json:"employee_no"`
	DisplayName string `json:"display_name"`
	// 个人签名（2026-11-17 个人签名模块）：≤100 字，空串=未设置；
	// 自助改（PATCH /me/profile），展示位仅单聊会话侧栏名片
	Signature    string `json:"signature,omitempty"`
	Email        string `json:"email,omitempty"`
	Phone        string `json:"phone,omitempty"`
	PasswordHash string `json:"-"` // 不序列化外泄
	// 首登强制改密（0029/D11）：批量导入用户置位；me/登录链路透出，改密成功清位
	MustChangePassword bool `json:"must_change_password,omitempty"`
	Status             int  `json:"status"`
	// DisabledAt 最近一次进入禁用态的时间（删除前置「禁用满 N 天」判定基准；零值=从未禁用）
	DisabledAt time.Time `json:"-"`
	// PendingCancelAt 自助注销冷静期截止时间（非零=冷静期中，登录即撤销注销）
	PendingCancelAt time.Time `json:"-"`
	Scopes          []string  `json:"scopes,omitempty"` // RBAC 权限点摘要（03 篇 §4.1）
	// IsSuperAdmin 平台超级管理员（受保护身份，独立于 RBAC 角色；2026-12-31 拍板
	// 「管理员是身份不是账号」）——有效权限点由 main 的 scopesOf 闭包补 admin 通配
	IsSuperAdmin bool `json:"-"`
	// SuperAdminSource 超管授权来源：init|config|cli|transfer（非超管为空串）
	SuperAdminSource string `json:"-"`
}

// Dept 部门（树 + 物化路径，03 篇 §3.1；阶段一仅定义占位）
type Dept struct {
	ID       int64  `json:"id"`
	TenantID int64  `json:"tenant_id"`
	ParentID int64  `json:"parent_id"`
	Name     string `json:"name"`
	Path     string `json:"path"` // 如 /1/7/23/，前缀匹配判"本部门及以下"
	Sort     int    `json:"sort"`
	Status   int    `json:"status"`
}

// UserReader auth 等模块依赖的最小只读接口（依赖规则 D02 §4：只 import api）
type UserReader interface {
	GetUserByLogin(ctx context.Context, tenantID int64, username string) (*User, error)
	GetUser(ctx context.Context, id string) (*User, error)
}

// SuperAdminStore 平台超级管理员身份读写（org 域实现；main/admin 域经闭包消费）
type SuperAdminStore interface {
	// SetSuperAdmin 设置/解除超管身份（source: init|config|cli|transfer；off 时 source 落空）
	SetSuperAdmin(ctx context.Context, tenantID int64, userID string, on bool, source string) error
	// ListSuperAdmins 当前超管行（含禁用/注销态——展示与对账用）
	ListSuperAdmins(ctx context.Context, tenantID int64) ([]User, error)
	// CountActiveSuperAdmins 启用中的超管数（最后超管守卫基准）
	CountActiveSuperAdmins(ctx context.Context, tenantID int64) (int64, error)
}

// UserListFilter 管理端用户列表过滤（D10 阶段一务实版）：
// keyword 匹配工号/姓名/邮箱（模糊，大小写不敏感）；status 0=全部 1=启用 2=禁用；
// cursor=上一页末条 id（uuid 二进制序=时间序，升序翻页），空串=首页；limit≤0 或 >100 取 20。
type UserListFilter struct {
	TenantID int64
	Keyword  string
	Status   int
	Cursor   string
	Limit    int
}

// LimitOrDefault limit 归一（缺省/越界取 20，上限 100）
func (f UserListFilter) LimitOrDefault() int {
	if f.Limit <= 0 || f.Limit > 100 {
		return 20
	}
	return f.Limit
}

// UserAdminReader 管理端用户管理最小接口（D10 阶段一务实版；admin 域经本接口
// 消费 org 域——依赖规则 D02 §4：跨模块只 import api 包）。
type UserAdminReader interface {
	// ListUsers 用户列表（keyword/status/cursor；返回当页行 + has_more）
	ListUsers(ctx context.Context, f UserListFilter) ([]User, bool, error)
	// CountUsers 用户总数
	CountUsers(ctx context.Context, tenantID int64) (int64, error)
	// SetUserStatus 启用/禁用（UserStatus*）；不存在返回 ErrUserNotFound
	SetUserStatus(ctx context.Context, id string, status int) error
	// SetPassword 改密+清首登标志（D11；hash 由 auth 域闭包生成）
	SetPassword(ctx context.Context, tenantID int64, userID string, passwordHash string) error
	// RenameUser 改名并重置登录账号（工号/邮箱联动重生成，值由 admin 域按注册
	// 规则生成后传入）；不存在返回 ErrUserNotFound
	RenameUser(ctx context.Context, tenantID int64, id, displayName, employeeNo, email string) error
	// DeleteUser 删除/注销（终态 UserStatusDeleted）：status=3 + cancelled_at/by 落库 +
	// 凭证与 PII 擦除（password_hash/mfa_secret_enc/phone/avatar_file_id）；行保留墓碑。
	// 不存在返回 ErrUserNotFound；已是终态=幂等 no-op
	DeleteUser(ctx context.Context, tenantID int64, id, byUserID string) error
	// RestoreUser 恢复已删除用户（管理端显式动作，2026-12-19 拍板）：status 回禁用态
	// （口令已擦除须重置后才能登录）、清 cancelled_*；非终态/不存在返回 ErrUserNotFound
	RestoreUser(ctx context.Context, tenantID int64, id string) error
}

// UserDeletePreflight 删除前置校验所需的名下资源清单（admin 域 DeleteUser 消费；
// 各域闭包在 main 装配）
type UserDeletePreflight struct {
	// OwnedConvs 仍为群主的群（id/名称）——须先转让或解散
	OwnedConvs []OwnedConv
}

// OwnedConv 用户名下的群（群主身份）
type OwnedConv struct {
	ID   int64  `json:"id,string"`
	Name string `json:"name"`
}

// ── 组织树（D10 PAD-04 / D12 §3；物化路径 /1/7/23/ 前缀匹配"本部门及以下"） ──

// DeptNode 树节点（ListTree 返回；children 递归）
type DeptNode struct {
	ID       int64      `json:"id,string"`
	ParentID int64      `json:"parent_id,string,omitempty"` // 0=根
	Name     string     `json:"name"`
	Sort     int        `json:"sort"`
	Path     string     `json:"path"` // 物化路径（治理面板展示）
	Children []DeptNode `json:"children,omitempty"`
}

// DeptTreeReaderWriter 组织树管理（admin 域经闭包消费；org repo 实现）
type DeptTreeReaderWriter interface {
	// CreateDept 建子部门（parentID=0 为根）；name ≤50 字；物化路径服务端维护
	CreateDept(ctx context.Context, tenantID, parentID int64, name string, sort int) (*DeptNode, error)
	// ListTree 全量树（部门量小；端内自组层级）
	ListTree(ctx context.Context, tenantID int64) ([]DeptNode, error)
	// RenameDept 改名（≤50 字）
	RenameDept(ctx context.Context, tenantID, deptID int64, name string) error
	// DeleteDept 删除（有子部门或挂人拒——先清后删，D12 §3 生命周期）
	DeleteDept(ctx context.Context, tenantID, deptID int64) error
}

// DeptMembershipReaderWriter 部门成员管理（D10：user_dept 挂/卸/查；
// admin 组织树页面经闭包消费，org repo 实现）
type DeptMembershipReaderWriter interface {
	// AttachUser 挂部门（UK 幂等；首挂自动 primary）
	AttachUser(ctx context.Context, tenantID int64, userID string, deptID int64, isPrimary bool) error
	// DetachUser 卸挂（卸 primary → 剩余最小 dept_id 接任，无剩余清空）
	DetachUser(ctx context.Context, tenantID int64, userID string, deptID int64) error
	// MoveUserPrimaryDept 换部门（拖拽调整所属组织）：deptID>0=目标设为主部门（旧主部门
	// 挂靠移出、其余次部门保留、其余 primary 标记清零）；deptID=0=移出全部部门（未分组）。
	// 目标部门不存在/跨租户返回 ErrDeptNotFound
	MoveUserPrimaryDept(ctx context.Context, tenantID int64, userID string, deptID int64) error
	// ListDeptUsers 部门成员集（含 primary 标记；空部门=空集）
	ListDeptUsers(ctx context.Context, tenantID, deptID int64) ([]UserDeptRow, error)
	// ListUserDepts 用户部门集
	ListUserDepts(ctx context.Context, tenantID int64, userID string) ([]UserDeptRow, error)
}

// UserDeptRow user_dept 行投影（orgapi 口径）
type UserDeptRow struct {
	UserID    string
	DeptID    int64
	IsPrimary bool
}

// DeptScopeReader 部门归属读（kb 三层知识检索经 main 闭包消费；D02 §4 跨域不引包）
type DeptScopeReader interface {
	// UserDeptIDsOf 用户直接所属部门集 + 主部门 ID（primary=0 表示未挂任何部门）
	UserDeptIDsOf(ctx context.Context, tenantID int64, userID string) (ids map[int64]bool, primary int64, err error)
	// UserDeptChainOf 用户可见部门集 = 直接部门 ∪ 各部门祖先链（深度无关；
	// kb dept 空间读取口径——父部门知识对子部门成员可见，兄弟互不可见）
	UserDeptChainOf(ctx context.Context, tenantID int64, userID string) (map[int64]bool, error)
}

// ErrDeptNotFound / ErrDeptNotEmpty / ErrDeptName 部门域 sentinel
var (
	ErrDeptNotFound = errors.New("orgapi: dept not found")
	ErrDeptNotEmpty = errors.New("orgapi: dept not empty")
	ErrDeptName     = errors.New("orgapi: dept name illegal")
)
