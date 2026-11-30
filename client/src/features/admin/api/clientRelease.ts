/**
 * 管理后台 · 客户端发布（D39）：安装包上传（预签名直传对象存储）→ 发布/撤回/回滚。
 *
 * 流程（上传）：
 *   1) presign 取直传票据 {storage_key, upload_url}
 *   2) PUT 文件到 upload_url（浏览器直传 RustFS，不经 Go 服务）
 *   3) 本地算 sha256 + 读 .sig 文本 → register 登记草稿
 * 发布/撤回/回滚：按行（版本×平台）操作，各平台线上版本独立推进；回滚=把该平台目标版本的
 * published_at 提到最新（清单指针）。platform 缺省时服务端按整版本处理（兼容只传 version 的旧调用）。
 */

import { http } from '../../../shared/api/http';

export interface ClientRelease {
  id: number;
  version: string;
  channel: string;
  platform: string;
  filename: string;
  size: number;
  sha256: string;
  storage_key: string;
  has_signature: boolean;
  notes: string;
  status: 'draft' | 'published' | 'revoked';
  published_at?: string;
  created_at: string;
}

export interface ReleaseList {
  items: ClientRelease[];
  /** 各平台线上版本里 semver 最高者（旧字段，保留兼容） */
  live_version: string;
  /** 各平台线上版本（平台键→版本号；该平台 published_at 最新者所属版本）。旧服务端不回此字段 */
  live_platforms?: Record<string, string>;
}

export interface PresignResp {
  storage_key: string;
  upload_url: string;
  expires_in: number;
}

export async function apiReleaseList(channel: string): Promise<ReleaseList> {
  return http.get<ReleaseList>(`/admin/client-releases?channel=${encodeURIComponent(channel)}`);
}

export async function apiReleasePresign(body: {
  version: string;
  channel: string;
  platform: string;
  filename: string;
}): Promise<PresignResp> {
  return http.post<PresignResp>('/admin/client-releases/presign', body);
}

export async function apiReleaseRegister(body: {
  version: string;
  channel: string;
  platform: string;
  filename: string;
  size: number;
  sha256: string;
  storage_key: string;
  signature: string;
  notes: string;
}): Promise<ClientRelease> {
  return http.post<ClientRelease>('/admin/client-releases', body);
}

export async function apiReleasePublish(
  version: string,
  channel: string,
  platform?: string,
): Promise<{ published: number }> {
  return http.post<{ published: number }>('/admin/client-releases/publish', { version, channel, platform });
}

export async function apiReleaseRevoke(
  version: string,
  channel: string,
  platform?: string,
): Promise<{ revoked: number }> {
  return http.post<{ revoked: number }>('/admin/client-releases/revoke', { version, channel, platform });
}

export async function apiReleaseRollback(
  version: string,
  channel: string,
  platform?: string,
): Promise<{ rolled_back_to: string; platform?: string }> {
  return http.post<{ rolled_back_to: string; platform?: string }>('/admin/client-releases/rollback', {
    version,
    channel,
    platform,
  });
}

export async function apiReleaseDelete(id: number): Promise<{ ok: boolean }> {
  return http.delete<{ ok: boolean }>(`/admin/client-releases/${id}`);
}

/** 浏览器直传文件到预签名 URL（不经应用服务） */
export async function putFileDirect(uploadUrl: string, file: File): Promise<void> {
  const res = await fetch(uploadUrl, { method: 'PUT', body: file });
  if (!res.ok) throw new Error(`直传失败：HTTP ${res.status}`);
}

/** 本地计算 SHA-256（hex；70MB 内一次性读入内存可接受） */
export async function sha256Hex(file: File): Promise<string> {
  const buf = await file.arrayBuffer();
  const digest = await crypto.subtle.digest('SHA-256', buf);
  return Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, '0'))
    .join('');
}