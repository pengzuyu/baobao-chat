/**
 * 本机文件动作（2026-12-28 对话文件展示对标 ZCode）：打开（系统默认应用）/ 定位 /
 * 用编辑器打开 / 已安装编辑器探测。壳命令在 agent_commands.rs（sys_open_path /
 * sys_open_with / sys_editors_installed / sys_reveal_path）；失败一律 toast 壳侧中文文案
 */

import { useEffect, useState } from 'react';
import { message } from 'antd';
import { invalidatePath } from './pathExists';

export interface EditorInfo {
  id: string;
  name: string;
}

function errText(e: unknown): string {
  // 壳命令 Err(String) 经 invoke 以字符串抛出（非 Error 实例），String(e) 取原文
  return typeof e === 'string' ? e : e instanceof Error ? e.message : String(e);
}

/** 系统默认应用打开（目录=进目录；可执行后缀壳侧拒绝）；失败作废存在性缓存（文件已不在） */
export async function openPathDefault(path: string): Promise<void> {
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('sys_open_path', { path });
  } catch (e) {
    invalidatePath(path);
    message.error(errText(e) || '打开失败');
  }
}

/** 在文件管理器中定位（失败=文件已删/移走：提示 + 作废存在性缓存，芯片退回普通行内码） */
export async function revealPath(path: string): Promise<void> {
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('sys_reveal_path', { path });
  } catch (e) {
    invalidatePath(path);
    message.error(errText(e) || '文件不存在或已被移动');
  }
}

/** 用编辑器打开（带行号：VS Code 系 -g path:line、JetBrains --line）；editorId 空=默认应用 */
export async function openWithEditor(editorId: string | null, path: string, line?: number): Promise<void> {
  if (!editorId) return openPathDefault(path);
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('sys_open_with', { editorId, path, line: line ?? null });
  } catch (e) {
    message.error(errText(e) || '打开失败');
  }
}

const LAST_EDITOR_KEY = 'bbc:path-open-editor';

export function lastEditorId(): string | null {
  return localStorage.getItem(LAST_EDITOR_KEY);
}

export function rememberEditor(id: string): void {
  localStorage.setItem(LAST_EDITOR_KEY, id);
}

let editorsPromise: Promise<EditorInfo[]> | null = null;

/** 已安装编辑器（白名单∩文件系统，壳侧查一次即缓存；探测失败按无编辑器处理） */
export function loadEditors(): Promise<EditorInfo[]> {
  if (!editorsPromise) {
    editorsPromise = import('@tauri-apps/api/core')
      .then(({ invoke }) => invoke<EditorInfo[]>('sys_editors_installed'))
      .catch(() => [] as EditorInfo[]);
  }
  return editorsPromise;
}

/** 右键菜单打开时才探测（enabled）；上次用过的编辑器排前 */
export function useInstalledEditors(enabled: boolean): EditorInfo[] | null {
  const [list, setList] = useState<EditorInfo[] | null>(null);
  useEffect(() => {
    if (!enabled || list) return;
    let alive = true;
    void loadEditors().then((all) => {
      if (!alive) return;
      const last = lastEditorId();
      setList([...all].sort((a, b) => Number(b.id === last) - Number(a.id === last)));
    });
    return () => {
      alive = false;
    };
  }, [enabled, list]);
  return list;
}
