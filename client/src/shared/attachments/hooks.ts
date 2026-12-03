/**
 * 附件交互 hooks（2026-11-26）：
 * - useFileDrop：Tauri 原生拖拽（窗口 dragDropEnabled 缺省 true，WebView 的
 *   HTML5 onDrop 不触发——必须走 getCurrentWebview().onDragDropEvent）；
 *   hover 高亮用 enter/leave 计数（over 事件高频，不驱动 React 状态）。
 * - usePastedFiles：粘贴事件里取剪贴板文件（原始 File，任意类型），调用方自行分流——
 *   agent 走壳命令落盘，IM 进混排编辑器（2026-11-30 待发区起，2026-12-03 放宽类型）。
 */

import { useEffect, useRef, useState } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';

/** 原生拖拽文件 → onPaths 回调；返回 hover 态（整窗范围，输入区高亮用） */
export function useFileDrop(enabled: boolean, onPaths: (paths: string[]) => void): boolean {
  const [dragOver, setDragOver] = useState(false);
  const onPathsRef = useRef(onPaths);
  onPathsRef.current = onPaths;

  useEffect(() => {
    if (!enabled) {
      setDragOver(false);
      return;
    }
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    let depth = 0;
    try {
      void getCurrentWebview()
        .onDragDropEvent((event) => {
          if (cancelled) return;
          if (event.payload.type === 'enter') {
            depth = 1;
            setDragOver(true);
          } else if (event.payload.type === 'over') {
            if (!dragOver) setDragOver(true);
          } else if (event.payload.type === 'leave') {
            depth = Math.max(0, depth - 1);
            if (depth === 0) setDragOver(false);
          } else if (event.payload.type === 'drop') {
            depth = 0;
            setDragOver(false);
            const paths = event.payload.paths;
            if (paths.length > 0) onPathsRef.current(paths);
          }
        })
        .then((un) => {
          if (cancelled) un();
          else unlisten = un;
        })
        .catch(() => undefined);
    } catch {
      // 纯浏览器 dev：无 Tauri internals，getCurrentWebview() 取 metadata 同步抛
      // （此前仅 .catch 兜 Promise 拒绝，2026-11-30 IM 页纯浏览器走查整页撞 ErrorBoundary）
      return;
    }
    return () => {
      cancelled = true;
      unlisten?.();
    };
    // dragOver 在闭包内只做「已高亮短路」，不作为依赖（避免 over 高频重挂）
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [enabled]);

  return dragOver;
}

/** 剪贴板文件 → onFile（原始 File，保 mime/文件名；调用方自行分流：agent 落盘路径
 *  引用 / IM 混排编辑器直收 File）。
 *  2026-12-03 从「只认 image/*」放宽到任意类型：此前非图片文件粘贴不拦截，而 WebKit 的
 *  默认粘贴对文件什么都不插入（WKWebView 实测：items 只给 {kind:"file",type}、字节可读、
 *  text/plain 为空），用户看到的是「粘了没反应」。纯文本粘贴不拦，原样交给输入框 */
export function usePastedFiles(enabled: boolean, onFile: (file: File) => void): void {
  const cbRef = useRef(onFile);
  cbRef.current = onFile;

  useEffect(() => {
    if (!enabled) return;
    const onPaste = (e: ClipboardEvent) => {
      const items = e.clipboardData?.items;
      if (!items) return;
      for (const item of items) {
        if (item.kind === 'file') {
          const f = item.getAsFile();
          if (!f) continue;
          e.preventDefault();
          cbRef.current(f);
          return;
        }
      }
    };
    document.addEventListener('paste', onPaste);
    return () => document.removeEventListener('paste', onPaste);
  }, [enabled]);
}
