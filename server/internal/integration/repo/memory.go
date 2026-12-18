package integrationrepo

import (
	"context"
	"sort"
	"strings"
	"sync"
	"time"
)

type prefKey struct {
	tenantID       int64
	userID, system string
	sourceID       int64
}

// Memory 内存实现（单测与无 PG 启动兜底）
type Memory struct {
	mu           sync.RWMutex
	srcSeq       int64
	sources      map[int64]map[int64]*Source     // tenant → 源 id → 源（同系统可多条）
	idents       map[string]map[string]*Identity // "tenant|system" → externalID → 映射
	identsByUser map[string]map[string]*Identity // "tenant|userID" → system → 映射
	events       map[string]*Event               // "tenant|sourceID|eventID" → 行
	prefs        map[prefKey]*Pref               // 订阅偏好
	unbound      map[string]*Unbound             // "tenant|system|externalID" → 未绑定登记
	subs         map[string]bool                 // "tenant|sourceID|userID" → 已订阅
	grants       map[int64]*AudienceGrant        // grant id → 受众邀请状态（0017）
	grantByRef   map[string]*AudienceGrant       // "tenant|source|kind|ref" → grant
	grantSeq     int64
}

var _ Repo = (*Memory)(nil)

// NewMemory 构造
func NewMemory() *Memory {
	return &Memory{
		sources:      map[int64]map[int64]*Source{},
		idents:       map[string]map[string]*Identity{},
		identsByUser: map[string]map[string]*Identity{},
		events:       map[string]*Event{},
		prefs:        map[prefKey]*Pref{},
		unbound:      map[string]*Unbound{},
		subs:         map[string]bool{},
		grants:       map[int64]*AudienceGrant{},
		grantByRef:   map[string]*AudienceGrant{},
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

func clonePref(p *Pref) *Pref {
	c := *p
	c.MutedTypes = append([]string(nil), p.MutedTypes...)
	c.MutedScopes = append([]string(nil), p.MutedScopes...)
	if p.TypeStates != nil {
		c.TypeStates = make(map[string]string, len(p.TypeStates))
		for k, v := range p.TypeStates {
			c.TypeStates[k] = v
		}
	}
	return &c
}

func cloneSource(s *Source) *Source {
	c := *s
	c.AudienceRefs = append([]string(nil), s.AudienceRefs...)
	return &c
}
func cloneIdentity(i *Identity) *Identity { c := *i; return &c }

// ── 源 ──

// ListSourcesBySystem 同系统下的全部连接（入站按 secret 逐条比）
func (m *Memory) ListSourcesBySystem(_ context.Context, tenantID int64, system string) ([]Source, error) {
	system = strings.ToLower(strings.TrimSpace(system))
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Source{}
	for _, s := range m.sources[tenantID] {
		if s.System == system {
			out = append(out, *cloneSource(s))
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].UpstreamScope != out[j].UpstreamScope {
			return out[i].UpstreamScope < out[j].UpstreamScope
		}
		return out[i].ID < out[j].ID
	})
	return out, nil
}

// GetSourceByID 按 id 取连接
func (m *Memory) GetSourceByID(_ context.Context, tenantID int64, id int64) (*Source, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if s, ok := m.sources[tenantID][id]; ok {
		return cloneSource(s), nil
	}
	return nil, ErrNotFound
}

// ListSources 列源（按 system、上游范围、id 升序）
func (m *Memory) ListSources(_ context.Context, tenantID int64) ([]Source, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Source{}
	for _, s := range m.sources[tenantID] {
		out = append(out, *cloneSource(s))
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].System != out[j].System {
			return out[i].System < out[j].System
		}
		if out[i].UpstreamScope != out[j].UpstreamScope {
			return out[i].UpstreamScope < out[j].UpstreamScope
		}
		return out[i].ID < out[j].ID
	})
	return out, nil
}

// UpsertSource 覆盖创建/更新（键 = system + 上游范围 + 创建者）
func (m *Memory) UpsertSource(_ context.Context, s *Source) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	byID := m.sources[s.TenantID]
	if byID == nil {
		byID = map[int64]*Source{}
		m.sources[s.TenantID] = byID
	}
	now := time.Now().UTC()
	for _, old := range byID {
		if old.System == s.System && old.Name == s.Name && old.CreatorUID == s.CreatorUID {
			s.ID, s.CreatedAt = old.ID, old.CreatedAt
			break
		}
	}
	if s.ID == 0 {
		m.srcSeq++
		s.ID = m.srcSeq
		s.CreatedAt = now
	}
	if s.AudienceMode == "" {
		s.AudienceMode = AudienceAll
	}
	s.UpdatedAt = now
	byID[s.ID] = cloneSource(s)
	return nil
}

// UpdateSourceAudience 创建者维护受众
func (m *Memory) UpdateSourceAudience(_ context.Context, tenantID int64, id int64, mode string, refs []string, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sources[tenantID][id]
	if !ok {
		return ErrNotFound
	}
	s.AudienceMode, s.AudienceRefs = mode, append([]string(nil), refs...)
	s.UpdatedAt = at
	return nil
}

// RotateSecret 轮换（旧值保留供 24h 双活）
func (m *Memory) RotateSecret(_ context.Context, tenantID int64, id int64, secretHash, secretPrefix, secretEnc string, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sources[tenantID][id]
	if !ok {
		return ErrNotFound
	}
	s.PrevSecretHash, s.PrevSecretEnc = s.SecretHash, s.SecretEnc
	s.SecretHash, s.SecretEnc, s.SecretPrefix = secretHash, secretEnc, secretPrefix
	s.RotatedAt = &at
	s.UpdatedAt = at
	return nil
}

// SetSourceEnabled 启停
// RenameSource 改显示名：同系统同创建者下已有同名 → ErrConflict；行不存在 → ErrNotFound
func (m *Memory) RenameSource(_ context.Context, tenantID int64, id int64, name string, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	cur, ok := m.sources[tenantID][id]
	if !ok {
		return ErrNotFound
	}
	for _, o := range m.sources[tenantID] {
		if o.ID != id && o.System == cur.System && o.CreatorUID == cur.CreatorUID && o.Name == name {
			return ErrConflict
		}
	}
	c := cloneSource(cur)
	c.Name, c.UpdatedAt = name, at
	m.sources[tenantID][id] = c
	return nil
}

func (m *Memory) SetSourceEnabled(_ context.Context, tenantID int64, id int64, enabled bool) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sources[tenantID][id]
	if !ok {
		return ErrNotFound
	}
	s.Enabled = enabled
	s.UpdatedAt = time.Now().UTC()
	return nil
}

// DeleteSource 删除连接及关联（同一写锁内清完，不留孤儿）
func (m *Memory) DeleteSource(_ context.Context, tenantID int64, id int64) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if _, ok := m.sources[tenantID][id]; !ok {
		return ErrNotFound
	}
	delete(m.sources[tenantID], id)
	for k := range m.events {
		if strings.HasPrefix(k, itoa(tenantID)+"|"+itoa(id)+"|") {
			delete(m.events, k)
		}
	}
	for k := range m.prefs {
		if k.tenantID == tenantID && k.sourceID == id {
			delete(m.prefs, k)
		}
	}
	for k := range m.subs {
		if strings.HasPrefix(k, itoa(tenantID)+"|"+itoa(id)+"|") {
			delete(m.subs, k)
		}
	}
	prefix := itoa(tenantID) + "|" + itoa(id) + "|"
	for k, g := range m.grantByRef {
		if strings.HasPrefix(k, prefix) {
			delete(m.grants, g.ID)
			delete(m.grantByRef, k)
		}
	}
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

func eventKey(tenantID, sourceID int64, eventID string) string {
	return itoa(tenantID) + "|" + itoa(sourceID) + "|" + eventID
}

// ClaimEvent 幂等插入
func (m *Memory) ClaimEvent(_ context.Context, e *Event) (bool, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	k := eventKey(e.TenantID, e.SourceID, e.EventID)
	if _, ok := m.events[k]; ok {
		return false, nil
	}
	if e.ReceivedAt.IsZero() {
		e.ReceivedAt = time.Now().UTC()
	}
	m.events[k] = &Event{
		TenantID: e.TenantID, SourceID: e.SourceID, SourceSystem: e.SourceSystem, EventID: e.EventID,
		Type: e.Type, Scope: e.Scope, ReceivedAt: e.ReceivedAt,
	}
	return true, nil
}

// BumpEventStats 累加投递计数
func (m *Memory) BumpEventStats(_ context.Context, tenantID, sourceID int64, eventID string, delivered, unbound, muted int) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if e, ok := m.events[eventKey(tenantID, sourceID, eventID)]; ok {
		e.Delivered += delivered
		e.DroppedUnbound += unbound
		e.DroppedMuted += muted
	}
	return nil
}

// Stats 近 7 天统计
func (m *Memory) Stats(_ context.Context, tenantID, sourceID int64) (*Stats, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	cutoff := time.Now().UTC().Add(-7 * 24 * time.Hour)
	out := &Stats{}
	for _, e := range m.events {
		if e.TenantID != tenantID || e.SourceID != sourceID || e.ReceivedAt.Before(cutoff) {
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
func (m *Memory) ListEvents(_ context.Context, tenantID, sourceID int64, limit int) ([]Event, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Event{}
	for _, e := range m.events {
		if e.TenantID != tenantID || e.SourceID != sourceID {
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

// ── 订阅偏好 ──

// GetPref 取系统偏好。
func (m *Memory) GetPref(ctx context.Context, tenantID int64, userID, system string) (*Pref, error) {
	return m.GetEffectivePref(ctx, tenantID, userID, system, 0)
}

// GetEffectivePref 优先取连接偏好，缺行继承系统偏好。
func (m *Memory) GetEffectivePref(_ context.Context, tenantID int64, userID, system string, sourceID int64) (*Pref, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	if p, ok := m.prefs[prefKey{tenantID, userID, system, sourceID}]; ok {
		return clonePref(p), nil
	}
	if p, ok := m.prefs[prefKey{tenantID, userID, system, 0}]; ok {
		return clonePref(p), nil
	}
	return nil, ErrNotFound
}

// ListPrefs 列本人全部偏好（系统行在前）
func (m *Memory) ListPrefs(_ context.Context, tenantID int64, userID string) ([]Pref, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []Pref{}
	for _, p := range m.prefs {
		if p.TenantID == tenantID && p.UserID == userID {
			out = append(out, *clonePref(p))
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].SourceID != out[j].SourceID {
			return out[i].SourceID < out[j].SourceID
		}
		return out[i].System < out[j].System
	})
	return out, nil
}

// UpsertPref 写入偏好（覆盖式；muted 列表整表替换）
func (m *Memory) UpsertPref(_ context.Context, p *Pref) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if p.UpdatedAt.IsZero() {
		p.UpdatedAt = time.Now().UTC()
	}
	m.prefs[prefKey{p.TenantID, p.UserID, p.System, p.SourceID}] = clonePref(p)
	return nil
}

// ── 未绑定账号登记 ──

// BumpUnbound 累加登记（同一外部 id 多次命中累加 hits，首次时间保留）
func (m *Memory) BumpUnbound(_ context.Context, tenantID int64, system string, rows []Unbound, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	for _, r := range rows {
		k := tenantKey(tenantID, system+"|"+r.ExternalID)
		cur, ok := m.unbound[k]
		if !ok {
			cp := r
			cp.FirstSeenAt, cp.LastSeenAt = at, at
			if cp.Hits == 0 {
				cp.Hits = 1
			}
			m.unbound[k] = &cp
			continue
		}
		add := r.Hits
		if add <= 0 {
			add = 1
		}
		cur.Hits += add
		cur.LastSeenAt = at
		if r.Username != "" {
			cur.Username = r.Username
		}
	}
	return nil
}

// ListUnbound 按最近命中倒序列「还没绑的人」
func (m *Memory) ListUnbound(_ context.Context, tenantID int64, system string, limit int) ([]Unbound, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	prefix := tenantKey(tenantID, system+"|")
	out := []Unbound{}
	for k, r := range m.unbound {
		if !strings.HasPrefix(k, prefix) {
			continue
		}
		out = append(out, *r)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].LastSeenAt.After(out[j].LastSeenAt) })
	if limit > 0 && len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}

// ClearUnbound 删除登记（绑定成功后调用）
func (m *Memory) ClearUnbound(_ context.Context, tenantID int64, system, externalID string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.unbound, tenantKey(tenantID, system+"|"+externalID))
	return nil
}

// ── 订阅（0017）──

func subKey(tenantID, sourceID int64, userID string) string {
	return itoa(tenantID) + "|" + itoa(sourceID) + "|" + userID
}

// SetSubscribable 开放/关闭订阅
func (m *Memory) SetSubscribable(_ context.Context, tenantID, sourceID int64, open bool) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	s, ok := m.sources[tenantID][sourceID]
	if !ok {
		return ErrNotFound
	}
	s.Subscribable = open
	return nil
}

// Subscribe 订阅（幂等）
func (m *Memory) Subscribe(_ context.Context, tenantID, sourceID int64, userID string, _ time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.subs[subKey(tenantID, sourceID, userID)] = true
	return nil
}

// Unsubscribe 退订（幂等）
func (m *Memory) Unsubscribe(_ context.Context, tenantID, sourceID int64, userID string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	delete(m.subs, subKey(tenantID, sourceID, userID))
	return nil
}

// ListSubscribers 该连接的全部订阅者
func (m *Memory) ListSubscribers(_ context.Context, tenantID, sourceID int64) ([]string, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []string{}
	for k := range m.subs {
		parts := strings.Split(k, "|")
		if len(parts) != 3 || parts[0] != itoa(tenantID) || parts[1] != itoa(sourceID) {
			continue
		}
		out = append(out, parts[2])
	}
	sort.Strings(out)
	return out, nil
}

// ListSubscriptionsOf 我订阅的连接 id
func (m *Memory) ListSubscriptionsOf(_ context.Context, tenantID int64, userID string) ([]int64, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []int64{}
	for k := range m.subs {
		parts := strings.Split(k, "|")
		if len(parts) != 3 || parts[0] != itoa(tenantID) || parts[2] != userID {
			continue
		}
		out = append(out, parseInt64(parts[1]))
	}
	sort.Slice(out, func(i, j int) bool { return out[i] < out[j] })
	return out, nil
}

func parseInt64(s string) int64 {
	var v int64
	for _, c := range s {
		if c < '0' || c > '9' {
			return 0
		}
		v = v*10 + int64(c-'0')
	}
	return v
}

func grantKey(tenantID, sourceID int64, kind, ref string) string {
	return itoa(tenantID) + "|" + itoa(sourceID) + "|" + kind + "|" + ref
}

// UpsertAudienceGrant 按 (tenant, source, kind, ref) 建行（已存在只刷新时间）
func (m *Memory) UpsertAudienceGrant(_ context.Context, g *AudienceGrant) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	if g.State == "" {
		g.State = GrantPending
	}
	now := time.Now().UTC()
	k := grantKey(g.TenantID, g.SourceID, g.Kind, g.Ref)
	if cur, ok := m.grantByRef[k]; ok {
		cur.UpdatedAt = now
		g.ID, g.State, g.CreatedAt = cur.ID, cur.State, cur.CreatedAt
		return nil
	}
	m.grantSeq++
	g.ID, g.CreatedAt, g.UpdatedAt = m.grantSeq, now, now
	c := *g
	m.grants[g.ID] = &c
	m.grantByRef[k] = &c
	return nil
}

// DeleteAudienceGrant 受众被移除时删行
func (m *Memory) DeleteAudienceGrant(_ context.Context, tenantID, sourceID int64, kind, ref string) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	k := grantKey(tenantID, sourceID, kind, ref)
	if cur, ok := m.grantByRef[k]; ok {
		delete(m.grants, cur.ID)
		delete(m.grantByRef, k)
	}
	return nil
}

// ListAudienceGrants 该连接的全部受众状态
func (m *Memory) ListAudienceGrants(_ context.Context, tenantID, sourceID int64) ([]AudienceGrant, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []AudienceGrant{}
	for _, g := range m.grants {
		if g.TenantID == tenantID && g.SourceID == sourceID {
			out = append(out, *g)
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Kind != out[j].Kind {
			return out[i].Kind < out[j].Kind
		}
		return out[i].Ref < out[j].Ref
	})
	return out, nil
}

// GetAudienceGrant 按 id 取
func (m *Memory) GetAudienceGrant(_ context.Context, tenantID, id int64) (*AudienceGrant, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	g, ok := m.grants[id]
	if !ok || g.TenantID != tenantID {
		return nil, ErrNotFound
	}
	c := *g
	return &c, nil
}

// SetGrantState 接受/拒绝
func (m *Memory) SetGrantState(_ context.Context, tenantID, id int64, state, responderID string, at time.Time) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	g, ok := m.grants[id]
	if !ok || g.TenantID != tenantID {
		return ErrNotFound
	}
	g.State, g.RespondedBy, g.RespondedAt, g.UpdatedAt = state, responderID, &at, at
	return nil
}

// ListAudienceGrantsOfTenant 全租户受众状态
func (m *Memory) ListAudienceGrantsOfTenant(_ context.Context, tenantID int64) ([]AudienceGrant, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []AudienceGrant{}
	for _, g := range m.grants {
		if g.TenantID == tenantID {
			out = append(out, *g)
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out, nil
}

// ListPendingGrants 全租户待处理邀请
func (m *Memory) ListPendingGrants(_ context.Context, tenantID int64, limit int) ([]AudienceGrant, error) {
	m.mu.RLock()
	defer m.mu.RUnlock()
	out := []AudienceGrant{}
	for _, g := range m.grants {
		if g.TenantID == tenantID && g.State == GrantPending {
			out = append(out, *g)
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].CreatedAt.Before(out[j].CreatedAt) })
	if limit > 0 && len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}
