/**
 * 整页视图（nav 落位）的宿主侧（D45 §5.2 / §5.4）。
 *
 * 布局：主布局的内容区里，`<Outlet/>` 之后常驻一个 `PluginNavLayer`。
 * - 路由落在 `/apps/{pluginId}/{viewId}/*` 且视图可用时，路由元素什么都不渲染，由本层渲染
 *   「标题条 + 满高视图」；别的路由下本层什么也不渲染
 * - 为什么要常驻一层、而不是把视图直接做成路由页面：路由一离开，路由页面会被 React 卸载，
 *   iframe 跟着销毁，视图来不及在销毁前把状态存进 bbc/storage。本层自己管实例——离开的
 *   视图先转隐藏（display:none，文档还活着），发 ui/resource-teardown，等它存完（≤2s）再卸载
 * - 实例列表在渲染期推导（不靠 effect）：URL 一变，旧视图必须在**同一次提交**里还在树上
 */

import { useReducer, useRef, useState, type ReactNode } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import { Button, Spin, theme, Typography } from 'antd';
import { ExternalLink, RotateCw } from 'lucide-react';
import { PluginView } from './PluginView';
import { ViewIcon } from './ViewIcon';
import { parsePluginViewPath, pluginViewPath, viewKey, type RegisteredView } from './types';
import { usePluginViews } from './viewRegistry';

interface Entry {
  key: string;
  /** true = 已离开，正在让视图存状态 */
  hidden: boolean;
}

const sameEntries = (a: Entry[], b: Entry[]) =>
  a.length === b.length && a.every((e, i) => e.key === b[i].key && e.hidden === b[i].hidden);

/** 每个实例的外框——类型与 key 稳定，视图从「显示」切到「隐藏」时组件实例不换 */
function NavEntry({ hidden, children }: { hidden: boolean; children: ReactNode }) {
  return (
    <div
      data-testid={hidden ? 'bbc-plugin-nav-retiring' : 'bbc-plugin-nav-page'}
      style={hidden ? { display: 'none' } : { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}
    >
      {children}
    </div>
  );
}

/** 页面壳：顶部 40px 标题条（视图标题 + 插件名 + 重新加载 / 插件详情），下面满高容器 */
function PluginNavPage({
  view,
  path,
  currentUrl,
  retiring,
  onRetired,
}: {
  view: RegisteredView;
  path: string;
  /** 当前地址（pathname + search）——视图报上来的路径与它相同就不重复压历史 */
  currentUrl: string;
  retiring?: boolean;
  onRetired?: () => void;
}) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  // 视图经 bbc/setTitle 改过的标题（没改过用清单里的）
  const [dynamicTitle, setDynamicTitle] = useState('');
  const [reloadKey, setReloadKey] = useState(0);
  const title = dynamicTitle || view.view.title;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}>
      <header
        style={{
          flexShrink: 0,
          height: 40,
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          paddingInline: '12px 8px',
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
          fontSize: 13,
        }}
      >
        <ViewIcon iconDataUrl={view.view.iconDataUrl} size={16} />
        <Typography.Text strong ellipsis style={{ maxWidth: 360, fontSize: 14 }}>
          {title}
        </Typography.Text>
        <Typography.Text type="secondary" style={{ fontSize: 12 }} ellipsis>
          {view.pluginName}
          {view.dev ? '（本地目录）' : ''}
        </Typography.Text>
        <span style={{ flex: 1 }} />
        <Button
          variant="text"
          size="small"
          title="重新加载"
          aria-label="重新加载"
          icon={<RotateCw size={14} aria-hidden />}
          onClick={() => {
            setDynamicTitle('');
            setReloadKey((k) => k + 1);
          }}
        />
        <Button
          variant="text"
          size="small"
          title="插件详情"
          aria-label="插件详情"
          icon={<ExternalLink size={14} aria-hidden />}
          onClick={() => navigate('/agent/plugins', { state: { openPlugin: view.pluginId } })}
        />
      </header>
      <div style={{ flex: 1, minHeight: 0 }}>
        <PluginView
          view={view}
          placement="nav"
          path={path}
          reloadKey={reloadKey}
          retiring={retiring}
          onRetired={onRetired}
          onTitle={setDynamicTitle}
          onNavigate={(p, replace) => {
            // 视图内部路由同步到宿主 URL：刷新、深链、前进后退都能还原
            const to = pluginViewPath(view.pluginId, view.view.id, p);
            if (to !== currentUrl) navigate(to, { replace });
          }}
          testId="bbc-plugin-nav-view"
        />
      </div>
    </div>
  );
}

export function PluginNavLayer() {
  const { all } = usePluginViews();
  const location = useLocation();
  const currentUrl = `${location.pathname}${location.search}`;
  const target = parsePluginViewPath(location.pathname, location.search);
  const active = target ? all.get(viewKey(target.pluginId, target.viewId)) : undefined;

  const entriesRef = useRef<Entry[]>([]);
  /** 每个显示过的视图最后一次的注册表信息与路由——离场中的实例靠它渲染 */
  const lastInfo = useRef(new Map<string, { view: RegisteredView; path: string }>());
  const [, bump] = useReducer((n: number) => n + 1, 0);

  // ---- 渲染期推导实例表（幂等：StrictMode 双渲染下第二次与第一次结果相同）----
  const prev = entriesRef.current;
  let next: Entry[];
  if (active) {
    const others = prev.filter((e) => e.key !== active.key).map((e) => ({ key: e.key, hidden: true }));
    next = [{ key: active.key, hidden: false }, ...others];
  } else {
    next = prev.map((e) => ({ key: e.key, hidden: true }));
  }
  if (!sameEntries(prev, next)) entriesRef.current = next;
  if (active) lastInfo.current.set(active.key, { view: active, path: target ? target.sub : '/' });

  const entries = entriesRef.current;
  const retire = (key: string) => {
    const cur = entriesRef.current;
    const e = cur.find((x) => x.key === key);
    // 离场途中又被点回来（已不是隐藏态）：这次回调不作数
    if (!e || !e.hidden) return;
    entriesRef.current = cur.filter((x) => x.key !== key);
    lastInfo.current.delete(key);
    bump();
  };

  if (entries.length === 0) return null;
  return (
    <>
      {entries.map((e) => {
        const info = e.hidden ? lastInfo.current.get(e.key) : null;
        const view = e.hidden ? info?.view : active;
        const path = e.hidden ? (info?.path ?? '/') : (target?.sub ?? '/');
        if (!view) return null;
        return (
          <NavEntry key={e.key} hidden={e.hidden}>
            <PluginNavPage
              view={view}
              path={path}
              currentUrl={currentUrl}
              retiring={e.hidden}
              onRetired={() => retire(e.key)}
            />
          </NavEntry>
        );
      })}
    </>
  );
}

/**
 * 路由元素：视图可用时让位给 PluginNavLayer；不可用（未装 / 已停用 / 视图不存在）给占位页。
 * 清单还没取到时先不给结论——否则每次直达都会先闪一下「未安装」
 */
export function PluginNavRoute() {
  const { all, status, local } = usePluginViews();
  const location = useLocation();
  const navigate = useNavigate();
  const { token } = theme.useToken();
  const target = parsePluginViewPath(location.pathname, location.search);
  const found = target ? all.get(viewKey(target.pluginId, target.viewId)) : undefined;
  if (found) return null;
  if (status === 'pending') {
    return (
      <div style={{ height: '100%', display: 'flex', alignItems: 'center', justifyContent: 'center' }}>
        <Spin />
      </div>
    );
  }
  const lp = target ? local.find((p) => p.pluginId === target.pluginId) : undefined;
  let title = '视图不存在';
  let desc = '';
  if (status === 'error') {
    title = '本机插件清单没有取到';
    desc = '请到插件页重试，或重新进入应用';
  } else if (!target) {
    title = '地址不正确';
    desc = '整页视图的地址形如 /apps/{插件}/{视图}';
  } else if (!lp) {
    title = `插件「${target.pluginId}」没有安装`;
    desc = '安装后这个视图会出现在这里';
  } else if (!lp.enabled) {
    title = `插件「${lp.manifest.displayName || lp.manifest.name || target.pluginId}」已停用`;
    desc = '启用后这个视图恢复可用';
  } else if (lp.manifest.ui?.views?.some((v) => v.id === target.viewId)) {
    title = '视图暂不可用';
    desc = '清单里有这条视图，但入口文件缺失或不合法';
  } else {
    desc = '这个视图不在插件清单里——可能是插件升级后视图被移除';
  }
  return (
    <div
      data-testid="bbc-plugin-nav-missing"
      style={{ height: '100%', display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', gap: 10 }}
    >
      <Typography.Title level={5} style={{ margin: 0, fontSize: 16 }}>
        {title}
      </Typography.Title>
      {desc ? (
        <Typography.Text type="secondary" style={{ fontSize: 13 }}>
          {desc}
        </Typography.Text>
      ) : null}
      <div style={{ display: 'flex', gap: 8, marginTop: 4 }}>
        {target && lp && !lp.enabled ? (
          <Button onClick={() => navigate('/agent/plugins', { state: { openPlugin: target.pluginId } })}>去启用</Button>
        ) : null}
        {target && !lp ? (
          <Button onClick={() => navigate('/agent/plugins', { state: { openPlugin: target.pluginId } })}>去插件页</Button>
        ) : null}
        <Button onClick={() => navigate(-1)}>
          返回
        </Button>
      </div>
      <span style={{ color: token.colorTextQuaternary, fontSize: 12 }}>{currentLabel(location.pathname)}</span>
    </div>
  );
}

const currentLabel = (pathname: string) => (pathname.length > 60 ? `${pathname.slice(0, 60)}…` : pathname);
