// Package integrationapi 跨系统通知平台对外接口与 DTO（D54）。
//
// 平台只认**统一信封**、不认厂商：「该通知谁」由连接器算出（信封 actors），
// 平台只做 actors→uid 映射 + 默认口径过滤 + 投递。三条红线（D54 §3.4）：
// 收件人只来自 payload、平台不代理内容（只发标题+摘要+链接）、订阅只能收窄。
package integrationapi

import (
	"context"
	"encoding/json"
	"net/http"
)

// 语义事件类型目录（D54 §6.1；跨系统共享，system 是独立维度）
const (
	TypeReviewRequested = "review_requested" // 要你检视/评审
	TypeAssigned        = "assigned"         // 派给你
	TypeMention         = "mention"          // @ 你
	TypeCommented       = "commented"        // 你参与的对象有新评论
	TypeFailed          = "failed"           // 你相关的任务失败
	TypeDeadline        = "deadline"         // 截止临近/超期
	TypeSucceeded       = "succeeded"        // 完成
	TypeMerged          = "merged"           // 合入
	TypeClosed          = "closed"           // 关闭
	TypeApproved        = "approved"         // 你的对象被通过/批准
	TypeCreated         = "created"          // 你相关的对象被新建
	TypeUpdated         = "updated"          // 你相关的对象被更新
	TypePushed          = "pushed"           // 有新提交
	TypeTagged          = "tagged"           // 有新标签
	TypeReleased        = "released"         // 有新发布
	TypeDeployed        = "deployed"         // 已部署
	TypeReacted         = "reacted"          // 有人对你的对象表态
	TypeMemberAdded     = "member_added"     // 被加入项目/组
	TypeConflicted      = "conflicted"       // 合并请求出现冲突（GitLab 无独立事件，连接器从 MR hook 派生）
	TypeSystemTest      = "system.test"      // 连通性测试
)

// 事件性质（TypeCap.Delivery）：决定「收件人从哪来」
//   - actor：payload 点名了人（reviewer/assignee/被 @ 者/操作人等）→ 声明 + 开关即可用
//   - subscription：payload 只有操作人、没有「该通知谁」→ 必须有订阅记录才有收件人
const (
	DeliveryActor        = "actor"
	DeliverySubscription = "subscription"
)

// 事件动作三态（Pref.TypeStates 的值域；D55）：通知到达后做什么。执行在客户端——服务端只
// 决定「投不投」，并给落卡/推送带上动作标记
const (
	ActionIgnore  = "ignore"  // 屏蔽：不投（dropped_muted）
	ActionNotify  = "notify"  // 通知：落卡，meta 无 action
	ActionAnalyze = "analyze" // 通知并分析：落卡，meta.action="analyze"（客户端在线收到实时推送后起分析会话）
)

// TypeCap 语义类型目录条目：标签与默认口径由服务端持有，
// 客户端只渲染不下定义——加类型/接新系统不需要改客户端（2026-12-17 用户拍板：
// 差异化由连接器消化，用户只面对一套固定逻辑）。
type TypeCap struct {
	Type        string `json:"type"`
	Label       string `json:"label"`
	Desc        string `json:"desc,omitempty"`
	DefaultPush bool   `json:"default_push"`
	Delivery    string `json:"delivery"` // actor | subscription
	// StaleSecs 自动分析补扫窗口（秒）：>0 = 通知到达后该秒数内允许客户端补做自动分析（离线
	// 重连/重启后补扫）；0 = 只认实时推送，离线不补
	StaleSecs int64 `json:"stale_secs"`
}

// TypeCatalog 语义类型目录（D54 §6.1；跨系统共享，system 是独立维度）。
// 单一事实源：KnownTypes / DefaultPushTypes / TypeDelivery 由它派生。
//
// 全声明口径（2026-12-27 用户拍板）：20 型一次声明完，用户按需开关；
// 默认只开「需要我动手」的，其余默认关但可自行打开。
var TypeCatalog = []TypeCap{
	// 定向类（payload 点名了人）：声明 + 开关即可用
	{Type: TypeReviewRequested, Label: "要求我检视", Desc: "被加为评审人", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeAssigned, Label: "指派给我", Desc: "被设为负责人/处理人", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeMention, Label: "@我", Desc: "评论或正文里点到我的名字", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeCommented, Label: "有新评论", Desc: "我参与的对象来了新评论", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeFailed, Label: "失败", Desc: "我相关的构建/任务失败", DefaultPush: true, Delivery: DeliveryActor, StaleSecs: 1800},
	{Type: TypeDeadline, Label: "临近截止", Desc: "截止日期临近或已超期", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeMemberAdded, Label: "被加入项目/组", Desc: "我被加进某个项目或组", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeApproved, Label: "已通过", Desc: "我提的/我检视的对象被通过", DefaultPush: true, Delivery: DeliveryActor},
	{Type: TypeCreated, Label: "新建", Desc: "我相关的对象被新建", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeUpdated, Label: "更新", Desc: "我相关的对象被更新（标题/分支/状态）", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeSucceeded, Label: "已完成", Desc: "构建/任务成功", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeMerged, Label: "已合入", Desc: "变更已合并", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeClosed, Label: "已关闭", Desc: "对象被关闭/取消", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeReacted, Label: "被表态", Desc: "有人对我的对象点赞/表态", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeConflicted, Label: "合并请求出现冲突", Desc: "我的 MR 无法合并（冲突态字段派生）", DefaultPush: false, Delivery: DeliveryActor},
	{Type: TypeSystemTest, Label: "连通性测试", Desc: "管理端试推", DefaultPush: true, Delivery: DeliveryActor},
	// 订阅类（payload 只有操作人，没有「该通知谁」）：必须有人订阅项目才有收件人
	// 订阅类：订阅了连接就默认收（订阅即同意，2026-12-27）；取消订阅即停，不必再逐个类型关
	{Type: TypePushed, Label: "有新提交", Desc: "项目/分支收到提交（订阅连接后默认收）", DefaultPush: true, Delivery: DeliverySubscription},
	{Type: TypeTagged, Label: "有新标签", Desc: "打了新 tag（订阅连接后默认收）", DefaultPush: true, Delivery: DeliverySubscription},
	{Type: TypeReleased, Label: "有新发布", Desc: "发布了新版本（订阅连接后默认收）", DefaultPush: true, Delivery: DeliverySubscription},
	{Type: TypeDeployed, Label: "已部署", Desc: "部署完成/失败（订阅连接后默认收）", DefaultPush: true, Delivery: DeliverySubscription},
}

// KnownTypes 目录内类型集合（由 TypeCatalog 派生）
var KnownTypes = map[string]bool{}

// DefaultPushTypes 默认推送给收件人的类型（D54 决策 6：只推「需要我动手/我关心」的）
var DefaultPushTypes = map[string]bool{}

// TypeDeliveries 类型 → 收件人来源（actor / subscription）
var TypeDeliveries = map[string]string{}

// TypeDelivery 查类型的事件性质（未知类型按 actor 处理）
func TypeDelivery(t string) string {
	if d, ok := TypeDeliveries[t]; ok {
		return d
	}
	return DeliveryActor
}

// TypeStaleSecs 目录的自动分析补扫窗口（秒；未知类型按 0=只认实时推送）
func TypeStaleSecs(t string) int64 {
	for _, c := range TypeCatalog {
		if c.Type == t {
			return c.StaleSecs
		}
	}
	return 0
}

// NeedsSubscription 该类型是否必须有订阅记录才有收件人
func NeedsSubscription(t string) bool { return TypeDelivery(t) == DeliverySubscription }

// TypeLabel 目录标签查询（未知类型回落原样）
func TypeLabel(t string) string {
	for _, c := range TypeCatalog {
		if c.Type == t {
			return c.Label
		}
	}
	return t
}

func init() {
	for _, c := range TypeCatalog {
		KnownTypes[c.Type] = true
		DefaultPushTypes[c.Type] = c.DefaultPush
		TypeDeliveries[c.Type] = c.Delivery
	}
}

// ScopeKind scope 维度说明：UI 的文案与填法由它驱动（GitLab 叫「项目」、TAPD 叫「需求目录」）
type ScopeKind struct {
	Key         string `json:"key"`
	Label       string `json:"label"`
	Placeholder string `json:"placeholder,omitempty"`
	Match       string `json:"match"` // prefix | exact
}

// SystemCaps 系统能力描述：连接器声明「我能发哪些类型、scope 叫什么、怎么验签」，
// 客户端据此渲染新建流程与偏好卡——加系统不改客户端。
type SystemCaps struct {
	System        string      `json:"system"`
	Name          string      `json:"name"`
	Icon          string      `json:"icon,omitempty"`
	Kind          string      `json:"kind"` // builtin=内置连接器 | envelope=通用信封
	Verify        []string    `json:"verify"`
	Types         []TypeCap   `json:"types"`
	ScopeKinds    []ScopeKind `json:"scope_kinds"`
	NeedsInstance bool        `json:"needs_instance"`
	Notes         []string    `json:"notes,omitempty"`
	// 连接的上游组织范围填法（D54 分享模型：一个组一条连接）：Label 为空=不区分
	UpstreamLabel       string `json:"upstream_label,omitempty"`
	UpstreamPlaceholder string `json:"upstream_placeholder,omitempty"`
}

// Actor 收件人（外部账号；external_id 与 username 至少给一个）
type Actor struct {
	System     string `json:"system"`
	ExternalID string `json:"external_id"`
	Username   string `json:"username,omitempty"`
	Role       string `json:"role,omitempty"`
}

// Link 卡片链接（只放行 http/https）
type Link struct {
	Label string `json:"label"`
	URL   string `json:"url"`
}

// SourceRef 事件来源
type SourceRef struct {
	System   string `json:"system"`
	Instance string `json:"instance,omitempty"`
}

// Envelope 统一信封（D54 §4；字段命名对齐 CloudEvents）
type Envelope struct {
	V          int               `json:"v"`
	ID         string            `json:"id"`
	Source     SourceRef         `json:"source"`
	Type       string            `json:"type"`
	Severity   string            `json:"severity,omitempty"`
	Subject    string            `json:"subject"`
	Summary    string            `json:"summary,omitempty"`
	Scope      map[string]string `json:"scope,omitempty"`
	Actors     []Actor           `json:"actors"`
	Links      []Link            `json:"links,omitempty"`
	DedupKey   string            `json:"dedup_key,omitempty"`
	DedupGroup string            `json:"dedup_group,omitempty"`
	// ThreadKey 事件线程标识（D56，可选）：连接器从 payload 确定性推导的「讨论对象」标识
	// （如 mr:100:123）——同一对象的多条事件进同一个 Agent 分析会话。平台不解析语义，只限
	// 长度与字符；缺省=每条事件独立成会话。与 DedupGroup（通知卡聚合展示）是两回事
	ThreadKey  string          `json:"thread_key,omitempty"`
	OccurredAt int64           `json:"occurred_at,omitempty"`
	Raw        json.RawMessage `json:"raw,omitempty"`
}

// IngestResult 入站结果（HTTP 语义见 D54 §5.3）
type IngestResult struct {
	Accepted       bool   `json:"accepted"`
	Duplicate      bool   `json:"duplicate"`
	Delivered      int    `json:"delivered"`
	DroppedUnbound int    `json:"dropped_unbound"`
	DroppedMuted   int    `json:"dropped_muted"`
	TypeUnknown    bool   `json:"type_unknown"`
	Note           string `json:"note,omitempty"`
}

// SourceDTO 连接视图（secret 只给掩码；受众/创建者随分享模型）
type SourceDTO struct {
	ID            int64    `json:"id"`
	System        string   `json:"system"`
	Name          string   `json:"name"`
	Instance      string   `json:"instance"`
	UpstreamScope string   `json:"upstream_scope"`
	Verify        string   `json:"verify"`
	Enabled       bool     `json:"enabled"`
	RateLimit     int      `json:"rate_limit"`
	SecretMask    string   `json:"secret_mask"`
	RotatedAt     string   `json:"rotated_at,omitempty"`
	CreatorUID    string   `json:"creator_uid,omitempty"`
	AudienceMode  string   `json:"audience_mode"`
	AudienceRefs  []string `json:"audience_refs"`
	// Subscribable 开放订阅（全租户可发现并自行订阅）；Subscribed 我订了没（收件权在自己手里）
	Subscribable bool `json:"subscribable"`
	Subscribed   bool `json:"subscribed"`
	// InvitePending 有发往我所在部门、还没被接受的邀请（需创建者/管理员处理）
	InvitePending bool `json:"invite_pending"`
	// Mine 我创建的；CanManage 我能改（创建者或管理员）
	Mine      bool `json:"mine"`
	CanManage bool `json:"can_manage"`
	// Access 谁能访问这条连接（仅创建者/管理员下发；其他人 nil）——卡片详情「谁能访问」区
	Access *SourceAccessDTO `json:"access,omitempty"`
}

// SourceAccessDTO 连接的访问者快照：可见受众（已接受/无需邀请）+ 待接受邀请 + 已订阅的人。
// 可见 ≠ 会收到：actor 类事件投给 payload 点到的人，subscription 类投给订阅者（D54 §3 可见性 vs 投递）
type SourceAccessDTO struct {
	// Members 受众里的具体人/部门（all 模式为空 = 全公司可见）
	Members []AccessEntryDTO `json:"members"`
	// Pending 待接受的邀请（部门或个人，接受前不显不投）
	Pending []AccessEntryDTO `json:"pending"`
	// Subscribers 已订阅的人（开放订阅的连接谁都能自己订）
	Subscribers []AccessEntryDTO `json:"subscribers"`
}

// AccessEntryDTO 访问者一行：uid / 姓名；部门行带 DeptID + 部门名
type AccessEntryDTO struct {
	UID     string `json:"uid,omitempty"`
	Name    string `json:"name,omitempty"`
	DeptID  int64  `json:"dept_id,omitempty"`
	Dept    string `json:"dept,omitempty"`
	Invited string `json:"invited,omitempty"`
	State   string `json:"state,omitempty"`
}

// CreateSourceReq 新建连接（任何人可建；创建者自动成为受众维护人）
type CreateSourceReq struct {
	System        string `json:"system"`
	Name          string `json:"name"` // 显示名（0019）：≤60 字符，同系统同创建者下唯一；空则回落 system · scope
	Instance      string `json:"instance"`
	UpstreamScope string `json:"upstream_scope"` // 上游组织范围（GitLab 组路径 / TAPD 空间）；''=整个实例；纯备注
	Verify        string `json:"verify"`         // token | hmac-sha256（缺省 hmac-sha256）
	RateLimit     int    `json:"rate_limit"`
	// AudienceMode all 全租户可见（缺省）/ refs 仅受众可见；AudienceRefs 形如 uid:<uuid>、dept:<id>
	AudienceMode string   `json:"audience_mode"`
	AudienceRefs []string `json:"audience_refs"`
	// Subscribable 开放订阅：全租户可发现并自行订阅（跨组共同关注同一系统的通知走这条）
	Subscribable bool `json:"subscribable"`
}

// SetAudienceReq 创建者维护受众（整体替换）
type SetAudienceReq struct {
	Mode string   `json:"mode"`
	Refs []string `json:"refs"`
}

// SetSubscribableReq 开放/关闭订阅
type SetSubscribableReq struct {
	Open bool `json:"open"`
}

// InviteDTO 待处理的受众邀请（dept 受众须被邀请方接受才生效；uid 受众无需接受）
type InviteDTO struct {
	ID            int64  `json:"id"`
	SourceID      int64  `json:"source_id"`
	System        string `json:"system"`
	UpstreamScope string `json:"upstream_scope,omitempty"`
	Kind          string `json:"kind"` // dept | uid
	Ref           string `json:"ref"`  // 部门 id / uid
	Label         string `json:"label"`
	State         string `json:"state"`
	InvitedBy     string `json:"invited_by,omitempty"`
	InvitedByName string `json:"invited_by_name,omitempty"`
	DeptName      string `json:"dept_name,omitempty"`
	CreatedAt     string `json:"created_at,omitempty"`
}

// RenameSourceReq 改显示名（创建者或管理员）
type RenameSourceReq struct {
	Name string `json:"name"`
}

// SourceSecretResp 建源/轮换响应（**明文 secret 仅此一次**）
type SourceSecretResp struct {
	Source SourceDTO `json:"source"`
	Secret string    `json:"secret"`
}

// SourceStats 源投递统计（近 7 天）
type SourceStats struct {
	Events         int        `json:"events"`
	Delivered      int        `json:"delivered"`
	DroppedUnbound int        `json:"dropped_unbound"`
	DroppedMuted   int        `json:"dropped_muted"`
	Recent         []EventDTO `json:"recent"`
}

// EventDTO 最近事件
type EventDTO struct {
	EventID        string `json:"event_id"`
	Type           string `json:"type"`
	ReceivedAt     string `json:"received_at"`
	Delivered      int    `json:"delivered"`
	DroppedUnbound int    `json:"dropped_unbound"`
	DroppedMuted   int    `json:"dropped_muted"`
}

// BindReq 绑定外部账号（external_id 缺省时由上游查询补齐）
type BindReq struct {
	System       string `json:"system"`
	ExternalName string `json:"external_name"`
	ExternalID   string `json:"external_id"`
}

// IdentityDTO 绑定视图
type IdentityDTO struct {
	System       string `json:"system"`
	ExternalID   string `json:"external_id"`
	ExternalName string `json:"external_name"`
	VerifiedAt   string `json:"verified_at"`
}

// PrefDTO 用户订阅偏好视图（缺行=按目录默认口径；type_states 是显式覆盖表）
type PrefDTO struct {
	SourceID    int64             `json:"source_id,omitempty"`
	System      string            `json:"system"`
	Enabled     bool              `json:"enabled"`
	MutedTypes  []string          `json:"muted_types"`
	MutedScopes []string          `json:"muted_scopes"`
	TypeStates  map[string]string `json:"type_states"` // 类型 → ignore|notify|analyze（缺键=按 DefaultPush：notify/ignore）
	UpdatedAt   string            `json:"updated_at,omitempty"`
}

// SetPrefReq 写偏好（muted 列表整表替换；type_states 整表替换，缺键=回默认口径）
type SetPrefReq struct {
	SourceID    *int64            `json:"source_id,omitempty"`
	Enabled     bool              `json:"enabled"`
	MutedTypes  []string          `json:"muted_types"`
	MutedScopes []string          `json:"muted_scopes"`
	TypeStates  map[string]string `json:"type_states"`
}

// UnboundDTO 未绑定账号（管理端排查「少的是谁」）
type UnboundDTO struct {
	ExternalID string `json:"external_id"`
	Username   string `json:"username,omitempty"`
	Hits       int    `json:"hits"`
	LastSeenAt string `json:"last_seen_at"`
}

// Service 跨系统通知平台对外接口
type Service interface {
	// Ingest 公共信封入口（验签 → 幂等 → 映射 → 过滤 → 投递）
	Ingest(ctx context.Context, tenantID int64, body []byte, hdr http.Header) (*IngestResult, error)
	// IngestGitlab GitLab 原始 payload 入口（内置连接器：验签 + 归一化 + 投递）
	IngestGitlab(ctx context.Context, tenantID int64, body []byte, hdr http.Header) (*IngestResult, error)

	// ── 连接管理（分享模型：列=可见的，改=创建者或管理员）──
	ListSources(ctx context.Context, tenantID int64, userID string) ([]SourceDTO, error)
	CreateSource(ctx context.Context, tenantID int64, operatorID string, req CreateSourceReq) (*SourceSecretResp, error)
	UpdateAudience(ctx context.Context, tenantID int64, operatorID string, id int64, req SetAudienceReq) (*SourceDTO, error)
	RotateSecret(ctx context.Context, tenantID int64, operatorID string, id int64) (*SourceSecretResp, error)
	SetSourceEnabled(ctx context.Context, tenantID int64, operatorID string, id int64, enabled bool) error
	// RenameSource 改显示名（创建者或管理员；同系统同创建者下重名 → 冲突）
	RenameSource(ctx context.Context, tenantID int64, operatorID string, id int64, name string) (*SourceDTO, error)
	// DeleteSource 删除连接（创建者或管理员）：级联清订阅/邀请/偏好/事件，保留身份绑定与历史通知
	DeleteSource(ctx context.Context, tenantID int64, operatorID string, id int64) error
	// SetSubscribable 开放/关闭订阅（创建者或管理员）
	SetSubscribable(ctx context.Context, tenantID int64, operatorID string, id int64, open bool) (*SourceDTO, error)
	TestEvent(ctx context.Context, tenantID int64, operatorID string, id int64) (*IngestResult, error)
	SourceStats(ctx context.Context, tenantID int64, userID string, id int64) (*SourceStats, error)

	// ── 用户端（自助绑定） ──
	ListIdentities(ctx context.Context, tenantID int64, userID string) ([]IdentityDTO, error)
	BindIdentity(ctx context.Context, tenantID int64, userID string, req BindReq) (*IdentityDTO, error)
	UnbindIdentity(ctx context.Context, tenantID int64, userID, system string) error

	// ── 订阅（0017：订阅即同意收，跨组共同关注不用任何人批）──
	Subscribe(ctx context.Context, tenantID int64, userID string, id int64) (*SourceDTO, error)
	Unsubscribe(ctx context.Context, tenantID int64, userID string, id int64) error

	// ── 受众邀请（0017：dept 受众待被邀请方接受才生效）──
	ListInvites(ctx context.Context, tenantID int64, userID string) ([]InviteDTO, error)
	RespondInvite(ctx context.Context, tenantID int64, userID string, grantID int64, accept bool) (*InviteDTO, error)

	// ── 订阅偏好（用户自助）──
	ListPrefs(ctx context.Context, tenantID int64, userID string) ([]PrefDTO, error)
	SetPref(ctx context.Context, tenantID int64, userID, system string, req SetPrefReq) (*PrefDTO, error)
	// ── 未绑定明细（连接管理侧排障）──
	ListUnbound(ctx context.Context, tenantID int64, userID string, id int64, limit int) ([]UnboundDTO, error)
	// ── 系统能力描述（客户端渲染的唯一依据）──
	SystemCaps(ctx context.Context, tenantID int64) ([]SystemCaps, error)
}
