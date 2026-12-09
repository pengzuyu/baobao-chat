-- 0010 用户删除/注销（2026-12-19 拍板：不可逆动作须先经可逆态过渡——
-- active →disabled→ 满 7 天 →deleted(终态)；管理端可恢复）。
--
-- users.status 语义扩一档：1 启用 / 2 禁用 / 3 已注销（终态，行保留墓碑供审计与
-- 历史消息署名解析，不物理删）。
--
-- 工号释放：注销后工号可被注册/建户链重新分配（占用检查走 GetUserByLogin，
-- 查不到 status=3 行即视为空闲）。DB 层把全量唯一约束换成部分唯一索引放行；
-- 新用户是新 uid（uuidv7），历史消息按 uid 解析不受影响。
--
-- 墓碑清理不在此迁移（由 org repo DeleteUser 单语句完成：password_hash='' /
-- mfa_secret_enc=NULL / phone='' / avatar_file_id=NULL / must_change_password=false）。

BEGIN;

ALTER TABLE public.users
    ADD COLUMN IF NOT EXISTS disabled_at  timestamp with time zone,
    ADD COLUMN IF NOT EXISTS cancelled_at timestamp with time zone,
    ADD COLUMN IF NOT EXISTS cancelled_by uuid,
    ADD COLUMN IF NOT EXISTS pending_cancel_at timestamp with time zone;

COMMENT ON COLUMN public.users.disabled_at IS '最近一次进入禁用态的时间（删除前置「禁用满 N 天」判定基准；启用不清，再次禁用覆盖）';
COMMENT ON COLUMN public.users.cancelled_at IS '删除/注销时间；NULL=未注销';
COMMENT ON COLUMN public.users.cancelled_by IS '执行删除的管理员 uid（00000000-0000-0000-0000-000000000000=本人自助注销）';
COMMENT ON COLUMN public.users.pending_cancel_at IS '自助注销冷静期截止时间（提交时=now+冷静期；登录撤销/到期转终态时清）；NULL=未在冷静期';

ALTER TABLE public.users DROP CONSTRAINT IF EXISTS uk_users_tenant_empno;
CREATE UNIQUE INDEX IF NOT EXISTS uk_users_tenant_empno_live
    ON public.users (tenant_id, employee_no) WHERE status <> 3;

COMMIT;
