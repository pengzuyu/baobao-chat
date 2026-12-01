/**
 * 引用附件预取（2026-12-01 拍板「图+小文件预取」）：机器人模式引用含附件的消息
 * 提问时，客户端取票下载（getDownloadTicket——与用户点击下载完全同链路，会话
 * 成员权校验在票务侧），字节经壳命令 agent_save_attachment 落用户工作空间
 * inbox/（与粘贴图同目录同授权面），本机路径随提问走 attachments 通道交 Agent
 * （「附带文件自动授权」拍板覆盖读权限）。
 *
 * - 「是否已下载」判据=本模块记账（IndexedDB meta：file_id→path），命中且文件
 *   仍在（agent_attach_stat 校验）即复用不重下；浏览器侧下载落系统目录不可追踪，
 *   也无须追踪——Agent 只认本模块管理的引用缓存；
 * - 闸门：图片无条件预取（引用看图最常见且必然小）；文件 ≤ INLINE_MAX_BYTES
 *   （8MB，与混排内联上限对齐）；超限/取票失败/下载失败/超时一律**不阻塞提问**，
 *   该段降级为引用块指引行（im_history 取 120s 下载链接，Agent 自取）；
 * - 纯浏览器 dev（无 invoke）/mock：整链降级指引行。
 */

import { localMetaGet, localMetaSet } from '../../../shared/api/localdb';
import { statAttachments, saveAttachmentBytes, type AttachmentMeta } from '../../../shared/attachments';
import { getDownloadTicket, downloadUrl } from '../api/files';
import { INLINE_MAX_BYTES } from '../utils/sendAttachment';
import type { ContentSeg, Message } from '../model/types';
import type { QuotedAttachment } from './quoteContext';

const CACHE_KEY = 'quote_att_cache';
/** 整段预取预算：超时即放弃剩余下载（降级指引），提问不被长时间阻塞 */
const PREFETCH_DEADLINE_MS = 12_000;

/** 引用消息附件段扫描：image/file/video/audio_clip 独立消息 + 混排 segs 的
 *  img/file 段（video/audio_clip 体积天然大，靠文件闸门自然走指引行） */
export function quotedAttachmentsOf(msg: Message): QuotedAttachment[] {
  const out: QuotedAttachment[] = [];
  const push = (kind: 'image' | 'file', fileId: unknown, name: unknown, size?: number) => {
    const fid = typeof fileId === 'string' ? fileId : '';
    if (!fid) return;
    out.push({ kind, fileId: fid, name: typeof name === 'string' && name ? name : 'attachment', size });
  };
  if (msg.type === 'text') {
    for (const s of ('segs' in msg.body ? msg.body.segs : undefined) ?? []) {
      if (s.t === 'img') push('image', s.file_id, s.name);
      else if (s.t === 'file') push('file', s.file_id, s.name, s.size);
    }
    return out;
  }
  // image/file/video/audio_clip 共用 FileMessageBody
  if ('file_id' in msg.body) {
    const b = msg.body as { file_id: string; name?: string; size?: number };
    const kind = msg.type === 'image' ? 'image' : 'file';
    push(kind, b.file_id, b.name, b.size);
  }
  return out;
}

type CacheMap = Record<string, { path: string; name: string }>;

async function cacheLoad(): Promise<CacheMap> {
  return (await localMetaGet<CacheMap>(CACHE_KEY)) ?? {};
}

async function cachePut(fid: string, path: string, name: string): Promise<void> {
  const map = await cacheLoad();
  map[fid] = { path, name };
  await localMetaSet(CACHE_KEY, map);
}

/** 逐段预取（保持入参顺序与一一对应——引用块行序=入参序）。缓存命中复用；
 *  下载成功回填 size（stat 权威，seg 常缺）。任何失败原样返回（path 空） */
export async function prefetchQuotedAttachments(list: QuotedAttachment[]): Promise<QuotedAttachment[]> {
  if (list.length === 0) return list;
  const deadline = Date.now() + PREFETCH_DEADLINE_MS;
  const cache = await cacheLoad().catch((): CacheMap => ({}));
  const out: QuotedAttachment[] = [];
  for (const a of list) {
    // 文件闸门：超限直接降级（size 未知按可预取处理——下载后由闸门事实兜底？
    // 不：未知大小的文件可能是 3GB——保守放行到下载前的 Content-Length 不可得，
    // 这里按「图片无条件、文件已知超限才跳过」拍板口径执行）
    if (a.kind === 'file' && typeof a.size === 'number' && a.size > INLINE_MAX_BYTES) {
      out.push(a);
      continue;
    }
    // 缓存命中且文件仍在 → 复用（stat 失败=已被清理/移动，按未命中重下）
    const hit = cache[a.fileId];
    if (hit) {
      try {
        const meta: AttachmentMeta[] = await statAttachments([hit.path]);
        out.push({ ...a, path: hit.path, size: meta[0]?.size });
        continue;
      } catch {
        /* 缓存失效，走重下 */
      }
    }
    if (Date.now() > deadline) {
      out.push(a);
      continue;
    }
    try {
      const t = await getDownloadTicket(a.fileId);
      const resp = await fetch(downloadUrl(t.url));
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const buf = new Uint8Array(await resp.arrayBuffer());
      const path = await saveAttachmentBytes(buf, a.name);
      const meta: AttachmentMeta[] = await statAttachments([path]);
      await cachePut(a.fileId, path, a.name);
      out.push({ ...a, path, size: meta[0]?.size ?? buf.length });
    } catch {
      out.push(a); // 取票/下载/落盘失败 → 降级指引行，不阻塞提问
    }
  }
  return out;
}

/** 预取结果 → 提问气泡 segs（仅取已预取段；未预取无卡片可渲染，引用条已可表达）。
 *  与机器人模式直发附件同构：path 段走 RichContent 本机渲染（图片 asset 直出/
 *  文件卡点击 Finder 定位） */
export function quotedSegsOf(atts: QuotedAttachment[]): ContentSeg[] {
  const out: ContentSeg[] = [];
  for (const a of atts) {
    if (!a.path) continue;
    const dot = a.name.lastIndexOf('.');
    out.push(
      a.kind === 'image'
        ? { t: 'img', file_id: '', name: a.name, path: a.path }
        : { t: 'file', file_id: '', name: a.name, size: a.size ?? 0, ext: dot >= 0 ? a.name.slice(dot + 1).toLowerCase() : '', path: a.path },
    );
  }
  return out;
}

/** 预取结果 → attachments 通道载荷（AttachmentPayload；仅已预取段） */
export function quotedPayloadsOf(atts: QuotedAttachment[]): Array<{ path: string; name: string; size: number; kind: 'image' | 'file'; mime?: string }> {
  return atts
    .filter((a) => !!a.path)
    .map((a) => ({ path: a.path!, name: a.name, size: a.size ?? 0, kind: a.kind }));
}
