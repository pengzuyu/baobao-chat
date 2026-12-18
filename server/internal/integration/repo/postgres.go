// PG 实现（表见 migrations/0011_integration.sql；D54）。
package integrationrepo

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

// Postgres PG 仓储
type Postgres struct{ pool *pgxpool.Pool }

var _ Repo = (*Postgres)(nil)

// NewPostgres 构造
func NewPostgres(pool *pgxpool.Pool) Repo { return &Postgres{pool: pool} }

const srcCols = `id, tenant_id, system, name, instance, upstream_scope, COALESCE(creator_uid::text,''),
	audience_mode, audience_refs, subscribable, verify, secret_hash, secret_enc, secret_prefix,
	prev_secret_hash, prev_secret_enc, rotated_at, enabled, rate_limit, cursor, created_at, updated_at`

func scanSource(row pgx.Row) (*Source, error) {
	var (
		s    Source
		refs []byte
	)
	if err := row.Scan(&s.ID, &s.TenantID, &s.System, &s.Name, &s.Instance, &s.UpstreamScope, &s.CreatorUID,
		&s.AudienceMode, &refs, &s.Subscribable, &s.Verify, &s.SecretHash, &s.SecretEnc, &s.SecretPrefix,
		&s.PrevSecretHash, &s.PrevSecretEnc, &s.RotatedAt, &s.Enabled, &s.RateLimit, &s.Cursor,
		&s.CreatedAt, &s.UpdatedAt); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	_ = json.Unmarshal(refs, &s.AudienceRefs)
	if s.AudienceMode == "" {
		s.AudienceMode = AudienceAll
	}
	return &s, nil
}

// ListSourcesBySystem 同系统下的全部连接（入站按 secret 逐条比对；顺序固定便于复现）
func (p *Postgres) ListSourcesBySystem(ctx context.Context, tenantID int64, system string) ([]Source, error) {
	system = strings.ToLower(strings.TrimSpace(system))
	rows, err := p.pool.Query(ctx, `SELECT `+srcCols+` FROM public.integration_sources
		WHERE tenant_id=$1 AND system=$2 ORDER BY upstream_scope, id`, tenantID, system)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Source{}
	for rows.Next() {
		s, err := scanSource(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *s)
	}
	return out, rows.Err()
}

// GetSourceByID 按 id 取连接
func (p *Postgres) GetSourceByID(ctx context.Context, tenantID int64, id int64) (*Source, error) {
	return scanSource(p.pool.QueryRow(ctx,
		`SELECT `+srcCols+` FROM public.integration_sources WHERE tenant_id=$1 AND id=$2`, tenantID, id))
}

// ListSources 列源
func (p *Postgres) ListSources(ctx context.Context, tenantID int64) ([]Source, error) {
	rows, err := p.pool.Query(ctx,
		`SELECT `+srcCols+` FROM public.integration_sources WHERE tenant_id=$1 ORDER BY system`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Source{}
	for rows.Next() {
		s, err := scanSource(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *s)
	}
	return out, rows.Err()
}

// UpsertSource 覆盖创建/更新
func (p *Postgres) UpsertSource(ctx context.Context, s *Source) error {
	if s.RateLimit <= 0 {
		s.RateLimit = 20
	}
	if s.Verify == "" {
		s.Verify = VerifyHMAC
	}
	if s.AudienceMode == "" {
		s.AudienceMode = AudienceAll
	}
	refs := s.AudienceRefs
	if refs == nil {
		refs = []string{}
	}
	now := time.Now().UTC()
	if s.Name == "" {
		// 0019 起名字是唯一键维度：没给就回落 system · scope，保持与存量回填同一口径
		s.Name = s.Label()
	}
	row := p.pool.QueryRow(ctx, `
		INSERT INTO public.integration_sources
			(tenant_id, system, name, instance, upstream_scope, creator_uid, audience_mode, audience_refs,
			 subscribable, verify, secret_hash, secret_enc, secret_prefix, enabled, rate_limit, created_at, updated_at)
		VALUES ($1,$2,$3,$4,$5,NULLIF($6,'')::uuid,$7,$8::jsonb,$9,$10,$11,$12,$13,$14,$15,$16,$16)
		ON CONFLICT (tenant_id, system, name,
		             COALESCE(creator_uid, '00000000-0000-0000-0000-000000000000'::uuid)) DO UPDATE SET
			instance=EXCLUDED.instance, upstream_scope=EXCLUDED.upstream_scope,
			audience_mode=EXCLUDED.audience_mode, audience_refs=EXCLUDED.audience_refs,
			subscribable=EXCLUDED.subscribable,
			verify=EXCLUDED.verify,
			secret_hash=CASE WHEN EXCLUDED.secret_hash='' THEN public.integration_sources.secret_hash ELSE EXCLUDED.secret_hash END,
			secret_enc=CASE WHEN EXCLUDED.secret_enc='' THEN public.integration_sources.secret_enc ELSE EXCLUDED.secret_enc END,
			secret_prefix=CASE WHEN EXCLUDED.secret_prefix='' THEN public.integration_sources.secret_prefix ELSE EXCLUDED.secret_prefix END,
			enabled=EXCLUDED.enabled, rate_limit=EXCLUDED.rate_limit, updated_at=EXCLUDED.updated_at
		RETURNING id, created_at, secret_hash, secret_enc, secret_prefix`,
		s.TenantID, s.System, s.Name, s.Instance, s.UpstreamScope, s.CreatorUID, s.AudienceMode,
		jsonOf(refs), s.Subscribable, s.Verify, s.SecretHash, s.SecretEnc, s.SecretPrefix, s.Enabled, s.RateLimit, now)
	return row.Scan(&s.ID, &s.CreatedAt, &s.SecretHash, &s.SecretEnc, &s.SecretPrefix)
}

// jsonOf 字符串组 → jsonb 文本（受众参考；nil 幂等于空组）
func jsonOf(items []string) string {
	if items == nil {
		items = []string{}
	}
	b, _ := json.Marshal(items)
	return string(b)
}

// RenameSource 改显示名：撞唯一键（同系统同创建者已有同名）→ ErrConflict；行不存在 → ErrNotFound
func (p *Postgres) RenameSource(ctx context.Context, tenantID int64, id int64, name string, at time.Time) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE public.integration_sources SET name=$3, updated_at=$4 WHERE tenant_id=$1 AND id=$2`,
		tenantID, id, name, at)
	if err != nil {
		var pgErr *pgconn.PgError
		if errors.As(err, &pgErr) && pgErr.Code == "23505" {
			return ErrConflict
		}
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// UpdateSourceAudience 创建者维护受众
func (p *Postgres) UpdateSourceAudience(ctx context.Context, tenantID int64, id int64, mode string, refs []string, at time.Time) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE public.integration_sources SET audience_mode=$3, audience_refs=$4::jsonb, updated_at=$5
		 WHERE tenant_id=$1 AND id=$2`, tenantID, id, mode, jsonOf(refs), at)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// RotateSecret 轮换（旧值保留供 24h 双活）
func (p *Postgres) RotateSecret(ctx context.Context, tenantID int64, id int64, secretHash, secretPrefix, secretEnc string, at time.Time) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE public.integration_sources
		   SET prev_secret_hash=secret_hash, prev_secret_enc=secret_enc,
		       secret_hash=$3, secret_prefix=$4, secret_enc=$5, rotated_at=$6, updated_at=$6
		 WHERE tenant_id=$1 AND id=$2`, tenantID, id, secretHash, secretPrefix, secretEnc, at)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// SetSourceEnabled 启停
func (p *Postgres) SetSourceEnabled(ctx context.Context, tenantID int64, id int64, enabled bool) error {
	tag, err := p.pool.Exec(ctx,
		`UPDATE public.integration_sources SET enabled=$3, updated_at=now() WHERE tenant_id=$1 AND id=$2`,
		tenantID, id, enabled)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// DeleteSource 删除连接及关联（单事务：先锁主行，再按 tenant+source 清关联，删主行）
func (p *Postgres) DeleteSource(ctx context.Context, tenantID int64, id int64) error {
	tx, err := p.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer tx.Rollback(ctx) //nolint:errcheck
	tag, err := tx.Exec(ctx, `DELETE FROM public.integration_sources WHERE tenant_id=$1 AND id=$2`, tenantID, id)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	for _, table := range []string{"integration_subscriptions", "integration_audience_grants", "integration_prefs", "integration_events"} {
		if _, err := tx.Exec(ctx, `DELETE FROM public.`+table+` WHERE tenant_id=$1 AND source_id=$2`, tenantID, id); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

const identCols = `tenant_id, user_id::text, system, external_id, external_name, verified_at, created_at, updated_at`

func scanIdentity(row pgx.Row) (*Identity, error) {
	var i Identity
	if err := row.Scan(&i.TenantID, &i.UserID, &i.System, &i.ExternalID, &i.ExternalName,
		&i.VerifiedAt, &i.CreatedAt, &i.UpdatedAt); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	return &i, nil
}

// GetIdentityByExternal 按外部账号查
func (p *Postgres) GetIdentityByExternal(ctx context.Context, tenantID int64, system, externalID string) (*Identity, error) {
	return scanIdentity(p.pool.QueryRow(ctx,
		`SELECT `+identCols+` FROM public.integration_identities
		  WHERE tenant_id=$1 AND system=$2 AND external_id=$3`, tenantID, system, externalID))
}

// GetIdentityByName 按上游用户名查（@ 提及场景）
func (p *Postgres) GetIdentityByName(ctx context.Context, tenantID int64, system, name string) (*Identity, error) {
	return scanIdentity(p.pool.QueryRow(ctx,
		`SELECT `+identCols+` FROM public.integration_identities
		  WHERE tenant_id=$1 AND system=$2 AND external_name=$3 LIMIT 1`, tenantID, system, name))
}

// ListIdentities 列某人的全部绑定
func (p *Postgres) ListIdentities(ctx context.Context, tenantID int64, userID string) ([]Identity, error) {
	rows, err := p.pool.Query(ctx,
		`SELECT `+identCols+` FROM public.integration_identities
		  WHERE tenant_id=$1 AND user_id=$2::uuid ORDER BY system`, tenantID, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Identity{}
	for rows.Next() {
		i, err := scanIdentity(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *i)
	}
	return out, rows.Err()
}

// UpsertIdentity 一人一系统一条；外部 id 被他人占用返回 ErrConflict
func (p *Postgres) UpsertIdentity(ctx context.Context, id *Identity) error {
	now := time.Now().UTC()
	row := p.pool.QueryRow(ctx, `
		INSERT INTO public.integration_identities
			(tenant_id, user_id, system, external_id, external_name, verified_at, created_at, updated_at)
		VALUES ($1,$2::uuid,$3,$4,$5,$6,$6,$6)
		ON CONFLICT (tenant_id, system, user_id) DO UPDATE SET
			external_id=EXCLUDED.external_id, external_name=EXCLUDED.external_name,
			verified_at=EXCLUDED.verified_at, updated_at=EXCLUDED.updated_at
		RETURNING created_at`,
		id.TenantID, id.UserID, id.System, id.ExternalID, id.ExternalName, now)
	if err := row.Scan(&id.CreatedAt); err != nil {
		var pgErr *pgconn.PgError
		if errors.As(err, &pgErr) && pgErr.Code == "23505" {
			return ErrConflict
		}
		return err
	}
	id.VerifiedAt, id.UpdatedAt = now, now
	return nil
}

// DeleteIdentity 解绑
func (p *Postgres) DeleteIdentity(ctx context.Context, tenantID int64, userID, system string) error {
	_, err := p.pool.Exec(ctx,
		`DELETE FROM public.integration_identities WHERE tenant_id=$1 AND user_id=$2::uuid AND system=$3`,
		tenantID, userID, system)
	return err
}

// ClaimEvent 幂等插入
func (p *Postgres) ClaimEvent(ctx context.Context, e *Event) (bool, error) {
	if e.ReceivedAt.IsZero() {
		e.ReceivedAt = time.Now().UTC()
	}
	tag, err := p.pool.Exec(ctx, `
		INSERT INTO public.integration_events (tenant_id, source_id, source_system, event_id, type, scope, received_at)
		VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING`,
		e.TenantID, e.SourceID, e.SourceSystem, e.EventID, e.Type, e.Scope, e.ReceivedAt)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// BumpEventStats 累加投递计数
func (p *Postgres) BumpEventStats(ctx context.Context, tenantID, sourceID int64, eventID string, delivered, unbound, muted int) error {
	_, err := p.pool.Exec(ctx, `
		UPDATE public.integration_events
		   SET delivered=delivered+$4, dropped_unbound=dropped_unbound+$5, dropped_muted=dropped_muted+$6
		 WHERE tenant_id=$1 AND source_id=$2 AND event_id=$3`,
		tenantID, sourceID, eventID, delivered, unbound, muted)
	return err
}

// Stats 近 7 天统计
func (p *Postgres) Stats(ctx context.Context, tenantID, sourceID int64) (*Stats, error) {
	out := &Stats{}
	err := p.pool.QueryRow(ctx, `
		SELECT count(*), coalesce(sum(delivered),0), coalesce(sum(dropped_unbound),0), coalesce(sum(dropped_muted),0)
		  FROM public.integration_events
		 WHERE tenant_id=$1 AND source_id=$2 AND received_at > now() - interval '7 days'`,
		tenantID, sourceID).Scan(&out.Events, &out.Delivered, &out.DroppedUnbound, &out.DroppedMuted)
	if err != nil {
		return nil, err
	}
	return out, nil
}

// ListEvents 最近事件（管理端排障）
func (p *Postgres) ListEvents(ctx context.Context, tenantID, sourceID int64, limit int) ([]Event, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := p.pool.Query(ctx, `
		SELECT tenant_id, source_id, source_system, event_id, type, scope, received_at, delivered, dropped_unbound, dropped_muted
		  FROM public.integration_events WHERE tenant_id=$1 AND source_id=$2
		 ORDER BY received_at DESC LIMIT $3`, tenantID, sourceID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Event{}
	for rows.Next() {
		var e Event
		if err := rows.Scan(&e.TenantID, &e.SourceID, &e.SourceSystem, &e.EventID, &e.Type, &e.Scope, &e.ReceivedAt,
			&e.Delivered, &e.DroppedUnbound, &e.DroppedMuted); err != nil {
			return nil, err
		}
		out = append(out, e)
	}
	return out, rows.Err()
}

// PurgeEvents 清理窗口外幂等行
func (p *Postgres) PurgeEvents(ctx context.Context, before time.Time) (int64, error) {
	tag, err := p.pool.Exec(ctx, `DELETE FROM public.integration_events WHERE received_at < $1`, before)
	if err != nil {
		return 0, err
	}
	return tag.RowsAffected(), nil
}

// ── 订阅偏好（D54 §6.3）──

// GetPref 取系统偏好。
func (p *Postgres) GetPref(ctx context.Context, tenantID int64, userID, system string) (*Pref, error) {
	return p.GetEffectivePref(ctx, tenantID, userID, system, 0)
}

// GetEffectivePref 优先取连接偏好，缺行继承系统偏好。
func (p *Postgres) GetEffectivePref(ctx context.Context, tenantID int64, userID, system string, sourceID int64) (*Pref, error) {
	row := p.pool.QueryRow(ctx, `
		SELECT source_id, system, enabled, muted_types, muted_scopes, type_states, updated_at
		  FROM public.integration_prefs
		 WHERE tenant_id=$1 AND user_id=$2::uuid AND system=$3 AND source_id IN (0,$4)
 ORDER BY source_id DESC LIMIT 1`, tenantID, userID, system, sourceID)
	var (
		out    Pref
		types  []byte
		scopes []byte
		states []byte
	)
	if err := row.Scan(&out.SourceID, &out.System, &out.Enabled, &types, &scopes, &states, &out.UpdatedAt); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	_ = json.Unmarshal(types, &out.MutedTypes)
	_ = json.Unmarshal(scopes, &out.MutedScopes)
	_ = json.Unmarshal(states, &out.TypeStates)
	out.TenantID, out.UserID = tenantID, userID
	return &out, nil
}

// ListPrefs 列本人全部偏好
func (p *Postgres) ListPrefs(ctx context.Context, tenantID int64, userID string) ([]Pref, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT source_id, system, enabled, muted_types, muted_scopes, type_states, updated_at
		  FROM public.integration_prefs
		 WHERE tenant_id=$1 AND user_id=$2::uuid
		 ORDER BY source_id, system`, tenantID, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Pref{}
	for rows.Next() {
		var (
			item   Pref
			types  []byte
			scopes []byte
			states []byte
		)
		if err := rows.Scan(&item.SourceID, &item.System, &item.Enabled, &types, &scopes, &states, &item.UpdatedAt); err != nil {
			return nil, err
		}
		_ = json.Unmarshal(types, &item.MutedTypes)
		_ = json.Unmarshal(scopes, &item.MutedScopes)
		_ = json.Unmarshal(states, &item.TypeStates)
		item.TenantID, item.UserID = tenantID, userID
		out = append(out, item)
	}
	return out, rows.Err()
}

// UpsertPref 写入偏好（muted 列表与 type_states 均整表替换）
func (p *Postgres) UpsertPref(ctx context.Context, pref *Pref) error {
	types, _ := json.Marshal(pref.MutedTypes)
	scopes, _ := json.Marshal(pref.MutedScopes)
	states, _ := json.Marshal(pref.TypeStates)
	if pref.UpdatedAt.IsZero() {
		pref.UpdatedAt = time.Now().UTC()
	}
	_, err := p.pool.Exec(ctx, `
		INSERT INTO public.integration_prefs
			(tenant_id, user_id, system, enabled, muted_types, muted_scopes, type_states, updated_at, source_id)
		VALUES ($1,$2::uuid,$3,$4,$5::jsonb,$6::jsonb,$7::jsonb,$8,$9)
		ON CONFLICT (tenant_id, user_id, system, source_id) DO UPDATE SET
			enabled=EXCLUDED.enabled, muted_types=EXCLUDED.muted_types,
			muted_scopes=EXCLUDED.muted_scopes, type_states=EXCLUDED.type_states,
			updated_at=EXCLUDED.updated_at`,
		pref.TenantID, pref.UserID, pref.System, pref.Enabled, types, scopes, states, pref.UpdatedAt, pref.SourceID)
	return err
}

// ── 未绑定账号登记 ──

// BumpUnbound 累加登记（hits 累加、首次时间保留、用户名后到时补上）
func (p *Postgres) BumpUnbound(ctx context.Context, tenantID int64, system string, rows []Unbound, at time.Time) error {
	if len(rows) == 0 {
		return nil
	}
	batch := &pgx.Batch{}
	for _, r := range rows {
		hits := r.Hits
		if hits <= 0 {
			hits = 1
		}
		batch.Queue(`
			INSERT INTO public.integration_unbound
				(tenant_id, system, external_id, username, hits, first_seen_at, last_seen_at)
			VALUES ($1,$2,$3,$4,$5,$6,$6)
			ON CONFLICT (tenant_id, system, external_id) DO UPDATE SET
				hits=public.integration_unbound.hits + EXCLUDED.hits,
				username=CASE WHEN EXCLUDED.username<>'' THEN EXCLUDED.username ELSE public.integration_unbound.username END,
				last_seen_at=EXCLUDED.last_seen_at`,
			tenantID, system, r.ExternalID, r.Username, hits, at)
	}
	return p.pool.SendBatch(ctx, batch).Close()
}

// ListUnbound 按最近命中倒序列未绑定账号
func (p *Postgres) ListUnbound(ctx context.Context, tenantID int64, system string, limit int) ([]Unbound, error) {
	if limit <= 0 {
		limit = 50
	}
	rows, err := p.pool.Query(ctx, `
		SELECT external_id, username, hits, first_seen_at, last_seen_at
		  FROM public.integration_unbound
		 WHERE tenant_id=$1 AND system=$2
		 ORDER BY last_seen_at DESC
		 LIMIT $3`, tenantID, system, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Unbound{}
	for rows.Next() {
		var item Unbound
		if err := rows.Scan(&item.ExternalID, &item.Username, &item.Hits, &item.FirstSeenAt, &item.LastSeenAt); err != nil {
			return nil, err
		}
		out = append(out, item)
	}
	return out, rows.Err()
}

// ClearUnbound 绑定成功后清掉该外部 id 的登记
func (p *Postgres) ClearUnbound(ctx context.Context, tenantID int64, system, externalID string) error {
	_, err := p.pool.Exec(ctx, `
		DELETE FROM public.integration_unbound
		 WHERE tenant_id=$1 AND system=$2 AND external_id=$3`, tenantID, system, externalID)
	return err
}

// ── 订阅（0017）──

// SetSubscribable 开放/关闭订阅（创建者或管理员）
func (p *Postgres) SetSubscribable(ctx context.Context, tenantID, sourceID int64, open bool) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE public.integration_sources SET subscribable=$3, updated_at=now()
		 WHERE tenant_id=$1 AND id=$2`, tenantID, sourceID, open)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// Subscribe 订阅（幂等：重复订阅不报错）
func (p *Postgres) Subscribe(ctx context.Context, tenantID, sourceID int64, userID string, at time.Time) error {
	_, err := p.pool.Exec(ctx, `
		INSERT INTO public.integration_subscriptions (tenant_id, source_id, user_id, created_at)
		VALUES ($1,$2,$3::uuid,$4) ON CONFLICT DO NOTHING`, tenantID, sourceID, userID, at)
	return err
}

// Unsubscribe 退订（幂等）
func (p *Postgres) Unsubscribe(ctx context.Context, tenantID, sourceID int64, userID string) error {
	_, err := p.pool.Exec(ctx, `
		DELETE FROM public.integration_subscriptions
		 WHERE tenant_id=$1 AND source_id=$2 AND user_id=$3::uuid`, tenantID, sourceID, userID)
	return err
}

// ListSubscribers 该连接的全部订阅者
func (p *Postgres) ListSubscribers(ctx context.Context, tenantID, sourceID int64) ([]string, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT user_id::text FROM public.integration_subscriptions
		 WHERE tenant_id=$1 AND source_id=$2 ORDER BY created_at`, tenantID, sourceID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var uid string
		if err := rows.Scan(&uid); err != nil {
			return nil, err
		}
		out = append(out, uid)
	}
	return out, rows.Err()
}

// ListSubscriptionsOf 我订阅的连接 id
func (p *Postgres) ListSubscriptionsOf(ctx context.Context, tenantID int64, userID string) ([]int64, error) {
	rows, err := p.pool.Query(ctx, `
		SELECT source_id FROM public.integration_subscriptions
		 WHERE tenant_id=$1 AND user_id=$2::uuid ORDER BY source_id`, tenantID, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []int64{}
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		out = append(out, id)
	}
	return out, rows.Err()
}

// ── 受众邀请状态（0017）──

const grantCols = `id, tenant_id, source_id, kind, ref, state,
	COALESCE(invited_by::text,''), COALESCE(responded_by::text,''), responded_at, created_at, updated_at`

func scanGrant(row pgx.Row) (*AudienceGrant, error) {
	var g AudienceGrant
	if err := row.Scan(&g.ID, &g.TenantID, &g.SourceID, &g.Kind, &g.Ref, &g.State,
		&g.InvitedBy, &g.RespondedBy, &g.RespondedAt, &g.CreatedAt, &g.UpdatedAt); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	return &g, nil
}

// UpsertAudienceGrant 按 (tenant, source, kind, ref) 建行；已存在则只刷新 updated_at
// （state 由调用方用 SetGrantState 显式改，避免重设受众把「已拒绝」冲回待批）
func (p *Postgres) UpsertAudienceGrant(ctx context.Context, g *AudienceGrant) error {
	if g.State == "" {
		g.State = GrantPending
	}
	now := time.Now().UTC()
	row := p.pool.QueryRow(ctx, `
		INSERT INTO public.integration_audience_grants
			(tenant_id, source_id, kind, ref, state, invited_by, created_at, updated_at)
		VALUES ($1,$2,$3,$4,$5,NULLIF($6,'')::uuid,$7,$7)
		ON CONFLICT (tenant_id, source_id, kind, ref) DO UPDATE SET updated_at=EXCLUDED.updated_at
		RETURNING id, state, created_at`,
		g.TenantID, g.SourceID, g.Kind, g.Ref, g.State, g.InvitedBy, now)
	return row.Scan(&g.ID, &g.State, &g.CreatedAt)
}

// DeleteAudienceGrant 受众被移除时删行
func (p *Postgres) DeleteAudienceGrant(ctx context.Context, tenantID, sourceID int64, kind, ref string) error {
	_, err := p.pool.Exec(ctx, `
		DELETE FROM public.integration_audience_grants
		 WHERE tenant_id=$1 AND source_id=$2 AND kind=$3 AND ref=$4`, tenantID, sourceID, kind, ref)
	return err
}

// ListAudienceGrants 该连接的全部受众状态
func (p *Postgres) ListAudienceGrants(ctx context.Context, tenantID, sourceID int64) ([]AudienceGrant, error) {
	rows, err := p.pool.Query(ctx, `SELECT `+grantCols+` FROM public.integration_audience_grants
		 WHERE tenant_id=$1 AND source_id=$2 ORDER BY kind, ref`, tenantID, sourceID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []AudienceGrant{}
	for rows.Next() {
		g, err := scanGrant(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *g)
	}
	return out, rows.Err()
}

// GetAudienceGrant 按 id 取
func (p *Postgres) GetAudienceGrant(ctx context.Context, tenantID, id int64) (*AudienceGrant, error) {
	return scanGrant(p.pool.QueryRow(ctx, `SELECT `+grantCols+` FROM public.integration_audience_grants
		 WHERE tenant_id=$1 AND id=$2`, tenantID, id))
}

// SetGrantState 接受/拒绝（记账人与时间）
func (p *Postgres) SetGrantState(ctx context.Context, tenantID, id int64, state, responderID string, at time.Time) error {
	tag, err := p.pool.Exec(ctx, `
		UPDATE public.integration_audience_grants
		   SET state=$3, responded_by=NULLIF($4,'')::uuid, responded_at=$5, updated_at=$5
		 WHERE tenant_id=$1 AND id=$2`, tenantID, id, state, responderID, at)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// ListAudienceGrantsOfTenant 全租户受众状态（列连接可见性判定）
func (p *Postgres) ListAudienceGrantsOfTenant(ctx context.Context, tenantID int64) ([]AudienceGrant, error) {
	rows, err := p.pool.Query(ctx, `SELECT `+grantCols+` FROM public.integration_audience_grants
		 WHERE tenant_id=$1 ORDER BY id`, tenantID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []AudienceGrant{}
	for rows.Next() {
		g, err := scanGrant(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *g)
	}
	return out, rows.Err()
}

// ListPendingGrants 全租户待处理邀请
func (p *Postgres) ListPendingGrants(ctx context.Context, tenantID int64, limit int) ([]AudienceGrant, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := p.pool.Query(ctx, `SELECT `+grantCols+` FROM public.integration_audience_grants
		 WHERE tenant_id=$1 AND state='pending' ORDER BY created_at LIMIT $2`, tenantID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []AudienceGrant{}
	for rows.Next() {
		g, err := scanGrant(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *g)
	}
	return out, rows.Err()
}
