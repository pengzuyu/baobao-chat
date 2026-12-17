package integrationrepo

import (
	"context"
	"sort"
	"sync"
	"time"
)

// Memory 内存实现（单测与无 PG 启动兜底）
type Memory struct {
	mu           sync.RWMutex
	srcSeq       int64
	sources      map[int64]map[string]*Source    // tenant → system → 源
	idents       map[string]map[string]*Identity // "tenant|system" → externalID → 映射
	identsByUser map[string]map[string]*Identity // "tenant|userID" → system → 映射
	events       map[string]*Event               // "tenant|system|eventID" → 行
}

var _ Repo = (*Memory)(nil)

// NewMemory 构造
func NewMemory() *Memory {
	return &Memory{
		sources:      map[int64]map[string]*Source{},
		idents:       map[string]map[string]*Identity{},
		identsByUser: map[string]map[string]*Identity{},
		events:       map[string]*Event{},
	}
}

func tenantKey(tenantID int64, a string) string {
	return itoa(tenantID) + "|" + a
}

func itoa(v int64) string {
	if v == 0 {
		return "0"
	}
	neg := v < 0
	if neg {
		v = -v
	}
	var b []byte
	for v > 0 {
		b = append([]byte{byte('0' + v%10)}, b...)
		v /= 10
	}
	if neg {
		return "-" + string(b)
	}
	return string(b)
}

func cloneSource(s *Source) *Source       { c := *s; return &c }
func cloneIdentity(i *Identity) *Identity { c := *i; return &c }

// ── 源 ──

// GetSource 取源
func (m *Memory) GetSource(_ context.Context, tenantID int64, system string) (*Source, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if s, ok := m.sources[tenantID][system]; ok {
		return cloneSource(s), nil
	}
	return nil, ErrNotFound
}

// ListSources 列源（按 system 升序）
func (m *Memory) ListSources(_ context.Context, tenantID int64) ([]Source, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Source{}
	for _, s := range m.sources[tenantID] {
		out = append(out, *cloneSource(s))
	}
	sort.Slice(out, func(i, j int) bool { return out[i].System < out[j].System })
	return out, nil
}

// UpsertSource 覆盖创建/更新
func (m *Memory) UpsertSource(_ context.Context, s *Source) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	bySys := m.sources[s.TenantID]
	if bySys == nil {
		bySys = map[string]*Source{}
		m.sources[s.TenantID] = bySys
	}
	now := time.Now().UTC()
	if old, ok := bySys[s.System]; ok {
		s.ID = old.ID
		s.CreatedAt = old.CreatedAt
	} else {
		m.srcSeq++
		s.ID = m.srcSeq
		s.CreatedAt = now
	}
	s.UpdatedAt = now
	bySys[s.System] = cloneSource(s)
	return nil
}

// RotateSecret 轮换（旧值保留供 24h 双活）
func (m *Memory) RotateSecret(_ context.Context, tenantID int64, system, secretHash, secretEnc string, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sources[tenantID][system]
	if !ok {
		return ErrNotFound
	}
	s.PrevSecretHash, s.PrevSecretEnc = s.SecretHash, s.SecretEnc
	s.SecretHash, s.SecretEnc = secretHash, secretEnc
	s.RotatedAt = &at
	s.UpdatedAt = at
	return nil
}

// SetSourceEnabled 启停
func (m *Memory) SetSourceEnabled(_ context.Context, tenantID int64, system string, enabled bool) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sources[tenantID][system]
	if !ok {
		return ErrNotFound
	}
	s.Enabled = enabled
	s.UpdatedAt = time.Now().UTC()
	return nil
}

// ── 身份映射 ──

// GetIdentityByExternal 按外部账号查
func (m *Memory) GetIdentityByExternal(_ context.Context, tenantID int64, system, externalID string) (*Identity, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if id, ok := m.idents[tenantKey(tenantID, system)][externalID]; ok {
		return cloneIdentity(id), nil
	}
	return nil, ErrNotFound
}

// GetIdentityByName 按上游用户名查（@ 提及场景）
func (m *Memory) GetIdentityByName(_ context.Context, tenantID int64, system, name string) (*Identity, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	for _, id := range m.idents[tenantKey(tenantID, system)] {
		if id.ExternalName == name {
			return cloneIdentity(id), nil
		}
	}
	return nil, ErrNotFound
}

// ListIdentities 列某人的全部绑定
func (m *Memory) ListIdentities(_ context.Context, tenantID int64, userID string) ([]Identity, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Identity{}
	for _, id := range m.identsByUser[tenantKey(tenantID, userID)] {
		out = append(out, *cloneIdentity(id))
	}
	sort.Slice(out, func(i, j int) bool { return out[i].System < out[j].System })
	return out, nil
}

// UpsertIdentity 一人一系统一条；外部 id 被他人占用返回 ErrConflict
func (m *Memory) UpsertIdentity(_ context.Context, id *Identity) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	key := tenantKey(id.TenantID, id.System)
	byExt := m.idents[key]
	if byExt == nil {
		byExt = map[string]*Identity{}
		m.idents[key] = byExt
	}
	if other, ok := byExt[id.ExternalID]; ok && other.UserID != id.UserID {
		return ErrConflict
	}
	byUser := m.identsByUser[tenantKey(id.TenantID, id.UserID)]
	if byUser == nil {
		byUser = map[string]*Identity{}
		m.identsByUser[tenantKey(id.TenantID, id.UserID)] = byUser
	}
	now := time.Now().UTC()
	if old, ok := byUser[id.System]; ok {
		delete(byExt, old.ExternalID)
		id.CreatedAt = old.CreatedAt
	} else {
		id.CreatedAt = now
	}
	id.VerifiedAt, id.UpdatedAt = now, now
	byExt[id.ExternalID] = cloneIdentity(id)
	byUser[id.System] = cloneIdentity(id)
	return nil
}

// DeleteIdentity 解绑
func (m *Memory) DeleteIdentity(_ context.Context, tenantID int64, userID, system string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	byUser := m.identsByUser[tenantKey(tenantID, userID)]
	if byUser == nil {
		return nil
	}
	if old, ok := byUser[system]; ok {
		delete(m.idents[tenantKey(tenantID, system)], old.ExternalID)
		delete(byUser, system)
	}
	return nil
}

// ── 事件 ──

func eventKey(tenantID int64, system, eventID string) string {
	return itoa(tenantID) + "|" + system + "|" + eventID
}

// ClaimEvent 幂等插入
func (m *Memory) ClaimEvent(_ context.Context, e *Event) (bool, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	k := eventKey(e.TenantID, e.SourceSystem, e.EventID)
	if _, ok := m.events[k]; ok {
		return false, nil
	}
	if e.ReceivedAt.IsZero() {
		e.ReceivedAt = time.Now().UTC()
	}
	m.events[k] = &Event{
		TenantID: e.TenantID, SourceSystem: e.SourceSystem, EventID: e.EventID,
		Type: e.Type, Scope: e.Scope, ReceivedAt: e.ReceivedAt,
	}
	return true, nil
}

// BumpEventStats 累加投递计数
func (m *Memory) BumpEventStats(_ context.Context, tenantID int64, system, eventID string, delivered, unbound, muted int) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if e, ok := m.events[eventKey(tenantID, system, eventID)]; ok {
		e.Delivered += delivered
		e.DroppedUnbound += unbound
		e.DroppedMuted += muted
	}
	return nil
}

// Stats 近 7 天统计
func (m *Memory) Stats(_ context.Context, tenantID int64, system string) (*Stats, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	cutoff := time.Now().UTC().Add(-7 * 24 * time.Hour)
	out := &Stats{}
	for _, e := range m.events {
		if e.TenantID != tenantID || e.SourceSystem != system || e.ReceivedAt.Before(cutoff) {
			continue
		}
		out.Events++
		out.Delivered += e.Delivered
		out.DroppedUnbound += e.DroppedUnbound
		out.DroppedMuted += e.DroppedMuted
	}
	return out, nil
}

// ListEvents 最近事件（管理端排障；limit ≤200）
func (m *Memory) ListEvents(_ context.Context, tenantID int64, system string, limit int) ([]Event, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Event{}
	for _, e := range m.events {
		if e.TenantID != tenantID || e.SourceSystem != system {
			continue
		}
		out = append(out, *e)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ReceivedAt.After(out[j].ReceivedAt) })
	if limit > 0 && len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}

// PurgeEvents 清理窗口外幂等行（ingest 低频调用）
func (m *Memory) PurgeEvents(_ context.Context, before time.Time) (int64, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	var n int64
	for k, e := range m.events {
		if e.ReceivedAt.Before(before) {
			delete(m.events, k)
			n++
		}
	}
	return n, nil
}
