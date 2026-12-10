/**
 * 视图注册表（D45 §5.1）——前端唯一事实来源。
 *
 * - 数据源：壳命令 `plugin_list_local`（本机清单），只收「已装 && 启用 && manifest.ui.views 非空」
 * - 更新：壳在装 / 卸 / 启禁 / 开发挂载之后发 `plugin://changed` → 这里失效重取
 * - 管理员导航策略：`GET /eco/plugins/nav-policy`；拉不到按「随清单」降级，不弹全局提示
 * - 容错：本机清单里不合法的视图（落位不认识、缺 entry、id 不合法）跳过并打一条 warn，
 *   不让一个坏插件拖垮导航栏
 */

import { useEffect, useMemo } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { qk } from '../../../shared/api/keys';
import { ApiError } from '../../../shared/api/http';
import { countPluginUpdates, fetchLocalPluginsStrict, fetchNavPolicies, listenPluginChanged, type LocalPlugin } from '../api/plugins';
import { pluginUiDirUrl, pluginUiUrl } from './pluginUiUrl';
import { viewKey, type NavPolicy, type PluginViewRegistry, type RegisteredView } from './types';

const VIEW_ID_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
const PLUGIN_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;

function asPolicy(v: unknown): NavPolicy {
  return v === 1 || v === 2 ? v : 0;
}

/** 纯函数：本机清单 + 导航策略 → 注册表（走查夹具直接调它断言） */
export function buildViewRegistry(list: LocalPlugin[], policies: Record<string, number>): PluginViewRegistry {
  const nav: RegisteredView[] = [];
  const dock: RegisteredView[] = [];
  const all = new Map<string, RegisteredView>();
  for (const p of list) {
    if (!p || !p.enabled || !p.activeVersion || !p.pluginId || !PLUGIN_ID_RE.test(p.pluginId)) continue;
    const ui = p.manifest?.ui;
    const views = Array.isArray(ui?.views) ? ui.views : [];
    if (views.length === 0) continue;
    const pluginName = p.manifest.displayName || p.manifest.name || p.pluginId;
    for (const v of views) {
      if (!v || typeof v.id !== 'string' || !VIEW_ID_RE.test(v.id) || !v.entry) {
        console.warn('[plugin-views] 跳过不合法的视图声明', p.pluginId, v);
        continue;
      }
      if (v.placement !== 'nav' && v.placement !== 'dock') {
        console.warn('[plugin-views] 跳过落位不认识的视图', p.pluginId, v.id, v.placement);
        continue;
      }
      const item: RegisteredView = {
        key: viewKey(p.pluginId, v.id),
        pluginId: p.pluginId,
        pluginName,
        version: p.activeVersion,
        dev: !!p.devSource,
        view: v,
        entryUrl: pluginUiUrl(p.pluginId, p.activeVersion, v.entry),
        baseHref: pluginUiDirUrl(p.pluginId, p.activeVersion, v.entry),
        api: ui?.apiBaseUrl
          ? { baseUrl: ui.apiBaseUrl, allowedPaths: Array.isArray(ui.apiAllowedPaths) ? ui.apiAllowedPaths : [] }
          : null,
        bbcApiAllow: Array.isArray(ui?.bbcApiAllow) ? ui.bbcApiAllow : [],
        navPolicy: asPolicy(policies[p.pluginId]),
      };
      // 同一视图键出现两次（不该发生）→ 以先到的为准
      if (all.has(item.key)) continue;
      all.set(item.key, item);
      (v.placement === 'nav' ? nav : dock).push(item);
    }
  }
  // 同落位内按 order 升序；order 相同按标题，保证两次启动顺序一致
  const byOrder = (a: RegisteredView, b: RegisteredView) =>
    (a.view.order ?? 0) - (b.view.order ?? 0) || a.view.title.localeCompare(b.view.title, 'zh-CN');
  nav.sort(byOrder);
  dock.sort(byOrder);
  return { nav, dock, all };
}

async function fetchPoliciesQuietly(): Promise<Record<string, number>> {
  try {
    return await fetchNavPolicies();
  } catch (e) {
    // 策略只是导航显隐的修饰：拿不到就按「随清单」走，不弹全局错误
    if (e instanceof ApiError) e.claim();
    return {};
  }
}

/** 订阅壳事件：本机插件有变化就失效注册表（装 / 卸 / 启禁 / 开发挂载） */
export function usePluginChangedListener(): void {
  const queryClient = useQueryClient();
  useEffect(() => {
    let disposed = false;
    let un: (() => void) | null = null;
    void listenPluginChanged(() => {
      void queryClient.invalidateQueries({ queryKey: qk.eco.pluginViews });
      void queryClient.invalidateQueries({ queryKey: qk.eco.navPolicies });
      // 可更新数与装机状态同源：装 / 卸 / 启禁后本机版本目录变了，红点跟着重算
      void queryClient.invalidateQueries({ queryKey: qk.eco.pluginUpdates });
    }).then((off) => {
      if (disposed) off();
      else un = off;
    });
    return () => {
      disposed = true;
      un?.();
    };
  }, [queryClient]);
}

/**
 * 视图注册表（react-query）：`{ nav, dock, all, status }`。
 * 纯浏览器形态（无壳）恒为空表——没装带视图的插件时，调用方什么都不渲染
 */
export function usePluginViews() {
  usePluginChangedListener();
  const policiesQuery = useQuery({
    queryKey: qk.eco.navPolicies,
    queryFn: fetchPoliciesQuietly,
    staleTime: 5 * 60_000,
    refetchOnWindowFocus: false,
    retry: false,
  });
  // 严格版：失败让查询进 error 态——status 只有在清单确实取到时才是 success
  const listQuery = useQuery({
    queryKey: qk.eco.pluginViews,
    queryFn: fetchLocalPluginsStrict,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  });
  const list = listQuery.data;
  const policies = policiesQuery.data ?? {};
  const registry = useMemo(() => buildViewRegistry(list ?? [], policies), [list, policies]);
  return { ...registry, status: listQuery.status, local: list ?? EMPTY_LOCAL };
}

const EMPTY_LOCAL: LocalPlugin[] = [];

/**
 * 可更新插件数（二级导航「插件」红点，2026-12-22）：只在有可更新项时出数字，0 / 加载中 / 失败都不出。
 * 服务端拿不到时不弹错（红点是提醒不是主内容）；refetchOnWindowFocus 关——与注册表同一口径，
 * 靠 plugin://changed 与插件页写操作后的显式失效保持新鲜
 */
export function usePluginUpdateCount(): number {
  usePluginChangedListener();
  return useQuery({
    queryKey: qk.eco.pluginUpdates,
    queryFn: async () => {
      try {
        return await countPluginUpdates();
      } catch (e) {
        if (e instanceof ApiError) e.claim();
        return 0;
      }
    },
    staleTime: 5 * 60_000,
    refetchOnWindowFocus: false,
    retry: false,
  }).data ?? 0;
}

/** 取某条视图（直达地址 / 右坞 tab 反查）；没装、已停用、视图不存在都是 undefined */
export function findView(registry: PluginViewRegistry, pluginId: string, viewId: string): RegisteredView | undefined {
  return registry.all.get(viewKey(pluginId, viewId));
}
