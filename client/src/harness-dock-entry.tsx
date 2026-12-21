/**
 * 走查夹具：工作台右坞入口（2026-12-21 用户报修「右边的菜单栏能打开、插件页面能点开展开，
 * 现在没办法展开」）——挂**真实** AgentWorkbenchPage，假 Tauri 给本机插件清单：
 *  S1 装了带视图的插件、右坞收起、无 tab：头部展开钮在 → 点开进「添加视图」清单 →
 *     点视图行 → 开 tab、插件面板挂上（iframe 在）
 *  S2 没装任何带视图的插件：入口照样在（展开钮 / 「+」）→ 清单空态自己解释；
 *     返回钮回页签、收起钮能收
 *  S3 关 tab：非激活 tab 的关闭钮点一下就关（onEdit → closeDockTab），激活 tab 不受影响
 * headless：--headless=new --disable-gpu --no-sandbox --allow-file-access-from-files
 *           --virtual-time-budget=20000 --dump-dom file://…/dock-entry.html
 */
import { installFakeTauri, setFakeInvoke } from './harness-fake-tauri';

installFakeTauri();

import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { QueryClient, QueryClientProvider, type QueryClient as QC } from '@tanstack/react-query';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { useAgentStore } from './features/agent/store/agent';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import { qk } from './shared/api/keys';
import type { LocalPlugin, PluginManifest } from './features/eco/api/plugins';
import './styles/tokens.css';
import './styles/global.css';

declare global {
  interface Window {
    __errs: string[];
    __qkc: QC;
  }
}

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');
/** 条件轮询（内嵌浏览器对后台页节流，固定 sleep 不稳） */
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(100);
  return cond();
};

const SID = 'sess-dock-entry';
const NOW = Date.now();

const manifest = (over: Partial<PluginManifest>): PluginManifest => ({
  name: 'x',
  version: '1.0.0',
  description: '',
  components: { skills: 0, mcpServers: 0, commands: 0, agents: 0, hooks: false },
  usesIdentity: false,
  ...over,
});

const VIEW_PLUGIN: LocalPlugin = {
  pluginId: 'usage-app',
  enabled: true,
  activeVersion: '1.0.0',
  versions: ['1.0.0'],
  manifest: manifest({
    name: 'usage-app',
    displayName: '模型用量',
    ui: { views: [{ id: 'board', title: '用量看板', placement: 'dock', order: 0, defaultVisible: false, nav: 'auto', entry: 'ui/board/index.html' }] },
  }),
};

let withViewPlugin = true;
const unknown = new Set<string>();
const commands: string[] = [];
setFakeInvoke((cmd) => {
  commands.push(cmd);
  switch (cmd) {
    case 'plugin_list_local':
      return withViewPlugin ? [VIEW_PLUGIN] : [];
    case 'agent_runs_list':
      return { items: [] };
    case 'run_history':
      return { items: [] };
    case 'workspace_root_get':
      return { path: '/Users/x/workspace' };
    default:
      unknown.add(cmd);
      // 其余命令一律空值：页面各处都按「拿不到就降级」处理，不影响右坞链路
      return null;
  }
});

// 插件入口走自定义方案 bbc-plugin://：浏览器里 fetch 不到，桩成一张最小页面让 iframe 挂上
const realFetch = window.fetch.bind(window);
window.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  if (url.startsWith('bbc-plugin://')) return Promise.resolve(new Response('<!doctype html><html><head></head><body>VIEW_MARKER</body></html>', { status: 200 }));
  return realFetch(input as RequestInfo, init);
}) as typeof fetch;

const el = (sel: string) => document.querySelector(sel) as HTMLElement | null;

function seed(status: 'idle' | 'running') {
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    sessions: [{ id: SID, title: '走查：右坞入口', workspace: '', mode: 'auto-edit', status, createdAt: NOW - 100_000, updatedAt: NOW, form: 'workbench' }],
    activeSessionId: SID,
    streams: { [SID]: [{ kind: 'user', key: 'u1', text: '看看右坞', ts: NOW }, { kind: 'agentText', key: 'a1', text: '好的。', streaming: false }] },
    historyLoadedBySession: { [SID]: true },
    runsBySession: { [SID]: [] },
    dockTabs: [],
    dockActiveBySession: {},
    dockCollapsed: true,
    dockPickerOpen: false,
  });
}

async function run() {
  await sleep(1500);
  try { localStorage.setItem('bbc:dockViews', '{}'); } catch { /* ignore */ }

  // ---- S1 装了带视图的插件：收起态 → 展开 → 清单 → 开 tab ----
  withViewPlugin = true;
  seed('idle');
  await until(() => !!el('[data-testid="bbc-dock-expand"]'));
  log(`S1a 收起态头部有展开钮: ${ok(!!el('[data-testid="bbc-dock-expand"]'))}`);
  log(`S1b 展开前右坞不渲染: ${ok(!el('.agent-dock-tabs') && !el('[data-testid="bbc-dock-picker"]'))}`);
  el('[data-testid="bbc-dock-expand"]')?.click();
  const s1c = await until(() => !!el('[data-testid="bbc-dock-picker"]'));
  log(`${ok(s1c)} S1c 点展开 → 「添加视图」清单（无 tab 直接进清单）`);
  const s1d = await until(() => !!el('[data-testid="bbc-dock-pick-usage-app-board"]'));
  log(`${ok(s1d)} S1d 清单里有带视图插件的行`);
  el('[data-testid="bbc-dock-pick-usage-app-board"]')?.click();
  const s1e = await until(() => useAgentStore.getState().dockTabs.length === 1 && !!el('[data-testid="bbc-dock-plugin-tab-usage-app-board"]'));
  log(`${ok(s1e)} S1e 点视图行 → 开 tab、回到页签（tabs=${useAgentStore.getState().dockTabs.length}）`);
  const s1f = await until(() => !!el('[data-testid="bbc-plugin-dock-view-frame"]'));
  log(`${ok(s1f)} S1f 插件面板挂上（iframe 在）`);
  // 「+」整面板：进去、返回
  el('[data-testid="bbc-dock-add"]')?.click();
  const s1g = await until(() => !!el('[data-testid="bbc-dock-picker-back"]'));
  log(`${ok(s1g)} S1g 「+」→ 整面板清单（返回钮在）`);
  el('[data-testid="bbc-dock-picker-back"]')?.click();
  log(`${ok(await until(() => !el('[data-testid="bbc-dock-picker-back"]') && !!el('[data-testid="bbc-dock-plugin-tab-usage-app-board"]')))} S1h 返回钮 → 回页签（tab 不动）`);

  // ---- S3 关 tab：两个 tab，点非激活 tab 的关闭钮 ----
  useAgentStore.setState({
    dockTabs: [
      ...useAgentStore.getState().dockTabs,
      { type: 'subagent', key: 'subagent:r1', sessionId: SID, runId: 'r1', title: '子任务一' },
      { type: 'subagent', key: 'subagent:r2', sessionId: SID, runId: 'r2', title: '子任务二' },
    ],
    dockActiveBySession: { [SID]: 'plugin:usage-app:board' },
  });
  await until(() => document.querySelectorAll('.agent-dock-tabs .ant-tabs-tab').length === 3);
  const tabsBefore = [...document.querySelectorAll<HTMLElement>('.agent-dock-tabs .ant-tabs-tab')];
  const target = tabsBefore.find((t) => t.getAttribute('data-node-key') === 'subagent:r1')!;
  const removeBtn = target.querySelector<HTMLElement>('.ant-tabs-tab-remove')!;
  removeBtn.click();
  const s3a = await until(() => useAgentStore.getState().dockTabs.length === 2);
  log(`${ok(s3a && !useAgentStore.getState().dockTabs.some((t) => t.key === 'subagent:r1'))} S3a 点非激活 tab 的关闭钮 → 只关它（tabs=${useAgentStore.getState().dockTabs.length}）`);
  log(`${ok(useAgentStore.getState().dockActiveBySession[SID] === 'plugin:usage-app:board')} S3b 激活项不变（关的不是激活 tab）`);

  // ---- S2 没装任何带视图的插件：入口照样在 ----
  withViewPlugin = false;
  // 注册表查询 staleTime=Infinity：真机靠 plugin://changed 失效，夹具直接失效重取
  await window.__qkc?.invalidateQueries({ queryKey: qk.eco.pluginViews });
  seed('idle');
  await sleep(600);
  log(`${ok(!!el('[data-testid="bbc-dock-expand"]'))} S2a 没有带视图的插件：收起态头部展开钮仍在`);
  el('[data-testid="bbc-dock-expand"]')?.click();
  const s2b = await until(() => !!el('[data-testid="bbc-dock-picker"]'));
  const pickerText = el('[data-testid="bbc-dock-picker"]')?.textContent ?? '';
  log(`${ok(s2b && pickerText.includes('没有可添加的视图'))} S2b 点开 → 清单空态说明（${pickerText.slice(0, 40)}…）`);
  // 空态面板没有 tab 条：收起钮在面板头部（DockPickerPanel 自带）
  const collapseBtn = [...document.querySelectorAll<HTMLElement>('button')].find((b) => b.getAttribute('title') === '收起右栏');
  collapseBtn?.click();
  log(`${ok(await until(() => !el('[data-testid="bbc-dock-picker"]') && !!el('[data-testid="bbc-dock-expand"]')))} S2c 收起钮 → 清单收起、头部展开钮回来`);
  // 「+」在页签条上常驻（开一个 tab 看；仍然没装任何带视图的插件）
  seed('idle');
  await sleep(400);
  useAgentStore.getState().openRunTab(SID, 'r9', '子任务九');
  await until(() => !!el('[data-testid="bbc-dock-add"]'));
  log(`${ok(!!el('[data-testid="bbc-dock-add"]'))} S2d 有 tab 时页签条上「+」常驻（没装带视图的插件也在）`);
  el('[data-testid="bbc-dock-add"]')?.click();
  const s2e = await until(() => !!el('[data-testid="bbc-dock-picker-back"]'));
  log(`${ok(s2e && (el('[data-testid="bbc-dock-picker"]')?.textContent ?? '').includes('没有可添加的视图'))} S2e 「+」→ 整面板空态说明`);
  el('[data-testid="bbc-dock-picker-back"]')?.click();
  log(`${ok(await until(() => !el('[data-testid="bbc-dock-picker-back"]') && !!el('[data-testid="bbc-dock-add"]')))} S2f 返回钮 → 回页签（tab 与「+」都在）`);

  log(`未桩命令（已按空值处理）: ${[...unknown].join(', ') || '无'}`);
  const errs = (window as unknown as { __errs: string[] }).__errs;
  log(errs.length ? `❌ 运行期报错 ${errs.length} 条: ${errs[0]}` : '✅ 运行期零报错');
  document.title = 'DONE';
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
Object.assign(window, { __qkc: queryClient });

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void run().catch((e: unknown) => log(`❌ 夹具异常: ${e instanceof Error ? e.stack ?? e.message : String(e)}`));
  }, []);
  return null;
}

createRoot(document.getElementById('root')!).render(
  <MemoryRouter initialEntries={[`/agent/s/${SID}`]}>
    <QueryClientProvider client={queryClient}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light', 'blue') as React.CSSProperties) }} data-theme="light">
          <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
            <AgentWorkbenchPage />
          </div>
          <pre id="log" style={{ height: 260, overflow: 'auto', background: '#111', color: '#0f0', fontSize: 12, margin: 0, padding: '6px 12px' }} />
        </div>
      </ConfigProvider>
    </QueryClientProvider>
    <AutoRun />
  </MemoryRouter>,
);
