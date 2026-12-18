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

/** 事件类型三态（D55）：ignore=不通知 / notify=仅通知 / analyze=通知并自动分析 */
export type IntegrationTypeState = 'ignore' | 'notify' | 'analyze';

/** 读回归一：服务端未升级前存量行可能仍是布尔（true→notify、false→ignore）；未知值按缺省（undefined=目录默认） */
export function normalizeTypeState(v: IntegrationTypeState | boolean | undefined): IntegrationTypeState | undefined {
  if (v === true) return 'notify';
  if (v === false) return 'ignore';
  return v === 'ignore' || v === 'notify' || v === 'analyze' ? v : undefined;
}

/** 整表归一成字符串枚举（写回用）：存量布尔一并归一，未知值丢弃 */
export function normalizeTypeStates(states: Record<string, IntegrationTypeState | boolean>): Record<string, IntegrationTypeState> {
  const out: Record<string, IntegrationTypeState> = {};
  for (const [k, v] of Object.entries(states)) {
    const s = normalizeTypeState(v);
    if (s) out[k] = s;
  }
  return out;
}

/** 订阅偏好（D54 §6.3）：缺行=全收；muted 列表整表替换 */
export interface IntegrationPref {
  system: string;
  /** 缺省或 0 为可继承的系统级偏好 */
  source_id?: number;
  enabled: boolean;
  /** 旧口径（0015 前落库的类型静音表），仅为兼容存量行回读，界面写 type_states */
  muted_types: string[];
  muted_scopes: string[];
  /** 类型三态：显式键=用户选择，缺键=按目录 default_push。布尔值仅服务端未升级的存量行，读经 normalizeTypeState */
  type_states: Record<string, IntegrationTypeState | boolean>;
  updated_at?: string;
}

export async function fetchIntegrationPrefs(): Promise<IntegrationPref[]> {
  const data = await http.get<IntegrationPref[] | null>(`/integrations/prefs`);
  return data ?? [];
}

/** 整行覆盖保存（服务端 SetPrefReq：source_id 缺省/0=系统级偏好——非正数回 400，故 0 不带键） */
export async function saveIntegrationPref(
  system: string,
  p: { source_id?: number; enabled: boolean; muted_types: string[]; muted_scopes: string[]; type_states: Record<string, IntegrationTypeState | boolean> },
): Promise<IntegrationPref> {
  const { source_id, ...rest } = p;
  const saved = await http.put<IntegrationPref>(
    `/integrations/prefs/${encodeURIComponent(system)}`,
    source_id ? { source_id, ...rest } : rest,
  );
  if ((saved?.source_id ?? 0) !== (source_id ?? 0)) {
    throw new Error('服务端返回的连接 ID 与当前连接不符，无法确认偏好已保存');
  }
  return saved;
}

/** 系统能力描述：偏好卡与连接页只读它渲染类型与 scope 文案 */
export interface IntegrationTypeCap {
  type: string;
  label: string;
  desc?: string;
  default_push: boolean;
  /** 投递性质：actor=payload 点名（声明即可用）/ subscription=需订阅才有收件人 */
  delivery?: 'actor' | 'subscription';
  /** 通知到达后允许补做自动分析的秒数（D55）：>0 离线积压在该窗口内重连后仍补做；0/缺省=只认实时推送 */
  stale_secs?: number;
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
  /** 连接的上游组织范围填法（一个组一条连接）；缺省=不区分 */
  upstream_label?: string;
  upstream_placeholder?: string;
}

export async function fetchIntegrationSystems(): Promise<IntegrationSystemCaps[]> {
  const data = await http.get<IntegrationSystemCaps[] | null>(`/integrations/systems`);
  return data ?? [];
}

// ── 外部系统连接（D54 分享模型，2026-12-27）────────────────────────────────
// 连接不再是管理端专属：所有人都能建，能看见谁由创建者定的受众决定（audience_mode/refs）；
// 改受众/轮换/启停/试推/统计只限创建者或管理员（can_manage）。投递仍由事件 actors 决定。

/** 访问者一行：具体人是 uid+姓名；部门行是 dept_id+部门名 */
export interface IntegrationAccessEntry {
  uid?: string;
  name?: string;
  dept_id?: number;
  dept?: string;
  /** 部门邀请的邀请人 uid */
  invited?: string;
  /** accepted | pending | rejected（部门邀请要本人/管理员接受后才可见） */
  state?: string;
}

/** 连接的访问者快照：受众名单决定「谁看得到这条连接」，订阅者才是「谁在收推送类事件」 */
export interface IntegrationSourceAccess {
  /** 已可见的受众（指定成员 / 已接受的部门）；audience_mode=all 时为空=全公司可见 */
  members: IntegrationAccessEntry[];
  /** 待接受的邀请（接受前对部门成员不显不投） */
  pending: IntegrationAccessEntry[];
  /** 已订阅的人（订阅类事件的收件人；actor 类事件看点名不看这个） */
  subscribers: IntegrationAccessEntry[];
}

/** 一连接一行：同一系统可多条（一个 GitLab 组一条），按 id 定位 */
export interface IntegrationSource {
  id: number;
  system: string;
  /** 显示名（0019）：人区分连接的维度，同系统同创建者下唯一；存量=system · scope */
  name: string;
  instance: string;
  /** 上游组织范围：GitLab 组路径 / TAPD 空间；''=整个实例 */
  upstream_scope: string;
  /** token | hmac-sha256 */
  verify: string;
  enabled: boolean;
  rate_limit: number;
  secret_mask: string;
  rotated_at?: string;
  /** 创建者 uid；空=平台级（管理端建/历史存量，全租户可见） */
  creator_uid?: string;
  /** all 全租户可见 | refs 仅 audience_refs 里的人可见 */
  audience_mode: string;
  /** 受众 token：uid:<uuid> / dept:<id> */
  audience_refs: string[];
  /** 我创建的 */
  mine: boolean;
  /** 我能改（创建者或管理员） */
  can_manage: boolean;
  /** 谁能访问（仅创建者/管理员下发）：可见 ≠ 会收到，见三个名单各自的注释 */
  access?: IntegrationSourceAccess;
  /** 开放订阅：全公司的人都能发现并自己订阅（跨组共同关注同一系统走这条） */
  subscribable: boolean;
  /** 我订了没：收是自己选的，无需任何人授权 */
  subscribed: boolean;
  /** 有发往我所在部门、还没被接受的邀请——接受前这条连接对我不生效 */
  invite_pending: boolean;
}

/** 建连接/轮换响应：明文 secret 只此一次（弹层展示 + 一键复制后即弃） */
export interface SourceSecretResp {
  source: IntegrationSource;
  secret: string;
}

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

/** 未绑定账号（投递时登记；绑定成功后自动消失） */
export interface IntegrationUnboundRow {
  external_id: string;
  username?: string;
  hits: number;
  last_seen_at: string;
}

/** 入口基址（与 http.ts 同源口径）：拼给用户看的 webhook 地址 */
export const INTEGRATION_API_BASE: string = import.meta.env.VITE_API_BASE ?? 'http://localhost:8080/api/v1';

/** 某系统的入站地址：GitLab 走内置连接器路由，其余走通用信封路由（带 X-Bbc-Source 头） */
export function ingressUrl(system: string): string {
  return system === 'gitlab'
    ? `${INTEGRATION_API_BASE}/integrations/events/gitlab`
    : `${INTEGRATION_API_BASE}/integrations/events`;
}

/** 我能看见的连接（我建的 + 分享给我的 + 全租户的；管理员看全量） */
export async function fetchIntegrationSources(): Promise<IntegrationSource[]> {
  const data = await http.get<IntegrationSource[] | null>(`/integrations/sources`);
  return data ?? [];
}

export async function createIntegrationSource(p: {
  system: string;
  /** 显示名（≤60 字符；空则服务端回落 system · scope） */
  name?: string;
  instance?: string;
  upstream_scope?: string;
  verify: string;
  rate_limit?: number;
  audience_mode?: string;
  audience_refs?: string[];
  subscribable?: boolean;
}): Promise<SourceSecretResp> {
  return http.post<SourceSecretResp>(`/integrations/sources`, p);
}

/** 改显示名（创建者或管理员；同系统同创建者下重名 → 9060） */
export async function renameIntegrationSource(id: number, name: string): Promise<IntegrationSource> {
  return http.patch<IntegrationSource>(`/integrations/sources/${id}`, { name });
}

/** 改受众（可见性）：mode=all 全租户，refs 仅列出的人 */
export async function setIntegrationAudience(
  id: number,
  p: { mode: string; refs: string[] },
): Promise<IntegrationSource> {
  return http.put<IntegrationSource>(`/integrations/sources/${id}/audience`, p);
}

export async function rotateIntegrationSecret(id: number): Promise<SourceSecretResp> {
  return http.post<SourceSecretResp>(`/integrations/sources/${id}/rotate-secret`);
}

/** 删除连接（创建者或管理员）：级联清订阅/邀请/偏好/事件；身份绑定与历史通知保留，不可恢复 */
export async function deleteIntegrationSource(id: number): Promise<void> {
  await http.delete(`/integrations/sources/${id}`);
}

export async function setIntegrationSourceEnabled(id: number, enabled: boolean): Promise<void> {
  await http.post(`/integrations/sources/${id}/enabled`, { enabled });
}

/** 试推一条（服务端按连接生成示例事件，走同一管道，投给绑定该源账号的人） */
export async function testIntegrationSource(id: number): Promise<IngestResult> {
  return http.post<IngestResult>(`/integrations/sources/${id}/test`);
}

export async function fetchIntegrationSourceStats(id: number): Promise<IntegrationSourceStats> {
  return http.get<IntegrationSourceStats>(`/integrations/sources/${id}/stats`);
}

export async function fetchIntegrationUnbound(id: number): Promise<IntegrationUnboundRow[]> {
  const data = await http.get<IntegrationUnboundRow[] | null>(`/integrations/sources/${id}/unbound`);
  return data ?? [];
}

/** 开放/关闭订阅（创建者或管理员）：打开后全公司可发现并自行订阅 */
export async function setIntegrationSubscribable(id: number, open: boolean): Promise<IntegrationSource> {
  return http.post<IntegrationSource>(`/integrations/sources/${id}/subscribable`, { open });
}

/** 订阅（收件权在自己手里）：受众里的人也能订；未开放订阅且不在受众里则 9051 */
export async function subscribeIntegrationSource(id: number): Promise<IntegrationSource> {
  return http.post<IntegrationSource>(`/integrations/sources/${id}/subscribe`);
}

/** 退订（幂等）：不再收这条连接的事件 */
export async function unsubscribeIntegrationSource(id: number): Promise<void> {
  await http.delete(`/integrations/sources/${id}/subscribe`);
}

/** 待处理的受众邀请（发往我所在部门、还没接受/拒绝） */
export interface IntegrationInvite {
  id: number;
  source_id: number;
  system: string;
  upstream_scope?: string;
  /** dept=部门受众邀请（须接受才生效） */
  kind: string;
  ref: string;
  label: string;
  state: string;
  invited_by?: string;
  /** 邀请人姓名 / 被邀请部门名（服务端经 org 域解析；缺省不展示） */
  invited_by_name?: string;
  dept_name?: string;
  created_at?: string;
}

export async function fetchIntegrationInvites(): Promise<IntegrationInvite[]> {
  const data = await http.get<IntegrationInvite[] | null>(`/integrations/invites`);
  return data ?? [];
}

/** 接受/拒绝：接受后这条连接的通知才投到本部门成员（谁收仍由事件 actors 决定） */
export async function respondIntegrationInvite(id: number, accept: boolean): Promise<IntegrationInvite> {
  return http.post<IntegrationInvite>(`/integrations/invites/${id}`, { accept });
}
