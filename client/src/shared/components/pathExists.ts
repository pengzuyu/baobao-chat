/**
 * 路径存在性缓存（2026-12-10 输出定位）：正文里像路径的文本渲染时区分「真文件」
 * （出定位芯片）与「示意/写错的路径」（保持普通行内码，不出图标）。
 *
 * - 查询壳 sys_paths_exist（只查存在、不授权、目录也算），按解析后的绝对路径缓存；
 *   同一 tick 多个路径合并一次 invoke（流式期同一路径反复出现只查一次）
 * - 定位失败（文件已被移走/删除）由 invalidatePath 作废，下次渲染重查
 * - 非桌面壳：不查、恒 unknown（上层按「不出图标」处理）
 */

import { useCallback, useEffect, useState } from 'react';

export type PathExists = 'unknown' | 'yes' | 'no';

const cache = new Map<string, boolean>();
const listeners = new Map<string, Set<() => void>>();
let queue: string[] = [];
let timer: number | null = null;

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function notify(path: string): void {
  listeners.get(path)?.forEach((fn) => fn());
}

function flush(): void {
  timer = null;
  const batch = queue;
  queue = [];
  if (batch.length === 0) return;
  void import('@tauri-apps/api/core')
    .then(({ invoke }) => invoke<boolean[]>('sys_paths_exist', { paths: batch }))
    .then((flags) => {
      batch.forEach((p, i) => {
        cache.set(p, flags[i] === true);
        notify(p);
      });
    })
    .catch(() => {
      // 查询失败按「未知」处理：不出图标（宁可少出，不误导）；不落缓存，下次渲染重试
      batch.forEach(notify);
    });
}

function ensure(path: string): void {
  if (cache.has(path) || queue.includes(path) || !isTauriHost()) return;
  queue.push(path);
  if (timer === null) timer = window.setTimeout(flush, 0);
}

function subscribe(path: string, fn: () => void): () => void {
  let set = listeners.get(path);
  if (!set) {
    set = new Set();
    listeners.set(path, set);
  }
  set.add(fn);
  return () => {
    set?.delete(fn);
  };
}

/** 路径存在性（同步读缓存；未查过=unknown 并在 effect 里发起查询）。订阅常驻：
 *  已知态下缓存被 invalidatePath 作废也要收到通知重渲（否则芯片残留到下次无关重渲） */
export function usePathExists(path: string | null): PathExists {
  const [, setTick] = useState(0);
  const force = useCallback(() => setTick((v) => v + 1), []);
  const known = path ? cache.get(path) : undefined;
  useEffect(() => {
    if (!path) return;
    const off = subscribe(path, force);
    if (known === undefined) ensure(path);
    return off;
  }, [path, known, force]);
  if (!path || known === undefined) return 'unknown';
  return known ? 'yes' : 'no';
}

/** 作废缓存（定位失败=文件已不在原处）：下次渲染重查 */
export function invalidatePath(path: string): void {
  if (cache.delete(path)) notify(path);
}
