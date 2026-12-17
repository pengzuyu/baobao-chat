-- 0017 订阅 + 邀请-接受（D54 授权模型第二轮，2026-12-27 用户拍板「邀请、订阅这两条路有用」）
--
-- 两个缺口一起补：
--   ① 幂等键没有连接维度：同系统多连接（两个 GitLab 实例、两个通用信封连接）撞
--      (tenant, system, event_id) → 第二条被误判 duplicate、整条静默不投。改为
--      (tenant, source_id, event_id)，统计/事件列表也按连接聚合。
--   ② 授权只有「受众可见性」一层：创建者单方面把一群人塞进收件人范围，收的人没同意过。
--      改成两条正当路径——订阅（自己同意，opt-in）与邀请-接受（dept 受众须被邀请方批准）。
--
-- 语义：
--   integration_sources.subscribable   该连接是否开放订阅（true=全租户可发现并自行订阅）
--   integration_subscriptions          谁订了哪条连接（收件权，缺行=不订）
--   integration_audience_grants        dept 受众的接受状态（pending 期间不投不显）；
--                                      uid 受众无需 accept（对本人无害，有静音可退）
--
-- 全幂等（IF NOT EXISTS / ON CONFLICT）：迁移器按全语句重放，重复执行安全。

BEGIN;

-- ── ① 幂等键加连接维度 ──
ALTER TABLE public.integration_events
  ADD COLUMN IF NOT EXISTS source_id bigint NOT NULL DEFAULT 0;

-- 存量回填：同 (tenant, system) 取最早一条连接（0011 口径下系统唯一，必然对得上）
UPDATE public.integration_events e
   SET source_id = s.id
  FROM (
        SELECT tenant_id, system, MIN(id) AS id
          FROM public.integration_sources
         GROUP BY tenant_id, system
       ) s
 WHERE e.source_id = 0
   AND s.tenant_id = e.tenant_id
   AND s.system = e.source_system;

ALTER TABLE public.integration_events
  DROP CONSTRAINT IF EXISTS integration_events_pkey;
ALTER TABLE public.integration_events
  ADD CONSTRAINT integration_events_pkey PRIMARY KEY (tenant_id, source_id, event_id);

CREATE INDEX IF NOT EXISTS idx_integration_events_source
  ON public.integration_events (tenant_id, source_id, received_at DESC);

COMMENT ON COLUMN public.integration_events.source_id IS '连接 id（0017）：幂等与统计的连接维度';

-- ── ② 连接可订阅开关 ──
ALTER TABLE public.integration_sources
  ADD COLUMN IF NOT EXISTS subscribable boolean NOT NULL DEFAULT false;

COMMENT ON COLUMN public.integration_sources.subscribable IS '开放订阅：true=全租户可发现并自行订阅（收件权由订阅决定）';

-- ── ③ 订阅表（opt-in：订阅即同意收）──
CREATE TABLE IF NOT EXISTS public.integration_subscriptions (
  tenant_id  bigint      NOT NULL,
  source_id  bigint      NOT NULL,
  user_id    uuid        NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT integration_subscriptions_pkey PRIMARY KEY (tenant_id, source_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_integration_subscriptions_user
  ON public.integration_subscriptions (tenant_id, user_id);

COMMENT ON TABLE public.integration_subscriptions IS '连接订阅（D54 0017）：订阅即同意收，缺行=不订';
COMMENT ON COLUMN public.integration_subscriptions.source_id IS '连接 id（integration_sources.id）';

-- ── ④ 受众接受状态（dept 受众须批准）──
CREATE TABLE IF NOT EXISTS public.integration_audience_grants (
  id           bigserial   NOT NULL,
  tenant_id    bigint      NOT NULL,
  source_id    bigint      NOT NULL,
  kind         text        NOT NULL,                     -- dept | uid
  ref          text        NOT NULL,                     -- 部门 id / uid
  state        text        NOT NULL DEFAULT 'pending',   -- pending | accepted | rejected
  invited_by   uuid,
  responded_by uuid,
  responded_at timestamptz,
  created_at   timestamptz NOT NULL DEFAULT now(),
  updated_at   timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT integration_audience_grants_pkey PRIMARY KEY (id)
);

CREATE UNIQUE INDEX IF NOT EXISTS uk_integration_audience_grants
  ON public.integration_audience_grants (tenant_id, source_id, kind, ref);
CREATE INDEX IF NOT EXISTS idx_integration_audience_grants_state
  ON public.integration_audience_grants (tenant_id, state);

COMMENT ON TABLE  public.integration_audience_grants IS '受众邀请状态（D54 0017）：dept 受众待批期间不投不显';
COMMENT ON COLUMN public.integration_audience_grants.state IS 'pending 待接受 / accepted 已接受 / rejected 已拒绝';
COMMENT ON COLUMN public.integration_audience_grants.ref IS 'kind=dept 时是部门 id；kind=uid 时是 uuid 串';

-- 存量回填：0016 已配的受众视同已接受（不让上线行为回退），uid 受众本来就无需 accept
INSERT INTO public.integration_audience_grants (tenant_id, source_id, kind, ref, state, invited_by, responded_at)
SELECT s.tenant_id,
       s.id,
       CASE WHEN r LIKE 'dept:%' THEN 'dept' ELSE 'uid' END,
       CASE WHEN r LIKE 'dept:%' THEN substr(r, 6) ELSE substr(r, 5) END,
       'accepted',
       s.creator_uid,
       now()
  FROM public.integration_sources s
 CROSS JOIN LATERAL jsonb_array_elements_text(s.audience_refs) AS r
 WHERE r LIKE 'dept:%' OR r LIKE 'uid:%'
ON CONFLICT DO NOTHING;

COMMIT;
