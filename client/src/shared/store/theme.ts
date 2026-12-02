/**
 * 主题全局态（D01 §12.2-5：主题属全局态，归 shared/store）：
 * - mode：外观方案（浅色 + 四套深色，见 themeConstants SCHEMES）或 'system'（跟随 OS
 *   prefers-color-scheme）。2026-12-02 起深色不再是一个值而是四套方案——旧存量值 'dark'
 *   读入时映射为暮蓝 dusk（=原「深色」重分层后的样子），用户无感升级
 * - resolved 为实际生效的方案，驱动 <html data-theme> 与 antd ConfigProvider；
 *   data-theme 保持 light/dark 二值（只驱动只有两版的 CSS：暗色兜底/hljs/color-scheme）
 * - 跟随系统命中深色时落到「上次手选的深色方案」（localStorage bbc-theme-dark），
 *   未手选过=暮蓝——多套深色下的通行做法，切回系统模式不会把用户的深色偏好冲掉
 * - accent 主题色（D27 修订2）：六套预置主色，与 scheme 正交组合；只影响主色系
 *   （primary/hover/light/secondary 四档，见 themeConstants ACCENTS 注册表），不动灰阶/语义色；
 *   无需 html 属性/防闪烁——providers 在首帧内容前经 ConfigProvider + CSS 变量注入生效
 * - 持久化：localStorage('bbc-theme' / 'bbc-theme-dark' / 'bbc-accent')。主题是 UI 偏好而非业务数据，
 *   不受"业务数据禁止 localStorage（D01 §12.2-5）"红线约束；后续统一设置存储迁 Rust 层。
 * - 防闪烁：index.html 内联脚本在 React 挂载前已先行设置 data-theme（三处取值逻辑须与本文件同步）。
 */

import { create } from 'zustand';
import {
  ACCENTS,
  DEFAULT_ACCENT,
  DEFAULT_DARK_SCHEME,
  isDarkScheme,
  isScheme,
  type ThemeAccent,
  type ThemeScheme,
} from '../ui/themeConstants';

export type ThemeMode = ThemeScheme | 'system';
export type ResolvedTheme = ThemeScheme;
export type { ThemeAccent };

const STORAGE_KEY = 'bbc-theme';
/** 上次手选的深色方案（跟随系统命中深色时回落到它） */
const DARK_SCHEME_KEY = 'bbc-theme-dark';
const ACCENT_STORAGE_KEY = 'bbc-accent';

/** 存量值归一：'dark'（多套深色前唯一深色值）→ 暮蓝；非法值 → null */
function normalizeScheme(v: string | null): ThemeScheme | null {
  if (v === 'dark') return 'dusk';
  return isScheme(v) ? v : null;
}

function readLastDark(): ThemeScheme {
  return normalizeScheme(localStorage.getItem(DARK_SCHEME_KEY)) ?? DEFAULT_DARK_SCHEME;
}

function resolveMode(mode: ThemeMode): ThemeScheme {
  if (mode !== 'system') return mode;
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? readLastDark() : 'light';
}

function applyTheme(resolved: ThemeScheme) {
  document.documentElement.dataset.theme = isDarkScheme(resolved) ? 'dark' : 'light';
}

function readInitialMode(): ThemeMode {
  const saved = normalizeScheme(localStorage.getItem(STORAGE_KEY));
  // 2026-11-16 用户拍板：默认主题=亮色（11-14 曾拍暗色，真机嫌暗色难看后修订）；
  // 用户显式选过则尊重其选择
  return saved ?? (localStorage.getItem(STORAGE_KEY) === 'system' ? 'system' : 'light');
}

function readInitialAccent(): ThemeAccent {
  const saved = localStorage.getItem(ACCENT_STORAGE_KEY);
  // D27 修订2：默认晨蓝；注册表外的存量值（含旧键污染）一律回落默认
  return saved && saved in ACCENTS ? (saved as ThemeAccent) : DEFAULT_ACCENT;
}

interface ThemeState {
  mode: ThemeMode;
  resolved: ResolvedTheme;
  accent: ThemeAccent;
  setMode: (mode: ThemeMode) => void;
  setAccent: (accent: ThemeAccent) => void;
}

export const useThemeStore = create<ThemeState>((set) => ({
  mode: readInitialMode(),
  resolved: resolveMode(readInitialMode()),
  accent: readInitialAccent(),
  setMode: (mode) => {
    const resolved = resolveMode(mode);
    localStorage.setItem(STORAGE_KEY, mode);
    // 手选某套深色=同时记为「上次深色」，供跟随系统回落
    if (mode !== 'system' && isDarkScheme(mode)) localStorage.setItem(DARK_SCHEME_KEY, mode);
    applyTheme(resolved);
    set({ mode, resolved });
  },
  setAccent: (accent) => {
    localStorage.setItem(ACCENT_STORAGE_KEY, accent);
    set({ accent });
  },
}));

// system 模式跟随 OS 实时切换（模块级注册一次，随应用生命周期存活）
// 注意：此处位于 create 回调外，set/get 不可见——必须经 getState/setState（曾因裸用 get 白屏）
if (typeof window !== 'undefined') {
  const followSystem = () => {
    const s = useThemeStore.getState();
    if (s.mode !== 'system') return;
    const resolved = resolveMode('system');
    applyTheme(resolved);
    useThemeStore.setState({ resolved });
  };
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', followSystem);
  // 挂载时校正一次（防闪烁脚本仅推导初始值，此处以 store 为准）
  applyTheme(useThemeStore.getState().resolved);
}
