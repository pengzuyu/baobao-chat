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
	TypeSucceeded       = "succeeded"        // 完成（默认不推）
	TypeMerged          = "merged"           // 合入（默认不推）
	TypeClosed          = "closed"           // 关闭（默认不推）
	TypeSystemTest      = "system.test"      // 连通性测试
)

// KnownTypes 目录内类型集合
var KnownTypes = map[string]bool{
	TypeReviewRequested: true, TypeAssigned: true, TypeMention: true, TypeCommented: true,
	TypeFailed: true, TypeDeadline: true, TypeSucceeded: true, TypeMerged: true,
	TypeClosed: true, TypeSystemTest: true,
}

// DefaultPushTypes 默认推送给收件人的类型（D54 决策 6：只推「需要我动手/我关心」的）
var DefaultPushTypes = map[string]bool{
	TypeReviewRequested: true, TypeAssigned: true, TypeMention: true, TypeCommented: true,
	TypeFailed: true, TypeDeadline: true, TypeSystemTest: true,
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
	OccurredAt int64             `json:"occurred_at,omitempty"`
	Raw        json.RawMessage   `json:"raw,omitempty"`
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

// SourceDTO 源视图（secret 只给掩码）
type SourceDTO struct {
	System     string `json:"system"`
	Instance   string `json:"instance"`
	Verify     string `json:"verify"`
	Enabled    bool   `json:"enabled"`
	RateLimit  int    `json:"rate_limit"`
	SecretMask string `json:"secret_mask"`
	RotatedAt  string `json:"rotated_at,omitempty"`
}

// CreateSourceReq 新建源
type CreateSourceReq struct {
	System    string `json:"system"`
	Instance  string `json:"instance"`
	Verify    string `json:"verify"` // token | hmac-sha256（缺省 hmac-sha256）
	RateLimit int    `json:"rate_limit"`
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

// PrefDTO 用户订阅偏好视图（缺行=全收，前端按未配置渲染）
type PrefDTO struct {
	System      string   `json:"system"`
	Enabled     bool     `json:"enabled"`
	MutedTypes  []string `json:"muted_types"`
	MutedScopes []string `json:"muted_scopes"`
	UpdatedAt   string   `json:"updated_at,omitempty"`
}

// SetPrefReq 写偏好（muted 列表整表替换；值含逗号会自动拆开）
type SetPrefReq struct {
	Enabled     bool     `json:"enabled"`
	MutedTypes  []string `json:"muted_types"`
	MutedScopes []string `json:"muted_scopes"`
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

	// ── 管理端 ──
	ListSources(ctx context.Context, tenantID int64) ([]SourceDTO, error)
	CreateSource(ctx context.Context, tenantID int64, operatorID string, req CreateSourceReq) (*SourceSecretResp, error)
	RotateSecret(ctx context.Context, tenantID int64, operatorID, system string) (*SourceSecretResp, error)
	SetSourceEnabled(ctx context.Context, tenantID int64, operatorID, system string, enabled bool) error
	TestEvent(ctx context.Context, tenantID int64, operatorID, system string) (*IngestResult, error)
	SourceStats(ctx context.Context, tenantID int64, system string) (*SourceStats, error)

	// ── 用户端（自助绑定） ──
	ListIdentities(ctx context.Context, tenantID int64, userID string) ([]IdentityDTO, error)
	BindIdentity(ctx context.Context, tenantID int64, userID string, req BindReq) (*IdentityDTO, error)
	UnbindIdentity(ctx context.Context, tenantID int64, userID, system string) error

	// ── 订阅偏好（用户自助）──
	ListPrefs(ctx context.Context, tenantID int64, userID string) ([]PrefDTO, error)
	SetPref(ctx context.Context, tenantID int64, userID, system string, req SetPrefReq) (*PrefDTO, error)
	// ── 未绑定明细（管理端）──
	ListUnbound(ctx context.Context, tenantID int64, system string, limit int) ([]UnboundDTO, error)
}
