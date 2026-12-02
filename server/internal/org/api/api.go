// Package orgapi 组织域对外接口与 DTO（D02 §3：api = Go interface + DTO，跨模块只允许 import 本包）。
// 模型来源：docs/03-身份认证与权限体系.md §3/§8。
package orgapi

import (
	"context"
	"errors"
)

// ErrUserNotFound 用户不存在（服务内 sentinel；对外映射 9002/2005 由调用方决定）
var ErrUserNotFound = errors.New("orgapi: user not found")

// 用户状态（03 篇 §8 user.status）
const (
	UserStatusActive   = 1
	UserStatusDisabled = 2
)

// 用户类型（users.type 预埋列：v0.1 仅 human）
const (
	UserTypeHuman = 1
)

// User 用户实体（口令哈希仅 auth 域消费；其余模块不得读取）。
// ID = UUIDv7 字符串（2026-11-30 拍板：用户身份单标识打穿 DB/sub/uid，防序号枚举）
type User struct {
	ID           string `json:"id"`
	TenantID     int64  `json:"tenant_id"`
	Type         int    `json:"type"`
	EmployeeNo   string `json:"employee_no"`
	DisplayName  string `json:"display_name"`
	// 个人签名（2026-11-17 个人签名模块）：≤100 字，空串=未设置；
	// 自助改（PATCH /me/profile），展示位仅单聊会话侧栏名片
	Signature    string `json:"signature,omitempty"`
	Email        string `json:"email,omitempty"`
	Phone        string `json:"phone,omitempty"`
	PasswordHash string `json:"-"` // 不序列化外泄
	// 首登强制改密（0029/D11）：批量导入用户置位；me/登录链路透出，改密成功清位
	MustChangePassword bool     `json:"must_change_password,omitempty"`
	Status             int      `json:"status"`
	Scopes             []string `json:"scopes,omitempty"` // RBAC 权限点摘要（03 篇 §4.1）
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
