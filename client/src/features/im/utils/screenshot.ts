/**
 * 截图（2026-12-09 IM 截图·粘贴）——主窗侧桥：
 * - 全局快捷键：壳 `shot://hotkey` 事件 → `startFromHotkey()`：收起浮层（Esc 语义）→
 *   invoke shot_start（抓屏 + 开覆盖窗）。失败经 bbc:toast 提示（macOS 未授权屏幕录制、
 *   组合键被占用等）。
 * - 覆盖窗完成：壳 `shot://done` 事件（成品 PNG base64 随事件带上，不依赖主窗读系统
 *   剪贴板——WKWebView 读自家刚写的 PNG 不稳）→ 这里先写一份**事件总线**：当前会话
 *   输入框（MessageInput，useEffect 订阅）直接插卡；没有输入框在挂（不在聊天页）则
 *   toast「已复制到剪贴板」——用户粘贴即可（剪贴板已有成品）。
 * - 快捷键偏好：shot_get_hotkey / shot_set_hotkey（设置页用），本文件不持久化。
 */

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

/** 截图成品（主窗侧一次消费；MessageInput 订阅后取字节插卡） */
export const SHOT_IMAGE_EVENT = 'bbc:shot-image';

export interface ShotImagePayload {
  bytes: Uint8Array;
  width: number;
  height: number;
}

/** 壳事件是否可监听（非 Tauri 宿主：纯浏览器 dev 无截图能力，全部静默） */
function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function toast(text: string): void {
  window.dispatchEvent(new CustomEvent('bbc:toast', { detail: text }));
}

/** 截图成品时间戳（yyyyMMdd-HHmmss）——与粘贴截图命名同口径 */
function stamp(): string {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
}

function base64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** 快捷键唤醒：收起浮层 + 抓屏开覆盖窗（失败 toast） */
export async function startScreenshot(): Promise<void> {
  if (!isTauriHost()) return;
  // 收起当前浮层（弹窗/抽屉/搜索）：覆盖窗是独立窗口，但回来时不想看到残留的浮层
  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  try {
    await invoke('shot_start');
  } catch (e) {
    toast(`截图失败：${e instanceof Error ? e.message : String(e)}`);
  }
}

/** 订阅壳事件：shot://hotkey（唤醒）/ shot://done（成品）。返回取消函数 */
export function bindScreenshotEvents(): () => void {
  if (!isTauriHost()) return () => undefined;
  const unsubs: UnlistenFn[] = [];
  let disposed = false;
  void (async () => {
    try {
      unsubs.push(
        await listen('shot://hotkey', () => {
          void startScreenshot();
        }),
      );
      unsubs.push(
        await listen<{ type?: string; pngBase64?: string; width?: number; height?: number }>('shot://done', (e) => {
          const p = e.payload;
          if (!p?.pngBase64) return;
          const payload: ShotImagePayload = {
            bytes: base64ToBytes(p.pngBase64),
            width: p.width ?? 0,
            height: p.height ?? 0,
          };
          // 当前会话输入框消费（消费者 preventDefault 表示「已插卡」）；无人消费=只在
          // 剪贴板，toast 提示用户自行粘贴
          const consumed = !window.dispatchEvent(
            new CustomEvent<ShotImagePayload>(SHOT_IMAGE_EVENT, { detail: payload, cancelable: true }),
          );
          if (!consumed) toast('截图已复制到剪贴板');
        }),
      );
    } catch {
      /* 壳旧版本无此事件：静默 */
    }
    if (disposed) unsubs.forEach((u) => u());
  })();
  return () => {
    disposed = true;
    unsubs.forEach((u) => u());
  };
}

/** 当前截图快捷键（设置页） */
export async function getShotHotkey(): Promise<string> {
  if (!isTauriHost()) return '';
  return invoke<string>('shot_get_hotkey');
}

/** 改截图快捷键（设置页）；返回壳侧报错文案（被占用等） */
export async function setShotHotkey(hotkey: string): Promise<string | null> {
  if (!isTauriHost()) return '当前环境不支持';
  try {
    await invoke<string>('shot_set_hotkey', { hotkey });
    return null;
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
}

/** 截图成品文件名（输入框插卡用；MessageInput 消费事件时取） */
export function shotImageName(): string {
  return `截图-${stamp()}.png`;
}
