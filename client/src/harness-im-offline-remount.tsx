/**
 * 走查夹具（2026-12-25，IM 聊天页「WS 连接态翻转不重挂消息流」——用户报修「聊天
 * 记录像定时刷新、跳回最早那轮到顶」的 IM 侧同款）：挂**真实** ChatPage（MemoryRouter
 * 定位 /im/c/1），window.fetch 桩给 40 条消息撑高流。验证：
 *   S1 打开会话首跳吸底
 *   S2 用户上滚到中段 → 离底
 *   S3 connStatus offline→online 翻转 → 消息流容器同一 DOM 节点（未重挂）
 *   S4 翻转后 scrollTop 保持（不跳顶）
 *   S5 offline 期间流上不叠面纱（2026-12-26 改口径：面纱盖住缓存消息）、会话头出「离线 · 待发」小标签；online 后标签消失
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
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
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');
const until = async (cond: () => boolean, ms = 60_000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(50);
  return cond();
};

/* ── 伪服务端：1 个群 + 40 条消息（撑高流） ── */
const SRV_CONVS = [
  { id: '1', type: 2, name: '走查群', latestSeq: 40, lastMsgDigest: '最后一条', lastMsgTs: Date.now() - 60_000, memberCount: 5, status: 1, my: { pinned: false, mute: false, draft: '', readSeq: 40, unreadBadge: 0, mentionUnread: false } },
];
const MESSAGES = Array.from({ length: 40 }, (_, i) => ({
  msgId: 'm' + (i + 1),
  convId: '1',
  seq: i + 1,
  clientMsgId: 'c' + (i + 1),
  senderId: i % 2 === 0 ? 'peer' : 'u-me',
  senderName: i % 2 === 0 ? '张三' : '走查员',
  type: 'text',
  body: { text: `第 ${i + 1} 条消息——内容撑高用，这一段是正文，带多行说明：\n\n- 要点一\n- 要点二\n- 要点三` },
  status: 1,
  ts: Date.now() - (41 - i) * 60_000,
}));
const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  void init;
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  if (u.pathname.endsWith('/convs')) return envelope({ items: SRV_CONVS.map((c) => ({ ...c, my: { ...c.my } })), has_more: false });
  if (/\/convs\/\d+\/messages$/.test(u.pathname)) return envelope({ items: MESSAGES, has_more: false });
  if (/\/convs\/\d+\/members$/.test(u.pathname)) {
    return envelope({
      items: [
        { uid: 'u-me', displayName: '走查员', role: 3, status: 1, joinAt: 0 },
        { uid: 'peer', displayName: '张三', role: 3, status: 1, joinAt: 0 },
      ],
    });
  }
  if (u.pathname.endsWith('/presences')) return envelope({ items: [] });
  if (u.pathname.endsWith('/notifications/unread_count')) return envelope({ count: 0 });
  return envelope({});
}) as typeof window.fetch;

/** 消息流滚动容器（ChatPage 的 streamRef 节点：messages 区 overflowY auto） */
const scroller = (): HTMLElement | null => {
  const all = [...document.querySelectorAll('div')] as HTMLElement[];
  return all.find((el) => el.style.overflowY === 'auto' && el.scrollHeight > el.clientHeight + 100) ?? null;
};
const metrics = (el: HTMLElement) => ({ top: Math.round(el.scrollTop), max: el.scrollHeight - el.clientHeight });
const offlineTag = (): Element | null => document.querySelector('[data-testid="chat-offline-tag"]');
/** 面纱形态=任一 div 带内联 backdrop-filter（旧 offline 遮罩的写法）——现应恒为 false */
const veilLike = (): boolean => [...document.querySelectorAll('div')].some((el) => (el as HTMLElement).style.backdropFilter !== '');

async function runAll() {
  useAuthStore.setState({ user: { uid: 'u-me', name: '走查员', perms: [] }, token: 'x' });
  useConnectionStore.setState({ status: 'online' });
  await sleep(50);
  const got = await until(() => useImStore.getState().convs.length === 1 && !!scroller() && (scroller()?.scrollHeight ?? 0) > 500);
  if (!got) {
    log(`S0 消息流未就绪 ❌ convs=${useImStore.getState().convs.length} scroller=${!!scroller()}`);
    document.title = 'DONE';
    return;
  }
  await sleep(600); // 等 absorb 首跳落定
  const el0 = scroller()!;
  const m0 = metrics(el0);
  log(`S1 打开会话首跳吸底：${ok(m0.max - m0.top < 20)} ｜ top=${m0.top} max=${m0.max}`);

  // S2 用户上滚到中段（带手势）
  el0.scrollTop = 800;
  el0.dispatchEvent(new WheelEvent('wheel', { bubbles: true }));
  el0.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(300);
  const m2 = metrics(el0);
  log(`S2 用户上滚到中段离底：${ok(m2.max - m2.top > 200)} ｜ top=${m2.top}`);

  // 容器重挂观测
  let remounts = 0;
  const mo = new MutationObserver((muts) => {
    for (const m of muts) {
      for (const n of m.removedNodes) {
        if (n instanceof HTMLElement && (n === el0 || n.contains(el0))) remounts += 1;
      }
    }
  });
  mo.observe(document.body, { childList: true, subtree: true });

  // S3/S5 offline
  useConnectionStore.getState().setStatus('offline');
  await sleep(400);
  const v1 = veilLike();
  const t1 = offlineTag();
  log(`S5a offline 时不叠面纱、会话头出「离线 · 待发」标签：${ok(!v1 && !!t1)} ｜ 面纱=${v1} 标签=${!!t1}`);
  // S3/S4 online
  useConnectionStore.getState().setStatus('online');
  await sleep(400);
  mo.disconnect();
  const t2 = offlineTag();
  log(`S5b online 后标签消失：${ok(!t2)} ｜ 标签=${!!t2}`);

  const el1 = scroller();
  const same = el1 === el0;
  const m4 = el1 ? metrics(el1) : { top: -1, max: -1 };
  log(`S3 offline→online 消息流容器未重挂：${ok(same && remounts === 0)} ｜ 同一节点=${same} 重挂=${remounts}`);
  log(`S4 翻转后 scrollTop 保持：${ok(same && Math.abs(m4.top - m2.top) < 40)} ｜ 翻转前=${m2.top} 翻转后=${m4.top}`);

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
  document.title = 'DONE';
}

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void runAll();
  }, []);
  return null;
}

const root = createRoot(document.getElementById('root')!);
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
root.render(
  <QueryClientProvider client={queryClient}>
  <MemoryRouter initialEntries={['/im/c/1']}>
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
        <div className="scene-bar">
          <span>IM 聊天页 WS 翻转不重挂走查</span>
        </div>
        <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
          <Routes>
            <Route path="/im/c/:convId" element={<ChatPage />} />
            <Route path="/im" element={<ChatPage />} />
          </Routes>
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
    <AutoRun />
  </MemoryRouter>,
  </QueryClientProvider>,
);
