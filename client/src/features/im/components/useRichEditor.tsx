/**
 * 混排编辑器内核（2026-11-30 混排气泡改造）：
 * contenteditable 宿主（MessageInput 持有 DOM）+ 附件节点（contenteditable=false 的
 * span，React 组件经 createRoot 挂载——与气泡侧 RichContent 同款组件，用户拍板
 * 「输入框和发出去的气泡展示方式完全一样」）。
 *
 * 职责：附件插入（光标处/末尾）/移除、DOM↔元数据双向同步（文字节点归用户/输入法
 * 直接编辑，React 不回写文字——防光标跳动与 IME 打断）、纯文本投影（草稿/@提及/
 * 斜杠检测共用坐标）、发送时按 DOM 顺序收集发送计划 collectSendPlan（2026-12-01
 * 乐观先行：上传/发送编排移入 store.sendRich）。
 *
 * 坐标约定：纯文本投影里文字节点逐字符计、BR 计 1、附件节点计 0——投影walker
 * （projectionOf）/光标定位（locateChar）同源同规则，@提及替换区间才不错位。
 */

import { useEffect, useRef, useState, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { assetUrlSafe } from '../../../shared/attachments';
import { isInlineAttachment } from '../utils/sendAttachment';
import type { ContentSeg, RichSendBig, RichSendSmall } from '../model/types';
import { FileCardSeg, InlineImageSeg } from './RichContent';

/** 混排附件元数据（key↔meta；DOM 顺序为真值）。
 *  来源二选一：file=内存态 File（普通模式，发送时上传服务器）；
 *  path=本机绝对路径引用（机器人模式零痕迹，随提问交本机 Agent 不上传——
 *  2026-12-01 两模式统一混排编辑器）。path 项 standalone 恒 false：无上传代价全部内联 */
export interface RichAtt {
  key: string;
  file?: File;
  /** file 的来源本机路径（拖入/对话框选择才有）：上传成功后登记 file_id→此路径，
   *  气泡文件卡据此显示定位而非下载（2026-12-03）；仅随发送计划回传，不进消息体 */
  localPath?: string;
  /** 本机绝对路径（机器人模式附件；与 file 互斥） */
  path?: string;
  kind: 'img' | 'file';
  name: string;
  size: number;
  ext: string;
  contentType?: string;
  /** 图片本地预览（compose 模式直显；卸载/移除时 revoke） */
  previewUrl?: string;
  width?: number;
  height?: number;
  /** 上传态（发送时驱动；卡片经 root 重渲染反馈进度/失败） */
  progress: number;
  uploading: boolean;
  failed: boolean;
  fileId?: string;
  /** 大附件（> INLINE_MAX_BYTES）：不内联合成，发送时拆为独立消息紧随其后
   *  （2026-12-01 折中方案——文字不被大文件传输时间绑架）；卡片带「单独发送」角标 */
  standalone: boolean;
}

function extOf(name: string): string {
  const i = name.lastIndexOf('.');
  return i >= 0 ? name.slice(i + 1).toLowerCase() : '';
}

export function useRichEditor(onRemoved?: (key: string) => void) {
  /** contenteditable 宿主（MessageInput 绑定到 div） */
  const edRef = useRef<HTMLDivElement | null>(null);
  /** ⚠ 真值源=同步可变 ref（上传回调/收集段必须读到即时值——曾用渲染期镜像导致
   *  Promise.all 后 collectSegs 读到未刷新镜像，附件段整段丢失，2026-11-30）；
   *  atts(state) 仅为渲染镜像 */
  const attsRef = useRef<Record<string, RichAtt>>({});
  const [atts, setAtts] = useState<Record<string, RichAtt>>({});
  const seqRef = useRef(0);
  /** key → DOM 挂载点与 React root（卡片组件挂载/重渲染/卸载登记） */
  const nodesRef = useRef<Map<string, { span: HTMLElement; root: Root }>>(new Map());
  const syncView = () => setAtts({ ...attsRef.current });

  /** 单卡片组件（compose 模式：本地预览/进度/失败/移除）。
   *  standalone 大附件一律渲染为文件卡片（带「单独发送」角标 + × 移除）——即便是图片：
   *  内联小图组件无角标/移除，用户看不出它会被单独发 */
  const cardFor = (key: string, a: RichAtt): ReactNode =>
    a.kind === 'img' && !a.standalone ? (
      <InlineImageSeg
        seg={{ t: 'img', file_id: a.fileId ?? '', name: a.name, contentType: a.contentType, width: a.width, height: a.height }}
        mode="compose"
        previewUrl={a.previewUrl}
        progress={a.progress}
        uploading={a.uploading}
        failed={a.failed}
      />
    ) : (
      <FileCardSeg
        name={a.name}
        size={a.size}
        ext={a.ext}
        mode="compose"
        progress={a.progress}
        uploading={a.uploading}
        failed={a.failed}
        standalone={a.standalone}
        onRemove={() => {
          removeAtt(key);
          onRemoved?.(key);
        }}
      />
    );

  /** atts 变化 → 已挂载卡片重渲染（进度/失败态反馈） */
  useEffect(() => {
    for (const [key, reg] of nodesRef.current) {
      const a = attsRef.current[key];
      if (a) reg.root.render(cardFor(key, a));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [atts]);

  const removeAtt = (key: string) => {
    const reg = nodesRef.current.get(key);
    const a = attsRef.current[key];
    if (reg) {
      reg.root.unmount();
      reg.span.remove();
      nodesRef.current.delete(key);
    }
    if (a?.previewUrl) URL.revokeObjectURL(a.previewUrl);
    delete attsRef.current[key];
    syncView();
  };

  /** 附件节点落 DOM（光标处/末尾）+ createRoot 挂载登记（insertFile/insertPath 公共尾段） */
  const placeAttNode = (key: string): void => {
    const ed = edRef.current;
    if (!ed) return;
    const span = document.createElement('span');
    span.setAttribute('contenteditable', 'false');
    span.setAttribute('data-key', key);
    span.style.display = 'inline-block';
    span.style.verticalAlign = 'middle';
    span.style.margin = '2px 4px 2px 0';
    const sel = window.getSelection();
    // 光标在编辑器内且不在附件卡片内部（卡片 contenteditable=false，拖选区可能落入）
    // → 原位插入；否则追加末尾
    const range0 = sel && sel.rangeCount > 0 ? sel.getRangeAt(0) : null;
    const insideCard = !!range0?.startContainer.parentElement?.closest('[data-key]');
    const atCaret = !!range0 && ed.contains(range0.startContainer) && !insideCard;
    if (atCaret && range0 && sel) {
      const range = range0;
      range.deleteContents();
      range.insertNode(span);
      const r2 = document.createRange();
      r2.setStartAfter(span);
      r2.collapse(true);
      sel.removeAllRanges();
      sel.addRange(r2);
    } else {
      ed.appendChild(span);
    }
    const root = createRoot(span);
    nodesRef.current.set(key, { span, root });
  };

  /** 图片预览+尺寸探测（尽力而为）：气泡侧预留宽高防加载跳动。
   *  objectURL=内存 File 专用；路径引用走 asset 直出（revokeObjectURL 对非 blob URL
   *  是无操作，移除时统一 revoke 无害） */
  const probeImage = (key: string, url: string): void => {
    const probe = new Image();
    probe.onload = () => {
      const cur = attsRef.current[key];
      if (cur) {
        cur.width = probe.naturalWidth;
        cur.height = probe.naturalHeight;
        syncView();
      }
    };
    probe.src = url;
  };

  /** 在光标处插入附件节点（光标不在编辑器内则追加末尾）；返回 key */
  const insertFile = (file: File, kind: 'img' | 'file', localPath?: string): string => {
    const key = `k${++seqRef.current}`;
    const a: RichAtt = {
      key,
      file,
      ...(localPath ? { localPath } : {}),
      kind,
      name: file.name,
      size: file.size,
      ext: extOf(file.name),
      contentType: file.type || undefined,
      progress: 0,
      uploading: false,
      failed: false,
      standalone: !isInlineAttachment(file),
    };
    if (kind === 'img') {
      a.previewUrl = URL.createObjectURL(file);
      probeImage(key, a.previewUrl);
    }
    placeAttNode(key);
    attsRef.current[key] = a;
    syncView();
    edRef.current?.focus();
    return key;
  };

  /** 插入本机路径引用附件（机器人模式零痕迹，2026-12-01 两模式统一混排编辑器）：
   *  选择/拖拽/粘贴落盘后的路径经 statAttachments 取元数据后走此入口——编辑器卡片
   *  与普通模式同款（图片 asset 直出预览、文件类型化卡片），发送时不经历上传 */
  const insertPath = (meta: { path: string; name: string; size: number; kind: 'image' | 'file' }): string => {
    const key = `k${++seqRef.current}`;
    const a: RichAtt = {
      key,
      path: meta.path,
      kind: meta.kind === 'image' ? 'img' : 'file',
      name: meta.name,
      size: meta.size,
      ext: extOf(meta.name),
      progress: 0,
      uploading: false,
      failed: false,
      standalone: false, // 无上传代价，全部内联（「单独发送」是上传折中方案概念，不适用）
    };
    if (a.kind === 'img') {
      a.previewUrl = assetUrlSafe(meta.path);
      probeImage(key, a.previewUrl);
    }
    placeAttNode(key);
    attsRef.current[key] = a;
    syncView();
    edRef.current?.focus();
    return key;
  };

  const updateAtt = (key: string, patch: Partial<RichAtt>) => {
    const cur = attsRef.current[key];
    if (!cur) return;
    attsRef.current[key] = { ...cur, ...patch };
    syncView();
  };

  /** DOM → 纯文本投影（文字逐字符、BR=\n、附件子树跳过不计） */
  const projectionOf = (): string => {
    const ed = edRef.current;
    if (!ed) return '';
    let out = '';
    const walk = (n: Node): void => {
      if (n.nodeType === Node.TEXT_NODE) {
        out += n.textContent ?? '';
        return;
      }
      if (n.nodeType !== Node.ELEMENT_NODE) return;
      const el = n as HTMLElement;
      if (el.tagName === 'BR') {
        out += '\n';
        return;
      }
      if (el.getAttribute('data-key')) return; // 附件子树不进投影
      for (const c of Array.from(el.childNodes)) walk(c);
    };
    for (const c of Array.from(ed.childNodes)) walk(c);
    return out;
  };

  /** 光标前的投影偏移（@提及/斜杠定位用；与 projectionOf 同规则） */
  const caretPlainOffset = (): number => {
    const ed = edRef.current;
    const sel = window.getSelection();
    if (!ed || !sel || sel.rangeCount === 0) return projectionOf().length;
    const range = sel.getRangeAt(0);
    let total = 0;
    let found = false;
    const walk = (n: Node): boolean => {
      if (found) return true;
      if (n === range.startContainer) {
        if (n.nodeType === Node.TEXT_NODE) {
          total += Math.min(range.startOffset, n.textContent?.length ?? 0);
        } else {
          // 容器是元素节点（编辑器根 div / 空行等）：offset 是子节点序号，累加前 offset 个子节点
          for (const c of Array.from(n.childNodes).slice(0, range.startOffset)) {
            const el = c.nodeType === Node.ELEMENT_NODE ? (c as HTMLElement) : null;
            if (el?.getAttribute('data-key')) continue;
            if (el?.tagName === 'BR') total += 1;
            else total += c.textContent?.length ?? 0;
          }
        }
        found = true;
        return true;
      }
      if (n.nodeType === Node.TEXT_NODE) {
        total += n.textContent?.length ?? 0;
        return false;
      }
      if (n.nodeType === Node.ELEMENT_NODE) {
        const el = n as HTMLElement;
        if (el.tagName === 'BR') {
          total += 1;
          return false;
        }
        if (el.getAttribute('data-key')) return false;
        for (const c of Array.from(n.childNodes)) if (walk(c)) return true;
      }
      return false;
    };
    for (const c of Array.from(ed.childNodes)) if (walk(c)) break;
    return found ? total : projectionOf().length;
  };

  /** 投影偏移 → (node, offset)（@提及回填替换区间用；附件子树跳过） */
  const locateChar = (index: number): { node: Text; offset: number } | null => {
    const ed = edRef.current;
    if (!ed) return null;
    let remaining = index;
    const walk = (n: Node): { node: Text; offset: number } | null => {
      if (n.nodeType === Node.TEXT_NODE) {
        const len = (n.textContent ?? '').length;
        if (remaining <= len) return { node: n as Text, offset: remaining };
        remaining -= len;
        return null;
      }
      if (n.nodeType !== Node.ELEMENT_NODE) return null;
      const el = n as HTMLElement;
      if (el.tagName === 'BR') {
        remaining -= 1;
        return null;
      }
      if (el.getAttribute('data-key')) return null;
      for (const c of Array.from(el.childNodes)) {
        const hit = walk(c);
        if (hit) return hit;
      }
      return null;
    };
    for (const c of Array.from(ed.childNodes)) {
      const hit = walk(c);
      if (hit) return hit;
    }
    // 越界（index==长度）：落到末尾
    const last = ed.lastChild;
    if (last?.nodeType === Node.TEXT_NODE) return { node: last as Text, offset: (last.textContent ?? '').length };
    return null;
  };

  /** 投影区间替换（@提及回填；start/end 为投影坐标） */
  const replaceRange = (start: number, end: number, text: string): void => {
    const s = locateChar(start);
    const e = locateChar(end);
    if (!s || !e) return;
    const range = document.createRange();
    range.setStart(s.node, s.offset);
    range.setEnd(e.node, e.offset);
    range.deleteContents();
    if (text) {
      const tn = document.createTextNode(text);
      range.insertNode(tn);
      const sel = window.getSelection();
      const r2 = document.createRange();
      r2.setStart(tn, text.length);
      r2.collapse(true);
      sel?.removeAllRanges();
      sel?.addRange(r2);
    }
    edRef.current?.focus();
  };

  /** 光标处/末尾插入纯文本（emoji/@按钮路径；execCommand 保平文本节点） */
  const insertTextAtCaret = (text: string): void => {
    edRef.current?.focus();
    document.execCommand('insertText', false, text);
  };

  /** 聚焦编辑器并把光标落到投影末尾（进入会话/模式切换等自动聚焦场景：
   *  裸 focus 在 Chrome 落到开头，带草稿续写会插在句首——统一置末尾） */
  const focusAtEnd = (): void => {
    const ed = edRef.current;
    if (!ed) return;
    ed.focus({ preventScroll: true });
    const pos = locateChar(projectionOf().length);
    const sel = window.getSelection();
    if (pos && sel) {
      const r = document.createRange();
      r.setStart(pos.node, pos.offset);
      r.collapse(true);
      sel.removeAllRanges();
      sel.addRange(r);
    }
  };

  /** 光标处插入换行（Shift+Enter） */
  const insertLineBreak = (): void => {
    document.execCommand('insertLineBreak');
  };

  /** 按 DOM 顺序收集发送计划（2026-12-01 乐观先行：点击发送即收集，上传/发送编排
   *  全在 store.sendRich——气泡即时上屏，进度在气泡上反馈）。
   *  - segs：小件以占位段（file_id 空串）插入原 DOM 位置（保文字/图/文件交错顺序），
   *    上传完成后由 store 按 segIdx 回填真 id；
   *  - smalls：内联小件清单（带 segIdx 供回填/进度对位）；
   *  - bigs：独立大件清单（不进 segs，发送时各自成一条消息紧随其后）。 */
  const collectSendPlan = (): { text: string; segs: ContentSeg[]; smalls: RichSendSmall[]; bigs: RichSendBig[] } => {
    const ed = edRef.current;
    const segs: ContentSeg[] = [];
    const smalls: RichSendSmall[] = [];
    const bigs: RichSendBig[] = [];
    let text = '';
    const pushText = (s: string): void => {
      if (!s) return;
      text += s;
      const last = segs[segs.length - 1];
      if (last && last.t === 'text') last.s += s;
      else segs.push({ t: 'text', s });
    };
    const walk = (n: Node): void => {
      if (n.nodeType === Node.TEXT_NODE) {
        pushText(n.textContent ?? '');
        return;
      }
      if (n.nodeType !== Node.ELEMENT_NODE) return;
      const el = n as HTMLElement;
      if (el.tagName === 'BR') {
        pushText('\n');
        return;
      }
      const key = el.getAttribute('data-key');
      if (key) {
        const a = attsRef.current[key];
        if (a && a.file) {
          if (a.standalone) {
            bigs.push({ file: a.file, ext: a.ext, width: a.width, height: a.height, ...(a.localPath ? { localPath: a.localPath } : {}) });
          } else if (a.kind === 'img') {
            const segIdx = segs.length;
            segs.push({ t: 'img', file_id: '', name: a.name, contentType: a.contentType, width: a.width, height: a.height });
            smalls.push({ file: a.file, segIdx, kind: 'img', ext: a.ext, width: a.width, height: a.height, ...(a.localPath ? { localPath: a.localPath } : {}) });
          } else {
            const segIdx = segs.length;
            segs.push({ t: 'file', file_id: '', name: a.name, size: a.size, ext: a.ext });
            smalls.push({ file: a.file, segIdx, kind: 'file', ext: a.ext, ...(a.localPath ? { localPath: a.localPath } : {}) });
          }
        }
        return; // 卡片子树不深入
      }
      for (const c of Array.from(el.childNodes)) walk(c);
    };
    if (ed) for (const c of Array.from(ed.childNodes)) walk(c);
    return { text, segs, smalls, bigs };
  };

  /** 机器人模式收集（2026-12-01 两模式统一混排编辑器）：零痕迹链路不走上传——
   *  返回文字投影 + 路径附件平清单（交本机 Agent）+ 携带 path 的 segs（仅落本机
   *  提问气泡，与普通气泡同款 RichContent 渲染；永不随消息发送到服务端） */
  const collectAgentPlan = (): {
    text: string;
    segs: ContentSeg[];
    atts: Array<{ path: string; name: string; size: number; kind: 'image' | 'file'; mime?: string }>;
  } => {
    const ed = edRef.current;
    const segs: ContentSeg[] = [];
    const atts: Array<{ path: string; name: string; size: number; kind: 'image' | 'file'; mime?: string }> = [];
    let text = '';
    const pushText = (s: string): void => {
      if (!s) return;
      text += s;
      const last = segs[segs.length - 1];
      if (last && last.t === 'text') last.s += s;
      else segs.push({ t: 'text', s });
    };
    const walk = (n: Node): void => {
      if (n.nodeType === Node.TEXT_NODE) {
        pushText(n.textContent ?? '');
        return;
      }
      if (n.nodeType !== Node.ELEMENT_NODE) return;
      const el = n as HTMLElement;
      if (el.tagName === 'BR') {
        pushText('\n');
        return;
      }
      const key = el.getAttribute('data-key');
      if (key) {
        const a = attsRef.current[key];
        if (a?.path) {
          atts.push({ path: a.path, name: a.name, size: a.size, kind: a.kind === 'img' ? 'image' : 'file', mime: a.contentType });
          segs.push(
            a.kind === 'img'
              ? { t: 'img', file_id: '', name: a.name, contentType: a.contentType, width: a.width, height: a.height, path: a.path }
              : { t: 'file', file_id: '', name: a.name, size: a.size, ext: a.ext, path: a.path },
          );
        }
        return; // 卡片子树不深入
      }
      for (const c of Array.from(el.childNodes)) walk(c);
    };
    if (ed) for (const c of Array.from(ed.childNodes)) walk(c);
    return { text, segs, atts };
  };

  /** onInput 同步：清理 DOM 里已被删除（Backspace/剪切）的附件 + 回调投影 */
  const syncFromDom = (onProject: (text: string, caret: number) => void): void => {
    const ed = edRef.current;
    if (!ed) return;
    const present = new Set<string>();
    for (const el of Array.from(ed.querySelectorAll<HTMLElement>('[data-key]'))) {
      const k = el.getAttribute('data-key');
      if (k) present.add(k);
    }
    for (const key of Array.from(nodesRef.current.keys())) {
      if (!present.has(key)) {
        const reg = nodesRef.current.get(key);
        const a = attsRef.current[key];
        if (reg) {
          reg.root.unmount();
          nodesRef.current.delete(key);
        }
        if (a?.previewUrl) URL.revokeObjectURL(a.previewUrl);
        delete attsRef.current[key];
        onRemoved?.(key);
      }
    }
    syncView();
    onProject(projectionOf(), caretPlainOffset());
  };

  /** 清空编辑器（发送成功/会话切换/斜杠执行） */
  const clear = (): void => {
    const ed = edRef.current;
    for (const [, reg] of nodesRef.current) {
      reg.root.unmount();
      const a = attsRef.current[reg.span.getAttribute('data-key') ?? ''];
      if (a?.previewUrl) URL.revokeObjectURL(a.previewUrl);
    }
    nodesRef.current.clear();
    attsRef.current = {};
    if (ed) ed.innerHTML = '';
    syncView();
  };

  /** 发出已合成的部分（文字 + 内联小件），保留 standalone 大件节点原地继续上传
   *  （折中方案：混排消息先走，大文件留在编辑器里独立发送——用户拍板「文字不被
   *  大文件传输时间绑架」）。keepKeys=要保留的附件 key 集合 */
  const clearExcept = (keepKeys: Set<string>): void => {
    const ed = edRef.current;
    if (!ed) return;
    // 删除非保留的顶层子节点（文字/BR/已合成的小件卡片）
    for (const c of Array.from(ed.childNodes)) {
      const el = c.nodeType === Node.ELEMENT_NODE ? (c as HTMLElement) : null;
      const k = el?.getAttribute('data-key');
      if (k && keepKeys.has(k)) continue;
      if (k) {
        const reg = nodesRef.current.get(k);
        const a = attsRef.current[k];
        reg?.root.unmount();
        nodesRef.current.delete(k);
        if (a?.previewUrl) URL.revokeObjectURL(a.previewUrl);
        delete attsRef.current[k];
      }
      c.remove();
    }
    syncView();
  };

  /** 写入纯文本（草稿恢复/编辑态回填；\n→BR） */
  const setPlainText = (text: string): void => {
    const ed = edRef.current;
    if (!ed) return;
    ed.innerHTML = '';
    const lines = text.split('\n');
    lines.forEach((line, i) => {
      if (i > 0) ed.appendChild(document.createElement('br'));
      if (line) ed.appendChild(document.createTextNode(line));
    });
  };

  const attsList = (): RichAtt[] => Object.values(attsRef.current);

  return {
    edRef,
    atts,
    attsList,
    insertFile,
    insertPath,
    updateAtt,
    removeAtt,
    projectionOf,
    caretPlainOffset,
    replaceRange,
    insertTextAtCaret,
    focusAtEnd,
    insertLineBreak,
    collectSendPlan,
    collectAgentPlan,
    syncFromDom,
    clear,
    clearExcept,
    setPlainText,
  };
}
