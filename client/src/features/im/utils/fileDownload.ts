/**
 * 聊天文件下载 + 本机副本（2026-12-03）。
 *
 * 此前三处下载入口（混排文件卡/独立文件卡/群文件列表）都走 window.open(票据,'_blank')——
 * 桌面壳没注册新窗口处理器，wry 对 window.open 直接丢弃，装包版点下载毫无反应。
 * 现统一走此模块：
 * - 桌面壳：取票 → sys_download_file 流式落盘到当前用户工作空间 downloads/
 *   （<根工作空间>/u-{uid}/workspace/downloads，按账号分区、随迁移整体搬走），进度/完成/失败
 *   经 download://* 事件回这里；完成即登记本机副本。
 * - 纯浏览器：取票 → fetch 转 blob → <a download>（文件名可控）。
 *
 * 本机副本（file_id → 本机路径）决定文件卡片的动作：已知且文件仍在 →「在文件管理器中
 * 定位」，否则「下载」。两个来源：下载完成（壳侧登记）、本机文件上传成功（rememberLocalCopy
 * 回填）——自己发出的文件因此不需要下载按钮，别人发的下载一次后同样变为定位。
 * 持久登记在壳侧用户目录（file-copies.json，按账号分区、登出不清）；这里只做进程内镜像，
 * 并把一批卡片挂载触发的查询合并成一次 invoke。
 */

import { useEffect } from 'react';
import { createElement } from 'react';
import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { message } from 'antd';
import { ApiError } from '../../../shared/api/http';
import { revealPath } from '../../../shared/attachments';
import { formatBytes } from '../../../shared/utils/format';
import { downloadUrl, getDownloadTicket } from '../api/files';

/** Tauri 宿主判定（与设置页同口径：有 __TAURI_INTERNALS__ 即桌面壳） */
export function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export interface DownloadProgress {
  received: number;
  /** 未知长度（无 Content-Length）为 null */
  total: number | null;
  /** 预留的落盘路径 */
  path: string;
}

interface FileCopyState {
  /** file_id → 本机路径（仅已知副本） */
  copies: Record<string, string>;
  /** 进行中的下载 */
  progress: Record<string, DownloadProgress>;
  /** 已向壳查询过的 file_id（没有副本的不因卡片重挂反复查） */
  checked: Record<string, true>;
  patchCopies: (patch: Record<string, string | undefined>) => void;
  setProgress: (fileId: string, p: DownloadProgress | null) => void;
  markChecked: (ids: string[]) => void;
}

export const useFileCopyStore = create<FileCopyState>((set) => ({
  copies: {},
  progress: {},
  checked: {},
  patchCopies: (patch) =>
    set((s) => {
      const copies = { ...s.copies };
      for (const [k, v] of Object.entries(patch)) {
        if (v) copies[k] = v;
        else delete copies[k];
      }
      return { copies };
    }),
  setProgress: (fileId, p) =>
    set((s) => {
      const progress = { ...s.progress };
      if (p) progress[fileId] = p;
      else delete progress[fileId];
      return { progress };
    }),
  markChecked: (ids) =>
    set((s) => {
      const checked = { ...s.checked };
      for (const id of ids) checked[id] = true;
      return { checked };
    }),
}));

/** 「在 Finder 中显示」的平台措辞（Windows=资源管理器；Linux=文件管理器） */
export function revealLabel(): string {
  const ua = typeof navigator !== 'undefined' ? navigator.userAgent : '';
  if (/Mac/i.test(ua)) return '在 Finder 中显示';
  if (/Win/i.test(ua)) return '在文件资源管理器中显示';
  return '在文件管理器中显示';
}

function notifyDone(path: string): void {
  const label = revealLabel();
  message.success({
    key: `dl-done-${path}`,
    duration: 6,
    content: createElement(
      'span',
      null,
      '已保存到工作空间 downloads/ · ',
      createElement('a', { onClick: () => void revealPath(path).catch(() => undefined) }, label),
    ),
  });
}

/**
 * 下载事件订阅（进程内只装一次；不随卡片卸载——发起下载后切会话，完成提示照常出现）。
 * 返回是否可用；装不上（非桌面壳/插件异常）由调用方回落浏览器式下载。
 */
let listenerReady: Promise<boolean> | null = null;
function ensureListener(): Promise<boolean> {
  if (!listenerReady) {
    listenerReady = (async () => {
      try {
        await listen<DownloadProgress & { fileId: string }>('download://progress', ({ payload }) => {
          const st = useFileCopyStore.getState();
          // 发起命令的回执还没到（极小文件已完成）时丢掉零星进度；完成事件不设此闸
          const cur = st.progress[payload.fileId];
          if (cur) st.setProgress(payload.fileId, { received: payload.received, total: payload.total, path: cur.path });
        });
        await listen<{ fileId: string; path: string }>('download://done', ({ payload }) => {
          const st = useFileCopyStore.getState();
          st.patchCopies({ [payload.fileId]: payload.path });
          st.setProgress(payload.fileId, null);
          notifyDone(payload.path);
        });
        await listen<{ fileId: string; path: string; error?: string | null }>('download://failed', ({ payload }) => {
          useFileCopyStore.getState().setProgress(payload.fileId, null);
          message.error(payload.error || '下载失败');
        });
        return true;
      } catch {
        listenerReady = null;
        return false;
      }
    })();
  }
  return listenerReady;
}

/** 批量查询合并：同一 tick 内多张卡片挂载只发一次 invoke */
const pendingIds = new Set<string>();
let flushTimer: number | null = null;

function loadCopies(fileId: string): void {
  const st = useFileCopyStore.getState();
  if (st.copies[fileId] || st.checked[fileId]) return;
  pendingIds.add(fileId);
  if (flushTimer !== null) return;
  flushTimer = window.setTimeout(() => {
    flushTimer = null;
    const ids = Array.from(pendingIds);
    pendingIds.clear();
    void invoke<{ items: Array<{ fileId: string; path: string }> }>('sys_file_copies_get', { fileIds: ids })
      .then((rep) => {
        const patch: Record<string, string> = {};
        for (const it of rep.items) patch[it.fileId] = it.path;
        const s = useFileCopyStore.getState();
        s.patchCopies(patch);
        s.markChecked(ids);
      })
      .catch(() => {
        /* 查询失败按「无副本」处理：卡片照常可下载 */
        useFileCopyStore.getState().markChecked(ids);
      });
  }, 0);
}

/** 登记本机副本（本机文件上传成功：file_id → 原路径）。非桌面壳/无路径=无事 */
export function rememberLocalCopy(fileId: string, path: string | undefined): void {
  if (!fileId || !path || !isTauriHost()) return;
  useFileCopyStore.getState().patchCopies({ [fileId]: path });
  void invoke('sys_file_copy_put', { fileId, path }).catch(() => undefined);
}

/** 下载到当前用户工作空间 downloads/（桌面壳）；浏览器回落 blob 下载。进行中不重复发起 */
export async function downloadFile(fileId: string, name: string): Promise<void> {
  if (useFileCopyStore.getState().progress[fileId]) return;
  const t = await getDownloadTicket(fileId);
  const url = downloadUrl(t.url);
  const safeName = name || 'download';
  if (isTauriHost() && (await ensureListener())) {
    const rep = await invoke<{ path: string }>('sys_download_file', { url, name: safeName, fileId });
    // 命令回执前已完成（done 事件先到并登记了副本）则不再置进度
    if (!useFileCopyStore.getState().copies[fileId]) {
      useFileCopyStore.getState().setProgress(fileId, { received: 0, total: null, path: rep.path });
    }
    return;
  }
  const resp = await fetch(url);
  if (!resp.ok) throw new ApiError(resp.status, `下载失败（HTTP ${resp.status}）`);
  const blobUrl = URL.createObjectURL(await resp.blob());
  const a = document.createElement('a');
  a.href = blobUrl;
  a.download = safeName;
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(blobUrl), 10_000);
}

/**
 * 文件卡片点击：已知本机副本 → 文件管理器定位；否则下载。
 * 定位失败=文件已被移走/删除：作废登记回落下载。
 * 取票失败抛 ApiError（未认领→全局兜底 toast）；壳命令失败是字符串，就地提示。
 */
export async function openFile(fileId: string, name?: string): Promise<void> {
  const st = useFileCopyStore.getState();
  const local = st.copies[fileId];
  if (local && isTauriHost()) {
    try {
      await revealPath(local);
      return;
    } catch {
      st.patchCopies({ [fileId]: undefined });
      void invoke('sys_file_copy_forget', { fileId }).catch(() => undefined);
    }
  }
  try {
    await downloadFile(fileId, name ?? 'download');
  } catch (e) {
    if (!(e instanceof ApiError)) message.error(e instanceof Error ? e.message : String(e));
  }
}

/** 卡片侧订阅：本机副本路径（无=undefined）与进行中的下载 */
export function useFileCopy(fileId: string | undefined): { path: string | undefined; downloading: DownloadProgress | undefined } {
  const path = useFileCopyStore((s) => (fileId ? s.copies[fileId] : undefined));
  const downloading = useFileCopyStore((s) => (fileId ? s.progress[fileId] : undefined));
  useEffect(() => {
    if (!fileId || !isTauriHost()) return;
    void ensureListener();
    loadCopies(fileId);
  }, [fileId]);
  return { path, downloading };
}

/** 下载进度文案：已知长度=百分比（封顶 99，完成即收起）；未知=已收字节数 */
export function downloadPctText(d: DownloadProgress): string {
  if (d.total && d.total > 0) return `${Math.min(99, Math.floor((d.received / d.total) * 100))}%`;
  return `已收 ${formatBytes(d.received)}`;
}
