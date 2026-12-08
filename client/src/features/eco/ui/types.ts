/**
 * 插件视图的类型（D45 §5.1）。`PluginUiView`（清单里的声明）在 api/plugins.ts；
 * 这里是注册表合成之后、容器与落位实际消费的那一条。
 */

import type { PluginUiView } from '../api/plugins';

/** 导航策略（按插件，服务端 eco_plugin.nav_policy）：0 随清单 / 1 强制显示 / 2 禁止进导航 */
export type NavPolicy = 0 | 1 | 2;

/** 注册表里的一条视图：已装 && 启用 && 清单里那条声明合法 */
export interface RegisteredView {
  /** `${pluginId}:${viewId}`——tab key、导航偏好、打开状态都用它 */
  key: string;
  pluginId: string;
  /** 展示名（清单 displayName，缺省回落 name） */
  pluginName: string;
  /** 协议地址里的版本段：已装=activeVersion，开发挂载=dev。升级后它变，容器按它重挂 */
  version: string;
  /** 「从本地目录加载」的副本 */
  dev: boolean;
  /** 清单里那条声明（本机清单带 entry 与 iconDataUrl） */
  view: PluginUiView;
  /** 入口地址（宿主取文本后以 srcdoc 注入，不把它直接当 src） */
  entryUrl: string;
  /** 入口所在目录（`<base href>`） */
  baseHref: string;
  /** 页面出站的目的地（清单 ui.api）；没声明就是 null */
  api: { baseUrl: string; allowedPaths: string[] } | null;
  /** 允许视图经宿主访问的 bbc 接口路径前缀 */
  bbcApiAllow: string[];
  navPolicy: NavPolicy;
}

export interface PluginViewRegistry {
  /** nav 落位：按 order 升序 */
  nav: RegisteredView[];
  /** dock 落位：按 order 升序 */
  dock: RegisteredView[];
  /** key → 视图 */
  all: Map<string, RegisteredView>;
}

/** 视图键 */
export const viewKey = (pluginId: string, viewId: string): string => `${pluginId}:${viewId}`;

/** 右坞 tab 的 key（与子任务 tab 的 `subagent:<runId>` 同在一个命名空间里，前缀区分） */
export const dockTabKey = (pluginId: string, viewId: string): string => `plugin:${pluginId}:${viewId}`;

/**
 * 整页视图的路由。`sub` 是视图内部路由（可带 query）：路径段逐段编码、query 原样
 * （视图给的是合法 query 串）——与 parsePluginViewPath 互逆
 */
export function pluginViewPath(pluginId: string, viewId: string, sub = ''): string {
  const cut = sub.indexOf('?');
  const pathname = cut < 0 ? sub : sub.slice(0, cut);
  const search = cut < 0 ? '' : sub.slice(cut);
  const encodedPath = pathname
    .replace(/^\//, '')
    .split('/')
    .filter((s) => s !== '')
    .map((s) => encodeURIComponent(decodeSegmentSafe(s)))
    .join('/');
  const base = `/apps/${encodeURIComponent(pluginId)}/${encodeURIComponent(viewId)}`;
  return `${base}${encodedPath ? `/${encodedPath}` : ''}${search}`;
}

const VIEW_KEY_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
const PLUGIN_KEY_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;

function decodeSegment(s: string): string | null {
  try {
    return decodeURIComponent(s);
  } catch {
    return null;
  }
}

/** 已是编码形态的段不再编码（否则 `%` 会被编成 `%25`）；解不出来的原样返回 */
function decodeSegmentSafe(s: string): string {
  return decodeSegment(s) ?? s;
}

/**
 * 解析整页视图的路由：`/apps/{pluginId}/{viewId}/{视图内部路由}`。
 * 两个键各自解一次码并过格式校验（解出来不合法的当没匹配——`..`、反斜杠进不了插件键）。
 * `sub` = 视图内部路由（路径段已解码，含 query；没有就是 /）
 */
export function parsePluginViewPath(
  pathname: string,
  search = '',
): { pluginId: string; viewId: string; sub: string } | null {
  const m = /^\/apps\/([^/]+)\/([^/]+)(\/[^#]*)?$/.exec(pathname);
  if (!m) return null;
  const pluginId = decodeSegment(m[1]);
  const viewId = decodeSegment(m[2]);
  if (!pluginId || !viewId || !PLUGIN_KEY_RE.test(pluginId) || !VIEW_KEY_RE.test(viewId)) return null;
  const rawRest = m[3] ?? '/';
  const cut = rawRest.indexOf('?');
  const segs = (cut < 0 ? rawRest : rawRest.slice(0, cut))
    .split('/')
    .map((seg) => (seg === '' ? '' : decodeSegment(seg)));
  if (segs.some((s) => s === null)) return null;
  return { pluginId, viewId, sub: `${segs.join('/')}${cut < 0 ? '' : rawRest.slice(cut)}${search}` };
}
