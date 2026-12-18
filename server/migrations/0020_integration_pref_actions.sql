-- 0020_integration_pref_actions.sql
-- 事件类型三态（D55 修订：屏蔽 / 通知 / 通知并自动分析合一到 type_states）。
-- 值域由布尔改为字符串 ignore | notify | analyze；缺键仍按目录 default_push。
-- 存量布尔值就地翻译：true → 'notify'、false → 'ignore'——旧语义只有收/不收，
-- 「收」等价于「通知」、「不收」等价于「屏蔽」，没有会丢的意图。
-- 只动 value 仍为 boolean 的键（jsonb_each + jsonb_typeof），已是字符串的键原样保留：
-- 重放安全（翻过一次后 WHERE 不再命中），且不会把用户已写的新值冲回默认。
UPDATE public.integration_prefs
   SET type_states = (
       SELECT COALESCE(jsonb_object_agg(e.key,
                  CASE WHEN jsonb_typeof(e.value) = 'boolean'
                       THEN CASE WHEN e.value::boolean THEN '"notify"'::jsonb ELSE '"ignore"'::jsonb END
                       ELSE e.value END), '{}'::jsonb)
         FROM jsonb_each(type_states) AS e)
 WHERE EXISTS (SELECT 1 FROM jsonb_each(type_states) AS e WHERE jsonb_typeof(e.value) = 'boolean');

COMMENT ON COLUMN public.integration_prefs.type_states IS
  '事件类型动作表（0020 起）：type → ignore | notify | analyze；缺键按目录 default_push（true→notify，false→ignore）';
