/**
 * 走查夹具（D45 插件视图贡献点·M3 前端）：无桌面壳、无后端，全链路用假 IPC + 纯函数断言。
 * 必须第一个 import harness-fake-tauri（先于业务模块装 IPC 替身）。
 *
 * 覆盖：
 *  1 视图注册表合成（落位分组/order 排序/停用排除/坏声明跳过/开发挂载标记/api 摘要）
 *  2 导航三层合成与栏内容量（清单 auto|hidden < 用户偏好 < 管理员策略；>3 → 2 项 + 应用入口）
 *  3 官方变量映射（键齐全、随方案与主题色变化、有意不给的 6 个缺席）
 *  4 桥协议线上形态（握手字面量/未握手拒/-32601/来源双保险/teardown 往返/open-link/出站分派）
 *  5 右坞 store（开 tab/关 tab 记忆/与注册表对齐/按会话过滤）
 *  6 路由互逆与 srcdoc 注入顺序
 *  7 三个可视场景：整页视图（入口加载失败的兜底）、未装占位页、右坞 tab 条
 */
import { installFakeTauri, setFakeInvoke } from './harness-fake-tauri';

installFakeTauri();

import { StrictMode, useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { antdThemeFrom, cssVarsFrom, mcpStyleVarsFrom, MCP_STYLE_VAR_KEYS } from './shared/ui/themeConstants';
import { buildViewRegistry } from './features/eco/ui/viewRegistry';
import { navDecision, railNavViews, pinNavView, hideNavView, readNavPrefs } from './features/eco/ui/navPrefs';
import { PluginViewBridge, TEARDOWN_WAIT_MS } from './features/eco/ui/bridge';
import { buildHostContext } from './features/eco/ui/hostContext';
import { buildSrcDoc } from './features/eco/ui/PluginView';
import { parsePluginViewPath, pluginViewPath, viewKey, type RegisteredView } from './features/eco/ui/types';
import { AgentRightDock } from './features/agent/components/AgentRightDock';
import { dockTabInSession, useAgentStore } from './features/agent/store/agent';
import { useAuthStore } from './features/auth/store/auth';
import type { AgentSessionMeta, RunInfo } from './features/agent/bridge/types';
import type { LocalPlugin, PluginManifest } from './features/eco/api/plugins';
import { PluginNavLayer, PluginNavRoute } from './features/eco/ui/PluginNavLayer';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');

// ---- 夹具数据 ----

const manifest = (over: Partial<PluginManifest>): PluginManifest => ({
  name: 'x',
  version: '1.0.0',
  description: '',
  components: { skills: 0, mcpServers: 0, commands: 0, agents: 0, hooks: false },
  usesIdentity: false,
  ...over,
});

const lp = (over: Partial<LocalPlugin> & { pluginId: string }): LocalPlugin => ({
  enabled: true,
  activeVersion: '1.0.0',
  versions: ['1.0.0'],
  manifest: manifest({ name: over.pluginId, displayName: over.manifest?.displayName }),
  ...over,
});

const FIXTURES: LocalPlugin[] = [
  lp({
    pluginId: 'exp-app',
    manifest: manifest({
      name: 'exp-app',
      displayName: '报销助手',
      ui: {
        views: [
          { id: 'panel', title: '报销', placement: 'nav', order: 0, defaultVisible: true, nav: 'auto', entry: 'ui/panel/index.html', iconDataUrl: 'data:image/svg+xml;base64,PHN2Zy8+' },
          { id: 'side', title: '汇总', placement: 'nav', order: 5, defaultVisible: true, nav: 'hidden', entry: 'ui/side/index.html' },
          { id: 'board', title: '看板', placement: 'dock', order: 0, defaultVisible: true, nav: 'auto', entry: 'ui/board/index.html' },
        ],
        hasApi: true,
        apiBaseUrl: 'http://oa.internal:8080/api',
        apiAllowedPaths: ['/v1/'],
        bbcApiAllow: ['/directory/'],
      },
    }),
  }),
  lp({
    pluginId: 'todo-app',
    manifest: manifest({
      name: 'todo-app',
      displayName: '待办',
      ui: { views: [{ id: 'list', title: '待办清单', placement: 'dock', order: 0, defaultVisible: false, nav: 'auto', entry: 'ui/list/index.html' }] },
    }),
  }),
  lp({
    pluginId: 'off-app',
    enabled: false,
    manifest: manifest({
      name: 'off-app',
      ui: { views: [{ id: 'v', title: '停用插件的视图', placement: 'nav', order: 0, defaultVisible: true, nav: 'auto', entry: 'ui/v/index.html' }] },
    }),
  }),
  lp({
    pluginId: 'bad-app',
    manifest: manifest({
      name: 'bad-app',
      ui: {
        views: [
          // 落位不认识 + 缺 entry——两条都该被跳过
          { id: 'v1', title: '坏落位', placement: 'panel', order: 0, defaultVisible: true, nav: 'auto', entry: 'ui/v.html' },
          { id: 'v2', title: '缺入口', placement: 'nav', order: 0, defaultVisible: true, nav: 'auto' },
        ] as never,
      },
    }),
  }),
  lp({
    pluginId: 'dev-app',
    activeVersion: 'dev',
    versions: ['dev'],
    devSource: '/tmp/dev-app',
    manifest: manifest({
      name: 'dev-app',
      displayName: '本地开发中',
      ui: { views: [{ id: 'panel', title: '开发面板', placement: 'nav', order: 0, defaultVisible: true, nav: 'auto', entry: 'ui/panel/index.html' }] },
    }),
  }),
];

setFakeInvoke((cmd) => {
  if (cmd === 'plugin_list_local') return FIXTURES;
  if (cmd === 'sys_open_url') return null; // open-link 断言只看调用发生过
  throw new Error(`夹具未配置命令: ${cmd}`);
});

// ---- 1 注册表 ----

function assertRegistry() {
  const reg = buildViewRegistry(FIXTURES, {});
  log('—— 注册表合成 ——');
  log(`${ok(reg.nav.map((v) => v.key).join(',') === 'exp-app:panel,dev-app:panel,exp-app:side')} nav 分组与 order 排序（order 升序、同序按标题拼音序；hidden 视图也在注册表只是不上栏）: ${reg.nav.map((v) => v.key).join(',')}`);
  log(`${ok(reg.dock.map((v) => v.key).join(',') === 'todo-app:list,exp-app:board')} dock 分组（同 order 按标题拼音序）: ${reg.dock.map((v) => v.key).join(',')}`);
  log(`${ok(!reg.all.has('off-app:v'))} 停用插件不进注册表`);
  log(`${ok(!reg.all.has('bad-app:v1') && !reg.all.has('bad-app:v2'))} 坏声明（落位不认识/缺 entry）逐条跳过`);
  const dev = reg.all.get('dev-app:panel');
  log(`${ok(!!dev && dev.dev && dev.version === 'dev' && dev.baseHref.endsWith('/ui/panel/'))} 开发挂载条目: dev=${!!dev?.dev} version=${dev?.version} baseHref=${dev?.baseHref}`);
  const exp = reg.all.get('exp-app:panel');
  log(
    `${ok(!!exp && exp.api?.baseUrl === 'http://oa.internal:8080/api' && exp.bbcApiAllow[0] === '/directory/' && exp.entryUrl.startsWith('bbc-plugin://localhost/exp-app/1.0.0/ui/panel/index.html'))} api 摘要与入口地址: ${exp?.entryUrl}`,
  );
}

// ---- 2 导航三层与容量 ----

function assertNav() {
  log('—— 导航三层合成与容量 ——');
  try { localStorage.removeItem('bbc:navPrefs'); } catch { /* ignore */ }
  const reg = buildViewRegistry(FIXTURES, {});
  const panel = reg.all.get('exp-app:panel')!;
  const side = reg.all.get('exp-app:side')!;
  const prefs0 = readNavPrefs();
  const d0 = navDecision(panel, prefs0);
  const ds0 = navDecision(side, prefs0);
  log(`${ok(d0.candidate && d0.canHide && !ds0.candidate && ds0.canPin)} 清单层：auto 上栏可隐藏、hidden 不上栏可固定`);
  const p1 = pinNavView(side.key);
  log(`${ok(navDecision(side, p1).candidate && readNavPrefs().pinned.includes(side.key))} 用户固定 hidden 视图 → 上栏候选`);
  const p2 = hideNavView(panel.key);
  log(`${ok(!navDecision(panel, p2).candidate && navDecision(panel, p2).canPin)} 用户隐藏 auto 视图 → 不上栏、可再固定`);
  const regBan = buildViewRegistry(FIXTURES, { 'exp-app': 2 } as Record<string, number>);
  const dban = navDecision(regBan.all.get('exp-app:panel')!, p2);
  log(`${ok(!dban.candidate && !dban.canPin && !dban.canHide)} 管理员禁止 → 不上栏且不可固定`);
  const regForce = buildViewRegistry(FIXTURES, { 'exp-app': 1 } as Record<string, number>);
  const dforce = navDecision(regForce.all.get('exp-app:panel')!, hideNavView(panel.key));
  log(`${ok(dforce.candidate && !dforce.canHide)} 管理员强制 → 用户隐藏了也上栏、不给隐藏`);

  // 容量：4 个候选 → 栏内 2 项 + overflow
  const four = lp({
    pluginId: 'quad-app',
    manifest: manifest({
      name: 'quad-app',
      ui: {
        views: [1, 2, 3, 4].map((i) => ({ id: `v${i}`, title: `视图${i}`, placement: 'nav', order: i, defaultVisible: true, nav: 'auto', entry: `ui/v${i}.html` })),
      },
    }),
  });
  const rail = railNavViews(buildViewRegistry([four], {}).nav, prefs0);
  log(`${ok(rail.rail.length === 2 && rail.overflow && rail.candidates.length === 4)} 容量：候选 4 → 栏内 2 项 + 应用入口（overflow）`);
  const two = railNavViews(buildViewRegistry([FIXTURES[0]], {}).nav, prefs0);
  log(`${ok(two.rail.length === 1 && !two.overflow)} 候选 ≤3 全部上栏（这里 1 项）`);
}

// ---- 3 官方变量 ----

function assertVars() {
  log('—— 官方样式变量映射 ——');
  const light = mcpStyleVarsFrom('light', 'blue');
  const dark = mcpStyleVarsFrom('midnight', 'blue');
  const violet = mcpStyleVarsFrom('light', 'violet');
  const missing = MCP_STYLE_VAR_KEYS.filter((k) => !light[k]);
  log(`${ok(missing.length === 0)} 提供的 ${MCP_STYLE_VAR_KEYS.length} 个官方键全部有值（缺：${missing.join(',')}）`);
  log(`${ok(light['--color-background-primary'] !== dark['--color-background-primary'] && dark['--color-background-primary'] === '#000000')} 随方案变化: light=${light['--color-background-primary']} midnight=${dark['--color-background-primary']}`);
  log(`${ok(violet['--color-ring-primary'] !== light['--color-ring-primary'] && violet['--color-text-primary'] === light['--color-text-primary'])} 随主题色变化（ring 变、正文不变）`);
  const withheld = ['--shadow-hairline', '--shadow-lg', '--font-heading-2xl-size', '--font-heading-2xl-line-height', '--font-heading-3xl-size', '--font-heading-3xl-line-height'];
  log(`${ok(withheld.every((k) => !(k in light)))} 有意不给的 6 个键缺席（${withheld.length} 个）`);
}

// ---- 4 桥协议（线上形态）----

interface Posted {
  jsonrpc: string;
  id?: number;
  method?: string;
  params?: unknown;
  result?: unknown;
  error?: { code: number; message: string };
}

function fakeFrame() {
  const posted: Posted[] = [];
  // MessageEvent 的 source 只收 EventTarget（WindowProxy / MessagePort）：拿 MessagePort 兼当
  // 「iframe 的 contentWindow」与「事件的 source」——桥比对的正是同一个引用；实例上遮蔽
  // postMessage 来捕获出站消息（原型方法带 transfer 形参，不合用）
  const port: MessagePort = new MessageChannel().port1;
  Object.defineProperty(port, 'postMessage', {
    value: (m: unknown) => posted.push(m as Posted),
    configurable: true,
  });
  const iframe = { contentWindow: port } as unknown as HTMLIFrameElement;
  const send = (data: unknown, origin = 'null', source: unknown = port) => {
    window.dispatchEvent(new MessageEvent('message', { data, origin, source: source as MessageEventSource }));
  };
  return { posted, iframe, send };
}

/** 起一个已握手的桥（出站分派用例各自需要独立的视图声明） */
async function handshakedBridge(
  view: RegisteredView,
  frame: ReturnType<typeof fakeFrame>,
  hostContext: () => ReturnType<typeof buildHostContext>,
): Promise<PluginViewBridge> {
  const bridge = new PluginViewBridge({ iframe: () => frame.iframe, view, hostContext });
  bridge.start();
  frame.send({ jsonrpc: '2.0', id: 1, method: 'ui/initialize', params: {} });
  frame.send({ jsonrpc: '2.0', method: 'ui/notifications/initialized' });
  await sleep(20);
  return bridge;
}

function viewFixture(placement: 'nav' | 'dock', bbcApiAllow: string[] = [], withApi = true): RegisteredView {
  return {
    key: 'exp-app:panel',
    pluginId: 'exp-app',
    pluginName: '报销助手',
    version: '1.0.0',
    dev: false,
    view: { id: 'panel', title: '报销', placement, order: 0, defaultVisible: true, nav: 'auto', entry: 'ui/panel/index.html' },
    entryUrl: 'bbc-plugin://localhost/exp-app/1.0.0/ui/panel/index.html',
    baseHref: 'bbc-plugin://localhost/exp-app/1.0.0/ui/panel/',
    api: withApi ? { baseUrl: 'http://oa.internal:8080/api', allowedPaths: ['/v1/'] } : null,
    bbcApiAllow,
    navPolicy: 0,
  };
}

async function assertBridge() {
  log('—— 桥协议（线上形态）——');
  // 只发 initialized（没走过 ui/initialize）不算握手——先在无其它桥监听时验证
  {
    const f0 = fakeFrame();
    const bare = new PluginViewBridge({ iframe: () => f0.iframe, view: viewFixture('nav'), hostContext: () => buildHostContext({ scheme: 'dusk', accent: 'blue', placement: 'nav', plugin: { id: 'exp-app', name: 'x', version: '1.0.0' }, viewId: 'panel' }, '/') });
    bare.start();
    f0.send({ jsonrpc: '2.0', method: 'ui/notifications/initialized' });
    await sleep(10);
    f0.posted.length = 0;
    f0.send({ jsonrpc: '2.0', id: 20, method: 'bbc/getContext' });
    await sleep(20);
    log(`${ok(f0.posted[0]?.error?.code === -32000)} 只发 initialized 通知（未走过 initialize）仍不算握手`);
    bare.dispose();
  }
  // bbc 变量从 document root 读：先注入一份
  for (const [k, v] of Object.entries(cssVarsFrom('dusk', 'blue'))) {
    document.documentElement.style.setProperty(k, v);
  }
  const frame = fakeFrame();
  const titles: string[] = [];
  const opens: string[] = [];
  setFakeInvoke((cmd, args) => {
    if (cmd === 'sys_open_url') {
      opens.push(String(args.url));
      return null;
    }
    if (cmd === 'plugin_list_local') return FIXTURES;
    throw new Error(`夹具未配置命令: ${cmd}`);
  });
  const hostContext = () =>
    buildHostContext(
      { scheme: 'dusk', accent: 'blue', placement: 'nav', plugin: { id: 'exp-app', name: '报销助手', version: '1.0.0' }, viewId: 'panel' },
      '/sub?x=1',
      { width: 800, height: 600 },
    );
  const bridge = new PluginViewBridge({
    iframe: () => frame.iframe,
    view: viewFixture('nav', []),
    hostContext,
    onTitle: (t) => titles.push(t),
  });
  bridge.start();
  // getContext 断言要登录用户（夹具内种一个；不落任何令牌）
  useAuthStore.setState({ user: { uid: 'u-9', name: '测试用户', perms: [] } });

  const rpc = (method: string, params?: unknown) =>
    frame.send({ jsonrpc: '2.0', id: Math.floor(Math.random() * 1e6), method, params });

  // 未握手先拒
  rpc('bbc/getContext');
  await sleep(20);
  log(`${ok(frame.posted[0]?.error?.code === -32000)} 未握手请求被拒（-32000）`);

  // 握手（官方 SDK 的请求形状）
  frame.posted.length = 0;
  frame.send({
    jsonrpc: '2.0',
    id: 1,
    method: 'ui/initialize',
    params: { appInfo: { name: 'hello', version: '1.0.0' }, appCapabilities: {}, protocolVersion: '2026-01-26' },
  });
  await sleep(20);
  const hs = frame.posted[0]?.result as Record<string, unknown> | undefined;
  const ctx = hs?.hostContext as Record<string, unknown> | undefined;
  const bbc = ctx?.bbc as Record<string, unknown> | undefined;
  const styles = ctx?.styles as { variables?: Record<string, string> } | undefined;
  log(
    `${ok(
      hs?.protocolVersion === '2026-01-26' &&
        (hs?.hostInfo as { name?: string } | undefined)?.name === 'BaobaoChat Desktop' &&
        !!(hs?.hostCapabilities as { openLinks?: unknown } | undefined)?.openLinks,
    )} 握手结果：协议版本 ${hs?.protocolVersion} / hostInfo=${(hs?.hostInfo as { name?: string } | undefined)?.name} / openLinks`,
  );
  log(
    `${ok(
      ctx?.theme === 'dark' &&
        styles?.variables?.['--color-background-primary'] === '#191d25' &&
        bbc?.placement === 'nav' &&
        bbc?.viewId === 'panel' &&
        (bbc?.initialPath === '/sub?x=1') &&
        typeof (bbc?.vars as Record<string, string> | undefined)?.['--bbc-primary'] === 'string' &&
        !!(ctx as { containerDimensions?: unknown }).containerDimensions,
    )} hostContext：theme/styles.variables/bbc 扩展（vars 含 --bbc-*、initialPath、容器尺寸）`,
  );

  // 走完整握手（ui/initialize → ui/notifications/initialized）
  frame.send({ jsonrpc: '2.0', method: 'ui/notifications/initialized' });
  await sleep(10);
  frame.posted.length = 0;
  rpc('bbc/getContext');
  await sleep(20);
  const gc = frame.posted[0]?.result as Record<string, unknown> | undefined;
  const user = gc?.user as Record<string, unknown> | undefined;
  log(`${ok(!!user && user.uid === 'u-9' && !('token' in user) && (gc?.view as Record<string, unknown> | undefined)?.placement === 'nav')} getContext：用户展示字段（uid=${user?.uid}）无 token、带落位`);

  // 来源双保险
  frame.posted.length = 0;
  frame.send({ jsonrpc: '2.0', id: 9, method: 'bbc/getContext' }, 'https://evil.example');
  frame.send({ jsonrpc: '2.0', id: 10, method: 'bbc/getContext' }, 'null', new MessageChannel().port2);
  await sleep(20);
  log(`${ok(frame.posted.length === 0)} origin 非 null / source 非本 iframe 的消息全部忽略`);

  // 方法表
  frame.posted.length = 0;
  rpc('tools/call', { name: 'x' });
  rpc('bbc/setTitle', { title: '  我的待办 (3)  ' });
  rpc('ui/open-link', { url: 'javascript:alert(1)' });
  rpc('ui/open-link', { url: 'https://example.com/a' });
  await sleep(30);
  const codes = frame.posted.map((p) => p.error?.code);
  log(`${ok(codes[0] === -32601)} 首版不支持的方法回 -32601`);
  log(`${ok(titles[0] === '我的待办 (3)')} setTitle 回调（去首尾空白）`);
  log(`${ok(codes[2] === -32602 && opens[0] === 'https://example.com/a')} open-link：javascript: 拒、http(s) 经 sys_open_url`);


  // teardown 往返
  const torn = bridge.requestTeardown();
  await sleep(20);
  const tearReq = frame.posted.find((p) => p.method === 'ui/resource-teardown');
  frame.send({ jsonrpc: '2.0', id: tearReq?.id ?? -1, result: {} });
  await Promise.race([torn, sleep(TEARDOWN_WAIT_MS + 500)]);
  log(`${ok(!!tearReq)} teardown 请求已发出且在时限内返回`);

  bridge.dispose();
  frame.posted.length = 0;
  rpc('bbc/getContext');
  await sleep(20);
  log(`${ok(frame.posted.length === 0)} dispose 后不再响应（监听器已移除）`);

  // 出站分派：独立桥各配不同视图声明（主桥已 dispose，不会抢先应答）
  setFakeInvoke((cmd) => {
    if (cmd === 'plugin_http_request') throw new Error('EUNINSTALLED: 插件未安装');
    if (cmd === 'plugin_list_local') return FIXTURES;
    if (cmd === 'sys_open_url') return null;
    throw new Error(`夹具未配置命令: ${cmd}`);
  });
  const noApi = await handshakedBridge(viewFixture('nav', [], false), frame, hostContext);
  frame.posted.length = 0;
  frame.send({ jsonrpc: '2.0', id: 31, method: 'bbc/request', params: { target: 'plugin', path: '/v1/list' } });
  await sleep(20);
  const e1 = frame.posted.find((p) => p.id === 31)?.error;
  log(`${ok(e1?.code === -32602 && e1?.message.includes('ui.api'))} 出站 plugin 目标：视图未声明 ui.api → -32602（${e1?.message ?? ''}）`);
  noApi.dispose();

  const withAllow = await handshakedBridge(viewFixture('nav', ['/directory/']), frame, hostContext);
  frame.posted.length = 0;
  frame.send({ jsonrpc: '2.0', id: 32, method: 'bbc/request', params: { target: 'bbc', path: '/admin/x' } });
  frame.send({ jsonrpc: '2.0', id: 33, method: 'bbc/request', params: { target: 'bbc', path: '/other/x' } });
  frame.send({ jsonrpc: '2.0', id: 34, method: 'bbc/request', params: { target: 'plugin', path: '/v1/x' } });
  await sleep(60);
  const e2 = frame.posted.find((p) => p.id === 32)?.error;
  const e3 = frame.posted.find((p) => p.id === 33)?.error;
  const e4 = frame.posted.find((p) => p.id === 34)?.error;
  log(`${ok(e2?.code === -32602 && e2?.message.includes('不允许') && e3?.code === -32602)} 出站 bbc 目标：保留前缀（${e2?.message ?? ''}）与未声明前缀被拒`);
  log(`${ok(e4?.code === -32006)} 出站 plugin 目标：壳错误码映射（EUNINSTALLED → -32006）`);
  withAllow.dispose();
}

// ---- 5 右坞 store ----

function assertDockStore() {
  log('—— 右坞 store ——');
  try { localStorage.removeItem('bbc:dockViews'); } catch { /* ignore */ }
  // 预置两个会话的激活表 + 当前会话（openPluginDockTab 会把每个会话的激活项都指向插件 tab）
  useAgentStore.setState({ dockTabs: [], dockActiveBySession: { s1: null, s2: null }, activeSessionId: 's1' });
  const s0 = useAgentStore.getState();
  s0.openPluginDockTab('exp-app', 'board', '看板');
  const s1 = useAgentStore.getState();
  const tab = s1.dockTabs.find((t) => t.type === 'plugin');
  log(
    `${ok(
      !!tab && tab.key === 'plugin:exp-app:board' && !s1.dockCollapsed && s1.dockActiveBySession['s1'] === tab?.key && s1.dockActiveBySession['s2'] === tab?.key,
    )} 开 tab：工作台级登记、每个会话都激活、坞展开`,
  );
  s0.setPluginDockTab('plugin:exp-app:board', { path: '/items/3', title: '看板 (3)' });
  const s2 = useAgentStore.getState();
  const t2 = s2.dockTabs.find((t) => t.type === 'plugin') as { path: string; title: string } | undefined;
  log(`${ok(t2?.path === '/items/3' && t2?.title === '看板 (3)')} 视图报上来的路由 / 标题记在 tab 上`);

  s0.openPluginDockTab('todo-app', 'list', '待办清单');
  s0.closeDockTab('plugin:exp-app:board');
  const s3 = useAgentStore.getState();
  const prefs = JSON.parse(localStorage.getItem('bbc:dockViews') ?? '{}') as Record<string, boolean>;
  log(
    `${ok(
      s3.dockTabs.some((t) => t.key === 'plugin:todo-app:list') && !s3.dockTabs.some((t) => t.key === 'plugin:exp-app:board') && prefs['exp-app:board'] === false,
    )} 关 tab：移除 + 打开状态记 false（重启不再自动开）`,
  );

  // 与注册表对齐：board 的记录是 false → 不补；list 已开 → 不重复；新视图 defaultVisible → 补
  s0.syncPluginDockTabs([
    { key: 'exp-app:board', pluginId: 'exp-app', viewId: 'board', title: '看板', defaultVisible: true },
    { key: 'todo-app:list', pluginId: 'todo-app', viewId: 'list', title: '待办清单', defaultVisible: false },
    { key: 'exp-app:side', pluginId: 'exp-app', viewId: 'side', title: '汇总', defaultVisible: false },
  ]);
  const s4 = useAgentStore.getState();
  const keys = s4.dockTabs.filter((t) => t.type === 'plugin').map((t) => t.key);
  const prefs4 = JSON.parse(localStorage.getItem('bbc:dockViews') ?? '{}') as Record<string, boolean>;
  log(
    `${ok(keys.join(',') === 'plugin:todo-app:list' && prefs4['exp-app:board'] === false && prefs4['exp-app:side'] === false)} 对齐：关过的 defaultVisible=true 不复活、defaultVisible=false 只记 false 不补 tab、已开的不重复`,
  );

  // 视图没了：tab 与记录一并清
  s0.syncPluginDockTabs([
    { key: 'exp-app:board', pluginId: 'exp-app', viewId: 'board', title: '看板', defaultVisible: true },
  ]);
  const s5 = useAgentStore.getState();
  const prefs5 = JSON.parse(localStorage.getItem('bbc:dockViews') ?? '{}') as Record<string, boolean>;
  log(`${ok(!s5.dockTabs.some((t) => t.key === 'plugin:todo-app:list') && !('todo-app:list' in prefs5))} 卸载/停用后：tab 与打开记录一并清除`);

  // 按会话过滤
  const sub = { type: 'subagent' as const, key: 'subagent:r1', sessionId: 's1', runId: 'r1', title: '子任务' };
  log(
    `${ok(dockTabInSession(sub, 's1') && !dockTabInSession(sub, 's2'))} dockTabInSession：子任务按会话过滤、插件 tab 恒保留`,
  );
}

// ---- 6 路由互逆 + srcdoc ----

function assertPathsAndDoc() {
  log('—— 路由互逆与 srcdoc 注入 ——');
  const u1 = pluginViewPath('exp-app', 'panel', '/a/b?x=1');
  const p1 = parsePluginViewPath('/apps/exp-app/panel/a/b', '?x=1');
  log(`${ok(u1 === '/apps/exp-app/panel/a/b?x=1' && !!p1 && p1.pluginId === 'exp-app' && p1.sub === '/a/b?x=1')} 编码 → 解析互逆: ${u1}`);
  const u2 = pluginViewPath('exp-app', 'panel', '/报 销/明细');
  const p2 = parsePluginViewPath(new URL(`http://x${u2}`).pathname);
  log(`${ok(!!p2 && p2.sub === '/报 销/明细')} 中文与空格段往返: ${u2}`);
  log(
    `${ok(
      parsePluginViewPath('/apps/../x') === null &&
        parsePluginViewPath('/apps/exp-app/Panel') === null &&
        parsePluginViewPath('/apps/exp-app') === null,
    )} 非法段（..、大写 id、缺视图段）解析为 null`,
  );
  const html = '<!DOCTYPE html><html><head><meta charset="gbk"><title>t</title></head><body>hi</body></html>';
  const doc = buildSrcDoc(html, 'bbc-plugin://localhost/a/1.0.0/ui/', { '--bbc-primary': '#5b8cff' }, true);
  const iCharset = doc.indexOf('<meta charset="utf-8">');
  const iBase = doc.indexOf('<base href=');
  const iCsp = doc.indexOf('Content-Security-Policy');
  const iRoot = doc.indexOf(':root{color-scheme:dark');
  log(`${ok(iCharset >= 0 && iCharset < iBase && iBase < iCsp && iCsp < iRoot && doc.includes(html.slice(html.indexOf('<title>'))))} 注入顺序 charset → base → CSP → 首帧变量，原文保留`);
}

// ---- 7 可视场景 ----

const qk = new QueryClient({ defaultOptions: { queries: { retry: false } } });

const sess = (id: string): AgentSessionMeta => ({
  id,
  title: '会话',
  workspace: '',
  mode: 'auto-edit',
  status: 'idle',
  createdAt: Date.now(),
  updatedAt: Date.now(),
  form: 'workbench',
});
const EMPTY_RUNS: RunInfo[] = [];

function Providers({ entry, children }: { entry: string; children: React.ReactNode }) {
  return (
    <QueryClientProvider client={qk}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <MemoryRouter initialEntries={[entry]}>{children}</MemoryRouter>
      </ConfigProvider>
    </QueryClientProvider>
  );
}

/** 整页视图场景：已装插件的视图（入口在纯浏览器里取不到 → 走到「加载失败，可重试」兜底） */
function ScenePage() {
  return (
    <Providers entry="/apps/exp-app/panel">
      <div style={{ height: 300, display: 'flex', flexDirection: 'column', border: '1px solid #ddd' }}>
        <PluginNavRoute />
        <PluginNavLayer />
      </div>
    </Providers>
  );
}

/** 未装占位页场景 */
function SceneMissing() {
  return (
    <Providers entry="/apps/ghost-app/nope">
      <div style={{ height: 260, display: 'flex', flexDirection: 'column', border: '1px solid #ddd' }}>
        <PluginNavRoute />
        <PluginNavLayer />
      </div>
    </Providers>
  );
}

/** 右坞场景：一个子任务 tab + 一个插件 tab（ready 前不开——断言块会改同一份 store） */
function SceneDock({ ready }: { ready: boolean }) {
  const session = sess('s1');
  useEffect(() => {
    if (!ready) return;
    useAgentStore.setState({ dockTabs: [], dockCollapsed: false, dockActiveBySession: {}, activeSessionId: 's1' });
    useAgentStore.getState().openPluginDockTab('exp-app', 'board', '看板');
  }, [ready]);
  return (
    <Providers entry="/">
      <div style={{ height: 300, width: 420, border: '1px solid #ddd', display: 'flex', flexDirection: 'column' }}>
        <AgentRightDock session={session} runs={EMPTY_RUNS} />
      </div>
    </Providers>
  );
}

async function runSceneAssertions() {
  await sleep(1500);
  // 场景一：入口取不到 → 错误兜底 + 标题条仍在
  const root = document.getElementById('stage');
  const title = root?.querySelector('[data-testid="bbc-plugin-nav-page"]') as HTMLElement | null;
  // antd Button 会在两个汉字之间插一个空格（「重 试」）——比较前去掉
  const retry = [...(title?.querySelectorAll('button') ?? [])].find((b) => (b.textContent ?? '').replace(/\s/g, '') === '重试');
  log(`${ok(!!title && !!retry && title.textContent?.includes('报销') && title.textContent?.includes('报销助手'))} 整页视图：标题条（视图名 + 插件名）在，入口取不到给「重试」`);
  // 场景二（嵌套 Router）：
  const missing = document.querySelector('[data-testid="bbc-plugin-nav-missing"]');
  log(`${ok(!!missing && missing.textContent?.includes('没有安装'))} 直达未装视图 → 占位页「没有安装」`);
  // 场景三：右坞 tab 条
  const tab = document.querySelector('[data-testid="bbc-dock-plugin-tab-exp-app-board"]');
  const addBtn = document.querySelector('[data-testid="bbc-dock-add"]') as HTMLButtonElement | null;
  log(`${ok(!!tab && tab.textContent?.includes('看板') && !!addBtn)} 右坞：插件 tab 在（图标+标题）、tab 条带「+」`);
  // 场景四（2026-12-24 用户口径）：「+」= 整面板视图清单（不再弹小下拉）
  const panelHeight = (sel: string) => document.querySelector(sel)?.getBoundingClientRect().height ?? 0;
  const tabbarHeight = panelHeight('.agent-dock-tabs > .ant-tabs-nav');
  addBtn?.click();
  await sleep(300);
  const picker = document.querySelector('[data-testid="bbc-dock-picker"]');
  const back = document.querySelector('[data-testid="bbc-dock-picker-back"]') as HTMLButtonElement | null;
  const pickRow = document.querySelector('[data-testid="bbc-dock-pick-todo-app-list"]') as HTMLElement | null;
  log(`${ok(!!picker && !document.querySelector('[data-testid="bbc-dock-add"]') && !!back)} 「+」→ 整面板：清单在、返回钮在、tab 条退场`);
  log(`${ok(picker ? panelHeight('[data-testid="bbc-dock-picker"]') > tabbarHeight * 4 : false)} 清单面积远大于原下拉（面板高 ${(panelHeight('[data-testid="bbc-dock-picker"]') | 0)}px vs tab 条 ${(tabbarHeight | 0)}px）`);
  // 选中清单里的视图 → 开 tab 并回到页签
  pickRow?.click();
  await sleep(300);
  const sideTab = document.querySelector('[data-testid="bbc-dock-plugin-tab-todo-app-list"]');
  log(`${ok(!!sideTab && !document.querySelector('[data-testid="bbc-dock-picker-back"]'))} 清单点视图 → tab 打开且回到页签`);
  // 返回钮：再进清单、点返回
  (document.querySelector('[data-testid="bbc-dock-add"]') as HTMLButtonElement | null)?.click();
  await sleep(300);
  (document.querySelector('[data-testid="bbc-dock-picker-back"]') as HTMLButtonElement | null)?.click();
  await sleep(300);
  log(`${ok(!document.querySelector('[data-testid="bbc-dock-picker-back"]') && !!document.querySelector('[data-testid="bbc-dock-plugin-tab-todo-app-list"]'))} 返回钮 → 回页签（tab 不动）`);
}

function App() {
  const ran = useRef(false);
  const [ready, setReady] = useState(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void (async () => {
      assertRegistry();
      assertNav();
      assertVars();
      await assertBridge();
      assertDockStore();
      assertPathsAndDoc();
      log('—— 断言跑完，下方为可视场景（整页视图 / 占位页 / 右坞）——');
      // 场景断言前先把 ready 置真（右坞场景等它才开 tab），留一拍让 React 提交
      setReady(true);
      await sleep(600);
      await runSceneAssertions();
      const errs = (window as unknown as { __errs: string[] }).__errs;
      log(errs.length ? `❌ 运行期报错 ${errs.length} 条: ${errs[0]}` : '✅ 运行期零报错');
    })();
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div
        style={{
          height: '100%',
          display: 'flex',
          flexDirection: 'column',
          ...(cssVarsFrom('light', 'blue') as React.CSSProperties),
        }}
        data-theme="light"
      >
        <div className="scene-bar">
          <span>D45 插件视图走查 · 上：整页视图（入口取不到的兜底）· 中：未装占位 · 下：右坞 tab</span>
        </div>
        <div id="stage" style={{ flexDirection: 'column', gap: 12, padding: 10, overflowY: 'auto' }}>
          <ScenePage />
          <SceneMissing />
          <SceneDock ready={ready} />
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

Object.assign(window, { __h: { viewKey } });

const root = createRoot(document.getElementById('root')!);
root.render(
  <StrictMode>
    <App />
  </StrictMode>,
);
