// Package integrationrepo 跨系统通知平台仓储（D54；memory/postgres 双实现）。
//
// 三张表各管一件事：源（签名/限流/游标）、身份映射（外部账号→平台用户，纯寻址）、
// 事件（幂等键 + 每源投递统计）。**不存原文**：卡片只带标题/摘要/链接，权限留在上游。
package integrationrepo

import (
	"context"
	"errors"
	"time"
)

var (
	// ErrNotFound 源/映射不存在
	ErrNotFound = errors.New("integration: not found")
	// ErrConflict 唯一键冲突（外部账号已被他人绑定、源重名）
	ErrConflict = errors.New("integration: conflict")
)

// Verify 验签方式
const (
	VerifyToken = "token"       // 头令牌，secret 只存哈希
	VerifyHMAC  = "hmac-sha256" // Standard Webhooks 签名头，密钥须可解密
)

// 受众模式（D54 分享模型）
const (
	AudienceAll  = "all"  // 全租户可见
	AudienceRefs = "refs" // 仅 audience_refs 里的人可见
)

// 受众 token 前缀
const (
	RefPrefixUser = "uid:"
	RefPrefixDept = "dept:"
)

// Source 外部系统的一个连接（同一系统可多条：不同上游组织/不同创建者）
type Source struct {
	ID             int64
	TenantID       int64
	System         string
	Name           string // 显示名（0019）：人区分连接的维度，同系统同创建者下唯一；存量=system · scope
	Instance       string
	UpstreamScope  string   // 上游组织范围（GitLab 组路径 / TAPD 空间 id）；''=整个实例；纯备注，服务端无基于它的行为
	CreatorUID     string   // 创建者 uid；''=平台级（管理端建/历史存量,全租户可见）
	AudienceMode   string   // all 全租户可见 / refs 仅受众可见
	AudienceRefs   []string // 受众 token：uid:<uuid> / dept:<id>
	Subscribable   bool     // 开放订阅：全租户可发现并自行订阅
	Verify         string
	SecretHash     string // token 模式：sha256 hex
	SecretPrefix   string // 明文 secret 前 4 位（仅用于卡片掩码展示，非凭据）
	SecretEnc      string // hmac 模式：AES-GCM 密文（base64）
	PrevSecretHash string
	PrevSecretEnc  string
	RotatedAt      *time.Time
	Enabled        bool
	RateLimit      int
	Cursor         []byte // jsonb（拉取式连接器，P1）
	CreatedAt      time.Time
	UpdatedAt      time.Time
}

// Label 给人看的连接标识（0019 起优先显示名；没名字的存量回落 system · scope）
func (s *Source) Label() string {
	if s.Name != "" {
		return s.Name
	}
	if s.UpstreamScope == "" {
		return s.System
	}
	return s.System + " · " + s.UpstreamScope // 与 0019 回填、normalizeSourceName 同一分隔符
}

// Identity 外部账号 → 平台用户
type Identity struct {
	TenantID     int64
	UserID       string
	System       string
	ExternalID   string
	ExternalName string
	VerifiedAt   time.Time
	CreatedAt    time.Time
	UpdatedAt    time.Time
}

// Event 事件幂等行 + 投递统计（0017 起按连接聚合：同系统多连接不再互相吞事件）
type Event struct {
	TenantID       int64
	SourceID       int64
	SourceSystem   string
	EventID        string
	Type           string
	Scope          []byte
	ReceivedAt     time.Time
	Delivered      int
	DroppedUnbound int
	DroppedMuted   int
}

// Pref 用户订阅偏好（连接优先，缺行继承系统；缺行=按目录默认口径）
type Pref struct {
	SourceID    int64 // 0 为系统偏好
	TenantID    int64
	UserID      string
	System      string
	Enabled     bool
	MutedTypes  []string          // 旧口径（0015 前）：保留字段供存量行读取，UI 不再写
	MutedScopes []string          // 项目/仓库前缀静音
	TypeStates  map[string]string // 类型 → ignore|notify|analyze（缺键=按 TypeCatalog.DefaultPush：notify/ignore）
	UpdatedAt   time.Time
}

// Unbound 未绑定的外部账号（投递时登记，管理端排查「谁没绑」）
type Unbound struct {
	ExternalID  string
	Username    string
	Hits        int
	FirstSeenAt time.Time
	LastSeenAt  time.Time
}

// 受众 token 的 kind（AudienceGrant.Kind 的取值，与 RefPrefix 对应）
const (
	RefKindUser = "uid"
	RefKindDept = "dept"
)

// 受众接受状态（0017；uid 受众恒 accepted，dept 受众须被邀请方批准）
const (
	GrantPending  = "pending"
	GrantAccepted = "accepted"
	GrantRejected = "rejected"
)

// AudienceGrant 受众邀请状态（一连接·一 kind·一 ref 一条）
type AudienceGrant struct {
	ID          int64
	TenantID    int64
	SourceID    int64
	Kind        string // dept | uid
	Ref         string // 部门 id / uid
	State       string // pending | accepted | rejected
	InvitedBy   string
	RespondedBy string
	RespondedAt *time.Time
	CreatedAt   time.Time
	UpdatedAt   time.Time
}

// Stats 每源投递统计（管理端观测）
type Stats struct {
	Events         int
	Delivered      int
	DroppedUnbound int
	DroppedMuted   int
}

// Repo 仓储接口
type Repo interface {
	// ── 源 ──
	// ListSourcesBySystem 同系统下全部连接（入站时按 secret 逐条比，定位到具体行）
	ListSourcesBySystem(ctx context.Context, tenantID int64, system string) ([]Source, error)
	ListSources(ctx context.Context, tenantID int64) ([]Source, error)
	GetSourceByID(ctx context.Context, tenantID int64, id int64) (*Source, error)
	// UpsertSource 按 (tenant_id, system, upstream_scope, creator_uid) 覆盖创建/更新，回填 ID/CreatedAt
	UpsertSource(ctx context.Context, s *Source) error
	// RenameSource 改显示名（创建者或管理员；唯一键冲突返回 ErrConflict）
	RenameSource(ctx context.Context, tenantID int64, id int64, name string, at time.Time) error
	// UpdateSourceAudience 创建者维护受众（mode/refs 整体替换）
	UpdateSourceAudience(ctx context.Context, tenantID int64, id int64, mode string, refs []string, at time.Time) error
	RotateSecret(ctx context.Context, tenantID int64, id int64, secretHash, secretPrefix, secretEnc string, at time.Time) error
	SetSourceEnabled(ctx context.Context, tenantID int64, id int64, enabled bool) error
	// DeleteSource 删除连接及其关联（订阅 / 受众邀请 / 连接级偏好 / 幂等与统计事件行）；
	// 身份绑定与已投递通知不在此列（属系统级，不属于单条连接）。PG 走单事务。
	DeleteSource(ctx context.Context, tenantID int64, id int64) error

	// ── 身份映射 ──
	GetIdentityByExternal(ctx context.Context, tenantID int64, system, externalID string) (*Identity, error)
	// GetIdentityByName 按上游用户名（external_name）查——@ 提及场景只给 username 不给 id
	GetIdentityByName(ctx context.Context, tenantID int64, system, name string) (*Identity, error)
	ListIdentities(ctx context.Context, tenantID int64, userID string) ([]Identity, error)
	// UpsertIdentity 同 (tenant,system) 下一人一条；外部 id 已被他人占用返回 ErrConflict
	UpsertIdentity(ctx context.Context, id *Identity) error
	DeleteIdentity(ctx context.Context, tenantID int64, userID, system string) error

	// ── 事件幂等 + 统计 ──
	// ClaimEvent 插入幂等行；已存在返 false（幂等命中，不重复投递）
	ClaimEvent(ctx context.Context, e *Event) (bool, error)
	// BumpEventStats 累加本次投递计数
	BumpEventStats(ctx context.Context, tenantID, sourceID int64, eventID string, delivered, unbound, muted int) error
	// Stats 近 7 天统计（按连接）
	Stats(ctx context.Context, tenantID, sourceID int64) (*Stats, error)
	// ListEvents 最近事件（管理端排障，limit ≤200）
	ListEvents(ctx context.Context, tenantID, sourceID int64, limit int) ([]Event, error)
	// PurgeEvents 清理窗口外幂等行（ingest 低频调用）
	PurgeEvents(ctx context.Context, before time.Time) (int64, error)

	// ── 订阅偏好（D54 §6.3）──
	GetPref(ctx context.Context, tenantID int64, userID, system string) (*Pref, error)
	GetEffectivePref(ctx context.Context, tenantID int64, userID, system string, sourceID int64) (*Pref, error)
	ListPrefs(ctx context.Context, tenantID int64, userID string) ([]Pref, error)
	UpsertPref(ctx context.Context, p *Pref) error

	// ── 未绑定账号登记（管理端排查用；绑定成功后由 service 清除）──
	BumpUnbound(ctx context.Context, tenantID int64, system string, rows []Unbound, at time.Time) error
	ListUnbound(ctx context.Context, tenantID int64, system string, limit int) ([]Unbound, error)
	ClearUnbound(ctx context.Context, tenantID int64, system, externalID string) error

	// ── 订阅（0017：订阅即同意收；缺行=不订）──
	SetSubscribable(ctx context.Context, tenantID, sourceID int64, open bool) error
	Subscribe(ctx context.Context, tenantID, sourceID int64, userID string, at time.Time) error
	Unsubscribe(ctx context.Context, tenantID, sourceID int64, userID string) error
	// ListSubscribers 该连接的全部订阅者（投递时构造收件人集合）
	ListSubscribers(ctx context.Context, tenantID, sourceID int64) ([]string, error)
	// ListSubscriptionsOf 我订阅的连接 id
	ListSubscriptionsOf(ctx context.Context, tenantID int64, userID string) ([]int64, error)

	// ── 受众邀请状态（0017；dept 受众待批期间不投不显）──
	// UpsertAudienceGrant 按 (tenant, source, kind, ref) 建/更新；已有行的 state 由调用方决定是否保留
	UpsertAudienceGrant(ctx context.Context, g *AudienceGrant) error
	DeleteAudienceGrant(ctx context.Context, tenantID, sourceID int64, kind, ref string) error
	ListAudienceGrants(ctx context.Context, tenantID, sourceID int64) ([]AudienceGrant, error)
	GetAudienceGrant(ctx context.Context, tenantID, id int64) (*AudienceGrant, error)
	SetGrantState(ctx context.Context, tenantID, id int64, state, responderID string, at time.Time) error
	// ListPendingGrants 全租户待处理邀请（管理端/代拟人处理队列）
	ListPendingGrants(ctx context.Context, tenantID int64, limit int) ([]AudienceGrant, error)
	// ListAudienceGrantsOfTenant 全租户受众状态（列连接的可见性判定用，避免逐连接查询）
	ListAudienceGrantsOfTenant(ctx context.Context, tenantID int64) ([]AudienceGrant, error)
}
