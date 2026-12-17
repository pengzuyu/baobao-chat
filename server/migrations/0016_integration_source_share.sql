-- D54 分享模型（0016）：连接归创建者，受众决定可见范围
--
-- 语义（用户拍板）：连接所有人都能创建，但「这个连接能通知谁」由创建者决定——
-- 创建者维护受众，被选中的人能在源列表里看到这个连接（类似分享）。受众只管
-- **可见性**，投递收件人依旧由事件 payload 的 actors 决定（红线 1 不变）。
--
-- 列语义：
--   upstream_scope  上游组织范围（GitLab 组路径 / TAPD 空间 id）；'' = 整个实例
--   creator_uid     创建者 uid；NULL = 平台/历史存量（管理端建、对全租户可见）
--   audience_mode   all（全租户可见）| refs（仅 audience_refs 里的人可见）
--   audience_refs   受众 token 数组：uid:<uuid> / dept:<id>
--
-- 唯一键从 (tenant_id, system) 松到 (tenant_id, system, upstream_scope, creator_uid)：
-- 同一个系统允许多个连接（不同上游组织、不同创建者各管各的），入站时按 secret 定位到行。
-- creator_uid 为 NULL 时用全零 UUID 参与唯一性（PG 的 NULL 互不相等）。

ALTER TABLE public.integration_sources
  ADD COLUMN IF NOT EXISTS upstream_scope text  NOT NULL DEFAULT '',
  ADD COLUMN IF NOT EXISTS creator_uid    uuid,
  ADD COLUMN IF NOT EXISTS audience_mode  text  NOT NULL DEFAULT 'all',
  ADD COLUMN IF NOT EXISTS audience_refs  jsonb NOT NULL DEFAULT '[]'::jsonb;

COMMENT ON COLUMN public.integration_sources.upstream_scope IS '上游组织范围（GitLab 组路径/TAPD 空间 id），''=整个实例';
COMMENT ON COLUMN public.integration_sources.creator_uid IS '连接创建者 uid；NULL=平台级（管理端创建/历史存量）';
COMMENT ON COLUMN public.integration_sources.audience_mode IS '受众模式：all 全租户可见 / refs 仅受众可见';
COMMENT ON COLUMN public.integration_sources.audience_refs IS '受众 token：uid:<uuid> / dept:<id>';

-- 存量行：upstream_scope=''、creator_uid=NULL、audience_mode='all'（默认值已回填）→ 全员可见，行为不变。

DROP INDEX IF EXISTS public.uk_integration_sources_tenant_system;
CREATE UNIQUE INDEX IF NOT EXISTS uk_integration_sources_owner
  ON public.integration_sources (
    tenant_id, system, upstream_scope,
    COALESCE(creator_uid, '00000000-0000-0000-0000-000000000000'::uuid)
  );
