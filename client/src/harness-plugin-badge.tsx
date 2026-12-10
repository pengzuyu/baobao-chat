/**
 * 走查夹具（2026-12-22，插件页两处计数）：挂**真实** PluginPage（自带 AgentSubNav），
 * window.fetch 换桩 + 假 IPC（plugin_list_local），无桌面端。验证：
 *   A1 二级导航「插件」项出红点数字 = 3（服务端 has_update 2：a 装在本机 / f 本机没目录 + 本机对账 1：b）
 *   A2 「已安装」页签常显数字 = 6（4 条服务端记录 ∪ 2 条仅本机；含「本机未装」两条），市场页签下也显示
 *   A3 「本机未装」口径与卡片对齐：服务端 has_update=true 的 f 卡片给「更新」且红点数它；
      has_update=false 的 c 卡片给「装到本机」且红点不数它（没文件、无 activeVersion 可对账）
 *   A4 对照：切成无可更新数据（has_update=false 且本机版本=服务端当前版）→ 导航红点消失
 *   A5 对照：清空安装记录 → 「已安装」数字消失（count=0 不渲染）
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    /** 错误收集（harness-plugin-badge.html 里 window.onerror 挂入） */
    __errs: string[];
    __pb: { mineCalls: () => number };
  }
}
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { installFakeTauri, setFakeInvoke } from './harness-fake-tauri';

installFakeTauri();

import { PluginPage } from './features/eco/pages/PluginPage';
import { qk } from './shared/api/keys';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import type { LocalPlugin, PluginEntry, PluginManifest } from './features/eco/api/plugins';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = Date.now();
  while (!cond()) {
    if (Date.now() - t0 > ms) return false;
    await sleep(40);
  }
  return true;
};

/* ── 夹具数据 ── */
const manifest = (over: Partial<PluginManifest>): PluginManifest => ({
  name: 'x',
  version: '1.0.0',
  description: '',
  components: { skills: 0, mcpServers: 0, commands: 0, agents: 0, hooks: false },
  usesIdentity: false,
  ...over,
});

interface EntryOver extends Partial<PluginEntry> {
  plugin_id: string;
}
const entry = (over: EntryOver): PluginEntry => ({
  id: over.plugin_id,
  name: over.plugin_id,
  description: '',
  category: 'other',
  policy: 3,
  status: 'published',
  current_version: '1.0.0',
  installs: 1,
  updated_at: 0,
  created_at: 0,
  installed: true,
  version: '1.0.0',
  has_update: false,
  ...over,
});

const lp = (over: Partial<LocalPlugin> & { pluginId: string }): LocalPlugin => ({
  enabled: true,
  activeVersion: '1.0.0',
  versions: ['1.0.0'],
  manifest: manifest({ name: over.pluginId, version: over.activeVersion ?? '1.0.0' }),
  ...over,
});

/** 服务端 /eco/plugins/mine：三条安装记录 */
const SRV_MINE: PluginEntry[] = [
  // a：服务端 has_update（记 1.0.0、在售 2.0.0）；本机 1.0.0 → 可更新
  entry({ plugin_id: 'a-srv-update', current_version: '2.0.0', version: '1.0.0', has_update: true }),
  // b：服务端记成 2.0.0（上次升级 installOnServer 先写、落盘失败）；本机仍 1.0.0 → 仅本机对账能发现
  entry({ plugin_id: 'b-local-stale', current_version: '2.0.0', version: '2.0.0', has_update: false }),
  // c：服务端有记录、本机没目录（换设备）→ 计入已安装；服务端版本已是最新、本机没文件 → 不可更新
  entry({ plugin_id: 'c-missing-on-device', current_version: '1.0.0', version: '1.0.0' }),
  // f：服务端 has_update=true 但本机没目录——卡片给的是「装到本机」（missingOnDevice 分支优先），红点也不该数它
  entry({ plugin_id: 'f-missing-with-update', current_version: '2.0.0', version: '1.0.0', has_update: true }),
];
/** 本机目录：a/b 同版本 1.0.0 + 两条仅本机（d 正常、e devSource） */
const LOCAL: LocalPlugin[] = [
  lp({ pluginId: 'a-srv-update' }),
  lp({ pluginId: 'b-local-stale' }),
  lp({ pluginId: 'd-local-only' }),
  lp({ pluginId: 'e-dev-mount', activeVersion: 'dev', versions: ['dev'], devSource: '/Users/x/dev/e-dev-mount' }),
];

let mineCalls = 0;
let mineNow: PluginEntry[] = SRV_MINE;
let localNow: LocalPlugin[] = LOCAL;

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
window.fetch = (async (input: RequestInfo | URL) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  if (u.pathname.endsWith('/eco/plugins/mine')) {
    mineCalls += 1;
    return envelope({ items: mineNow.map((m) => ({ ...m })) });
  }
  if (u.pathname.endsWith('/eco/plugins/catalog')) return envelope({ items: mineNow.map((m) => ({ ...m })) });
  if (u.pathname.endsWith('/eco/plugins/nav-policy')) return envelope({});
  if (u.pathname.endsWith('/notifications/unread_count')) return envelope({ count: 0 });
  return envelope({});
}) as typeof window.fetch;

setFakeInvoke((cmd) => {
  if (cmd === 'plugin_list_local') return localNow;
  throw new Error(`夹具未配置命令: ${cmd}`);
});

/* ── DOM 探针 ── */
const navPluginsItem = () =>
  [...document.querySelectorAll('[aria-label="Agent 二级导航"] .ant-menu-item')].find((el) => (el.textContent ?? '').includes('插件'));
/** 二级导航「插件」项里的红点数字（无则 null） */
const navBadgeCount = (): string | null => {
  const sup = navPluginsItem()?.querySelector('.ant-badge-count, .ant-scroll-number') as HTMLElement | null;
  return sup && sup.offsetParent !== null ? (sup.textContent ?? '').trim() : null;
};
const installedTab = () =>
  [...document.querySelectorAll('[data-testid="bbc-plugin"] .ant-tabs-tab')].find((el) => (el.textContent ?? '').includes('已安装'));
const installedTabCount = (): string | null => {
  const sup = installedTab()?.querySelector('.ant-scroll-number') as HTMLElement | null;
  return sup ? (sup.textContent ?? '').trim() : null;
};

function App() {
  const ran = useRef(false);
  const [ready, setReady] = useState(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void (async () => {
      await until(() => !!navPluginsItem() && document.querySelectorAll('[data-testid^="bbc-plugin-card-"]').length > 0);
      // 等两条链路都落定：导航红点（独立 query）+ 页签数字（entries ∪ localPlugins）
      await sleep(600);
      log('—— 计数断言 ——');
      log(`${ok(navBadgeCount() === '3')} A1 二级导航「插件」红点=3（服务端 has_update 2 + 本机对账 1；本机没目录且无更新的 c 不计）: ${navBadgeCount()}`);
      log(`${ok(installedTabCount() === '6')} A2 「已安装」页签数字=6 且市场页签下也显示（服务端 4 ∪ 仅本机 2）: ${installedTabCount()}`);
      // A3「本机未装」口径与卡片对齐：f 服务端 has_update=true → 卡片「更新」且红点数它；c 无更新 → 卡片「装到本机」且不数
      const cCard = document.querySelector('[data-testid="bbc-plugin-card-c-missing-on-device"]');
      const cBtn = cCard ? [...cCard.querySelectorAll('button')].map((b) => (b.textContent ?? '').replace(/\s/g, '')).join('|') : '';
      const fCard = document.querySelector('[data-testid="bbc-plugin-card-f-missing-with-update"]');
      const fBtn = fCard ? [...fCard.querySelectorAll('button')].map((b) => (b.textContent ?? '').replace(/\s/g, '')).join('|') : '';
      log(`${ok(!!cCard && !cBtn.includes('更新') && cBtn.includes('装到本机') && !!fCard && fBtn.includes('更新') && !fBtn.includes('装到本机'))} A3 「本机未装」与卡片同口径（c→装到本机不数 / f→更新数）: c[${cBtn}]/f[${fBtn}]`);

      // A4 对照：a 本机追平 2.0.0、b 在售版退回 1.0.0（与本机一致）、服务端 has_update 全清 → 红点消失
      mineNow = SRV_MINE.map((m) => ({ ...m, has_update: false, current_version: m.plugin_id === 'b-local-stale' ? '1.0.0' : m.current_version }));
      localNow = LOCAL.map((p) => (p.pluginId === 'a-srv-update' ? { ...p, activeVersion: '2.0.0', manifest: manifest({ name: 'a-srv-update', version: '2.0.0' }) } : p));
      queryClient.invalidateQueries({ queryKey: qk.eco.pluginUpdates });
      // 回归等待：query 重拉后 React 提交
      await until(() => navBadgeCount() === null, 4000);
      log(`${ok(navBadgeCount() === null)} A4 对照·全部最新 → 导航红点消失: ${navBadgeCount()}`);

      // A5 对照：清空安装记录 → 页签数字消失（count=0 不渲染）；切到已安装页签让 reload 走 mine
      mineNow = [];
      localNow = [];
      installedTab()?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      queryClient.invalidateQueries({ queryKey: qk.eco.pluginUpdates });
      await until(() => installedTabCount() === null && document.querySelectorAll('[data-testid^="bbc-plugin-card-"]').length === 0, 4000);
      await sleep(300);
      log(`${ok(installedTabCount() === null)} A5 对照·清空安装记录 → 页签数字消失: ${installedTabCount()}`);

      const errs = (window as unknown as { __errs: string[] }).__errs;
      log(errs.length ? `❌ 运行期报错 ${errs.length} 条: ${errs[0]}` : '✅ 运行期零报错');
      setReady(true);
    })();
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div
        style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light', 'blue') as React.CSSProperties) }}
        data-theme="light"
      >
        <div className="scene-bar">
          <span>插件计数走查 · 上：二级导航（「插件」红点）· 下：插件页（「已安装」页签数字）</span>
        </div>
        <div id="stage" style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
          {ready ? null : <PluginPage />}
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
Object.assign(window, { __pb: { mineCalls: () => mineCalls } });
const root = createRoot(document.getElementById('root')!);
root.render(
  <QueryClientProvider client={queryClient}>
    <MemoryRouter initialEntries={['/agent/plugins']}>
      <App />
    </MemoryRouter>
  </QueryClientProvider>,
);
