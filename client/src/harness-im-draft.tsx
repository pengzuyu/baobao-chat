/**
 * 走查夹具（2026-12-18，草稿口径收紧——输入不再实时上列表）：挂**真实** ChatPage
 * （MemoryRouter 定位 /im/c/1），window.fetch 换桩记录 PATCH /convs/1/state 调用——
 * 无需桌面端/凭据。验证四条规则：
 *   S1 输入过程中不上报草稿、左栏列表不显示 [草稿]（仍显示最后一条消息摘要）
 *   S2 切到其它会话（离开）→ 补一次 PATCH（flushDraft），且列表进入未打开态
 *   S3 再切回来 → 端内草稿回填编辑器（不依赖服务端回声）；此时无新改动不重复上报
 *   S4 伪服务端：PATCH 后改写 /convs 桩里的 draft —— 重开会话 seedDraft 回填链成立
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    /** 错误收集（harness-im-draft.html 里 window.onerror 挂入） */
    __errs: string[];
    __hd: { stateCalls: () => string[] };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { ChatPage } from './features/im/pages/ChatPage';
import { useConnectionStore } from './shared/store/connection';
import { useAuthStore } from './features/auth/store/auth';
import { useImStore } from './features/im/store/im';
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
/** 按条件轮询（虚拟时钟下 rAF 不可靠，用 sleep 轮询） */
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(20);
  return cond();
};

/* ── 伪服务端：/convs（会话表，draft 可被 PATCH 改写）+ 消息/其余端点空壳 ── */
interface FakeConv {
  id: string;
  type: number;
  name: string;
  latestSeq: number;
  lastMsgDigest: string;
  lastMsgTs: number;
  memberCount: number;
  status: number;
  my: { pinned: boolean; mute: boolean; draft: string; readSeq: number; unreadBadge: number; mentionUnread: boolean };
}
const SRV_CONVS: FakeConv[] = [
  { id: '1', type: 2, name: '走查群', latestSeq: 3, lastMsgDigest: '最后一条消息', lastMsgTs: Date.now() - 60_000, memberCount: 5, status: 1, my: { pinned: false, mute: false, draft: '', readSeq: 3, unreadBadge: 0, mentionUnread: false } },
  { id: '2', type: 2, name: '另一个群', latestSeq: 5, lastMsgDigest: '另一群的最后消息', lastMsgTs: Date.now() - 120_000, memberCount: 3, status: 1, my: { pinned: false, mute: false, draft: '', readSeq: 5, unreadBadge: 0, mentionUnread: false } },
];
const stateCalls: Array<Record<string, unknown>> = [];
const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  void init;
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  // file:// 页面里 fetch('/api/v1/…') 的 input 是裸相对路径，必须给 base
  const u = new URL(url, window.location.href);
  if (u.pathname.endsWith('/convs/1/state') || u.pathname.endsWith('/convs/2/state')) {
    const patch = JSON.parse((init?.body as string) ?? '{}') as Record<string, unknown>;
    stateCalls.push({ path: u.pathname, ...patch });
    // 服务端语义：按字段覆盖 user_conv_state
    const convId = u.pathname.endsWith('/1/state') ? '1' : '2';
    const row = SRV_CONVS.find((c) => c.id === convId)!;
    if ('draft' in patch) row.my.draft = (patch.draft as string) ?? '';
    return envelope({ pinned: row.my.pinned, mute: row.my.mute, draft: row.my.draft });
  }
  if (u.pathname.endsWith('/convs')) {
    return envelope({
      items: SRV_CONVS.map((c) => ({ ...c, my: { ...c.my } })),
      has_more: false,
    });
  }
  if (/\/convs\/\d+\/members$/.test(u.pathname)) {
    // GroupMembersPanel（他人会话在途组件）：members 桩（displayName 必填——Avatar hashName 要用）
    return envelope({
      items: [
        { uid: 'u-me', displayName: '走查员', role: 3, status: 1, joinAt: 0 },
        { uid: 'peer', displayName: '张三', role: 3, status: 1, joinAt: 0 },
      ],
    });
  }
  if (/\/convs\/\d+\/messages$/.test(u.pathname)) {
    const items = [1, 2, 3].map((s) => ({
      msgId: 'm' + s,
      convId: u.pathname.includes('/convs/1/') ? '1' : '2',
      seq: s,
      clientMsgId: 'c' + s,
      senderId: 'peer',
      senderName: '张三',
      type: 'text',
      body: { text: `第 ${s} 条消息` },
      status: 1,
      ts: Date.now() - (4 - s) * 60_000,
    }));
    return envelope({ items, has_more: false });
  }
  if (u.pathname.endsWith('/presences')) return envelope({ items: [] });
  if (u.pathname.endsWith('/notifications/unread_count')) return envelope({ count: 0 });
  return envelope({});
}) as typeof window.fetch;

/* ── DOM 探针 ── */
/** 左栏会话行摘要文本（走查群） */
const convRowDigest = (): string => {
  const row = [...document.querySelectorAll('.ant-list-item')].find((el) => el.textContent?.includes('走查群'));
  return row?.textContent ?? '';
};
const editorEl = (): HTMLElement | null => document.querySelector('[data-testid="chat-input-rich"]');

async function runAll() {
  // 登录态（列表查询由 auth 门控——convs query key enable 依赖 token/user）
  useAuthStore.setState({ user: { uid: 'u-me', name: '走查员', perms: [] }, token: '***' });
  useConnectionStore.setState({ status: 'online' });
  await sleep(50);

  // 等列表灌水 + 会话打开（消息流渲染）
  const gotConvs = await until(() => useImStore.getState().convs.length === 2 && !!editorEl());
  log(`S0 灌水：convs=${useImStore.getState().convs.length} ${ok(gotConvs)} · editor=${!!editorEl()}`);
  await sleep(100);
  const initialCalls = stateCalls.length;

  // S1 输入过程：不上报 + 列表不显示草稿
  const ed = editorEl()!;
  ed.focus();
  document.execCommand('insertText', false, '写到一半的话');
  await sleep(300); // > 老版防抖 500ms 窗口？300ms 不够……用 800ms 保险
  await sleep(500);
  const s1NoPatch = stateCalls.length === initialCalls;
  const s1ListClean = !convRowDigest().includes('[草稿]') && convRowDigest().includes('最后一条消息');
  log(`S1 输入中：零 PATCH 上报 ${ok(s1NoPatch)} · 列表不显 [草稿] 仍显摘要 ${ok(s1ListClean)}（行文本=${convRowDigest().slice(0, 40)}）`);

  // S2 切走（离开会话）→ flush 一次 PATCH；列表此刻未打开仍不显示
  // 用左栏列表点击切换会话（真实交互路径）
  const row2 = [...document.querySelectorAll('.ant-list-item')].find((el) => el.textContent?.includes('另一个群'));
  (row2 as HTMLElement | null)?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  await sleep(400);
  const s2Patch = stateCalls.length === initialCalls + 1 && String(stateCalls[stateCalls.length - 1]?.draft ?? '') === '写到一半的话';
  log(`S2 离开会话：补 PATCH 一次（draft=写到一半的话）${ok(s2Patch)}（calls=${JSON.stringify(stateCalls.slice(initialCalls))}）`);

  // S3 重进会话 1：编辑器回填草稿；无新改动不重复上报
  const row1 = [...document.querySelectorAll('.ant-list-item')].find((el) => el.textContent?.includes('走查群'));
  (row1 as HTMLElement | null)?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  await sleep(400);
  const back = editorEl()?.textContent ?? '';
  const s3Filled = back.includes('写到一半的话');
  const callsBeforeS3 = stateCalls.length;
  await sleep(500);
  const s3NoRepatch = stateCalls.length === callsBeforeS3;
  log(`S3 重进会话：编辑器回填草稿 ${ok(s3Filled)}（编辑器=${back.slice(0, 20)}）· 无重复上报 ${ok(s3NoRepatch)}`);

  // S4 清空后离开：选全删 → 投影归一化空草稿 → 离开时上报空串（清除草稿）
  const ed2 = editorEl()!;
  ed2.focus();
  document.execCommand('selectAll');
  document.execCommand('delete');
  await sleep(200);
  log(`   S4 探针：编辑器文本=${JSON.stringify(editorEl()?.textContent ?? null)} · 端内草稿=${JSON.stringify(useImStore.getState().drafts['1'] ?? null)}`);
  const rowB = [...document.querySelectorAll('.ant-list-item')].find((el) => el.textContent?.includes('另一个群'));
  (rowB as HTMLElement | null)?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  await sleep(400);
  const clearCall = stateCalls.filter((c) => c.draft === '').length;
  // 清空（探针确认端内草稿已空）→ 离开时须补发空串清除服务端草稿（防发送后刷新草稿复活）
  const s4 = clearCall === 1;
  log(`S4 清空后离开：草稿清除补发空串 ${ok(s4)}（清空调用数=${clearCall} · calls=${JSON.stringify(stateCalls.slice(1))}）`);

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
}

/** 手动模式 ?manual=1 不自动跑（供调试） */
const MANUAL = new URLSearchParams(location.search).has('manual');
function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    window.__hd = { stateCalls: () => stateCalls.map((c) => JSON.stringify(c)) };
    if (MANUAL) return;
    void sleep(400).then(() => runAll().catch((e) => log(`runAll 异常：${String(e)}`)));
  }, []);
  const queryClient = useRef(new QueryClient({ defaultOptions: { queries: { retry: false } } })).current;
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter initialEntries={['/im/c/1']}>
            <Routes>
              <Route path="/im/c/:convId" element={<ChatPage />} />
              <Route path="/im" element={<ChatPage />} />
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
