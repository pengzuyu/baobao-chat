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

// Source 外部系统源（一系统一条）
type Source struct {
	ID             int64
	TenantID       int64
	System         string
	Instance       string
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

// Event 事件幂等行 + 投递统计
type Event struct {
	TenantID       int64
	SourceSystem   string
	EventID        string
	Type           string
	Scope          []byte
	ReceivedAt     time.Time
	Delivered      int
	DroppedUnbound int
	DroppedMuted   int
}

// Pref 用户订阅偏好（一系统一条；缺行=按目录默认口径）
type Pref struct {
	TenantID    int64
	UserID      string
	System      string
	Enabled     bool
	MutedTypes  []string        // 旧口径（0015 前）：保留字段供存量行读取，UI 不再写
	MutedScopes []string        // 项目/仓库前缀静音
	TypeStates  map[string]bool // 类型 → 收/不收（缺键=按 TypeCatalog.DefaultPush）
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
	GetSource(ctx context.Context, tenantID int64, system string) (*Source, error)
	ListSources(ctx context.Context, tenantID int64) ([]Source, error)
	// UpsertSource 按 (tenant_id, system) 覆盖创建/更新，回填 ID/CreatedAt
	UpsertSource(ctx context.Context, s *Source) error
	RotateSecret(ctx context.Context, tenantID int64, system, secretHash, secretPrefix, secretEnc string, at time.Time) error
	SetSourceEnabled(ctx context.Context, tenantID int64, system string, enabled bool) error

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
	BumpEventStats(ctx context.Context, tenantID int64, system, eventID string, delivered, unbound, muted int) error
	// Stats 近 7 天统计
	Stats(ctx context.Context, tenantID int64, system string) (*Stats, error)
	// ListEvents 最近事件（管理端排障，limit ≤200）
	ListEvents(ctx context.Context, tenantID int64, system string, limit int) ([]Event, error)
	// PurgeEvents 清理窗口外幂等行（ingest 低频调用）
	PurgeEvents(ctx context.Context, before time.Time) (int64, error)

	// ── 订阅偏好（D54 §6.3；缺行=全收）──
	GetPref(ctx context.Context, tenantID int64, userID, system string) (*Pref, error)
	ListPrefs(ctx context.Context, tenantID int64, userID string) ([]Pref, error)
	UpsertPref(ctx context.Context, p *Pref) error

	// ── 未绑定账号登记（管理端排查用；绑定成功后由 service 清除）──
	BumpUnbound(ctx context.Context, tenantID int64, system string, rows []Unbound, at time.Time) error
	ListUnbound(ctx context.Context, tenantID int64, system string, limit int) ([]Unbound, error)
	ClearUnbound(ctx context.Context, tenantID int64, system, externalID string) error
}
