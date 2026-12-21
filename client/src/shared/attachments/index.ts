/**
 * Agent 附件共享层（2026-11-26）：工作台与聊天页机器人模式共用的附件能力。
 *
 * - 类型：AttachmentMeta（壳侧 agent_attach_stat 产出）/ PendingAttachment（待发区）；
 * - bridge：文件选择（plugin-dialog 多选）/ 粘贴图片落盘 / 元数据 / Finder 定位；
 * - hooks：useFileDrop（Tauri 原生拖拽事件——窗口 dragDropEnabled 缺省 true，
 *   HTML5 onDrop 不触发，必须走 onDragDropEvent）+ usePastedFiles（剪贴板文件，任意类型）。
 * - 拖拽接入两分层（2026-11-27 收敛）：只要路径 → useFileDrop 一行；
 *   要字节/File → useFileDrop + pathsToFiles 两行。
 *
 * 纯浏览器 dev/preview 下 invoke 不可用：选择/粘贴入口 try/catch 提示（附件是
 * 壳功能，mock 桥不提供剧本）。
 */

import { invoke } from '@tauri-apps/api/core';
import { convertFileSrc } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';

/** 附件元数据（壳 agent_attach_stat 返回项；协议 Attachment 的前端镜像） */
export interface AttachmentMeta {
  path: string;
  name: string;
  size: number;
  kind: 'image' | 'file';
}

/** 协议附件（sendMessage payload；camelCase 与 RT Attachment 同构） */
export type AttachmentPayload = AttachmentMeta & { mime?: string };

/** 每条消息附件上限（壳侧同步校验） */
export const MAX_ATTACHMENTS = 20;

/** 文件选择对话框（多选；返回本机绝对路径） */
export async function pickAttachmentPaths(title = '选择要发送给 Agent 的文件'): Promise<string[]> {
  const picked = await open({ multiple: true, title });
  if (!picked) return [];
  return Array.isArray(picked) ? picked : [picked];
}

/** 批量取元数据（存在性/大小/图片判定都在壳侧做，异常外抛给调用方提示） */
export async function statAttachments(paths: string[]): Promise<AttachmentMeta[]> {
  const rep = await invoke<{ items: AttachmentMeta[] }>('agent_attach_stat', { paths });
  return rep.items;
}

/** 本地图片 asset URL（缩略图/预览渲染；需壳侧已授权——图片进待发区时 agent_attach_stat
 *  即登记运行时 scope，📎/拖拽/粘贴三入口同覆盖；发送时再持久登记） */
export function assetUrl(path: string): string {
  return convertFileSrc(path);
}

/** assetUrl 安全版：纯浏览器 dev 无 __TAURI_INTERNALS__，convertFileSrc 同步抛
 *  （同 getCurrentWebview 坑）——渲染路径（气泡恢复/混排卡片预览）不可抛，回落空串
 *  由上层走错误态/占位降级 */
export function assetUrlSafe(path: string): string {
  try {
    return convertFileSrc(path);
  } catch {
    return '';
  }
}

/**
 * Tauri 拖拽路径数组 → File 数组（2026-11-27，自发版页上传上收为共享工具）。
 * 用途：需要自己读字节（直传/sha256/解包解析）的拖拽场景；只要路径的场景
 * 直接用 useFileDrop 回调里的 paths，不必转。链路：壳 sys_grant_asset_paths
 * 授权当次路径（运行时 scope 不落盘）→ asset 协议 fetch（响应带窗口源 CORS 头）
 * 读回 blob 转 File。纯浏览器 dev：invoke 不可用会抛错，HTML5 拖拽走 Dragger
 * 原生路径不经此。
 */
export async function pathsToFiles(paths: string[]): Promise<File[]> {
  return (await readPathFiles(paths)).map((x) => x.file);
}

/**
 * 同上，但每个 File 带来源路径（2026-12-03）：调用方若要「上传成功后登记本机副本」
 * （file_id→原路径，文件卡片据此显示定位而非下载）用此版——拖入/经对话框选择的本机
 * 文件才有路径，<input type=file> 与剪贴板粘贴拿不到。
 */
export async function readPathFiles(paths: string[]): Promise<Array<{ file: File; path: string }>> {
  await invoke('sys_grant_asset_paths', { paths });
  const out: Array<{ file: File; path: string }> = [];
  for (const p of paths) {
    const name = p.split(/[\\/]/).pop() || p;
    // 图片走壳侧分块读字节（sys_read_file_chunk），不经 asset 协议：asset 图与页面跨源，
    // <img>→canvas→toBlob 在两端都同步抛「污染」错误且 Promise 永不 resolve（Windows
    // 「Tainted canvases may not be exported」/ macOS「The operation is insecure」，2026-12-28），
    // fetch(asset://) 在 WKWebView 同样抛 SecurityError。顺带保留原格式（原 canvas 路径把
    // jpg/gif 一律转成 png）；非图片仍走 fetch（文档/压缩包等，不经 canvas 无污染问题）
    const type = imageMimeOf(name);
    if (type) {
      out.push({ file: new File([await readBytesViaChunks(p)], name, { type }), path: p });
      continue;
    }
    const res = await fetch(convertFileSrc(p));
    if (!res.ok) throw new Error(`读取拖入文件失败：HTTP ${res.status}（${name}）`);
    out.push({ file: new File([await res.blob()], name), path: p });
  }
  return out;
}

const IMAGE_MIME: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  bmp: 'image/bmp',
};

function imageMimeOf(name: string): string | null {
  const ext = name.split('.').pop()?.toLowerCase() ?? '';
  return IMAGE_MIME[ext] ?? null;
}

/** 壳侧按块读文件字节（1MB/块，base64 经 IPC 回传）：整文件一次 invoke 回不来（postMessage 字符串上限） */
async function readBytesViaChunks(path: string): Promise<Uint8Array<ArrayBuffer>> {
  const CH = 1 << 20;
  const parts: Uint8Array[] = [];
  let offset = 0;
  for (;;) {
    const r = await invoke<{ data: string; total: number }>('sys_read_file_chunk', { path, offset, len: CH });
    const bin = atob(r.data);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    parts.push(bytes);
    offset += bytes.length;
    if (bytes.length < CH || offset >= r.total) break;
  }
  const all = new Uint8Array(offset);
  let o = 0;
  for (const b of parts) {
    all.set(b, o);
    o += b.length;
  }
  return all;
}

/** 在文件管理器中定位 */
export async function revealPath(path: string): Promise<void> {
  await invoke('sys_reveal_path', { path });
}

/** 剪贴板图片落盘（写入用户工作空间 inbox/，返回本机路径） */
export async function savePastedImage(bytes: Uint8Array): Promise<string> {
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  const b64 = btoa(binary);
  const rep = await invoke<{ path: string }>('agent_paste_image', { dataBase64: b64 });
  return rep.path;
}

/**
 * 剪贴板文件落盘（2026-12-03，工作台 Composer 与聊天页机器人模式共用）：剪贴板不暴露
 * 原路径（WKWebView 实测 types=["Files"]、text/plain 为空），只能把字节落到用户自己的
 * 工作空间 inbox/ 后按路径引用——零痕迹口径不变。图片沿用 agent_paste_image（嗅探格式、
 * paste-<ts> 命名）；嗅探不认的图片格式（bmp/heic/svg…）与其它类型走 agent_save_attachment
 * 保留原文件名。空文件外抛给调用方提示；大小不设限（2026-12-23 与壳侧同步放开）
 */
export async function savePastedFile(file: File): Promise<string> {
  if (file.size <= 0) throw new Error(`「${file.name || '粘贴内容'}」是空文件`);
  const bytes = new Uint8Array(await file.arrayBuffer());
  if (file.type.startsWith('image/')) {
    try {
      return await savePastedImage(bytes);
    } catch {
      /* 非 png/jpeg/gif/webp 的图片格式：按普通文件落盘保留原名 */
    }
  }
  return saveAttachmentBytes(bytes, file.name || `粘贴文件-${Date.now()}`);
}

/** IM 引用附件预取落盘（2026-12-01「图+小文件预取」拍板）：下载字节写入用户
 *  工作空间 inbox/（与粘贴图同目录），返回本机路径随提问交 Agent。壳侧只取
 *  name 末段防穿越+重名毫秒前缀+运行时 asset scope（气泡预览先于发送授权） */
export async function saveAttachmentBytes(bytes: Uint8Array, name: string): Promise<string> {
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  const b64 = btoa(binary);
  const rep = await invoke<{ path: string }>('agent_save_attachment', { dataBase64: b64, name });
  return rep.path;
}

/** 文件大小人性化（format.ts 单源补充：附件场景内聚，避免跨域 import 泛化） */
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
