// Package migrations 内嵌 SQL 迁移（go:embed，随二进制分发）。
// 2026-11-16 squash（D28 会话拍板：无升级场景）：原 0001-0038 增量链收口为
// 单一终态基线——由 dev 库全链终态 pg_dump 导出。此后新增 schema 变更仍按
// NNNN 追加文件并在 List 登记（保持"单基线+增量"并存形态）。
// 执行通道：bbc-server 内嵌 Migrate（单通道权威；compose init 只做 pg 等待+扩展）。
package migrations

import _ "embed"

// Migration 单个迁移单元
type Migration struct {
	Version int64  // 版本号 = 文件名前缀 NNN（golang-migrate 约定）
	Name    string // 文件名去扩展名
	// Probe 已应用探测对象（regclass）。兼容"迁移已被外部通道直灌但无版本记录"
	// 的场景：探测命中则补登记版本而非重放 DDL——基线不含 IF NOT EXISTS，重放
	// 必然报 already exists。
	Probe string
	SQL   string // up 脚本内容
}

//go:embed 0001_init.sql
var baselineSQL string

//go:embed 0002_oidc_confirm_attempts.sql
var confirmAttemptsSQL string

//go:embed 0003_users_signature.sql
var usersSignatureSQL string

//go:embed 0004_workday_calendar.sql
var workdayCalendarSQL string

//go:embed 0005_client_release.sql
var clientReleaseSQL string

//go:embed 0006_plugin_readme.sql
var pluginReadmeSQL string

//go:embed 0007_drop_eco_apps.sql
var dropEcoAppsSQL string

//go:embed 0008_user_id_uuid.sql
var userIDUUIDSQL string

//go:embed 0009_plugin_nav_policy.sql
var pluginNavPolicySQL string

//go:embed 0010_user_delete.sql
var userDeleteSQL string

//go:embed 0011_integration.sql
var integrationSQL string

//go:embed 0012_notify_integration.sql
var notifyIntegrationSQL string

//go:embed 0013_integration_delivery.sql
var integrationDeliverySQL string

//go:embed 0014_integration_secret_prefix.sql
var integrationSecretPrefixSQL string

//go:embed 0015_integration_pref_types.sql
var integrationPrefTypesSQL string

//go:embed 0016_integration_source_share.sql
var integrationSourceShareSQL string

//go:embed 0017_integration_subscription.sql
var integrationSubscriptionSQL string

//go:embed 0018_integration_pref_source.sql
var integrationPrefSourceSQL string

//go:embed 0019_integration_source_name.sql
var integrationSourceNameSQL string

//go:embed 0020_integration_pref_actions.sql
var integrationPrefActionsSQL string

//go:embed 0021_super_admin.sql
var superAdminSQL string

// List 全量迁移（顺序 = 切片序 = 版本序）；新增迁移向后追加，禁止插入/修改已发布项。
var List = []Migration{
	{Version: 1, Name: "0001_init", Probe: "public.users", SQL: baselineSQL},
	{Version: 2, Name: "0002_oidc_confirm_attempts", Probe: "", SQL: confirmAttemptsSQL},
	{Version: 3, Name: "0003_users_signature", Probe: "", SQL: usersSignatureSQL},
	{Version: 4, Name: "0004_workday_calendar", Probe: "public.workday_calendar", SQL: workdayCalendarSQL},
	{Version: 5, Name: "0005_client_release", Probe: "public.client_release", SQL: clientReleaseSQL},
	{Version: 6, Name: "0006_plugin_readme", Probe: "public.idx_eco_plugin_install_pkg", SQL: pluginReadmeSQL},
	{Version: 7, Name: "0007_drop_eco_apps", Probe: "", SQL: dropEcoAppsSQL},
	{Version: 8, Name: "0008_user_id_uuid", Probe: "", SQL: userIDUUIDSQL},
	{Version: 9, Name: "0009_plugin_nav_policy", Probe: "", SQL: pluginNavPolicySQL},
	{Version: 10, Name: "0010_user_delete", Probe: "", SQL: userDeleteSQL},                            // 全幂等（IF NOT EXISTS/DROP IF EXISTS），外部直灌后重放亦安全
	{Version: 11, Name: "0011_integration", Probe: "", SQL: integrationSQL},                           // D54 跨系统通知平台三表（全幂等）
	{Version: 12, Name: "0012_notify_integration", Probe: "", SQL: notifyIntegrationSQL},              // D54 通知表补 dedup_group/meta
	{Version: 13, Name: "0013_integration_delivery", Probe: "", SQL: integrationDeliverySQL},          // D54 订阅偏好 + 未绑定登记
	{Version: 14, Name: "0014_integration_secret_prefix", Probe: "", SQL: integrationSecretPrefixSQL}, // D54 secret 明文前缀（卡片掩码与弹层一致）
	{Version: 15, Name: "0015_integration_pref_types", Probe: "", SQL: integrationPrefTypesSQL},       // D54 P1 类型三态开关（type_states）
	{Version: 16, Name: "0016_integration_source_share", Probe: "", SQL: integrationSourceShareSQL},   // D54 分享模型：连接归创建者 + 受众可见性
	{Version: 17, Name: "0017_integration_subscription", Probe: "", SQL: integrationSubscriptionSQL},  // D54 订阅 + 邀请-接受（幂等键加连接维度）
	{Version: 18, Name: "0018_integration_pref_source", Probe: "", SQL: integrationPrefSourceSQL},
	{Version: 19, Name: "0019_integration_source_name", Probe: "", SQL: integrationSourceNameSQL},   // 连接显示名 + 唯一键换 name
	{Version: 20, Name: "0020_integration_pref_actions", Probe: "", SQL: integrationPrefActionsSQL}, // D55 type_states 布尔→ignore|notify|analyze（仅翻 boolean 值，重放安全）
	{Version: 21, Name: "0021_super_admin", Probe: "", SQL: superAdminSQL},                          // 平台超级管理员身份（users.is_super_admin + source，幂等）
}
