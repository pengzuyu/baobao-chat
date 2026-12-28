-- 0021_super_admin.sql
-- 平台超级管理员身份（2026-12-31 拍板「管理员是身份不是账号」）：与 RBAC 角色完全分离的
-- 受保护身份——不进角色编辑页，不能通过角色授权/收回通道变更，只由部署配置
-- （BBC_SUPER_ADMIN_UIDS）、初始化引导（/setup）、运维 CLI（admin grant）或超管交接产生。
-- super_admin_source 记录来源：init | config | cli | transfer | legacy（非超管为空串）。
-- 幂等：IF NOT EXISTS + 回填带 NOT EXISTS 守卫，重放安全。
ALTER TABLE public.users ADD COLUMN IF NOT EXISTS is_super_admin boolean NOT NULL DEFAULT false;
ALTER TABLE public.users ADD COLUMN IF NOT EXISTS super_admin_source text NOT NULL DEFAULT '';

COMMENT ON COLUMN public.users.is_super_admin IS
  '平台超级管理员（受保护身份，独立于 RBAC 角色；有效权限点含 admin 通配）';
COMMENT ON COLUMN public.users.super_admin_source IS
  '超管授权来源（0021 起）：init | config | cli | transfer | legacy；空=非超管';

-- 存量迁移（一次性，升级时自动执行，无需运维 CLI/配置）：升级前持有「管理员级角色」
-- （角色权限点含 admin 通配，即内置「管理员」）且启用中的账号，视同平台超级管理员
-- （来源 legacy）——升级后可直接用该账号登录，在「管理 → 管理员管理 → 转移超管身份」
-- 把超管交接给个人账号。守卫 NOT EXISTS：库里已有任何超管就不生效（一次性语义；
-- 以后若有人被移出配置来源，重放迁移也不会误提）。
UPDATE public.users u
   SET is_super_admin = true, super_admin_source = 'legacy'
 WHERE u.status = 1
   AND NOT EXISTS (SELECT 1 FROM public.users WHERE is_super_admin)
   AND EXISTS (
       SELECT 1
         FROM public.user_role ur
         JOIN public.role r ON r.id = ur.role_id AND r.tenant_id = ur.tenant_id,
              jsonb_array_elements_text(r.permissions) AS p(perm)
        WHERE ur.tenant_id = u.tenant_id AND ur.user_id = u.id AND p.perm = 'admin');
