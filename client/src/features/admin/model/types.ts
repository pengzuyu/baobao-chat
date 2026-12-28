/**
 * 管理域模型（D10 阶段一务实版；字段与服务端 internal/admin/api 契约同源）。
 * ID 一律字符串透出（14 篇 §5 契约）。
 */

/** 仪表盘（API-ADM-01 务实版：六指标。今日 AI 调用与 tokens 趋势随服务端 AI 网关
 *  退役（2026-12-06 模型直连：模型请求不再经服务端，无计量数据）） */
export interface AdminDashboard {
  as_of: string;
  users_total: number;
  online_now: number;
  sessions_today: number;
  msgs_today: number;
  kb_docs: number;
  file_storage_bytes: number;
}

/** 用户状态（org 域口径：1 启用 2 禁用） */
export type AdminUserStatus = 1 | 2 | 3;

/** 用户行内角色引用（ListUsers 聚合；点击开角色权限只读抽屉） */
export interface AdminUserRoleRef {
  role_id: string;
  role_name: string;
}

/** 管理端用户行 */
export interface AdminUser {
  id: string;
  employee_no: string;
  display_name: string;
  email?: string;
  status: AdminUserStatus;
  /** 最近禁用时间（RFC3339；缺省=从未禁用）——删除按钮「禁用满 7 天才亮」判定 */
  disabled_at?: string;
  scopes: string[];
  /** 角色引用（服务端恒非 null 空数组；mock/旧响应兜 ?? []） */
  roles?: AdminUserRoleRef[];
  /** 平台超级管理员（受保护身份，2026-12-31；非超管不下发） */
  super_admin?: boolean;
}

/** 分页壳（cursor 翻页；next_cursor 空=到底） */
export interface CursorPage<T> {
  items: T[];
  has_more: boolean;
  next_cursor: string;
}

/** Agent 工具策略只读快照（v0.1 恒默认策略） */
/** 工具策略行（agent_tool_policy 行级覆盖；D7 编辑器数据源） */
export interface AgentToolPolicyRow {
  subject: string;
  allowed: boolean;
  risk_override: string;
  config: string;
  updated_by: string;
  updated_at: string;
}

export interface AgentPolicySnapshot {
  version: number;
  updated_at: string;
  source: 'default' | 'table';
  policy: Record<string, unknown>;
  rows?: AgentToolPolicyRow[];
}

/** 敏感词行（0006 表；mode v0.1 恒 1=拦截） */
export interface SensitiveWord {
  id: string;
  word: string;
  mode: number;
  category?: string;
  enabled: boolean;
  created_at: string;
}

/** 词库分页（total=全量计数，策略页副标题） */
export interface WordPage extends CursorPage<SensitiveWord> {
  total: number;
}

/** 审计行（v0.1 落 admin_audit_action 窄表） */
export interface AuditItem {
  id: string;
  operator_id: string;
  operator_name: string;
  action: string;
  target: string;
  detail?: Record<string, unknown>;
  created_at: string;
}

/** 审计动作 → 中文标签（时间线渲染；未登记者原样展示 action） */
export const AUDIT_ACTION_LABEL: Record<string, string> = {
  'user.disable': '禁用用户',
  'user.enable': '启用用户',
  'policy.sensitive_word.add': '新增敏感词',
  'policy.sensitive_word.delete': '删除敏感词',
};
