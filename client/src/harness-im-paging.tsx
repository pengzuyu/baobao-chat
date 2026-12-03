/**
 * 走查夹具（2026-12-03，会话消息分页加载 + 机器人消息时间线落位）：挂**真实** ChatPage
 * （MemoryRouter 定位 /im/c/1），window.fetch 换成复刻服务端分页语义的桩（首屏 order=-seq
 * 取最新 N 条；区间 `after<seq<before` 升序取前 N）——无需桌面端/凭据。
 *   S1 首屏=最新 50 条且贴底；S2 触顶上翻取紧邻的一页、视口锚定不跳；S3 连续上翻到会话
 *   起点出「没有更多」；S4 机器人提问+回答卡按时间线落位（后发消息排在其下）；S5 首屏页
 *   重拉不截掉已上翻的页；S6 本地缓存占位随首屏页到达让位。
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    /** 错误收集（harness-im-paging.html 里 window.onerror 挂入） */
    __errs: string[];
    /** 探针（手动模式 ?manual=1 下供自动化驱动；名字带后缀，不与 harness-live-chips 的 __h 声明冲突） */
    __hp: { stream: () => HTMLDivElement | undefined; seqs: () => number[]; calls: () => string[] };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { ChatPage } from './features/im/pages/ChatPage';
import { useConnectionStore } from './shared/store/connection';
import { useImStore } from './features/im/store/im';
import type { Message } from './features/im/model/types';
import type { AgentCardBody } from './shared/components/AgentProcessCard';
import { localClearAll, localPutMessages } from './shared/api/localdb';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const CONV = '1';
const T0 = 1_700_000_000_000;
const QUESTION = '帮我看下这个问题怎么解';
const CARD_BODY: AgentCardBody = { kind: 'embedded_agent', session_id: 'harness', status: 'running', stages: [], sources: [], rounds: 1, started_at: Date.now() };

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const frames = (n: number) => new Promise<void>((r) => {
  const step = (left: number) => (left <= 0 ? r() : requestAnimationFrame(() => step(left - 1)));
  step(n);
});
const ok = (c: boolean) => (c ? '✅' : '❌');
/** 内嵌浏览器里 IndexedDB 可能打开不回调（Promise 永不落定）——本地库操作一律限时，不卡走查 */
const within = <T,>(p: Promise<T>, ms = 1500): Promise<T | null> => Promise.race([p, sleep(ms).then(() => null)]);
/** 按条件轮询（内嵌浏览器对后台页节流定时器/动画帧，不用固定 sleep） */
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(50);
  return cond();
};

const mk = (seq: number, x: Partial<Message> = {}): Message => ({
  msgId: 'm' + seq,
  convId: CONV,
  seq,
  clientMsgId: 'c' + seq,
  senderId: 'peer',
  senderName: '张三',
  type: 'text',
  body: { text: `第 ${seq} 条消息` },
  status: 1,
  ts: T0 + seq * 60_000,
  ...x,
});

// ── fetch 桩：复刻服务端 handleListMessages + ListMessages / ListMessagesLatest 语义 ──
const SRV = { max: 100, calls: [] as string[] };
const range = (a: number, b: number) => Array.from({ length: b - a + 1 }, (_, i) => a + i);
const envelope = (data: unknown) => new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
const realFetch = window.fetch.bind(window);
window.fetch = (async (input: RequestInfo | URL) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url);
  if (u.pathname.endsWith('/convs')) {
    return envelope({
      items: [{ id: CONV, type: 2, name: '走查群', latestSeq: SRV.max, memberCount: 5, status: 1, my: { pinned: false, mute: false, draft: '', readSeq: 0, unreadBadge: 0, mentionUnread: false } }],
      has_more: false,
    });
  }
  if (/\/convs\/\d+\/messages$/.test(u.pathname)) {
    SRV.calls.push(u.search);
    const q = u.searchParams;
    const after = Number(q.get('after')) || 0;
    const before = Number(q.get('before')) || 0;
    let limit = Number(q.get('limit')) || 0;
    if (limit <= 0 || limit > 100) limit = 20; // 服务端同款修正
    const all = range(1, SRV.max);
    if (after === 0 && before === 0 && q.get('order') !== 'seq') {
      await sleep(80);
      return envelope({ items: all.slice(-limit).map((s) => mk(s)), has_more: false }); // Latest：最新 N 条升序
    }
    await sleep(60);
    return envelope({ items: all.filter((s) => (after === 0 || s > after) && (before === 0 || s < before)).slice(0, limit).map((s) => mk(s)), has_more: false });
  }
  if (u.pathname.endsWith('/presences')) return envelope({ items: [] });
  return envelope({});
}) as typeof window.fetch;
void realFetch;

// ── DOM 探针 ──
const stream = () =>
  [...document.querySelectorAll<HTMLDivElement>('div')].find((el) => el.style.overflowY === 'auto' && el.querySelector('[data-seq]'));
const seqs = () => [...document.querySelectorAll('[data-seq]')].map((el) => Number(el.getAttribute('data-seq')));
const row = (seq: number) => stream()?.querySelector(`[data-seq="${seq}"]`);
const distBottom = (el: HTMLDivElement) => el.scrollHeight - el.scrollTop - el.clientHeight;
const msgCalls = () => SRV.calls.filter((c) => c.includes('before='));
window.__hp = { stream, seqs, calls: () => SRV.calls.slice() };
const MANUAL = new URLSearchParams(location.search).has('manual');
const homeCalls = () => SRV.calls.filter((c) => c.includes('order=-seq'));

async function runAll() {
  // ── S6 前置：本地缓存灌 200 条（1..200 里的 51..200 占位面），首开只取首屏页同条数 ──
  const cleared = await within(localClearAll());
  const seeded = await within(localPutMessages(range(1, 200).map((s) => ({ convId: CONV, seq: s, payload: mk(s) }))));
  log(`S0 本地缓存预置 ${seeded !== null ? '完成' : '跳过（内嵌浏览器 IndexedDB 不可用，S6 占位让位见 node 断言 M6）'}（清库 ${cleared !== null ? '完成' : '超时'}）`);
  useConnectionStore.setState({ status: 'online' });
  await sleep(50);

  // S1 首屏：最新 50 条 + 贴底
  await until(() => seqs().length === 50 && !!stream());
  await frames(4);
  let el = stream()!;
  let s = seqs();
  const home1 = homeCalls()[0] ?? '';
  log(`S1 首屏=最新 50 条 ${ok(s[0] === 51 && s[49] === 100)} · 贴底 ${ok(distBottom(el) <= 2)}（距底 ${distBottom(el)}px） · 流内正 seq 共 50 条 ${ok(useImStore.getState().messagesByConv[CONV]?.filter((m) => m.seq > 0).length === 50)} · 请求 ${ok(home1 === '?order=-seq&limit=50')}（${home1}）`);

  // S2 触顶上翻：取紧邻一页 + 视口锚定（基准取「滚到顶之后」的位置——锚定以此刻为参照）
  el.scrollTop = 0;
  await frames(3);
  const firstTop = row(51)!.getBoundingClientRect().top;
  const prevHeight = el.scrollHeight;
  await until(() => seqs().length === 70); // 触顶 40px 内 → 静默加载更早
  await frames(12);
  el = stream()!;
  s = seqs();
  const drift = Math.abs(row(51)!.getBoundingClientRect().top - firstTop);
  const added = el.scrollHeight - prevHeight;
  log(
    `S2 上翻=紧邻的 31..50 ${ok(s[0] === 31 && s[69] === 100)} · 视口锚定 ${ok(drift <= 3)}（原顶部消息位移 ${drift.toFixed(1)}px；scrollTop=${el.scrollTop} 新增高度=${added}） · 请求 ${ok(msgCalls()[0] === '?before=51&limit=20&order=seq&after=30')}（${msgCalls()[0]}）`,
  );

  // S3 连续上翻到起点
  el.scrollTop = 0;
  await until(() => seqs().length === 90);
  await frames(6);
  const midOk = seqs()[0] === 11;
  stream()!.scrollTop = 0;
  await until(() => seqs().length === 100);
  await until(() => !!document.querySelector('[data-testid="no-more-hint"]'));
  await frames(6);
  log(`S3 再上翻 11..30 ${ok(midOk)} · 到底 1..100 ${ok(seqs()[0] === 1 && seqs().length === 100)} · 顶部出「没有更多」 ${ok(document.querySelector('[data-testid="no-more-hint"]')?.textContent === '已经没有更多聊天记录了')} · 上翻共 3 次请求 ${ok(msgCalls().length === 3)}（${msgCalls().length}）`);

  // S4 机器人消息时间线落位：贴底 → 提问 + 回答卡 → 他人新消息排在它们下面
  el = stream()!;
  el.scrollTop = el.scrollHeight;
  await frames(2);
  const qId = useImStore.getState().appendLocalQuestion(CONV, QUESTION);
  useImStore.getState().upsertLocalAgentCard(CONV, 'harness-card', CARD_BODY, qId);
  await frames(3);
  const afterAsk = seqs();
  SRV.max = 101;
  useImStore.getState().appendIncoming(mk(101));
  await frames(6);
  s = seqs();
  const tail = s.slice(-4);
  const qEl = row(tail[1]);
  const [t100, tQ, tCard, t101] = tail;
  const askedAtTail = afterAsk[afterAsk.length - 1] < 0 && afterAsk[afterAsk.length - 2] < 0 && afterAsk[afterAsk.length - 3] === 100;
  const newerBelow = t100 === 100 && tQ < 0 && tCard < 0 && tCard < tQ && t101 === 101;
  log(
    `S4 提问落在流尾 ${ok(askedAtTail)} · 后发消息排在提问/回答之下 ${ok(newerBelow)} · DOM 顺序 ${JSON.stringify(tail)} · 提问气泡可见 ${ok(!!qEl?.textContent?.includes(QUESTION))}`,
  );

  // S5 首屏页重拉（重连/切回会话）：已上翻的页不被截掉
  const client = (window as unknown as { __qc?: QueryClient }).__qc!;
  await client.invalidateQueries({ queryKey: ['im', 'messages'] });
  await until(() => homeCalls().length >= 2);
  await sleep(400);
  await frames(4);
  const positive = useImStore.getState().messagesByConv[CONV]?.filter((m) => m.seq > 0).map((m) => m.seq) ?? [];
  const contiguous = positive.length === 101 && positive.every((v, i) => i === 0 || v === positive[i - 1] + 1);
  log(`S5 重拉后仍是 1..101 连续 ${ok(contiguous)}（正 seq ${positive.length} 条） · DOM 行数 ${seqs().length} · 顶部「没有更多」仍在 ${ok(!!document.querySelector('[data-testid="no-more-hint"]'))}`);
  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false, staleTime: 30_000 } } });
(window as unknown as { __qc?: QueryClient }).__qc = queryClient;

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    if (!MANUAL) void runAll();
  }, []);
  return null;
}

createRoot(document.getElementById('root')!).render(
  <QueryClientProvider client={queryClient}>
    <MemoryRouter initialEntries={[`/im/c/${CONV}`]}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
          <div style={{ height: 48, flex: 'none', display: 'flex', alignItems: 'center', padding: '0 16px', fontWeight: 600 }}>走查：会话消息分页加载（真实 ChatPage，100 条历史）</div>
          <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
            {/* 与 App.tsx 同构的路由（ChatPage 经 useParams 取会话 id——须在 Routes 的匹配上下文内） */}
            <Routes>
              <Route path="/im/c/:convId" element={<ChatPage />} />
            </Routes>
          </div>
        </div>
      </ConfigProvider>
      <AutoRun />
    </MemoryRouter>
  </QueryClientProvider>,
);
