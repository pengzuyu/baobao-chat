/**
 * 附件交互 hooks（2026-11-26）：
 * - useFileDrop：Tauri 原生拖拽（窗口 dragDropEnabled 缺省 true，WebView 的
 *   HTML5 onDrop 不触发——必须走 getCurrentWebview().onDragDropEvent）；
 *   hover 高亮用 enter/leave 计数（over 事件高频，不驱动 React 状态）。
 * - useImagePaste：粘贴事件里取剪贴板图片（原始 File），调用方自行分流——
 *   agent 走壳命令落盘（agent_paste_image），IM 进待发区（2026-11-30）。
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

/** 粘贴图片 → onImagePaste（原始 File，保 mime/文件名；调用方自行分流：
 *  agent 落盘路径引用 / IM 待发区直收 File——2026-11-30 待发区改造） */
export function useImagePaste(enabled: boolean, onImagePaste: (file: File) => void): void {
  const cbRef = useRef(onImagePaste);
  cbRef.current = onImagePaste;

  useEffect(() => {
    if (!enabled) return;
    const onPaste = (e: ClipboardEvent) => {
      const items = e.clipboardData?.items;
      if (!items) return;
      for (const item of items) {
        if (item.kind === 'file' && item.type.startsWith('image/')) {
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
