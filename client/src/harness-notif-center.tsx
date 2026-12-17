/**
 * 走查夹具（2026-12-27，通知中心重排：去返回箭头 / 分组按「要你干什么」/ 系统→通知|连接页签）：
 * 挂**真实** NotificationCenterPage（MemoryRouter 定位 /notifications），window.fetch 桩给
 * 未读数（按 kind）+ 各分组列表 + 1 条待处理邀请 + 1 条连接。验证：
 *   S1 页头无返回箭头，有标题「通知」与「通知设置」
 *   S2 六个分组齐；「待处理」带数=审批未读 1 + 邀请 1=2；「系统」带数=系统通知未读 1
 *   S3 「全部」下邀请置顶区：1 行，含部门名/邀请人，接受/拒绝钮在
 *   S4 「全部」列表 3 条（mention/apply/integration）
 *   S5 切「待处理」：URL kind=pending，列表只剩 apply，邀请区仍在
 *   S6 切「系统」：URL kind=system，出「通知 | 连接 1」页签
 *   S7 点「连接」：URL tab=connections，连接面板出现，「全部已读」隐藏
 *   S8 点「通知」页签：列表只剩 integration
 *   S9 回「待处理」点接受：POST 一次，邀请区消失，「待处理」带数降为 1
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
    __notifUrl: string;
  }
}
import { useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { NotificationCenterPage } from './features/im/pages/NotificationCenterPage';
import { useConnectionStore } from './shared/store/connection';
import { useAuthStore } from './features/auth/store/auth';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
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
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(20);
  return cond();
};

const NOW = Date.now();
// 通知项按线上 DTO（服务端 camel 标签：createdAt 毫秒/readAt 可空）给，别给 snake——
// 首版夹具给成 snake 导致页面读到 undefined、时间渲染 NaN（页面没问题，是桩错了）
const item = (id: string, kind: string, title: string, extra: Record<string, unknown> = {}) => ({
  id,
  kind,
  convId: kind === 'integration' || kind === 'agent_done' ? '' : '1',
  msgId: '',
  seq: 1,
  title,
  digest: '',
  count: 1,
  createdAt: NOW - 60_000,
  readAt: null,
  ...extra,
});

/* ── 伪服务端 ── */
const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
let inviteAccepted = false;
const invitePosts: string[] = [];
window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  const p = u.pathname;
  if (p.endsWith('/notifications/unread_count')) {
    return envelope({ count: 3, by_kind: { apply: 1, integration: 1, mention: 1 } });
  }
  if (p.endsWith('/notifications')) {
    const kind = u.searchParams.get('kind') ?? '';
    const all = [
      item('1', 'mention', '张三 在走查群提到了你'),
      item('2', 'apply', '李四 申请加入「发布群」'),
      item('3', 'integration', 'order-center/backend 流水线 #5567 失败', { meta: { system: 'gitlab', severity: 'high', links: [{ label: '#5567', url: 'http://gitlab.corp/-/pipelines/5567' }] } }),
    ];
    const want = kind === '' ? all : all.filter((i) => kind.split(',').includes(i.kind));
    return envelope({ items: want, has_more: false });
  }
  if (p.endsWith('/integrations/invites') && (!init?.method || init.method === 'GET')) {
    return envelope(
      inviteAccepted
        ? []
        : [
            {
              id: 77,
              source_id: 3012,
              system: 'gitlab',
              upstream_scope: 'order-center',
              kind: 'dept',
              ref: '21',
              label: 'gitlab · order-center',
              state: 'pending',
              invited_by: 'u-zhouba',
              invited_by_name: '周八',
              dept_name: '测试组',
              created_at: new Date(NOW - 5 * 60_000).toISOString(),
            },
          ],
    );
  }
  if (p.endsWith('/integrations/invites/77') && init?.method === 'POST') {
    inviteAccepted = JSON.parse(String(init.body ?? '{}')).accept === true;
    invitePosts.push(String(init.body));
    return envelope({ id: 77, state: inviteAccepted ? 'accepted' : 'rejected' });
  }
  if (p.endsWith('/integrations/sources')) {
    return envelope([
      {
        id: 3011,
        system: 'jenkins',
        instance: 'http://jenkins.corp',
        upstream_scope: 'order-center',
        verify: 'hmac-sha256',
        enabled: true,
        rate_limit: 600,
        secret_mask: '9f3c…',
        creator_uid: 'u-me',
        audience_mode: 'all',
        audience_refs: [],
        mine: true,
        can_manage: true,
        subscribable: true,
        subscribed: true,
        invite_pending: false,
      },
    ]);
  }
  if (p.endsWith('/integrations/systems')) return envelope([]);
  return envelope({});
}) as typeof window.fetch;

/* ── DOM 探针 ── */
const tabLabel = (g: string): string => document.querySelector(`[data-testid="notif-tab-${g}"]`)?.textContent ?? '';
const itemsOf = (kind?: string) =>
  [...document.querySelectorAll('[data-testid="notif-item"]')].filter((el) => !kind || el.getAttribute('data-kind') === kind).length;
const clickSegment = (g: string) => {
  const span = document.querySelector(`[data-testid="notif-tab-${g}"]`);
  const input = span?.closest('label')?.querySelector('input') as HTMLElement | null;
  (input ?? (span as HTMLElement | null))?.click();
};
const clickSystemTab = (t: 'notices' | 'connections') => {
  const span = document.querySelector(`[data-testid="notif-system-tab-${t}"]`);
  const input = span?.closest('label')?.querySelector('input') as HTMLElement | null;
  (input ?? (span as HTMLElement | null))?.click();
};

function UrlProbe() {
  const loc = useLocation();
  useEffect(() => {
    window.__notifUrl = loc.pathname + loc.search;
  }, [loc]);
  return null;
}

async function runAll() {
  useAuthStore.setState({ user: { uid: 'u-me', name: '走查员', perms: [] }, token: 't' });
  useConnectionStore.setState({ status: 'online' });
  await until(() => itemsOf() === 3);
  await sleep(150);

  // S1 页头：无返回箭头，有标题与设置入口
  const s1 = !document.querySelector('[aria-label="返回"]') && !!document.querySelector('[data-testid="notif-settings-btn"]') &&
    (document.querySelector('[data-testid="notif-page"] header')?.textContent ?? '').includes('通知');
  log(`S1 页头：无返回箭头 · 有「通知」标题与「通知设置」 ${ok(s1)}`);

  // S2 分组齐 + 带数
  const tabs = ['all', 'mention', 'reply', 'pending', 'system', 'announcement'].map((g) => !!document.querySelector(`[data-testid="notif-tab-${g}"]`));
  const s2 = tabs.every(Boolean) && tabLabel('pending').includes('2') && tabLabel('system').includes('1');
  log(`S2 六个分组齐 · 待处理带数 2（审批 1 + 邀请 1）· 系统带数 1 ${ok(s2)}（pending=${tabLabel('pending')} system=${tabLabel('system')}）`);

  // S3 邀请置顶区
  const inv = document.querySelector('[data-testid="notif-invite-item"]')?.textContent ?? '';
  const s3 = !!document.querySelector('[data-testid="notif-invites"]') && inv.includes('测试组') && inv.includes('周八') &&
    !!document.querySelector('[data-testid="notif-invite-accept"]') && !!document.querySelector('[data-testid="notif-invite-reject"]');
  log(`S3 「全部」下邀请置顶：1 行含部门名/邀请人 + 接受/拒绝 ${ok(s3)}`);

  // S4 全部列表 3 条
  log(`S4 「全部」列表 3 条 ${ok(itemsOf() === 3)}（${itemsOf()}）`);

  // S5 切待处理
  clickSegment('pending');
  await until(() => window.__notifUrl.includes('kind=pending') && itemsOf() === 1);
  await sleep(100);
  const s5 = itemsOf() === 1 && itemsOf('apply') === 1 && !!document.querySelector('[data-testid="notif-invites"]');
  log(`S5 切「待处理」：URL=${window.__notifUrl} · 只剩审批 1 条 · 邀请区仍在 ${ok(s5)}`);

  // S6 切系统
  clickSegment('system');
  await until(() => window.__notifUrl.includes('kind=system') && !!document.querySelector('[data-testid="notif-system-tab-connections"]'));
  await sleep(200);
  const connLabel = document.querySelector('[data-testid="notif-system-tab-connections"]')?.textContent ?? '';
  const s6 = !!document.querySelector('[data-testid="notif-system-tab-notices"]') && connLabel.includes('1');
  log(`S6 切「系统」：出「通知 | 连接」页签，连接带数 1 ${ok(s6)}（${connLabel}）`);

  // S7 点连接页签
  clickSystemTab('connections');
  await until(() => window.__notifUrl.includes('tab=connections') && !!document.querySelector('[data-testid="integration-sources"]'));
  await sleep(100);
  const s7 = !!document.querySelector('[data-testid="integration-source-card"]') && !document.querySelector('[data-testid="notif-read-all-btn"]');
  log(`S7 「连接」页签：面板出现（1 张连接卡）· 「全部已读」隐藏 ${ok(s7)}`);

  // S8 回通知页签
  clickSystemTab('notices');
  await until(() => !window.__notifUrl.includes('tab=connections') && itemsOf() === 1);
  await sleep(100);
  const s8 = itemsOf() === 1 && itemsOf('integration') === 1;
  log(`S8 「通知」页签：列表只剩系统通知 1 条 ${ok(s8)}（${itemsOf()}）`);

  // S9 回待处理点接受
  clickSegment('pending');
  await until(() => window.__notifUrl.includes('kind=pending') && !!document.querySelector('[data-testid="notif-invite-accept"]'));
  document.querySelector('[data-testid="notif-invite-accept"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  const gone = await until(() => !document.querySelector('[data-testid="notif-invites"]'));
  await sleep(150);
  const s9 = gone && invitePosts.length === 1 && invitePosts[0].includes('"accept":true') && tabLabel('pending').includes('1');
  log(`S9 点接受：POST 一次 · 邀请区消失 · 「待处理」带数降为 1 ${ok(s9)}（posts=${JSON.stringify(invitePosts)} pending=${tabLabel('pending')}）`);

  log(window.__errs.length ? `页面错误：${JSON.stringify(window.__errs.slice(0, 3))}` : '页面无运行时错误');
  document.title = 'DONE';
}

/** ?manual=1：只灌数据不跑断言（截图/人工走查用；分组与页签由 ?kind=&tab= 带入） */
const MANUAL = new URLSearchParams(window.location.search).has('manual');

function AutoRun() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  useEffect(() => {
    useAuthStore.setState({ user: { uid: 'u-me', name: '走查员', perms: [] }, token: 't' });
    useConnectionStore.setState({ status: 'online' });
    if (MANUAL) return;
    void sleep(300).then(() => runAll().catch((e) => log(`runAll 异常：${String(e)}`)));
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter initialEntries={[MANUAL ? `/notifications${window.location.search.replace('manual=1', '').replace(/^&/, '?')}` : '/notifications']}>
            <Routes>
              <Route
                path="/notifications"
                element={
                  <>
                    <NotificationCenterPage />
                    <UrlProbe />
                  </>
                }
              />
            </Routes>
          </MemoryRouter>
        </QueryClientProvider>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

const root = createRoot(document.getElementById('root')!);
root.render(<AutoRun />);
