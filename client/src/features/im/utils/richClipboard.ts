/**
 * 混排消息剪贴板（2026-12-01「混排一起复制，粘贴重现」）：
 * - 复制侧：text/plain=文字投影兜底（外部纯文本目标可粘）+ text/html=带 data-bbc-rich
 *   标记的混排 HTML——图片段内嵌 data URL（取原图，粘贴重现不降质）、文件段携带
 *   file_id 元数据（外部富文本目标看到 [文件] 名字；自家粘贴侧凭票取回字节重现）。
 *   纯 image/file 消息同走此链（此前复制只得「[图片]」文字占位）。
 * - 粘贴侧：parseRichPasteHtml 只认自家标记（DOMParser 惰性解析不注入文档），
 *   图片 data URL → File（普通模式走上传链/机器人模式落盘转路径引用零痕迹），
 *   文件段凭 file_id 取票下载 → File 重插编辑器（机器人模式无上传链路，降级文字占位）。
 * - 剪贴板手势约束（WKWebView/Safari）：clipboard.write 必须在用户手势内调用——
 *   取票/拉图是网络异步，手势等不起；用 ClipboardItem 的 Promise 值在手势内同步
 *   发起、数据就绪后落盘（Safari 系 API 原生设计，Chromium 108+ 同样支持）。
 *   ClipboardItem 不可用/写入失败 → 回落 writeText（保底不劣化于旧版纯文字复制）。
 */

import { invoke } from '@tauri-apps/api/core';
import { assetUrlSafe } from '../../../shared/attachments';
import { downloadUrl, getDownloadTicket } from '../api/files';
import type { ContentSeg, ImgSeg, Message } from '../model/types';

/** 自家混排 HTML 标记（粘贴侧识别唯一依据；外部目标不受影响正常渲染） */
const RICH_MARKER = 'data-bbc-rich';

/* ── 复制侧 ── */

function escapeHtml(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
}

/** 混排 segs → 纯文本投影（图片/文件以 digest 占位——与会话摘要 digestOf 同风格，
 *  外部纯文本目标粘贴不丢「这里曾有图/文件」的信息） */
export function plainOfSegs(segs: ContentSeg[]): string {
  return segs
    .map((s) => (s.t === 'text' ? s.s : s.t === 'img' ? '[图片]' : `[文件]${s.name ?? ''}`))
    .join('');
}

/** 消息 → 复制用 segs（混排 body.segs 原样；纯 text/image/file 消息包装成段——
 *  image 带附言 caption 作文字段；其余类型返回 null 走旧 copyTextOf 文案） */
export function copyableSegsOf(msg: Message): ContentSeg[] | null {
  if (msg.type === 'text' && 'text' in msg.body) {
    return msg.body.segs?.length ? msg.body.segs : [{ t: 'text', s: msg.body.text }];
  }
  if (msg.type === 'image' && 'file_id' in msg.body) {
    const segs: ContentSeg[] = [{ t: 'img', file_id: msg.body.file_id, name: msg.body.name, width: msg.body.width, height: msg.body.height }];
    if (msg.body.caption) segs.unshift({ t: 'text', s: msg.body.caption });
    return segs;
  }
  if (msg.type === 'file' && 'file_id' in msg.body) {
    return [{ t: 'file', file_id: msg.body.file_id, name: msg.body.name, size: msg.body.size, ext: msg.body.ext }];
  }
  return null; // system/语音/表情/视频/agent 卡：维持旧 digest 文案
}

/** 单图段字节（原图优先，粘贴重现不降质）：服务端段凭票拉流（同 InlineImageSeg
 *  链路）；本机 path 段（机器人提问气泡）先 sys_grant_asset_paths 授权再 asset
 *  协议拉字节。失败外抛由调用方降级占位 */
async function fetchSegBlob(seg: ImgSeg): Promise<Blob> {
  if (seg.file_id) {
    const t = await getDownloadTicket(seg.file_id);
    const resp = await fetch(downloadUrl(t.url));
    if (!resp.ok) throw new Error(`status ${resp.status}`);
    return resp.blob();
  }
  if (seg.path) {
    try {
      await invoke('sys_grant_asset_paths', { paths: [seg.path] });
    } catch {
      // 纯浏览器 dev 无 invoke：授权不可用，asset 直出未授权路径会 404，交上层降级
    }
    const resp = await fetch(assetUrlSafe(seg.path));
    if (!resp.ok) throw new Error(`status ${resp.status}`);
    return resp.blob();
  }
  throw new Error('img seg 无 file_id/path');
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(r.result as string);
    r.onerror = () => reject(r.error ?? new Error('blob→dataURL 失败'));
    r.readAsDataURL(blob);
  });
}

/** segs + 已取图片字节 → 自家混排 HTML（图片内嵌 data URL；文件段带元数据，
 *  外部富文本目标回退显示 [文件] 名字） */
async function buildRichHtml(segs: ContentSeg[]): Promise<string> {
  const parts: string[] = [`<div ${RICH_MARKER}="1">`];
  for (const s of segs) {
    if (s.t === 'text') {
      parts.push(escapeHtml(s.s).replace(/\n/g, '<br>'));
    } else if (s.t === 'img') {
      try {
        const blob = await fetchSegBlob(s);
        const mime = blob.type || 'image/png';
        const url = mime.startsWith('image/') ? await blobToDataUrl(blob) : '';
        if (url) {
          parts.push(`<img ${RICH_MARKER}-seg="img" src="${url}" data-name="${escapeHtml(s.name ?? '')}">`);
          continue;
        }
      } catch {
        // 取图失败：降级占位文字（其余段继续——部分成功优于整条失败）
      }
      parts.push('[图片]');
    } else {
      parts.push(
        `<span ${RICH_MARKER}-seg="file" data-fid="${escapeHtml(s.file_id)}" data-name="${escapeHtml(s.name ?? '')}"` +
          ` data-size="${s.size ?? ''}" data-ext="${escapeHtml(s.ext ?? '')}">[文件]${escapeHtml(s.name ?? '')}</span>`,
      );
    }
  }
  parts.push('</div>');
  return parts.join('');
}

/** 手势内同步发起剪贴板写入（值用 Promise 延迟供给）；ClipboardItem 不可用或写入
 *  拒绝（手势失效兜底）→ 返回 false 由调用方回落 writeText */
function writeClipboardDeferred(plainP: Promise<string>, htmlP: Promise<string>): boolean {
  if (typeof ClipboardItem === 'undefined' || !navigator.clipboard?.write) return false;
  try {
    const item = new ClipboardItem({
      // TS DOM 类型只收 Blob；Promise 值是 Safari 系 API 原生形态，运行时合法
      'text/plain': plainP as unknown as Blob,
      'text/html': htmlP as unknown as Blob,
    });
    void navigator.clipboard.write([item]).catch(() => undefined); // 失败由调用方回落兜底
    return true;
  } catch {
    return false;
  }
}

/** 消息复制主入口（ChatPage onCopy）：混排/纯图/纯文件走富复制（plain+html 双写）；
 *  其余类型与富写入不可用时回落旧 writeText 文案。返回 false=两种通道皆失败 */
export async function copyMsgRich(msg: Message, fallbackText: string): Promise<boolean> {
  const segs = copyableSegsOf(msg);
  if (!segs) return writeTextSafe(fallbackText);
  const plain = plainOfSegs(segs);
  const htmlP = buildRichHtml(segs);
  if (writeClipboardDeferred(Promise.resolve(plain), htmlP)) return true;
  // 回落：等数据就绪后尽力写纯文本（此时手势多半已失效，允许失败）
  try {
    await htmlP;
  } catch {
    // 忽略：html 组装失败不影响 plain 回落
  }
  return writeTextSafe(plain);
}

/** 灯箱「复制图片」：src 字节 → 统一转 PNG（ClipboardItem 图像类以 image/png 支持面
 *  最稳）→ 手势内同步发起写入（取数延迟供值）。返回 false=环境不支持，调用方提示 */
export async function copyImageFromSrc(src: string): Promise<boolean> {
  if (typeof ClipboardItem === 'undefined' || !navigator.clipboard?.write) return false;
  const pngP = (async (): Promise<Blob> => {
    const resp = await fetch(src);
    if (!resp.ok) throw new Error(`status ${resp.status}`);
    const blob = await resp.blob();
    if (blob.type === 'image/png') return blob;
    // 非 PNG（jpeg/webp…）经 canvas 转码；耗时换兼容（ WKWebView 对非 png 写入不稳）
    const bmp = await createImageBitmap(blob);
    const canvas = document.createElement('canvas');
    canvas.width = bmp.width;
    canvas.height = bmp.height;
    canvas.getContext('2d')?.drawImage(bmp, 0, 0);
    return await new Promise<Blob>((resolve, reject) =>
      canvas.toBlob((b) => (b ? resolve(b) : reject(new Error('toBlob 失败'))), 'image/png'),
    );
  })();
  try {
    const item = new ClipboardItem({ 'image/png': pngP as unknown as Blob });
    await navigator.clipboard.write([item]);
    return true;
  } catch {
    return false;
  }
}

async function writeTextSafe(text: string): Promise<boolean> {
  try {
    await navigator.clipboard?.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/* ── 粘贴侧 ── */

/** 富粘贴解析项（自家标记 HTML → 还原清单） */
export type RichPasteItem =
  | { t: 'text'; s: string }
  | { t: 'img'; bytes: ArrayBuffer; mime: string; name?: string }
  | { t: 'file'; fid: string; name?: string; size?: number; ext?: string };

/** 解析自家混排 HTML（含标记才返回项清单，否则 null 交回通用粘贴分支）。
 *  DOMParser 惰性文档解析：只读文本与 data 属性、fetch data: URL，不注入活文档；
 *  剪贴板里他源 HTML 一律放过。async 因图片 data URL 需取回字节 */
export async function parseRichPasteHtml(html: string): Promise<RichPasteItem[] | null> {
  if (!html.includes(RICH_MARKER)) return null;
  const doc = new DOMParser().parseFromString(html, 'text/html');
  const root = doc.querySelector(`[${RICH_MARKER}]`);
  if (!root) return null;
  const items: RichPasteItem[] = [];
  const walk = async (n: Node): Promise<void> => {
    if (n.nodeType === Node.TEXT_NODE) {
      const s = n.textContent ?? '';
      if (s) items.push({ t: 'text', s });
      return;
    }
    if (n.nodeType !== Node.ELEMENT_NODE) return;
    const el = n as HTMLElement;
    if (el.tagName === 'BR') {
      items.push({ t: 'text', s: '\n' });
      return;
    }
    if (el.tagName === 'IMG' && el.getAttribute(`${RICH_MARKER}-seg`) === 'img') {
      const src = el.getAttribute('src') ?? '';
      try {
        const resp = await fetch(src);
        // ⚠ Response.type 是 'basic'/'cors' 类别不是 mime——data URL 的类型在 content-type 头
        const mime = resp.headers.get('content-type')?.split(';')[0] || 'image/png';
        items.push({ t: 'img', bytes: await resp.arrayBuffer(), mime, name: el.getAttribute('data-name') || undefined });
      } catch {
        items.push({ t: 'text', s: '[图片]' }); // 字节取回失败降级占位
      }
      return;
    }
    if (el.getAttribute(`${RICH_MARKER}-seg`) === 'file') {
      const size = Number(el.getAttribute('data-size'));
      items.push({
        t: 'file',
        fid: el.getAttribute('data-fid') ?? '',
        name: el.getAttribute('data-name') || undefined,
        size: Number.isFinite(size) && size > 0 ? size : undefined,
        ext: el.getAttribute('data-ext') || undefined,
      });
      return;
    }
    for (const c of Array.from(el.childNodes)) await walk(c);
  };
  for (const c of Array.from(root.childNodes)) await walk(c);
  return items;
}
