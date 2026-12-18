-- 连接名称（0019，2026-12-18 用户要求「外部连接支持名字机制，比如写 xx 项目 GitLab 的连接」）。
--
-- 此前连接没有独立名字：展示名由 labelOf() 拼成 system · upstream_scope，upstream_scope
-- 本义是「上游组织范围（GitLab 组路径）」，被借去当自由文本的显示名——语义用歪，
-- 且同一 GitLab 组想建两条连接（MR 一条、流水线一条）会撞唯一键。
--
-- 改法：
--   name  连接的显示名（必填，≤ 60 字符，按 trim 后非空）
--   唯一键 (tenant, system, upstream_scope, creator) → (tenant, system, name, creator)：
--   名字才是人区分连接的维度；upstream_scope 退回纯可选备注（服务端本就没有基于它的行为）。
--
-- 存量回填：name = system || ' · ' || upstream_scope（scope 为空则只 system），显示不变。
-- 回填后若同 (tenant, system, creator) 下多行撞名（理论上 scope 不同才允许共存，不会撞），
-- 由 DO 块追加 #id 兜底保证唯一索引可建。全幂等（IF NOT EXISTS / IF NOT EXISTS 约束名）。

ALTER TABLE public.integration_sources
  ADD COLUMN IF NOT EXISTS name text NOT NULL DEFAULT '';

UPDATE public.integration_sources
   SET name = CASE WHEN upstream_scope = '' THEN system ELSE system || ' · ' || upstream_scope END
 WHERE name = '';

-- 撞名兜底：同 (tenant, system, creator) 已有多行同名时给后建的追加 #id
UPDATE public.integration_sources s
   SET name = s.name || ' #' || s.id::text
 WHERE EXISTS (
       SELECT 1 FROM public.integration_sources o
        WHERE o.tenant_id = s.tenant_id AND o.system = s.system
          AND o.name = s.name AND o.id < s.id
          AND COALESCE(o.creator_uid, '00000000-0000-0000-0000-000000000000'::uuid)
            = COALESCE(s.creator_uid, '00000000-0000-0000-0000-000000000000'::uuid)
 );

DROP INDEX IF EXISTS public.uk_integration_sources_owner;
CREATE UNIQUE INDEX IF NOT EXISTS uk_integration_sources_owner
  ON public.integration_sources (
    tenant_id, system, name,
    COALESCE(creator_uid, '00000000-0000-0000-0000-000000000000'::uuid)
  );

COMMENT ON COLUMN public.integration_sources.name IS '连接显示名（0019）：人区分连接的维度，同系统同创建者下唯一';
