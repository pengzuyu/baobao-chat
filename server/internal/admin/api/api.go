// Package adminapi 管理域对外接口与 DTO（D10；D02 §3：跨模块只 import 本包）。
// 阶段取舍登记（docs/detail/D10 §1 vs 务实范围）：
//   - RBAC 阶段二已接（权限点判定闭环）：登录/续签 perms = 行内 ∪ role/user_role 聚合；
//     per-route 守卫 requirePerm（2001）；权限点字典内嵌（perms.go，D12 §2.4）经
//     GET /admin/perm-points 下发；授权/收回/角色变更推 perm.changed；
//   - 仍不做：二次验证票据/双人审批（9008/9009 路径）、导入导出/交接异步任务、
//     user_role 部门数据范围（scope 阶段一恒 1，随 D12 组织树阶段二）。
package adminapi

import (
	"context"

	"github.com/baobaochat/server/internal/platform/pinyinutil"
)

// ── 仪表盘（API-ADM-01 务实版）──

// Dashboard 六指标聚合（在线数=hub 连接数（含一人多端），登记；存储量=file 未软删行
// size 求和）。今日 AI 调用与 tokens 趋势随服务端 AI 网关于 2026-12-06 退役——模型
// 请求由客户端直连用户自配的供应商，不再经服务端，没有计量数据
type Dashboard struct {
	AsOf             string `json:"as_of"`
	UsersTotal       int64  `json:"users_total"`
	OnlineNow        int64  `json:"online_now"`
	SessionsToday    int64  `json:"sessions_today"`
	MsgsToday        int64  `json:"msgs_today"`
	KBDocs           int64  `json:"kb_docs"`
	FileStorageBytes int64  `json:"file_storage_bytes"`
}

// ── 用户管理（API-ADM-06/08 务实版）──

// AdminUser 管理端用户行（ID 字符串化透出，14 篇 §5 契约）
type AdminUser struct {
	ID          string `json:"id"`
	EmployeeNo  string `json:"employee_no"`
	DisplayName string `json:"display_name"`
	Email       string `json:"email,omitempty"`
	Status      int    `json:"status"` // 1 启用 2 禁用 3 已注销（终态）
	// DisabledAt 最近禁用时间（RFC3339；零值省略）——端侧判「禁用满 7 天才可删」按钮态
	DisabledAt string        `json:"disabled_at,omitempty"`
	Scopes     []string      `json:"scopes"`
	Roles      []UserRoleRef `json:"roles"` // 角色引用聚合（ListUsers 行内展示；恒非 nil）
	// SuperAdmin 平台超级管理员（受保护身份；用户管理页标「超管」徙）
	SuperAdmin bool `json:"super_admin,omitempty"`
}

// ── 管理员管理（2026-12-31 拍板：管理员是身份不是账号）──

// SuperAdminDTO 平台超级管理员行（来源可追溯；config 锁后台不可转移）
type SuperAdminDTO struct {
	UserID       string `json:"user_id"`
	EmployeeNo   string `json:"employee_no"`
	DisplayName  string `json:"display_name"`
	Source       string `json:"source"` // init | config | cli | transfer
	Status       int    `json:"status"`
	ConfigLocked bool   `json:"config_locked"` // true=部署配置指定（BBC_SUPER_ADMIN_UIDS）
}

// AdminEntryDTO 普通管理员（持有「管理员」角色的授权行；管理员管理页展示/移除）
type AdminEntryDTO struct {
	UserID      string `json:"user_id"`
	EmployeeNo  string `json:"employee_no"`
	DisplayName string `json:"display_name"`
	GrantID     string `json:"grant_id"`
	RoleID      string `json:"role_id"`
	RoleName    string `json:"role_name"`
}

// AdminsOverview 管理员总览（GET /admin/admins）
type AdminsOverview struct {
	SuperAdmins []SuperAdminDTO `json:"super_admins"`
	Admins      []AdminEntryDTO `json:"admins"`
}

// UserRoleRef 用户行内角色引用（点击开角色权限抽屉用；2026-11-18 组织用户管理页）
type UserRoleRef struct {
	RoleID   string `json:"role_id"`
	RoleName string `json:"role_name"`
}

// UserPage 用户列表分页（cursor=末条 id；空 next_cursor=到底）
type UserPage struct {
	Items      []AdminUser `json:"items"`
	HasMore    bool        `json:"has_more"`
	NextCursor string      `json:"next_cursor"`
}

// ── 策略查看（API-ADM-14 务实版：agent 域只读）──

// AgentPolicySnapshot agent_tool_policy 快照。
// 阶段一取舍：agent_tool_policy 表未建（09 篇 DDL 随 Agent 域阶段二落地），
// PG 模式探测表存在则读、否则返回默认策略 JSON；内存模式恒默认快照（只读展示）。
type AgentPolicySnapshot struct {
	Version   int            `json:"version"`
	UpdatedAt string         `json:"updated_at"`
	Source    string         `json:"source"` // "default" | "table"
	Policy    map[string]any `json:"policy"`
	// 行级覆盖明细（source=table 时携带；编辑器数据源——D7）
	Rows []AgentToolPolicyRow `json:"rows,omitempty"`
}

// AgentToolPolicyRow agent_tool_policy 行（编辑器/写接口口径）
type AgentToolPolicyRow struct {
	Subject      string `json:"subject"` // 工具名/命名空间（app:ns:*）
	Allowed      bool   `json:"allowed"`
	RiskOverride string `json:"risk_override"` // JSON（"{}"=矩阵默认）
	Config       string `json:"config"`        // JSON 扩展配置
	UpdatedBy    string `json:"updated_by"`
	UpdatedAt    string `json:"updated_at"`
}

// AgentToolPolicyReq PUT /admin/policies/agent/tools
type AgentToolPolicyReq struct {
	Subject      string `json:"subject"`
	Allowed      *bool  `json:"allowed"`       // 指针：显式传 false 合法
	RiskOverride string `json:"risk_override"` // 空=保持；"{}"=清空覆盖
	Config       string `json:"config"`
}

// SensitiveWord 敏感词行（迁移 0006 sensitive_word）
type SensitiveWord struct {
	ID        string `json:"id"`
	Word      string `json:"word"`
	Mode      int    `json:"mode"` // 1 拦截 2 替换 3 审计（v0.1 管理端仅支持 1）
	Category  string `json:"category,omitempty"`
	Enabled   bool   `json:"enabled"`
	CreatedAt string `json:"created_at"`
}

// WordPage 敏感词分页（total 为全量计数——策略页副标题用）
type WordPage struct {
	Items      []SensitiveWord `json:"items"`
	Total      int64           `json:"total"`
	HasMore    bool            `json:"has_more"`
	NextCursor string          `json:"next_cursor"`
}

// ── 审计日志（API-ADM-18 务实版：v0.1 落 admin_audit_action 窄表）──

// AuditItem 审计行（操作人名称经 org 域闭包解析；解析失败回退 uid 字符串）
type AuditItem struct {
	ID           string         `json:"id"`
	OperatorID   string         `json:"operator_id"`
	OperatorName string         `json:"operator_name"`
	Action       string         `json:"action"`
	Target       string         `json:"target"`
	Detail       map[string]any `json:"detail,omitempty"`
	CreatedAt    string         `json:"created_at"`
}

// AuditPage 审计分页（id 倒序时间线；cursor=末条 id）
type AuditPage struct {
	Items      []AuditItem `json:"items"`
	HasMore    bool        `json:"has_more"`
	NextCursor string      `json:"next_cursor"`
}

// AdminService 管理域服务接口（main 路由壳消费）
// RoleDTO 角色行（PAD-08 角色编辑器）
type RoleDTO struct {
	ID          int64    `json:"id,string"`
	Name        string   `json:"name"`
	Description string   `json:"description,omitempty"`
	Permissions []string `json:"permissions"`
	IsBuiltin   bool     `json:"is_builtin"`
	UserCount   int64    `json:"user_count"` // 授权人数
	CreatedAt   int64    `json:"created_at"` // ms
}

// GrantDTO 授权行（用户视角；user_id 已切 uuid 字符串直出）
type GrantDTO struct {
	ID        int64  `json:"id,string"`
	UserID    string `json:"user_id"`
	RoleID    int64  `json:"role_id,string"`
	RoleName  string `json:"role_name"`
	CreatedAt int64  `json:"created_at"` // ms
}

// NoticeDTO 公告行（PAD-15；created_by 已切 uuid 字符串）
type NoticeDTO struct {
	ID        int64  `json:"id,string"`
	Title     string `json:"title"`
	Content   string `json:"content"`
	CreatedBy string `json:"created_by"`
	Reach     int    `json:"reach"`      // 广播落行数（全员触达快照）
	CreatedAt int64  `json:"created_at"` // ms
}

// ImportUserRow 导入输入行（2026-11-18 起仅姓名——工号=拼音自动生成（重名两位补零
// 递增）、邮箱=工号@BBC_MAIL_DOMAIN，均不支持自定义；初始口令=工号+!BBC 首登强制改密）
type ImportUserRow struct {
	Name string `json:"name"`
}

// CreateUserReq 单建用户（2026-11-12 通讯录合并页：组织树上直接开人）——
// 初始口令=工号+!BBC 首登强制改密（与批量导入同口径）；EmployeeNo 空则服务端
// 按姓名全拼自动生成（重名两位补零递增 zhangsan02，用户拍板口径）
type CreateUserReq struct {
	EmployeeNo  string `json:"employee_no,omitempty"` // 空串=自动生成建议值
	DisplayName string `json:"display_name"`
	Email       string `json:"email,omitempty"`
	DeptID      int64  `json:"dept_id,omitempty"` // >0 建成即挂该部门并标主部门
	RoleID      int64  `json:"role_id,omitempty"` // >0 建成即授予角色（scope=4 全租户）
}

// EmpnoSuggestion 工号建议结果（注册/改名表单多音字场景）：姓名每个字的读音候选供
// 前端渲染选择器（复姓整体一个单元），empno 按当前所选拼出（已查重递增）
type EmpnoSuggestion struct {
	Chars []pinyinutil.CharReading `json:"chars"`
	Empno string                   `json:"empno"`
}

// ImportRow 导入行结果（PAD-06；成功行回填生成的工号/邮箱供管理员分发首登凭据）
type ImportRow struct {
	Row    int    `json:"row"` // 1 起行号（不含表头）
	Name   string `json:"name"`
	Empno  string `json:"empno,omitempty"` // 成功=生成工号；失败=空
	Email  string `json:"email,omitempty"` // 成功=生成邮箱（工号@邮件域）
	OK     bool   `json:"ok"`
	Reason string `json:"reason,omitempty"` // 失败原因（姓名非法/工号生成失败/挂部门失败）
}

// ImportResult 批量导入结果
type ImportResult struct {
	Created int         `json:"created"`
	Failed  int         `json:"failed"`
	Rows    []ImportRow `json:"rows"`
}

// KBSpaceRow KB 治理总览行（PAD-10；全量空间视角——绕过用户可见性；owner_id 已切 uuid）
type KBSpaceRow struct {
	ID         int64  `json:"id,string"`
	Type       string `json:"type"` // personal|dept|company
	Name       string `json:"name"`
	Status     string `json:"status"` // active|archived（D8 治理态）
	OwnerID    string `json:"owner_id"`
	OwnerName  string `json:"owner_name"`
	DocCount   int64  `json:"doc_count"`
	QuotaBytes int64  `json:"quota_bytes"`
	UsedBytes  int64  `json:"used_bytes"`
}

type AdminService interface {
	// ── KB 治理（PAD-10；admin:kb:govern——v0.1 只读总览，空间停用/删除随 D07 敏感治理阶段二）──
	ListKBSpaces(ctx context.Context, tenantID int64) ([]KBSpaceRow, error)
	// SetKBSpaceStatus KB 空间停用/启用（D8 治理；闭包转 kb 域）
	SetKBSpaceStatus(ctx context.Context, tenantID, spaceID int64, archived bool) error
	// DeleteKBSpace KB 空间删除（级联；personal 7010）
	DeleteKBSpace(ctx context.Context, tenantID, spaceID int64) error
	// ── Agent 治理（PAD-14）：只剩平台总闸。「活跃 Agent 用户」列表与按人撤销通道
	// 随服务端 AI 网关于 2026-12-06 退役（数据源是网关计量，模型直连后恒空）──
	// 用户 id 口径（2026-11-30）：operatorID 为 uuid 字符串直通；
	// killswitch 查询态传空串 operatorID（旧 int64 0 同语义）
	// AgentKillswitch 平台总闸（true=紧急停止；生效路径=OBO 签发闸门）
	AgentKillswitch(ctx context.Context, tenantID int64, operatorID string, on bool) (bool, error)
	// AgentKillOn 总闸状态读（main 装配消费：auth OBO 签发处）
	AgentKillOn() bool
	// ── 批量导入（PAD-06；2026-11-18 收编组织用户页：仅姓名列，工号/邮箱服务端
	// 按规范生成（SuggestEmpno/工号@邮件域）；deptID>0 建成即挂该组织标主部门；
	// v0.1 同步 ≤100 行/次，admin_task 异步化阶段二登记）──
	BatchImportUsers(ctx context.Context, tenantID int64, operatorID string, deptID int64, rows []ImportUserRow) (*ImportResult, error)
	// ── 单建用户（2026-11-12 通讯录合并页）──
	// CreateUser 单建（工号空=按姓名全拼自动生成；可选挂部门/授权/审计；初始口令=工号+!BBC）
	CreateUser(ctx context.Context, tenantID int64, operatorID string, req CreateUserReq) (*AdminUser, error)
	// SuggestEmpno 工号建议（姓名→全拼小写；重名 zhangsan02 两位补零递增；前端预填可改）
	SuggestEmpno(ctx context.Context, tenantID int64, name string) (string, error)
	// SuggestEmpnoReading 工号建议（带多音字读音候选）：返回每个字的候选读音供前端
	// 渲染选择器，empno 按 choices 拼出（注册/改名表单共用）；excludeUID 非空=查重排除
	// 该用户（改名场景传本人 uid——同名改名保号，预览值即落库值）
	SuggestEmpnoReading(ctx context.Context, tenantID int64, name string, choices []int, excludeUID string) (*EmpnoSuggestion, error)
	// ── 平台公告（PAD-15；admin:notice:publish）──
	PublishNotice(ctx context.Context, tenantID int64, operatorID string, title, content string) (*NoticeDTO, error)
	ListNotices(ctx context.Context, tenantID int64, cursor int64, limit int) ([]NoticeDTO, bool, error)
	// ── 角色与授权（PAD-08；admin:role:manage）──
	ListRoles(ctx context.Context, tenantID int64) ([]RoleDTO, error)
	CreateRole(ctx context.Context, tenantID int64, operatorID string, name, description string, permissions []string) (*RoleDTO, error)
	UpdateRole(ctx context.Context, tenantID int64, operatorID string, roleID int64, name, description string, permissions []string) error
	DeleteRole(ctx context.Context, tenantID int64, operatorID string, roleID int64) error
	// GrantRole 授予（D10：scope 四档透传——1 本人 2 本部门 3 本部门及以下 4 全租户；
	// 2/3 须 deptID>0；权限判定引擎按 scope 收敛随 S5 判定链接线）
	GrantRole(ctx context.Context, tenantID int64, operatorID, userID string, roleID int64, scopeType int, scopeDeptID int64) error
	RevokeRole(ctx context.Context, tenantID int64, operatorID string, grantID int64) error
	// ListUserGrants 用户已授权列表
	ListUserGrants(ctx context.Context, tenantID int64, userID string) ([]GrantDTO, error)
	// ── 管理员管理（2026-12-31：管理员是身份不是账号）──
	// IsSuperAdmin 是否平台超管（requireSuperAdmin 路由守卫消费）
	IsSuperAdmin(ctx context.Context, tenantID int64, userID string) bool
	// AdminsOverview 管理员总览：超管（来源可追溯）+ 持有「管理员」角色的授权行
	AdminsOverview(ctx context.Context, tenantID int64) (*AdminsOverview, error)
	// TransferSuperAdmin 超管交接（口令二次验证 → 原子转移：原超管降为普通、目标成新超管）
	TransferSuperAdmin(ctx context.Context, tenantID int64, operatorID, toUserID, password string) error
	// IsAdmin 管理员判定 v0.2（有效权限点 admin:*/platform:* / 应急白名单；03 篇 §4）
	IsAdmin(ctx context.Context, tenantID int64, userID string) bool
	// HasPerm 权限点判定（per-route 守卫：requirePerm 工厂消费；2001 拒绝前置）
	HasPerm(ctx context.Context, tenantID int64, userID string, code string) bool
	// MyPermPoints 当前用户权限摘要（GET /me/permissions；perm.changed 后端侧重拉源）
	MyPermPoints(ctx context.Context, tenantID int64, userID string) ([]string, error)
	// Dashboard 仪表盘聚合
	Dashboard(ctx context.Context, tenantID int64) (*Dashboard, error)
	// ListUsers 用户列表（cursor=末条用户 id uuid 串，空=首页）
	ListUsers(ctx context.Context, tenantID int64, keyword string, status int, cursor string, limit int) (*UserPage, error)
	// SetUserStatus 启用/禁用（禁用=踢线+吊销 refresh+审计；enable 幂等恢复）
	SetUserStatus(ctx context.Context, tenantID int64, operatorID, targetUserID string, status int) (*AdminUser, error)
	// DeleteUser 删除用户（终态注销，2026-12-19 拍板）：前置=已禁用满 DeleteHoldDays
	// 且名下群主群清零；执行=状态落库+凭证/PII 擦除+踢线+全令牌吊销（内部 refresh 与
	// OIDC web/grant）+自动退全部群+审计 user.delete。幂等：已终态直接成功返回
	DeleteUser(ctx context.Context, tenantID int64, operatorID, targetUserID, reason string) (*AdminUser, error)
	// RestoreUser 恢复已删除用户（管理端显式动作）：回禁用态；口令已擦除须重置才能登录。
	// 审计 user.restore
	RestoreUser(ctx context.Context, tenantID int64, operatorID, targetUserID string) (*AdminUser, error)
	// RenameUser 改名并按注册同款规则重置登录账号（工号=新姓名全拼重名递增、
	// 邮箱=新工号@MailDomain；choices=多音字读音选择 nil 默认；审计 user.rename；
	// 返回含新登录账号）
	RenameUser(ctx context.Context, tenantID int64, operatorID, targetUserID, displayName string, choices []int) (*AdminUser, error)
	// AgentPolicy agent 工具策略只读快照
	AgentPolicy(ctx context.Context, tenantID int64) (*AgentPolicySnapshot, error)
	// UpdateAgentToolPolicy 行级 upsert（D7：快照 source 切 table；热更事件随 Agent 域阶段二）
	UpdateAgentToolPolicy(ctx context.Context, tenantID int64, updatedBy string, req AgentToolPolicyReq) (*AgentPolicySnapshot, error)
	// DeleteAgentToolPolicy 删行回落默认（subject 不存在 9002）
	DeleteAgentToolPolicy(ctx context.Context, tenantID int64, subject string) (*AgentPolicySnapshot, error)
	// ListSensitiveWords 敏感词分页
	ListSensitiveWords(ctx context.Context, tenantID int64, cursor, limit int64) (*WordPage, error)
	// AddSensitiveWord 新增敏感词（默认 mode=1 拦截；UK 冲突→9001）+审计
	AddSensitiveWord(ctx context.Context, tenantID int64, operatorID string, word, category string) (*SensitiveWord, error)
	// DeleteSensitiveWord 删除敏感词 + 审计
	DeleteSensitiveWord(ctx context.Context, tenantID int64, operatorID string, id int64) error
	// ListAudit 审计时间线
	ListAudit(ctx context.Context, tenantID int64, cursor, limit int64) (*AuditPage, error)
	// RecordAudit 通用审计落库（跨域管理写操作复用；D35 工作日日历）
	RecordAudit(ctx context.Context, tenantID int64, operatorID string, action, target string, detail map[string]any) error
}
