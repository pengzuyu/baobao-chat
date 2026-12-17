/**
 * 跨系统通知平台 · 管理端（D54）：外部系统源（建源/轮换 secret/启停/统计/试推）。
 * 路由挂 admin:integration:manage；DTO 由服务端下发，键为 snake（api.SourceDTO 无 camel 标签）。
 */

import { http } from '../../../shared/api/http';

/** 入口基址（与 http.ts 同源口径）：拼给管理员看的 webhook 地址 */
export const INTEGRATION_API_BASE: string =
  import.meta.env.VITE_API_BASE ?? 'http://localhost:8080/api/v1';

/** 某系统的入站地址：GitLab 走内置连接器路由，其余走通用信封路由（带 X-Bbc-Source 头） */
export function ingressUrl(system: string): string {
  return system === 'gitlab'
    ? `${INTEGRATION_API_BASE}/integrations/events/gitlab`
    : `${INTEGRATION_API_BASE}/integrations/events`;
}

/** 源（一系统一条）；secret 永不明文回传，只有 secret_mask */
export interface IntegrationSource {
  system: string;
  instance: string;
  /** token | hmac-sha256 */
  verify: string;
  enabled: boolean;
  rate_limit: number;
  secret_mask: string;
  rotated_at?: string;
}

/** 建源/轮换响应：明文 secret 只此一次（弹层展示 + 一键复制后即弃） */
export interface SourceSecretResp {
  source: IntegrationSource;
  secret: string;
}

/** 近 7 天投递统计 */
export interface IntegrationEventRow {
  event_id: string;
  type: string;
  received_at: string;
  delivered: number;
  dropped_unbound: number;
  dropped_muted: number;
}

export interface IntegrationSourceStats {
  events: number;
  delivered: number;
  dropped_unbound: number;
  dropped_muted: number;
  recent: IntegrationEventRow[];
}

/** 入站返回（试推回显：投递几人、是否幂等命中、类型是否在目录内） */
export interface IngestResult {
  accepted: boolean;
  delivered: number;
  dropped_unbound: number;
  duplicate: boolean;
  type_unknown: boolean;
}

export async function fetchIntegrationSources(): Promise<IntegrationSource[]> {
  const data = await http.get<IntegrationSource[] | null>(`/admin/integrations/sources`);
  return data ?? [];
}

export async function createIntegrationSource(p: {
  system: string;
  instance?: string;
  verify: string;
  rate_limit?: number;
}): Promise<SourceSecretResp> {
  return http.post<SourceSecretResp>(`/admin/integrations/sources`, p);
}

export async function rotateIntegrationSecret(system: string): Promise<SourceSecretResp> {
  return http.post<SourceSecretResp>(`/admin/integrations/sources/${encodeURIComponent(system)}/rotate-secret`);
}

export async function setIntegrationSourceEnabled(system: string, enabled: boolean): Promise<void> {
  await http.post(`/admin/integrations/sources/${encodeURIComponent(system)}/enabled`, { enabled });
}

/** 试推一条（服务端按源生成示例事件，走同一管道，投给绑定该源账号的人） */
export async function testIntegrationSource(system: string): Promise<IngestResult> {
  return http.post<IngestResult>(`/admin/integrations/sources/${encodeURIComponent(system)}/test`);
}

export async function fetchIntegrationSourceStats(system: string): Promise<IntegrationSourceStats> {
  return http.get<IntegrationSourceStats>(`/admin/integrations/sources/${encodeURIComponent(system)}/stats`);
}

/** 未绑定账号（投递时登记；绑定成功后自动消失） */
export interface IntegrationUnboundRow {
  external_id: string;
  username?: string;
  hits: number;
  last_seen_at: string;
}

export async function fetchIntegrationUnbound(system: string): Promise<IntegrationUnboundRow[]> {
  const data = await http.get<IntegrationUnboundRow[] | null>(
    `/admin/integrations/sources/${encodeURIComponent(system)}/unbound`,
  );
  return data ?? [];
}

/** 语义类型能力（目录条目，服务端持有标签与默认口径） */
export interface IntegrationTypeCap {
  type: string;
  label: string;
  desc?: string;
  default_push: boolean;
  /** 投递性质：actor=payload 点名（声明即可用）/ subscription=需订阅才有收件人 */
  delivery?: 'actor' | 'subscription';
}

/** scope 维度说明：偏好卡的文案与填法由它驱动 */
export interface IntegrationScopeKind {
  key: string;
  label: string;
  placeholder?: string;
  match?: string;
}

/** 系统能力描述：新建流程与偏好卡只读它——加系统不改客户端 */
export interface IntegrationSystemCaps {
  /** 空串=通用信封兜底（"其他系统"） */
  system: string;
  name: string;
  icon?: string;
  /** builtin=内置连接器 | envelope=通用信封 */
  kind: 'builtin' | 'envelope' | string;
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
