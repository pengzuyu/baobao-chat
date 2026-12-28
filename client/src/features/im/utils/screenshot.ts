/**
 * 截图（2026-12-09 IM 截图·粘贴）——主窗侧桥：
 * - 全局快捷键：壳 `shot://hotkey` 事件 → `startFromHotkey()`：收起浮层（Esc 语义）→
 *   invoke shot_start（抓屏 + 开覆盖窗）。失败经 bbc:toast 提示（macOS 未授权屏幕录制、
 *   组合键被占用等）。
 * - 覆盖窗完成：壳 `shot://done` 事件（成品 PNG base64 随事件带上，不依赖主窗读系统
 *   剪贴板——WKWebView 读自家刚写的 PNG 不稳）→ 这里先写一份**事件总线**：当前会话
 *   输入框（MessageInput，useEffect 订阅）直接插卡；没有输入框在挂（不在聊天页）则
 *   toast「已复制到剪贴板」——用户粘贴即可（剪贴板已有成品）。
 * - 快捷键偏好：shot_get_hotkey / shot_set_hotkey / shot_get_hide_app / shot_set_hide_app
 *   （设置页用），本文件不持久化；displayShotHotkey 给设置页与输入框截图钮 tooltip 共用。
 */

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

/** 截图成品（主窗侧一次消费；MessageInput 订阅后取字节插卡） */
export const SHOT_IMAGE_EVENT = 'bbc:shot-image';

export interface ShotImagePayload {
  /** 成品 PNG 本机路径（工作空间 inbox/shot-<ts>.png） */
  path: string;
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

/** 快捷键唤醒：收起浮层 + 抓屏开覆盖窗（失败 toast） */
export async function startScreenshot(): Promise<void> {
  if (!isTauriHost()) return;
  // 收起当前浮层（弹窗/抽屉/搜索）：覆盖窗是独立窗口，但回来时不想看到残留的浮层
  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  try {
    await invoke('shot_start');
  } catch (e) {
    // 常驻通知（不走几秒就消失的 toast）：权限类报错用户需要照着文案去系统设置操作
    const msg = e instanceof Error ? e.message : String(e);
    void import('antd')
      .then(({ notification }) => {
        notification.warning({
          key: 'shot-error',
          duration: null,
          message: '截图无法启动',
          description: msg,
          style: { width: 460 },
        });
      })
      .catch(() => toast(`截图失败：${msg}`));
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
        await listen<{ type?: string; path?: string | null; width?: number; height?: number }>('shot://done', (e) => {
          const p = e.payload;
          if (p?.type !== 'done' || !p.path) return;
          // 成品已落盘到工作空间 inbox/（壳侧写），只传路径——字节不走 IPC（Retina 4K 一张
          // base64 30-60MB 经 WKWebView postMessage 会被静默丢弃）；输入框经 readPathFiles
          // 读文件，与拖入本机文件同链路（带 localPath，气泡卡片显示定位）
          const payload: ShotImagePayload = { path: p.path, width: p.width ?? 0, height: p.height ?? 0 };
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

export const isMacHost =
  typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

/** 壳侧键位串（Ctrl+Alt+A）→ 展示用符号（mac ⌃⌥A / win Ctrl+Alt+A）；设置页与输入框截图钮 tooltip 共用 */
export function displayShotHotkey(h: string): string {
  if (!isMacHost) return h;
  return h
    .split('+')
    .map((k) => {
      switch (k) {
        case 'Ctrl':
          return '⌃';
        case 'Alt':
          return '⌥';
        case 'Shift':
          return '⇧';
        case 'Super':
        case 'Command':
          return '⌘';
        default:
          return k.replace(/^Key/, '');
      }
    })
    .join('');
}

/** 当前截图快捷键（设置页 / 输入框截图钮 tooltip） */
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

/** 重置截图快捷键回默认（设置页）；返回壳侧报错文案（被占用等） */
export async function resetShotHotkey(): Promise<string | null> {
  if (!isTauriHost()) return '当前环境不支持';
  try {
    await invoke<string>('shot_reset_hotkey');
    return null;
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
}

/** 「截图时隐藏本应用」开关（设置页）：开=截图画面不含本窗口（截不到自身）；关=可截本应用界面 */
export async function getShotHideApp(): Promise<boolean> {
  if (!isTauriHost()) return false;
  return invoke<boolean>('shot_get_hide_app');
}

/** 改「截图时隐藏本应用」（设置页）；下一次截图即生效。返回壳侧报错文案 */
export async function setShotHideApp(hide: boolean): Promise<string | null> {
  if (!isTauriHost()) return '当前环境不支持';
  try {
    await invoke<boolean>('shot_set_hide_app', { hide });
    return null;
  } catch (e) {
    return e instanceof Error ? e.message : String(e);
  }
}

/** 截图成品文件名（输入框插卡用；MessageInput 消费事件时取） */
export function shotImageName(): string {
  return `截图-${stamp()}.png`;
}
