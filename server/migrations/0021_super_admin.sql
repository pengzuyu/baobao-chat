-- 0021_super_admin.sql
-- 平台超级管理员身份（2026-12-31 拍板「管理员是身份不是账号」）：与 RBAC 角色完全分离的
-- 受保护身份——不进角色编辑页，不能通过角色授权/收回通道变更，只由部署配置
-- （BBC_SUPER_ADMIN_UIDS）、初始化引导（/setup）、运维 CLI（admin grant）或超管交接产生。
-- super_admin_source 记录来源：init | config | cli | transfer（非超管为空串）。
-- 幂等：IF NOT EXISTS，重放安全。
ALTER TABLE public.users ADD COLUMN IF NOT EXISTS is_super_admin boolean NOT NULL DEFAULT false;
ALTER TABLE public.users ADD COLUMN IF NOT EXISTS super_admin_source text NOT NULL DEFAULT '';

COMMENT ON COLUMN public.users.is_super_admin IS
  '平台超级管理员（受保护身份，独立于 RBAC 角色；有效权限点含 admin 通配）';
COMMENT ON COLUMN public.users.super_admin_source IS
  '超管授权来源（0021 起）：init | config | cli | transfer；空=非超管';
