/**
 * Git 克隆桥（2026-12-28 添加项目·Git 仓库）：工作台「+」的「Git 仓库」入口。
 *
 * - 克隆由壳侧执行（git_clone.rs：`git clone --progress`，认证复用本机 Git 环境），
 *   这里只封装 `git_clone_start`（校验不过直接 reject）+ `git://clone-*` 事件按 id 路由
 *   成一次 Promise：成功 resolve 目标路径，失败 reject 结构化错误（code/message/log）。
 * - 事件监听进程内只装一次，且必须先于 start 装好——登记在 invoke 之后才会回，早到的
 *   进度事件按 id 查不到处理方就丢（只影响最早的几帧，完成/失败事件不受此限）。
 * - 「保存位置」记在本机 localStorage，下次克隆默认沿用（首次由用户自己选）。
 * - 非桌面壳（浏览器演示桥）：无 Git 能力，一律 reject desktop_only。
 */

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

export interface CloneProgress {
  /** prepare=远程枚举/压缩（无百分比进度可展示）/ receive=接收对象 / resolve=解析增量 / checkout=检出 */
  phase: 'prepare' | 'receive' | 'resolve' | 'checkout';
  percent: number;
  received?: number | null;
  total?: number | null;
  /** git 原文，如 "36.80 MiB" */
  bytes?: string | null;
  /** git 原文，如 "8.20 MiB/s" */
  speed?: string | null;
}

/** 壳侧结构化错误：code 见 git_clone.rs 头部清单；path 只在目录类错误带；log=stderr 尾部（凭据已打码） */
export interface CloneError {
  code: string;
  message: string;
  path?: string;
  log?: string[];
}

export interface CloneHandlers {
  onProgress?: (p: CloneProgress) => void;
  onLog?: (line: string) => void;
}

export interface CloneParams {
  url: string;
  parentDir: string;
  dirName: string;
}

interface Pending extends CloneHandlers {
  resolve: (path: string) => void;
  reject: (e: CloneError) => void;
}

const pending = new Map<string, Pending>();

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function asCloneError(raw: unknown, fallback: string): CloneError {
  if (raw && typeof raw === 'object' && typeof (raw as CloneError).code === 'string') {
    const e = raw as CloneError;
    return { code: e.code, message: e.message || fallback, path: e.path, log: e.log };
  }
  // 壳侧 serde 直出对象；若拿到字符串（旧壳/桥异常）按未知错误处理并保留原文
  return { code: 'unknown', message: typeof raw === 'string' && raw ? raw : fallback };
}

let listenerReady: Promise<boolean> | null = null;
function ensureListener(): Promise<boolean> {
  if (!listenerReady) {
    listenerReady = (async () => {
      const unsubs: UnlistenFn[] = [];
      try {
        unsubs.push(
          await listen<{ id: string; progress: CloneProgress }>('git://clone-progress', ({ payload }) => {
            pending.get(payload.id)?.onProgress?.(payload.progress);
          }),
        );
        unsubs.push(
          await listen<{ id: string; line: string }>('git://clone-log', ({ payload }) => {
            pending.get(payload.id)?.onLog?.(payload.line);
          }),
        );
        unsubs.push(
          await listen<{ id: string; path: string }>('git://clone-done', ({ payload }) => {
            const p = pending.get(payload.id);
            pending.delete(payload.id);
            p?.resolve(payload.path);
          }),
        );
        unsubs.push(
          await listen<{ id: string; error: CloneError }>('git://clone-failed', ({ payload }) => {
            const p = pending.get(payload.id);
            pending.delete(payload.id);
            p?.reject(asCloneError(payload.error, '克隆失败'));
          }),
        );
        return true;
      } catch {
        unsubs.forEach((u) => u());
        listenerReady = null;
        return false;
      }
    })();
  }
  return listenerReady;
}

/** 发起克隆：`done` resolve=克隆完成后的仓库目录绝对路径，reject=校验失败或克隆失败（含取消 cancelled）；
 *  `id` 供 cancelGitClone 使用 */
export interface CloneHandle {
  id: string;
  done: Promise<string>;
}

function cloneError(code: string, message: string): CloneError {
  return { code, message };
}

export async function startGitClone(params: CloneParams, handlers: CloneHandlers = {}): Promise<CloneHandle> {
  if (!isTauriHost()) {
    throw cloneError('desktop_only', '克隆仓库需要桌面端：请在 BaobaoChat 桌面应用里添加项目');
  }
  if (!(await ensureListener())) {
    throw cloneError('desktop_only', '无法连接桌面壳（事件通道不可用）');
  }
  const id = crypto.randomUUID?.() ?? `gc-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  const done = new Promise<string>((resolve, reject) => {
    pending.set(id, { ...handlers, resolve, reject });
  });
  // 防泄漏：克隆失败/取消后没人 catch 的 rejection 只是通知载体，这里挂个空 catch
  done.catch(() => undefined);
  try {
    await invoke('git_clone_start', { id, url: params.url, parentDir: params.parentDir, dirName: params.dirName });
  } catch (e) {
    pending.delete(id);
    throw asCloneError(e, '无法开始克隆');
  }
  return { id, done };
}

/** 取消进行中的克隆（壳侧 kill 子进程并清理本次写入；随后 done 以 cancelled reject） */
export async function cancelGitClone(id: string): Promise<void> {
  if (!isTauriHost()) return;
  await invoke('git_clone_cancel', { id }).catch(() => undefined);
}

/** 从仓库地址推导项目目录名：`…/team/demo.git` / `git@host:team/demo.git` / `…:2222/x/demo` → demo */
export function suggestDirName(url: string): string {
  const s = url
    .trim()
    .replace(/[?#].*$/, '')
    .replace(/\/+$/, '');
  const last = s.split(/[/:]/).pop() ?? '';
  return last.replace(/\.git$/i, '').trim();
}

const PARENT_KEY = 'bbc:git-clone-parent';

/** 上次使用的保存位置（本机偏好，换设备各自记） */
export function lastCloneParent(): string {
  try {
    return window.localStorage.getItem(PARENT_KEY) ?? '';
  } catch {
    return '';
  }
}

export function rememberCloneParent(dir: string): void {
  try {
    window.localStorage.setItem(PARENT_KEY, dir);
  } catch {
    // 隐私模式等存不进去：下次再选一次，不阻断
  }
}
