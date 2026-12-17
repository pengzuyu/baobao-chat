-- 0 保留原系统偏好；正数为连接级覆盖。
ALTER TABLE public.integration_prefs
    ADD COLUMN IF NOT EXISTS source_id bigint NOT NULL DEFAULT 0 CHECK (source_id >= 0);

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid='public.integration_prefs'::regclass
                   AND conname='integration_prefs_source_pkey') THEN
        ALTER TABLE public.integration_prefs DROP CONSTRAINT IF EXISTS integration_prefs_pkey;
        ALTER TABLE public.integration_prefs ADD CONSTRAINT integration_prefs_source_pkey
            PRIMARY KEY (tenant_id, user_id, system, source_id);
    END IF;
END $$;
