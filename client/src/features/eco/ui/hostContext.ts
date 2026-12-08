/**
 * 握手里的 `hostContext`（D45 §6.3 / §6.4）：主题、样式变量、显示模式、语言、容器尺寸，
 * 外加 bbc 扩展（统一收在 `hostContext.bbc` 一个子对象下，不与官方字段混放）。
 *
 * 两套变量分开放，原因在官方 SDK 的校验：`styles.variables` 只认官方那 76 个键，别的键
 * 会被判非法——bbc 自家变量（`--bbc-*`）因此走 `bbc.vars`，由 bbc SDK 写回页面。
 *
 * bbc 变量不手工维护清单：挂载时从 document root 的计算样式里读出全部 `--bbc-*` 原样
 * 注入，以后 tokens.css 加变量，插件页面自动拿到。
 */

import pkg from '../../../../package.json';
import { DEVICE_NAME } from '../../../shared/brand';
import { useI18nStore } from '../../../shared/i18n';
import {
  isDarkScheme,
  mcpStyleVarsFrom,
  type McpStyleVars,
  type ThemeAccent,
  type ThemeScheme,
} from '../../../shared/ui/themeConstants';

/** 官方 SDK 2.1.0 的协议版本（LATEST_PROTOCOL_VERSION）；握手里原样回给视图 */
export const MCP_APPS_PROTOCOL_VERSION = '2026-01-26';

export interface HostContextInput {
  scheme: ThemeScheme;
  accent: ThemeAccent;
  placement: 'nav' | 'dock';
  plugin: { id: string; name: string; displayName?: string; version: string };
  viewId: string;
}

/** `hostContext.bbc`：bbc 扩展 */
export interface BbcHostExtension {
  placement: 'nav' | 'dock';
  plugin: { id: string; name: string; displayName?: string; version: string };
  viewId: string;
  /** 视图内部路由的当前段（首次挂载 = 进入时的路径；dock 重挂时还原） */
  initialPath: string;
  /** bbc 自家样式变量（`--bbc-*`） */
  vars: Record<string, string>;
}

export interface ContainerSize {
  width: number;
  height: number;
}

export interface HostContextBundle {
  /** 握手结果里的 `hostContext`（官方字段 + `bbc`） */
  context: Record<string, unknown>;
  /** 官方变量（另有一份写进入口的 `<head>`） */
  styleVars: McpStyleVars;
  /** bbc 变量 */
  bbcVars: Record<string, string>;
}

/** 从 document root 读出全部 `--bbc-*` 变量（providers 已按当前方案写入） */
export function bbcVarsFromDocument(): Record<string, string> {
  if (typeof document === 'undefined') return {};
  const out: Record<string, string> = {};
  try {
    const style = getComputedStyle(document.documentElement);
    for (let i = 0; i < style.length; i++) {
      const name = style[i];
      if (name.startsWith('--bbc-')) out[name] = style.getPropertyValue(name).trim();
    }
  } catch {
    /* 拿不到计算样式：只给官方变量 */
  }
  return out;
}

/**
 * 组一份 hostContext。`path` 是视图内部路由的当前段，`size` 是容器尺寸——尺寸为 0
 * （dock 里隐藏的实例）时省略 containerDimensions，官方 schema 只要求给的时候是正数
 */
export function buildHostContext(input: HostContextInput, path: string, size?: ContainerSize): HostContextBundle {
  const styleVars = mcpStyleVarsFrom(input.scheme, input.accent);
  const bbcVars = bbcVarsFromDocument();
  const displayMode = input.placement === 'nav' ? 'fullscreen' : 'inline';
  const context: Record<string, unknown> = {
    theme: isDarkScheme(input.scheme) ? 'dark' : 'light',
    styles: { variables: styleVars },
    displayMode,
    availableDisplayModes: [displayMode],
    locale: useI18nStore.getState().locale,
    timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
    platform: 'desktop',
    deviceCapabilities: {
      touch: typeof navigator !== 'undefined' && navigator.maxTouchPoints > 0,
      hover: true,
    },
  };
  if (size && size.width > 0 && size.height > 0) context.containerDimensions = { width: size.width, height: size.height };
  context.bbc = {
    placement: input.placement,
    plugin: input.plugin,
    viewId: input.viewId,
    initialPath: path,
    vars: bbcVars,
  } satisfies BbcHostExtension;
  return { context, styleVars, bbcVars };
}

/**
 * 两次 hostContext 之间变了的部分（只带变化的顶层键——官方约定 host-context-changed
 * 是「部分更新」；对象型的值整体替换）。没变回 null，调用方就不发
 */
export function diffHostContext(prev: Record<string, unknown>, next: Record<string, unknown>): Record<string, unknown> | null {
  const out: Record<string, unknown> = {};
  const keys = new Set([...Object.keys(prev), ...Object.keys(next)]);
  for (const k of keys) {
    const a = prev[k];
    const b = next[k];
    const same = a === b || JSON.stringify(a) === JSON.stringify(b);
    // 新值里没有的键不带（视图保留旧值）：带 null 过不了官方 schema
    if (!same && b !== undefined) out[k] = b;
  }
  return Object.keys(out).length > 0 ? out : null;
}

/** 握手结果里的 `hostInfo`（版本号与关于页同源：package.json） */
export const HOST_INFO = { name: DEVICE_NAME, version: pkg.version };
