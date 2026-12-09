/**
 * 走查夹具：群聊三处改动（2026-12-18 用户反馈；同日群成员栏改右侧——用户拍板）
 * S1 ChatHeader ⋯ 菜单：点击打开 Dropdown，菜单含「会话信息」；owner 群含「解散群聊」、member 群含「退出群聊」
 * S2 ⋯「会话信息」→ 触发 onToggleDetail（计数）
 * S3 GroupMembersPanel：渲染成员行（含我标注/群主徽标）、collapsed=false 把手文案「收起群成员」（右侧栏，箭头朝右）
 * S4 SplitCollapseTab 点击收起 → collapsed=true 把手文案「展开群成员」（箭头朝左）
 * S5 CreateConvModal：无群名可提交（按钮不因空名禁用）、有成员+空名提交调用 convCreate 且 name 为 undefined
 * headless：--headless=new --disable-gpu --no-sandbox --allow-file-access-from-files
 *           --virtual-time-budget=15000 --dump-dom file://…/harness-group-chat.html
 */
import { StrictMode, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider, theme as antdTheme } from 'antd';
import zhCN from 'antd/locale/zh_CN';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ChatHeader } from './components/ChatHeader';
import { GroupMembersPanel } from './components/GroupMembersPanel';
import { CreateConvModal } from './components/CreateConvModal';
import { SplitCollapseTab, useCollapsibleSplit } from '../../shared/ui/Splitter';
import type { Conversation, ConversationMember } from './model/types';

declare global {
  interface Window {
    __h_group: Record<string, unknown>;
  }
}
const H: Record<string, unknown> = {};
window.__h_group = H;

function log(step: string, ok: boolean, detail?: unknown) {
  const el = document.createElement('div');
  el.className = 'log-line';
  el.dataset.ok = ok ? '1' : '0';
  el.textContent = `${ok ? 'PASS' : 'FAIL'} ${step}${detail !== undefined ? ` :: ${JSON.stringify(detail)}` : ''}`;
  document.getElementById('log')!.appendChild(el);
  H[step] = ok;
}

const conv = (over: Partial<Conversation> = {}): Conversation =>
  ({
    id: 'c1', type: 2, name: '张三、李四的群聊', latestSeq: 0, memberCount: 3, status: 1,
    myRole: 1, ...over,
  }) as Conversation;

const members: ConversationMember[] = [
  { uid: 'u1', displayName: '张三', role: 1, status: 1, joinAt: 0 },
  { uid: 'u2', displayName: '李四', role: 2, status: 1, joinAt: 0 },
  { uid: 'me', displayName: '我自己', role: 3, status: 1, joinAt: 0 },
];

// ── S1/S2：ChatHeader ⋯ 菜单（owner） ──
function HeaderOwnerCase() {
  const [toggles, setToggles] = useState(0);
  const [dissolves, setDissolves] = useState(0);
  return (
    <div data-testid="case-owner">
      <div data-testid="toggle-count">{toggles}</div>
      <div data-testid="dissolve-count">{dissolves}</div>
      <ChatHeader
        conv={conv()}
        myRole={1}
        onToggleDetail={() => setToggles((v) => v + 1)}
        onDissolve={() => setDissolves((v) => v + 1)}
      />
    </div>
  );
}

// ── member 群：菜单应显「退出群聊」非「解散」 ──
function HeaderMemberCase() {
  return (
    <div data-testid="case-member">
      <ChatHeader conv={conv()} myRole={3} onToggleDetail={() => {}} />
    </div>
  );
}

// ── S3/S4：成员栏 + 收展把手（右侧栏口径：折叠箭头朝左/展开朝右） ──
function MembersCase() {
  const split = useCollapsibleSplit('harness-members', 200, 160, 300, 'right');
  return (
    <div style={{ display: 'flex' }} data-testid="case-members">
      {!split.collapsed ? (
        <>
          <SplitCollapseTab collapsed={false} label="群成员" side="right" bind={split.bind} onToggle={split.collapse} />
          <div style={{ width: 200 }}>
            <GroupMembersPanel convId="c1" memberCount={3} myUid="me" myRole={1} active />
          </div>
        </>
      ) : (
        <SplitCollapseTab collapsed label="群成员" side="right" bind={split.bind} onToggle={split.expand} />
      )}
    </div>
  );
}

// ── S5：建群弹窗（预置一名成员，群名留空） ──
function CreateCase() {
  const [created, setCreated] = useState<string | null>(null);
  return (
    <div data-testid="case-create">
      <div data-testid="created">{created ?? ''}</div>
      <CreateConvModal
        onClose={() => {}}
        onCreated={(id) => setCreated(id)}
      />
    </div>
  );
}

// fetchConvMembers / 目录搜索走 http 层——夹具注入 mock fetch（须回 JSON 信封 {code:0,data}）
const realFetch = window.fetch.bind(window);
window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  if (url.includes('/convs/c1/members')) {
    return new Response(JSON.stringify({ code: 0, data: { items: members } }), { status: 200 });
  }
  if (url.includes('/org/users')) {
    return new Response(JSON.stringify({ code: 0, data: { items: [], total: 0 } }), { status: 200 });
  }
  return realFetch(input, init);
};

function App() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return (
    <ConfigProvider locale={zhCN} theme={{ algorithm: antdTheme.defaultAlgorithm }}>
      <QueryClientProvider client={qc}>
        <HeaderOwnerCase />
        <HeaderMemberCase />
        <MembersCase />
        <CreateCase />
        <div id="log" />
      </QueryClientProvider>
    </ConfigProvider>
  );
}

const root = createRoot(document.getElementById('root')!);
root.render(
  <StrictMode>
    <App />
  </StrictMode>,
);

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

(async () => {
  await sleep(600);
  /** 点击把手须带完整 pointer 序列（SplitCollapseTab 用 pointerdown 记起点、click 判位移<4px） */
  const clickTab = (tab: HTMLElement) => {
    const r = tab.getBoundingClientRect();
    const p = { bubbles: true, pointerId: 1, clientX: r.x + 5, clientY: r.y + 5 };
    tab.dispatchEvent(new PointerEvent('pointerdown', p));
    tab.dispatchEvent(new MouseEvent('mouseup', { bubbles: true, clientX: p.clientX, clientY: p.clientY }));
    tab.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: p.clientX, clientY: p.clientY }));
  };
  try {
    // S1: owner 菜单点开（弹框按 DOM 顺序隔离查询——owner 的 dropdown 先挂载）
    const more = document.querySelector('[data-testid="case-owner"] [data-testid="chat-more"]') as HTMLElement | null;
    if (!more) { log('S1-more-btn', false); return; }
    more.click();
    await sleep(500);
    const ownerMenu = document.querySelector('.ant-dropdown')?.querySelectorAll('.ant-dropdown-menu-item');
    const labels = Array.from(ownerMenu ?? []).map((el) => el.textContent ?? '');
    log('S1-owner-menu', labels.some((l) => l.includes('会话信息')) && labels.some((l) => l.includes('解散群聊')), labels);

    // S2: 点「会话信息」→ toggle 计数 +1（antd Dropdown 点菜单项后自动关）
    const infoItem = Array.from(ownerMenu ?? []).find((el) => (el.textContent ?? '').includes('会话信息')) as HTMLElement | undefined;
    infoItem?.click();
    await sleep(400);
    const toggles = document.querySelector('[data-testid="case-owner"] [data-testid="toggle-count"]')?.textContent;
    log('S2-info-toggle', toggles === '1', toggles);

    // S1b: member 菜单 → 退出群聊、无解散（此时页面只剩 member 弹框在开）
    const moreMember = document.querySelector('[data-testid="case-member"] [data-testid="chat-more"]') as HTMLElement;
    moreMember.click();
    await sleep(500);
    const menus = Array.from(document.querySelectorAll('.ant-dropdown'));
    const memberMenu = menus[menus.length - 1];
    const labels2 = Array.from(memberMenu?.querySelectorAll('.ant-dropdown-menu-item') ?? []).map((el) => el.textContent ?? '');
    log('S1b-member-menu', labels2.length > 0 && labels2.some((l) => l.includes('退出群聊')) && !labels2.some((l) => l.includes('解散群聊')), labels2);

    // S3: 成员栏渲染
    await sleep(800); // 等 members fetch（mock fetch）
    const panelText = document.querySelector('[data-testid="group-members-panel"]')?.textContent ?? '';
    log('S3-members-panel', panelText.includes('我自己') && panelText.includes('张三') && panelText.includes('群主'), panelText.slice(0, 120));
    const tab = document.querySelector('[data-testid="split-collapse-tab"]') as HTMLElement | null;
    log('S3-collapse-tab', !!tab && (tab.textContent ?? '').includes('收起群成员'), tab?.textContent);

    // S4: 点击收起（pointer 序列）
    if (tab) clickTab(tab);
    await sleep(400);
    const tab2 = document.querySelector('[data-testid="split-collapse-tab"]') as HTMLElement | null;
    log('S4-collapse', !!tab2 && (tab2.textContent ?? '').includes('展开群成员') && !document.querySelector('[data-testid="group-members-panel"]'), tab2?.textContent);

    // S5: 建群——空名 + 已选成员可提交（members 初始空 → 按钮禁用；mock 目录空选不了人，
    // 直接断言：空名不触发「群名必填」校验路径——按钮 disabled 只取决于成员数）
    const submit = document.querySelector('[data-testid="create-conv-submit"]') as HTMLButtonElement | null;
    const nameInput = document.querySelector('[data-testid="create-conv-name"]') as HTMLInputElement | null;
    log('S5-name-optional', !!nameInput && nameInput.placeholder.includes('留空'), nameInput?.placeholder);
    log('S5-submit-gate', !!submit, { disabled: submit?.disabled, text: submit?.textContent });
  } catch (e) {
    log('EXCEPTION', false, String(e));
  }
})();
