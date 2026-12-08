/**
 * 导航可见性三层合成（D45 §5.2）：管理员策略 > 用户偏好 > 清单声明。
 *
 * | 层 | 载体 | 作用 |
 * |---|---|---|
 * | 作者默认 | 视图的 `nav`（auto / hidden） | hidden：不主动上栏，仍可从「应用」面板与插件页打开 |
 * | 管理员策略 | `navPolicy`（按插件） | 2 禁止进导航；1 强制显示且用户不可隐藏 |
 * | 用户偏好 | localStorage `bbc:navPrefs`（键带 uid） | pinned / hidden 两组视图键 |
 *
 * 合成：策略 2 → 不上栏；策略 1 → 必上栏；否则用户固定 → 上栏候选、用户隐藏 → 不上栏；
 * 都没有用户偏好时按清单（auto 上栏、hidden 不上栏）。
 *
 * 栏内容量：插件相关入口合计不超过 3 个（含「应用」入口）。候选 ≤3 全部上栏；>3 时栏内
 * 放优先级最高的 2 项（强制 > 固定 > 其余，同档按 order），其余经「应用」面板进入。
 */

import { userScopedKey } from '../../../shared/utils/userStorage';
import type { RegisteredView } from './types';

const NAV_PREFS_KEY = 'bbc:navPrefs';

/** 栏内插件入口的格数上限（含「应用」入口） */
export const RAIL_PLUGIN_SLOTS = 3;

export interface NavPrefs {
  pinned: string[];
  hidden: string[];
}

const EMPTY: NavPrefs = { pinned: [], hidden: [] };

function asList(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
}

export function readNavPrefs(): NavPrefs {
  try {
    const raw = localStorage.getItem(userScopedKey(NAV_PREFS_KEY));
    if (!raw) return { pinned: [], hidden: [] };
    const parsed = JSON.parse(raw) as Partial<NavPrefs> | null;
    return { pinned: asList(parsed?.pinned), hidden: asList(parsed?.hidden) };
  } catch {
    return { pinned: [], hidden: [] };
  }
}

function writeNavPrefs(next: NavPrefs): NavPrefs {
  try {
    localStorage.setItem(userScopedKey(NAV_PREFS_KEY), JSON.stringify(next));
  } catch {
    /* localStorage 不可用静默——仅本次会话生效 */
  }
  return next;
}

const without = (list: string[], key: string) => list.filter((k) => k !== key);

/** 固定到导航栏（与「隐藏」互斥） */
export function pinNavView(key: string): NavPrefs {
  const p = readNavPrefs();
  return writeNavPrefs({ pinned: [...without(p.pinned, key), key], hidden: without(p.hidden, key) });
}

/** 取消固定：只摘掉图钉，不改动可见性的其它两层（回到清单 / 管理员策略说了算） */
export function unpinNavView(key: string): NavPrefs {
  const p = readNavPrefs();
  return writeNavPrefs({ ...p, pinned: without(p.pinned, key) });
}

/** 从导航栏隐藏（与「固定」互斥） */
export function hideNavView(key: string): NavPrefs {
  const p = readNavPrefs();
  return writeNavPrefs({ pinned: without(p.pinned, key), hidden: [...without(p.hidden, key), key] });
}

export interface NavDecision {
  /** 是否上栏候选（还要过容量） */
  candidate: boolean;
  /** 右键菜单是否给「从导航栏隐藏」 */
  canHide: boolean;
  /** 「应用」面板是否给「固定到导航栏」 */
  canPin: boolean;
}

/** 三层合成的单条判定（纯函数） */
export function navDecision(v: RegisteredView, prefs: NavPrefs): NavDecision {
  if (v.navPolicy === 2) return { candidate: false, canHide: false, canPin: false };
  if (v.navPolicy === 1) return { candidate: true, canHide: false, canPin: false };
  if (prefs.hidden.includes(v.key)) return { candidate: false, canHide: false, canPin: true };
  if (prefs.pinned.includes(v.key)) return { candidate: true, canHide: true, canPin: false };
  const auto = v.view.nav !== 'hidden';
  return { candidate: auto, canHide: auto, canPin: !auto };
}

/** 栏内最终排哪几项（纯函数；入参是注册表的 nav 视图） */
export function railNavViews(
  navViews: RegisteredView[],
  prefs: NavPrefs,
): { rail: RegisteredView[]; overflow: boolean; candidates: RegisteredView[] } {
  const candidates = navViews.filter((v) => navDecision(v, prefs).candidate);
  if (candidates.length <= RAIL_PLUGIN_SLOTS) return { rail: candidates, overflow: false, candidates };
  const tier = (v: RegisteredView) => (v.navPolicy === 1 ? 0 : prefs.pinned.includes(v.key) ? 1 : 2);
  // 稳定排序：同档保持注册表里的 order 顺序
  const sorted = [...candidates].sort((a, b) => tier(a) - tier(b));
  // 腾一格给「应用」入口
  return { rail: sorted.slice(0, RAIL_PLUGIN_SLOTS - 1), overflow: true, candidates };
}

export { EMPTY as EMPTY_NAV_PREFS };
