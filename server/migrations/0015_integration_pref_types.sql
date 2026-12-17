-- 0015_integration_pref_types.sql
-- D54 P1 事件全声明：用户开关从「静音列表」改为显式三态表 type_states。
-- 语义：缺键 = 按目录 default_push 口径（默认开/默认关），有键 = 用户显式选择（true 收 / false 不收）。
-- 全幂等：迁移器按全语句重放，重复执行安全。
ALTER TABLE integration_prefs
    ADD COLUMN IF NOT EXISTS type_states jsonb NOT NULL DEFAULT '{}'::jsonb;

-- 存量翻译：muted_types 里的 '*' 表示整关 → enabled=false
UPDATE integration_prefs
   SET enabled = false
 WHERE muted_types ? '*';

-- 存量翻译：其余每个静音类型翻成 type_states[t]=false，随后清空旧列（UI 不再维护）
-- 用 || 合并而非覆盖：重放时不能把已存在的显式开关冲掉
UPDATE integration_prefs
   SET type_states = type_states || COALESCE((
           SELECT jsonb_object_agg(t, false)
             FROM jsonb_array_elements_text(muted_types) AS t
            WHERE t <> '*'
       ), '{}'::jsonb),
       muted_types = '[]'::jsonb
 WHERE jsonb_array_length(muted_types) > 0;
