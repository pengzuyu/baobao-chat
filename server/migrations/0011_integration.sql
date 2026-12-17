-- 0011 跨系统通知平台：外部系统源 / 身份映射 / 事件幂等（D54，2026-12-16）
-- 三张表各司其职：
--   integration_sources    一个外部系统一条源（签名方式 + secret + 限流 + 拉取游标）
--   integration_identities 外部账号 → 平台用户（寻址，不是权限）
--   integration_events     幂等键 + 每源投递统计（7 天清理，不带原文）
-- 全幂等（IF NOT EXISTS）：外部直灌后重放亦安全，Probe 留空。
BEGIN;

CREATE TABLE IF NOT EXISTS public.integration_sources (
  id               bigserial   NOT NULL,
  tenant_id        bigint      NOT NULL,
  system           text        NOT NULL,
  instance         text        DEFAULT '' NOT NULL,
  verify           text        DEFAULT 'hmac-sha256' NOT NULL,
  secret_hash      text        DEFAULT '' NOT NULL,
  secret_enc       text        DEFAULT '' NOT NULL,
  prev_secret_hash text        DEFAULT '' NOT NULL,
  prev_secret_enc  text        DEFAULT '' NOT NULL,
  rotated_at       timestamptz,
  enabled          boolean     DEFAULT true NOT NULL,
  rate_limit       integer     DEFAULT 20 NOT NULL,
  cursor           jsonb,
  created_at       timestamptz DEFAULT now() NOT NULL,
  updated_at       timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT integration_sources_pkey PRIMARY KEY (id)
);
CREATE UNIQUE INDEX IF NOT EXISTS uk_integration_sources_tenant_system
  ON public.integration_sources (tenant_id, system);

CREATE TABLE IF NOT EXISTS public.integration_identities (
  tenant_id     bigint      NOT NULL,
  user_id       uuid        NOT NULL,
  system        text        NOT NULL,
  external_id   text        NOT NULL,
  external_name text        DEFAULT '' NOT NULL,
  verified_at   timestamptz DEFAULT now() NOT NULL,
  created_at    timestamptz DEFAULT now() NOT NULL,
  updated_at    timestamptz DEFAULT now() NOT NULL,
  CONSTRAINT integration_identities_pkey PRIMARY KEY (tenant_id, system, user_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS uk_integration_identities_external
  ON public.integration_identities (tenant_id, system, external_id);

CREATE TABLE IF NOT EXISTS public.integration_events (
  tenant_id       bigint      NOT NULL,
  source_system   text        NOT NULL,
  event_id        text        NOT NULL,
  type            text        DEFAULT '' NOT NULL,
  scope           jsonb,
  received_at     timestamptz DEFAULT now() NOT NULL,
  delivered       integer     DEFAULT 0 NOT NULL,
  dropped_unbound integer     DEFAULT 0 NOT NULL,
  dropped_muted   integer     DEFAULT 0 NOT NULL,
  CONSTRAINT integration_events_pkey PRIMARY KEY (tenant_id, source_system, event_id)
);
CREATE INDEX IF NOT EXISTS idx_integration_events_received
  ON public.integration_events (received_at);

COMMENT ON TABLE  public.integration_sources IS '外部系统通知源（D54）：一系统一条，签名/限流/拉取游标';
COMMENT ON COLUMN public.integration_sources.verify IS '验签方式：token（存哈希）| hmac-sha256（密钥须可解密）';
COMMENT ON COLUMN public.integration_sources.rate_limit IS '每源 QPS 上限（缺省 20）';
COMMENT ON COLUMN public.integration_sources.cursor IS '拉取式连接器游标（last_seen_id / updated_after）';
COMMENT ON TABLE  public.integration_identities IS '外部账号→平台用户映射（D54 决策 3）：寻址用，不承担权限';
COMMENT ON COLUMN public.integration_identities.external_id IS '上游数字 id（GitLab user id），username 可改不存为主键';
COMMENT ON TABLE  public.integration_events IS '事件幂等键与投递统计（D54 §5.2）：7 天清理，不存原文';
COMMENT ON COLUMN public.integration_events.dropped_unbound IS '收件人未绑定外部账号而丢弃的人数';

COMMIT;
