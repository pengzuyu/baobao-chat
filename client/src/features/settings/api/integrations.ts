/**
 * 外部系统账号绑定（D54 跨系统通知平台）：GET/POST/DELETE /integrations/identities。
 * 语义：把「我在 GitLab 的数字 user id」映射到平台账号——平台只按这个映射决定谁该收到通知，
 * 不做任何权限判断（红线 3）。DTO 由服务端下发，键为 snake（api.IdentityDTO 无 camel 标签）。
 */

import { http } from '../../../shared/api/http';

/** 一条绑定：system（gitlab…）+ 外部数字 id（@ 提及解析还需 external_name） */
export interface IntegrationIdentity {
  system: string;
  external_id: string;
  external_name?: string;
  /** 绑定时间（服务端 RFC3339；P0 不展示） */
  verified_at?: string;
}

/** 我的绑定清单 */
export async function fetchIntegrationIdentities(): Promise<IntegrationIdentity[]> {
  const data = await http.get<IntegrationIdentity[] | null>(`/integrations/identities`);
  return data ?? [];
}

/** 绑定（同一 (system,external_id) 撞别人 → 服务端 9057） */
export async function bindIntegrationIdentity(p: {
  system: string;
  external_id: string;
  external_name?: string;
}): Promise<IntegrationIdentity> {
  return http.post<IntegrationIdentity>(`/integrations/identities`, p);
}

/** 解绑（按系统；幂等） */
export async function unbindIntegrationIdentity(system: string): Promise<void> {
  await http.delete(`/integrations/identities/${encodeURIComponent(system)}`);
}

/** 订阅偏好（D54 §6.3）：缺行=全收；muted 列表整表替换 */
export interface IntegrationPref {
  system: string;
  enabled: boolean;
  /** 旧口径（0015 前落库的类型静音表），仅为兼容存量行回读，界面写 type_states */
  muted_types: string[];
  muted_scopes: string[];
  /** 类型开关三态：显式键=用户选择，缺键=按目录 default_push */
  type_states: Record<string, boolean>;
  updated_at?: string;
}

export async function fetchIntegrationPrefs(): Promise<IntegrationPref[]> {
  const data = await http.get<IntegrationPref[] | null>(`/integrations/prefs`);
  return data ?? [];
}

export async function saveIntegrationPref(
  system: string,
  p: { enabled: boolean; muted_types: string[]; muted_scopes: string[]; type_states: Record<string, boolean> },
): Promise<IntegrationPref> {
  return http.put<IntegrationPref>(`/integrations/prefs/${encodeURIComponent(system)}`, p);
}

/** 系统能力描述（与 admin/api/integrations.ts 同形；偏好卡只读它渲染类型与 scope 文案） */
export interface IntegrationTypeCap {
  type: string;
  label: string;
  desc?: string;
  default_push: boolean;
  /** 投递性质：actor=payload 点名（声明即可用）/ subscription=需订阅才有收件人 */
  delivery?: 'actor' | 'subscription';
}

export interface IntegrationScopeKind {
  key: string;
  label: string;
  placeholder?: string;
  match?: string;
}

export interface IntegrationSystemCaps {
  system: string;
  name: string;
  icon?: string;
  kind: string;
  verify: string[];
  types: IntegrationTypeCap[];
  scope_kinds: IntegrationScopeKind[];
  needs_instance: boolean;
  notes?: string[];
}

export async function fetchIntegrationSystems(): Promise<IntegrationSystemCaps[]> {
  const data = await http.get<IntegrationSystemCaps[] | null>(`/integrations/systems`);
  return data ?? [];
}
