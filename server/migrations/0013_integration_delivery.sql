-- 0013_integration_delivery.sql
-- D54 投递侧两张表：用户订阅偏好 + 未绑定账号登记。
-- 幂等（IF NOT EXISTS）：迁移器 Probe 留空按全语句重放，重复执行安全。

-- 用户订阅偏好（一租户·一用户·一系统一条；缺行=全收，与「不打扰」的默认口径一致）
CREATE TABLE IF NOT EXISTS integration_prefs (
    tenant_id    bigint      NOT NULL,
    user_id      uuid        NOT NULL,
    system       text        NOT NULL,
    enabled      boolean     NOT NULL DEFAULT true,
    muted_types  jsonb       NOT NULL DEFAULT '[]'::jsonb, -- 语义类型静音：["merged","closed"]
    muted_scopes jsonb       NOT NULL DEFAULT '[]'::jsonb, -- 项目/仓库静音（前缀匹配）：["team-a","team-b/legacy"]
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, user_id, system)
);

-- 未绑定外部账号登记（投递时 upsert 累加；管理端按源列出「谁没绑」，绑定成功后删行）
CREATE TABLE IF NOT EXISTS integration_unbound (
    tenant_id     bigint      NOT NULL,
    system        text        NOT NULL,
    external_id   text        NOT NULL,
    username      text        NOT NULL DEFAULT '',
    hits          bigint      NOT NULL DEFAULT 0,
    first_seen_at timestamptz NOT NULL DEFAULT now(),
    last_seen_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, system, external_id)
);

CREATE INDEX IF NOT EXISTS idx_integration_unbound_last_seen
    ON integration_unbound (tenant_id, system, last_seen_at DESC);
