-- 0008 用户 id 切 UUIDv7（2026-11-30 拍板：用户身份单标识打穿——DB 主键/OIDC sub/
-- 前端 uid/客户端本地目录同值；自增序号可枚举且经 sub 泄露规模，v7 时间有序保住
-- 游标翻页 `id > $N ORDER BY id` 语义（uuid 二进制序=时间序））。
--
-- ⚠破坏性（拍板「存量彻底不考虑」）：本迁移先清空全部含用户引用的业务表再改型——
-- 老 bigint 值无 uuid 文本形态，任何映射/保留都超出拍板范围。升级即清库：
-- 用户需重新注册/导入，OIDC client 登记需重建，phebs 等 RP 首登按新 sub 重新 JIT。
-- mail_domain（域名配置，无用户列）保留；tenant 行为外部种子不受影响。
--
-- 改型口径：
-- - 用户引用列 bigint → uuid（无 DB 级 FK，索引随 ALTER 自动重建）；
-- - resource_acl.grant_target 语义复用列（grant_type 区分 user/dept）→ varchar(64)
--   存字符串形态（user=uuid 串 / dept=int 十进制串）， DEFAULT ''=无；
-- - 0 哨兵列（updated_by/granted_by DEFAULT 0）→ uuid.Nil 哨兵
--   '00000000-0000-0000-0000-000000000000'（Go 侧常量 ids.Nil）；
-- - ai_provider 的 COALESCE(owner_user_id,0) 唯一索引表达式随列型重建。
-- 本文件为幂等不可重放型（TRUNCATE+ALTER）；执行失败人工排查，不做断点续跑。

BEGIN;

-- ① 清空含用户引用的业务表（CASCADE 兜 mail 域自域 FK 链与分区表）
TRUNCATE TABLE
    users, user_dept, user_role, device, refresh_token,
    conversation, conversation_member, conversation_apply, message,
    message_favorite, message_receipt, user_conv_state, user_notification,
    user_notify_pref, sticker_set, sticker,
    admin_audit_action, admin_notice, agent_tool_policy, sensitive_word,
    file, transfer_record, client_release,
    kb_doc, kb_chunk, kb_doc_view, kb_node, kb_space,
    mailbox, mail_folder_meta, mail_message, mail_app_password, mail_rule, mail_alias,
    ai_provider, ai_route_rule, ai_usage_hourly,
    agent_session_backup,
    eco_expert, eco_plugin, eco_plugin_version, eco_plugin_install, eco_skill, eco_skill_install,
    resource_acl, oidc_client,
    oidc_access_token, oidc_auth_request, oidc_grant, oidc_refresh_token, oidc_web_session,
    workday_calendar
CASCADE;

-- ②a 先摘除 0 哨兵默认值与踩用户列的表达式索引（ALTER TYPE 会重编索引，
-- 旧 COALESCE(owner_user_id,0::bigint) 在列改 uuid 后无法匹配，必须先行摘除）
DROP INDEX public.uk_ai_provider_owner_name;
ALTER TABLE public.agent_tool_policy  ALTER COLUMN updated_by  DROP DEFAULT;
ALTER TABLE public.ai_usage_hourly    ALTER COLUMN user_id     DROP DEFAULT;
ALTER TABLE public.eco_expert         ALTER COLUMN owner_user_id DROP DEFAULT;
ALTER TABLE public.eco_expert         ALTER COLUMN created_by  DROP DEFAULT;
ALTER TABLE public.eco_plugin         ALTER COLUMN owner_user_id DROP DEFAULT;
ALTER TABLE public.mail_alias         ALTER COLUMN created_by  DROP DEFAULT;
ALTER TABLE public.resource_acl       ALTER COLUMN grant_target DROP DEFAULT;
ALTER TABLE public.resource_acl       ALTER COLUMN granted_by  DROP DEFAULT;
ALTER TABLE public.sensitive_word     ALTER COLUMN created_by  DROP DEFAULT;
ALTER TABLE public.workday_calendar   ALTER COLUMN updated_by  DROP DEFAULT;
ALTER TABLE public.client_release     ALTER COLUMN created_by  DROP DEFAULT;

-- ② 改型（users.id 主键及其余 50 个用户引用列）
ALTER TABLE public.users              ALTER COLUMN id          TYPE uuid USING NULL;
ALTER TABLE public.user_dept          ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.user_role          ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.device             ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.refresh_token      ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.conversation       ALTER COLUMN owner_id    TYPE uuid USING NULL;
ALTER TABLE public.conversation       ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.conversation_member ALTER COLUMN user_id    TYPE uuid USING NULL;
ALTER TABLE public.conversation_apply ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.conversation_apply ALTER COLUMN handled_by  TYPE uuid USING NULL;
ALTER TABLE public.message            ALTER COLUMN sender_id   TYPE uuid USING NULL;
ALTER TABLE public.message_favorite   ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.message_receipt    ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.user_conv_state    ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.user_notification  ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.user_notify_pref   ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.sticker_set        ALTER COLUMN owner_id    TYPE uuid USING NULL;
ALTER TABLE public.admin_audit_action ALTER COLUMN operator_id TYPE uuid USING NULL;
ALTER TABLE public.admin_notice       ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.agent_tool_policy  ALTER COLUMN updated_by  TYPE uuid USING NULL;
ALTER TABLE public.sensitive_word     ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.file               ALTER COLUMN owner_id    TYPE uuid USING NULL;
ALTER TABLE public.transfer_record    ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.client_release     ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.kb_doc             ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.kb_doc_view        ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.kb_node            ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.kb_space           ALTER COLUMN owner_id    TYPE uuid USING NULL;
ALTER TABLE public.mailbox            ALTER COLUMN owner_user_id TYPE uuid USING NULL;
ALTER TABLE public.mail_app_password  ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.mail_rule          ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.mail_alias         ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.ai_provider        ALTER COLUMN owner_user_id TYPE uuid USING NULL;
ALTER TABLE public.ai_route_rule      ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.ai_route_rule      ALTER COLUMN approved_by TYPE uuid USING NULL;
ALTER TABLE public.ai_usage_hourly    ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.agent_session_backup ALTER COLUMN user_id   TYPE uuid USING NULL;
ALTER TABLE public.eco_expert         ALTER COLUMN owner_user_id TYPE uuid USING NULL;
ALTER TABLE public.eco_expert         ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.eco_plugin         ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.eco_plugin         ALTER COLUMN owner_user_id TYPE uuid USING NULL;
ALTER TABLE public.eco_plugin_install ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.eco_skill          ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.eco_skill_install  ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.resource_acl       ALTER COLUMN granted_by  TYPE uuid USING NULL;
ALTER TABLE public.oidc_access_token  ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.oidc_auth_request  ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.oidc_grant         ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.oidc_refresh_token ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.oidc_web_session   ALTER COLUMN user_id     TYPE uuid USING NULL;
ALTER TABLE public.oidc_client        ALTER COLUMN created_by  TYPE uuid USING NULL;
ALTER TABLE public.workday_calendar   ALTER COLUMN updated_by  TYPE uuid USING NULL;

-- ③ 0 哨兵与复用列特例
ALTER TABLE public.resource_acl ALTER COLUMN grant_target TYPE varchar(64) USING NULL;
ALTER TABLE public.resource_acl ALTER COLUMN grant_target SET DEFAULT '';
ALTER TABLE public.resource_acl ALTER COLUMN granted_by  SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.workday_calendar ALTER COLUMN updated_by SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.client_release ALTER COLUMN created_by SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.agent_tool_policy  ALTER COLUMN updated_by  SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.ai_usage_hourly    ALTER COLUMN user_id     SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.eco_expert         ALTER COLUMN owner_user_id SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.eco_expert         ALTER COLUMN created_by  SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.eco_plugin         ALTER COLUMN owner_user_id SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.mail_alias         ALTER COLUMN created_by  SET DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE public.sensitive_word     ALTER COLUMN created_by  SET DEFAULT '00000000-0000-0000-0000-000000000000';

-- ④ ai_provider 唯一索引随列型重建（0 哨兵 → uuid.Nil；DROP 已前置于 ②a）
CREATE UNIQUE INDEX uk_ai_provider_owner_name ON public.ai_provider
    USING btree (tenant_id, COALESCE(owner_user_id, '00000000-0000-0000-0000-000000000000'::uuid), lower(name));

COMMIT;
