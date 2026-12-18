/**
 * 走查夹具（通知中心：去返回箭头 / 分组按「要你干什么」/ 外部系统管理一级入口 + 连接卡片 → 详情抽屉）：
 * 挂**真实** NotificationCenterPage（MemoryRouter 定位 /notifications），window.fetch 桩给
 * 未读数（按 kind）+ 各分组列表 + 1 条待处理邀请 + 3 条连接（我建的/我订的/可订阅的各一）+ 1 条绑定。验证：
 *   S1 页头无返回箭头，有标题「通知」与「通知设置」
 *   S2 六个分组齐 + 「外部系统管理」；「待处理」带数=审批未读 1 + 邀请 1=2；「系统」带数=系统通知未读 1
 *   S3 「全部」下邀请置顶区：1 行，含部门名/邀请人，接受/拒绝钮在
 *   S4 「全部」列表 3 条（mention/apply/integration）
 *   S5 切「待处理」：URL kind=pending，列表只剩 apply，邀请区仍在
 *   S6 切「系统」：URL kind=system，只剩系统通知（不再有二级页签）
 *   S7 点「外部系统管理」：URL kind=integrations，3 张连接卡，「全部已读」隐藏
 *   S7b 连接按关系分组：我订阅的 1 · 我创建的 1 · 分享给我/可订阅 1，各组卡数对（我建的又订了的归「我创建的」）
 *   S8 点开我建的连接：右侧抽屉开，「我收哪些事件 / 谁能访问 / 接入信息 / 管理」四节在；谁能访问列出
 *      全公司可见（all 模式）+ 1 个待接受部门 + 1 个订阅者（含姓名）
 *   S9 抽屉里把「有新提交」拨成「仅通知」（D55 三态）：PUT /integrations/prefs/jenkins 且 body 带 source_id=3011、type_states 写字符串枚举（按连接保存，不是按系统）
 *   S10 点开「我订阅的」那条（非创建者）：有「我收哪些事件」与统计，**没有**「谁能访问」与管理开关
 *   S11 回「待处理」点接受：POST 一次，邀请区消失，「待处理」带数降为 1
 *   S12 旧深链 ?kind=system&tab=prefs 进入外部系统管理（不留死页签）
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
let deletedSource = 0;
/** 连接名（0019）：改名后回读用 */
const sourceNames: Record<number, string> = {};
const invitePosts: string[] = [];
const prefPuts: string[] = [];
const deleteCalls: string[] = [];
const renameCalls: string[] = [];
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
  // 改名（S15）：PATCH 记一次，列表回读新名
  if (/\/integrations\/sources\/\d+$/.test(p) && init?.method === 'PATCH') {
    const id = Number(p.split('/').pop());
    const body = JSON.parse(String(init.body ?? '{}'));
    sourceNames[id] = String(body.name ?? '').trim();
    renameCalls.push(`${init.method} ${p} ${JSON.stringify(body)}`);
    return envelope({ id, system: 'jenkins', name: sourceNames[id], enabled: true, can_manage: true, mine: true });
  }
  // 删除连接（S13）：记一次 DELETE，之后列表里不再有这条
  if (/\/integrations\/sources\/\d+$/.test(p) && init?.method === 'DELETE') {
    deleteCalls.push(`${init.method} ${p}`);
    deletedSource = Number(p.split('/').pop());
    return envelope({ ok: true });
  }
  if (p.endsWith('/integrations/sources')) {
    return envelope([
      {
        id: 3011,
        system: 'jenkins',
        name: sourceNames[3011] ?? '订单中心 Jenkins',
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
        // 谁能访问（仅创建者/管理员下发）
        access: {
          members: [{ uid: 'u-zhao', name: '赵六', state: 'accepted' }],
          pending: [{ dept_id: 21, dept: '测试组', state: 'pending', invited: 'u-me' }],
          subscribers: [{ uid: 'u-zhao', name: '赵六' }],
        },
      },
      // 周八建、开放订阅、我订了 → 「我订阅的」
      {
        id: 3012,
        system: 'gitlab',
        name: sourceNames[3012] ?? 'team-a GitLab',
        instance: 'http://gitlab.corp',
        upstream_scope: 'team-a',
        verify: 'token',
        enabled: true,
        rate_limit: 600,
        secret_mask: 'f1da…',
        creator_uid: 'u-zhouba',
        audience_mode: 'all',
        audience_refs: [],
        mine: false,
        can_manage: false,
        subscribable: true,
        subscribed: true,
        invite_pending: false,
      },
      // 开放订阅、还没订 → 「分享给我 / 可订阅」
      {
        id: 3013,
        system: 'gitlab',
        name: sourceNames[3013] ?? 'team-b GitLab',
        instance: 'http://gitlab.corp',
        upstream_scope: 'team-b',
        verify: 'token',
        enabled: true,
        rate_limit: 600,
        secret_mask: '0be7…',
        creator_uid: 'u-zhouba',
        audience_mode: 'all',
        audience_refs: [],
        mine: false,
        can_manage: false,
        subscribable: true,
        subscribed: false,
        invite_pending: false,
      },
    ].filter((s) => s.id !== deletedSource));
  }
  if (p.endsWith('/integrations/identities')) return envelope([{ system: 'gitlab', external_id: '1024', external_name: 'me' }]);
  if (p.endsWith('/integrations/prefs')) return envelope([]);
  if (/\/integrations\/prefs\/[^/]+$/.test(p) && init?.method === 'PUT') {
    prefPuts.push(String(init.body ?? ''));
    return envelope(JSON.parse(String(init.body ?? '{}')));
  }
  if (p.endsWith('/integrations/systems'))
    return envelope([
      {
        system: 'gitlab',
        name: 'GitLab',
        icon: 'gitlab',
        kind: 'builtin',
        verify: ['token'],
        needs_instance: true,
        types: [
          { type: 'review_requested', label: '要求我检视', default_push: true, delivery: 'actor' },
          { type: 'pushed', label: '有新提交', default_push: false, delivery: 'subscription' },
        ],
        scope_kinds: [{ key: 'project', label: '项目', placeholder: 'team-a/backend', match: 'prefix' }],
      },
      {
        system: 'jenkins',
        name: 'Jenkins',
        icon: 'jenkins',
        kind: 'builtin',
        verify: ['token', 'hmac-sha256'],
        needs_instance: true,
        types: [
          { type: 'deployed', label: '已部署', default_push: true, delivery: 'actor' },
          { type: 'pushed', label: '有新提交', default_push: false, delivery: 'subscription' },
        ],
        scope_kinds: [{ key: 'job', label: '任务', placeholder: 'order-center/api', match: 'prefix' }],
      },
    ]);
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
/** 点开某张连接卡 */
const openCard = (id: number) => {
  document
    .querySelector(`[data-testid="integration-source-card"][data-source-id="${id}"]`)
    ?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
};
const drawerText = () => document.querySelector('[data-testid="integration-source-drawer"]')?.textContent ?? '';
const inDrawer = (sel: string) => !!document.querySelector(`[data-testid="integration-source-drawer"] ${sel}`);
const closeDrawer = () =>
  document.querySelector('[data-testid="integration-source-drawer"] .ant-drawer-close')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));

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
  const tabs = ['all', 'mention', 'reply', 'pending', 'system', 'announcement', 'integrations'].map((g) =>
    !!document.querySelector(`[data-testid="notif-tab-${g}"]`),
  );
  const s2 = tabs.every(Boolean) && tabLabel('pending').includes('2') && tabLabel('system').includes('1');
  log(`S2 六个分组 + 「外部系统管理」齐 · 待处理带数 2 · 系统带数 1 ${ok(s2)}（pending=${tabLabel('pending')} system=${tabLabel('system')}）`);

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

  // S6 切系统：只剩系统通知，不再有二级页签
  clickSegment('system');
  await until(() => window.__notifUrl.includes('kind=system') && itemsOf() === 1);
  await sleep(150);
  const s6 = itemsOf('integration') === 1 && !document.querySelector('[data-testid="notif-system-tab-connections"]') && !document.querySelector('[data-testid="integration-sources"]');
  log(`S6 切「系统」：URL=${window.__notifUrl} · 只剩系统通知 1 条 · 无二级页签 ${ok(s6)}`);

  // S7 点「外部系统管理」
  clickSegment('integrations');
  await until(() => window.__notifUrl.includes('kind=integrations') && !!document.querySelector('[data-testid="integration-sources"]'));
  await sleep(150);
  const s7 =
    document.querySelectorAll('[data-testid="integration-source-card"]').length === 3 &&
    !document.querySelector('[data-testid="notif-read-all-btn"]') &&
    (document.querySelector('[data-testid="integration-sources"]')?.textContent ?? '').includes('外部系统管理');
  log(`S7 「外部系统管理」：URL=${window.__notifUrl} · 3 张连接卡 · 「全部已读」隐藏 ${ok(s7)}`);

  // S7b 按关系分组：组头带数 + 各组卡数（我建的又订了的 3011 归「我创建的」，不重复）
  const grp = (k: string) => document.querySelector(`[data-testid="integration-group-${k}"]`);
  const cnt = (k: string) => (grp(k)?.querySelector('.ant-tag')?.textContent ?? '').trim();
  const cardsIn = (k: string) => grp(k)?.querySelectorAll('[data-testid="integration-source-card"]').length ?? 0;
  const s7b =
    cnt('subscribed') === '1' && cnt('mine') === '1' && cnt('others') === '1' &&
    cardsIn('subscribed') === 1 && cardsIn('mine') === 1 && cardsIn('others') === 1;
  log(`S7b 连接按关系分组：我订阅的 1 · 我创建的 1 · 分享给我/可订阅 1，各组卡数对 ${ok(s7b)}（${cnt('subscribed')}/${cnt('mine')}/${cnt('others')}，卡 ${cardsIn('subscribed')}/${cardsIn('mine')}/${cardsIn('others')}）`);

  // S8 点开我建的连接：抽屉四节 + 谁能访问三份名单
  openCard(3011);
  await until(() => !!document.querySelector('[data-testid="integration-source-drawer"]') && inDrawer('[data-testid="integration-access-list"]'));
  await sleep(200);
  const dt = drawerText();
  const s8 =
    ['我收哪些事件', '谁能访问', '接入信息', '管理'].every((t) => dt.includes(t)) &&
    dt.includes('赵六') && dt.includes('测试组') && dt.includes('待接受') &&
    inDrawer('[data-testid="integration-pref-type-pushed"]') &&
    inDrawer('[data-testid="integration-share-btn"]') &&
    inDrawer('[data-testid="integration-source-switch"]');
  log(`S8 点开卡片 → 抽屉：四节齐 · 事件开关可用 · 谁能访问=全公司可见 / 待接受 测试组 / 订阅者 赵六 ${ok(s8)}`);

  // S9 抽屉里把「有新提交」拨成「仅通知」（D55 三态 Segmented）：PUT 偏好带 source_id（按连接保存），
  //    type_states 写字符串枚举
  prefPuts.length = 0;
  const seg = document.querySelector('[data-testid="integration-source-drawer"] [data-testid="integration-pref-type-pushed"]');
  // rc-segmented 的选项是 input[type=radio] + label：点第 2 项「仅通知」
  (seg?.querySelectorAll('.ant-segmented-item-input')[1] as HTMLElement | undefined)?.click();
  const put = await until(() => prefPuts.length === 1);
  // 保存期间 busy 禁用三态，等它恢复可用再断言
  await until(() => !!seg && !seg.classList.contains('ant-segmented-disabled'));
  const body = put ? JSON.parse(prefPuts[0]) : {};
  const segEnabled = !!seg && !seg.classList.contains('ant-segmented-disabled');
  const s9 = put && body.source_id === 3011 && body.type_states?.pushed === 'notify' && segEnabled;
  log(`S9 「有新提交」拨成仅通知：PUT /integrations/prefs/jenkins 带本连接 source_id=3011 · 三态可用 ${ok(s9)}（${prefPuts[0] ?? '无请求'}）`);

  // S10 点开「我订阅的」那条（非创建者）：有我的通知设置与统计，没有「谁能访问」和管理开关
  closeDrawer();
  await until(() => !document.querySelector('.ant-drawer-open'));
  await sleep(200);
  openCard(3012);
  await until(() => !!document.querySelector('[data-testid="integration-source-drawer"]') && inDrawer('[data-testid="integration-pref-type-pushed"]'));
  await sleep(150);
  const dt2 = drawerText();
  const s10 =
    dt2.includes('我收哪些事件') && dt2.includes('近 7 天统计') && inDrawer('[data-testid="integration-pref-type-pushed"]') &&
    !dt2.includes('谁能访问') && !inDrawer('[data-testid="integration-source-switch"]') && !inDrawer('[data-testid="integration-rotate-btn"]');
  log(`S10 非创建者的连接：有「我收哪些事件」与统计 · 无「谁能访问」与管理开关 ${ok(s10)}`);
  closeDrawer();
  await until(() => !document.querySelector('.ant-drawer-open'));

  // S10 回待处理点接受
  clickSegment('pending');
  await until(() => window.__notifUrl.includes('kind=pending') && !!document.querySelector('[data-testid="notif-invite-accept"]'));
  document.querySelector('[data-testid="notif-invite-accept"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  const gone = await until(() => !document.querySelector('[data-testid="notif-invites"]'));
  await sleep(150);
  const s11 = gone && invitePosts.length === 1 && invitePosts[0].includes('"accept":true') && tabLabel('pending').includes('1');
  log(`S11 点接受：POST 一次 · 邀请区消失 · 「待处理」带数降为 1 ${ok(s11)}（posts=${JSON.stringify(invitePosts)} pending=${tabLabel('pending')}）`);


  // S12 新布局：分类导航在左栏（nav 内按钮）、顶部不再有分段控件；内容区铺满（宽度≈页宽-左栏）
  clickSegment('integrations');
  await until(() => !!document.querySelector('[data-testid="integration-sources"]'));
  await sleep(150);
  const nav = document.querySelector('nav[aria-label="通知分类"]') as HTMLElement | null;
  const page = document.querySelector('[data-testid="notif-page"]') as HTMLElement | null;
  const content = document.querySelector('[data-testid="integration-sources"]')?.parentElement as HTMLElement | null;
  const navBtns = nav?.querySelectorAll('button[data-testid^="notif-tab-"]').length ?? 0;
  const pageW = page?.getBoundingClientRect().width ?? 0;
  const contentW = content?.getBoundingClientRect().width ?? 0;
  const s12 =
    !!nav && navBtns === 7 && !document.querySelector('.ant-segmented') &&
    pageW > 0 && contentW > pageW * 0.7 && (content?.getBoundingClientRect().left ?? 0) > 100;
  log(`S12 布局：左栏 nav 7 项 · 无顶部分段 · 内容区 ${Math.round(contentW)}/${Math.round(pageW)} 铺满 ${ok(s12)}`);

  // S15 连接名（0019）：卡片标题=服务端 name；我建的抽屉标题旁铅笔 → 改名弹层 → PATCH → 卡片标题与抽屉标题都变
  const titleOf = (id: number) => document.querySelector(`[data-source-id="${id}"] .ant-typography`)?.textContent ?? '';
  const s15a = titleOf(3011).includes('订单中心 Jenkins') && titleOf(3012).includes('team-a GitLab');
  log(`S15a 卡片标题=连接名：我建的「订单中心 Jenkins」· 我订的「team-a GitLab」 ${ok(s15a)}（${titleOf(3011)} | ${titleOf(3012)}）`);
  openCard(3011);
  await until(() => !!inDrawer('[data-testid="integration-rename-btn"]'));
  await sleep(150);
  const drawerTitleBefore = (document.querySelector('[data-testid="integration-source-drawer"] .ant-drawer-title')?.textContent ?? '');
  document.querySelector('[data-testid="integration-source-drawer"] [data-testid="integration-rename-btn"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  await until(() => !!document.querySelector('[data-testid="integration-rename-modal"]'));
  await sleep(150);
  const inp = document.querySelector('[data-testid="integration-rename-input"]') as HTMLInputElement | null;
  const prefilled = inp?.value ?? '';
  // React 受控输入：用 native setter + input 事件
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
  setter?.call(inp, '结算平台 Jenkins');
  inp?.dispatchEvent(new Event('input', { bubbles: true }));
  await sleep(100);
  document.querySelector('[data-testid="integration-rename-modal"] .ant-btn-primary')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  await until(() => renameCalls.length === 1);
  await until(() => titleOf(3011).includes('结算平台 Jenkins'), 5000);
  // antd Modal 关闭后不卸载 DOM（.ant-modal-wrap 置 display:none），判「隐藏」不判「不存在」
  // data-testid 落在 .ant-modal-root（常驻 display:block），关闭态体现在子节点 .ant-modal-wrap 的 display:none
  const modalHidden = () => {
    const m = document.querySelector('[data-testid="integration-rename-modal"]');
    if (!m) return true;
    const wrap = m.querySelector('.ant-modal-wrap') as HTMLElement | null;
    return !wrap || getComputedStyle(wrap).display === 'none';
  };
  await until(modalHidden, 3000);
  const drawerTitleAfter = (document.querySelector('[data-testid="integration-source-drawer"] .ant-drawer-title')?.textContent ?? '');
  const s15b =
    prefilled === '订单中心 Jenkins' &&
    renameCalls[0] === 'PATCH /integrations/sources/3011 {"name":"结算平台 Jenkins"}' &&
    titleOf(3011).includes('结算平台 Jenkins') &&
    drawerTitleBefore.includes('订单中心 Jenkins') &&
    drawerTitleAfter.includes('结算平台 Jenkins') &&
    modalHidden();
  log(`S15b 改名：弹层预填旧名 · PATCH 一次 · 卡片标题变 · 抽屉标题变 · 弹层关闭 ${ok(s15b)}（${renameCalls[0]} | ${drawerTitleAfter}）`);
  closeDrawer();
  await until(() => !document.querySelector('.ant-drawer-open'));
  // 非创建者：无铅笔
  openCard(3012);
  await until(() => !!document.querySelector('[data-testid="integration-source-drawer"] [data-testid="integration-pref-type-pushed"]'));
  await sleep(100);
  const s15c = !inDrawer('[data-testid="integration-rename-btn"]') && renameCalls.length === 1;
  log(`S15c 非创建者的连接：无改名铅笔 ${ok(s15c)}`);
  closeDrawer();
  await until(() => !document.querySelector('.ant-drawer-open'));

  // S13 删除连接：我建的（can_manage）抽屉有「删除连接」→ 确认弹层 → DELETE /sources/3011 → 卡片消失、「我创建的」计数降 0
  openCard(3011);
  await until(() => !!document.querySelector('[data-testid="integration-source-drawer"] [data-testid="integration-delete-btn"]'));
  await sleep(100);
  document.querySelector('[data-testid="integration-source-drawer"] [data-testid="integration-delete-btn"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  await until(() => !!document.querySelector('[data-testid="integration-delete-modal"]'));
  await sleep(150);
  const modalText = document.querySelector('[data-testid="integration-delete-modal"]')?.textContent ?? '';
  const okBtn = document.querySelector('[data-testid="integration-delete-modal"] .ant-btn-dangerous') as HTMLElement | null;
  const s13a = modalText.includes('删除') && modalText.includes('不可恢复') && !!okBtn;
  log(`S13a 点「删除连接」→ 确认弹层写明影响与不可恢复、危险色确认钮 ${ok(s13a)}`);
  okBtn?.click();
  await until(() => deleteCalls.length === 1);
  await until(() => !document.querySelector('[data-source-id="3011"]'));
  await sleep(200);
  const mineCnt = (document.querySelector('[data-testid="integration-group-mine"] .ant-tag')?.textContent ?? '').trim();
  // 抽屉关闭有动画：等到 .ant-drawer-open 真正消失（≤3s）再断言
  await until(() => !document.querySelector('.ant-drawer-open'), 3000);
  const s13b =
    deleteCalls[0] === 'DELETE /integrations/sources/3011' &&
    !document.querySelector('[data-source-id="3011"]') &&
    !document.querySelector('.ant-drawer-open') &&
    mineCnt === '0' &&
    !!document.querySelector('[data-source-id="3012"]') && !!document.querySelector('[data-source-id="3013"]');
  log(`S13b 确认删除：DELETE 一次 · 卡片消失 · 抽屉关闭 · 「我创建的」降为 0 · 其余两张不受影响 ${ok(s13b)}（${deleteCalls[0]} mine=${mineCnt}）`);

  // S14 非创建者（can_manage=false）抽屉无删除入口
  openCard(3012);
  await until(() => !!document.querySelector('[data-testid="integration-source-drawer"] [data-testid="integration-pref-type-pushed"]'));
  await sleep(100);
  const s14 = !inDrawer('[data-testid="integration-delete-btn"]') && deleteCalls.length === 1;
  log(`S14 非创建者的连接：无「删除连接」入口 ${ok(s14)}`);
  closeDrawer();

  log(window.__errs.length ? `页面错误：${JSON.stringify(window.__errs.slice(0, 3))}` : '页面无运行时错误');
  document.title = 'DONE';
}

/** ?manual=1：只灌数据不跑断言（截图/人工走查用；分组与页签由 ?kind=&tab= 带入） */
const MANUAL = new URLSearchParams(window.location.search).has('manual');
/** ?deeplink=1：只验旧深链 ?kind=system&tab=prefs 是否落在外部系统管理（file:// 下不能 pushState，单独一次加载验） */
const DEEPLINK = new URLSearchParams(window.location.search).has('deeplink');

function AutoRun() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  useEffect(() => {
    useAuthStore.setState({ user: { uid: 'u-me', name: '走查员', perms: [] }, token: 't' });
    useConnectionStore.setState({ status: 'online' });
    if (MANUAL) {
      // ?manual=1&open=<id>：等卡片出来后自动点开，给抽屉打开态截图
      const open = Number(new URLSearchParams(window.location.search).get('open') ?? 0);
      if (open) void until(() => !!document.querySelector('[data-testid="integration-source-card"]')).then(() => openCard(open));
      return;
    }
    if (DEEPLINK) {
      void sleep(1200).then(async () => {
        await until(() => !!document.querySelector('[data-testid="integration-sources"]'));
        const hit = window.__notifUrl.includes('kind=integrations') && !!document.querySelector('[data-testid="integration-sources"]');
        log(`S12 旧深链 ?kind=system&tab=prefs → 外部系统管理 ${ok(hit)}（URL=${window.__notifUrl}）`);
        document.title = 'DONE';
      });
      return;
    }
    void sleep(300).then(() => runAll().catch((e) => log(`runAll 异常：${String(e)}`)));
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter
            initialEntries={[
              MANUAL || DEEPLINK
                ? `/notifications${(() => {
                    const q = new URLSearchParams(window.location.search);
                    q.delete('manual');
                    q.delete('deeplink');
                    const str = q.toString();
                    return str ? `?${str}` : '';
                  })()}`
                : '/notifications',
            ]}
          >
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
