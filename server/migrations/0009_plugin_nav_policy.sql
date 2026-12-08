-- 0009 插件导航策略（2026-12-08 D45 §5.2；沿用 D41 §5.3，迁移号顺延）。
-- 管理员对「插件视图能否进左栏导航」的策略，按插件（其全部 nav 视图同策略）：
-- 0 随清单（缺省）/ 1 强制显示 / 2 禁止进导航。与作者默认（清单 ui.views[].nav）、
-- 用户偏好（客户端本地）三层合成，管理员 > 用户 > 清单。
-- 列级新增没有可探测的独立对象；IF NOT EXISTS 保证外部通道直灌后重放不报错。
ALTER TABLE public.eco_plugin ADD COLUMN IF NOT EXISTS nav_policy smallint NOT NULL DEFAULT 0;
