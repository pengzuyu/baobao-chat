-- 0012 通知表扩展：跨系统通知（D54 §8.1，2026-12-16）
-- 只加两列：
--   dedup_group 聚合维度（NULL/''=沿用旧口径「同一 kind+conv 窗口内合并」）
--   meta        结构化附加信息（system / event_type / severity / scope / links）
-- 全幂等（IF NOT EXISTS），Probe 留空。
BEGIN;

ALTER TABLE public.user_notification
  ADD COLUMN IF NOT EXISTS dedup_group text DEFAULT '' NOT NULL;
ALTER TABLE public.user_notification
  ADD COLUMN IF NOT EXISTS meta jsonb;

CREATE INDEX IF NOT EXISTS idx_user_notification_user_dedup
  ON public.user_notification (user_id, kind, dedup_group);

COMMENT ON COLUMN public.user_notification.dedup_group IS '跨系统通知聚合键（D54）；空=按 kind+conv 聚合';
COMMENT ON COLUMN public.user_notification.meta IS '跨系统通知附加信息 {system,event_type,severity,scope,links}';

COMMIT;
