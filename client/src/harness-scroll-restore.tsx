/**
 * 走查夹具（2026-12-12，切会话滚动位置保持——用户报修「会话聊天记录原先是底部，
 * 切到别的会话又切回来，不会继续保持底部」）：挂真实 AgentWorkbenchPage（MemoryRouter），
 * store 预置两个长会话流（A/B 交替点击左栏行），桥替身走 mock（listSessions 返回夹具）。
 * 断言：A 上滚离开底部 → 切 B → 切回 A：scrollTop 保持（不吸底）；
 * 且从未进过的 B 首次打开仍吸底（进会话=底部口径不变）。
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
    /** 夹具自动化入口（键名带夹具前缀，避免与其它 harness 的全局声明合并冲突） */
    __scrollRestoreH?: { run: () => Promise<void>; log: (s: string) => void };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { getAgentBridge } from './features/agent/bridge';
import { useAgentStore, type StreamItem } from './features/agent/store/agent';
import type { AgentEvent, AgentSessionMeta, HistoryItem } from './features/agent/bridge/types';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const NOW = Date.now();
const A = 'sess-scroll-a';
const B = 'sess-scroll-b';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');

type ToolCall = Extract<AgentEvent, { type: 'toolCall' }>;
type ToolResult = Extract<AgentEvent, { type: 'toolResult' }>;
/** 长流：N 个回合（用户+若干工具+回答），scrollHeight 远超视口 */
function mkStream(sid: string, turns: number): StreamItem[] {
  const items: StreamItem[] = [];
  for (let i = 0; i < turns; i += 1) {
    items.push({ kind: 'user', key: `${sid}-u${i}`, text: `第 ${i + 1} 问：帮我看看这个模块`, ts: NOW - (turns - i) * 60_000, turnDoneAt: NOW - (turns - i) * 60_000 + 30_000 });
    for (let c = 0; c < 3; c += 1) {
      items.push({
        kind: 'tool',
        key: `${sid}-t${i}-${c}`,
        call: { type: 'toolCall', sessionId: sid, callId: `${sid}-c${i}-${c}`, tool: 'read_file', args: { path: `src/mod${i}${c}.rs` }, risk: 'low' } as ToolCall,
        result: { type: 'toolResult', sessionId: sid, callId: `${sid}-c${i}-${c}`, ok: true, summary: `mod${i}${c}.rs 共 ${100 + i * 7 + c} 行，要点：……`, truncated: false } as ToolResult,
      });
    }
    items.push({ kind: 'agentText', key: `${sid}-a${i}`, text: `第 ${i + 1} 答落笔。内容撑高用——这一段是回答正文，带多行说明：\n\n- 要点一\n- 要点二\n- 要点三\n- 要点四`, streaming: false });
  }
  return items;
}

const mkSession = (id: string, title: string): AgentSessionMeta => ({
  id,
  title,
  workspace: '',
  mode: 'auto-edit',
  status: 'idle',
  createdAt: NOW - 600_000,
  updatedAt: NOW,
  form: 'workbench',
});

const streamA = mkStream(A, 14);
const streamB = mkStream(B, 14);
/** 真机口径：会话流不预置 store（streams 只有 A），B 首开走六态 loading→历史回填链 */
const streamBLoaded = { loaded: false };

/** 列表行点击（左栏 antd Menu item，key=session:<id>） */
async function clickSession(id: string) {
  const rows = [...document.querySelectorAll('[data-menu-id]')] as HTMLElement[];
  const row = rows.find((n) => (n.getAttribute('data-menu-id') ?? '').endsWith(`session:${id}`)) ?? null;
  if (!row) {
    log(`DBG clickSession(${id}) 未找到行；全部 data-menu-id=${rows.map((n) => n.getAttribute('data-menu-id')).slice(0, 8).join(',')}`);
    return false;
  }
  row.click();
  await sleep(250);
  log(`DBG clickSession(${id}) 已点 active=${useAgentStore.getState().activeSessionId}`);
  return true;
}

const dom = {
  scroller: () => document.querySelector('[data-testid="agent-stream"]') as HTMLElement | null,
  rows: () => [...document.querySelectorAll('.ant-menu-item')] as HTMLElement[],
};

/** 观测 stickBottomRef：抓 AgentWorkbenchPage 渲染的流容器实例，反查 React fiber 拿不到 ref——
 *  改从 ref 指纹侧记录：pinBottom 每次写底都会置 stick=true，直接观察 scroll 事件里
 *  scrollTop 被程序化拉回底部的事实即可。此处只留 hook 点（无实现需求时恒 undefined） */
(window as unknown as { __stick?: boolean }).__stick = undefined;

async function setup() {
  const bridge = getAgentBridge();
  bridge.listSessions = async () => [mkSession(A, '走查会话A（长流）'), mkSession(B, '走查会话B（长流）')];
  // loadHistory 带 400ms 延迟模拟真机 IPC；回执按 HistoryItem 协议形状给（与
  // store historyToStreamItem 映射对齐——非 StreamItem）
  const toHist = (items: StreamItem[]): HistoryItem[] =>
    items.map((it): HistoryItem => {
      if (it.kind === 'user') return { kind: 'user', text: it.text, ts: it.ts, turnDoneAt: it.turnDoneAt };
      if (it.kind === 'agentText') return { kind: 'assistant', text: it.text };
      if (it.kind === 'reasoning') return { kind: 'reasoning', text: it.text };
      if (it.kind === 'tool') return { kind: 'tool', callId: it.call.callId, tool: it.call.tool, ok: it.result?.ok, summary: it.result?.summary, args: JSON.stringify(it.call.args) };
      return { kind: 'turnTruncated' };
    });
  const load = async (sid: string): Promise<{ items: HistoryItem[] }> => {
    await sleep(400);
    streamBLoaded.loaded = true;
    return { items: toHist(sid === A ? streamA : streamB) };
  };
  bridge.loadHistory = load;
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    sessions: [mkSession(A, '走查会话A（长流）'), mkSession(B, '走查会话B（长流）')],
    streams: { [A]: streamA },
    historyLoadedBySession: { [A]: true },
    runsBySession: {},
    dockTabs: [],
    dockCollapsed: true,
  });
  useAgentStore.getState().selectSession(A);
  await sleep(400);
  const st = useAgentStore.getState();
  log(`DBG activeSessionId=${st.activeSessionId} sessions=${st.sessions.length} itemsA=${(st.streams[A] ?? []).length} ready=${st.ready}`);
}

/** 滚动恢复走查（2026-12-12）：注入诊断 log 到页面（夹具专用——页面从 window 取，
 *  生产无此全局，恒 undefined 短路） */
;(window as unknown as { __wblog?: (s: string) => void }).__wblog = (s: string) => log(s);

async function run() {
  // 等页面自身 init 的 pullSessions 落定（mock 桥 250ms 延迟会晚于预置覆盖 store）
  await sleep(800);
  await setup();
  const sc = () => dom.scroller();
  if (!sc()) {
    log(`S0 滚动容器未找到 ❌`);
    return;
  }
  const metrics = () => {
    const el = sc()!;
    return { top: Math.round(el.scrollTop), max: el.scrollHeight - el.clientHeight, h: el.scrollHeight, view: el.clientHeight };
  };
  const m0 = metrics();
  log(`S0 打开 A：scrollTop=${m0.top} max=${m0.max} 内容=${m0.h} 视口=${m0.view} 吸底 ${ok(m0.max - m0.top < 20)}`);

  // S5：用户报修的字面场景——A 一直在底部（从未滚动），切 B 再切回，应仍在底部
  await clickSession(B);
  await sleep(400);
  await clickSession(A);
  await sleep(500);
  const m5 = metrics();
  log(`S5 底部→切B→切回A 仍在底部：${ok(m5.max - m5.top < 20)} ｜ scrollTop=${m5.top} max=${m5.max}`);

  // S1：A 上滚到顶（模拟浏览历史）
  sc()!.scrollTop = 0;
  sc()!.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(120);
  const m1 = metrics();
  log(`S1 A 上滚到顶：scrollTop=${m1.top} 离底 ${ok(m1.max - m1.top > 200)}`);

  // 切 B：B 首次打开应吸底——真机路径：B 无流 → 六态 loading（骨架屏）→ 历史回填
  // （400ms）→ 容器重挂 → 应吸底。等回填完成再断言（条件轮询，对齐 harness-live-chips）
  await clickSession(B);
  const untilB = async (cond: () => boolean, ms = 8000) => {
    const t0 = performance.now();
    while (!cond() && performance.now() - t0 < ms) await sleep(100);
    return cond();
  };
  await untilB(() => (useAgentStore.getState().streams[B] ?? []).length > 0);
  await sleep(400);
  const m2 = metrics();
  const bLoaded = (useAgentStore.getState().streams[B] ?? []).length;
  const near2 = m2.max - m2.top < 20;
  log(`S2 切到 B 首开（loading→回填链）吸底：${ok(near2)} ｜ 回填=${bLoaded}条 scrollTop=${m2.top} max=${m2.max}`);

  // S6：快速连切（120ms 间隔，B 的两帧补钉还没跑完就切回）——A 应保持在上滚位
  await clickSession(B);
  await sleep(120);
  await clickSession(A);
  await sleep(500);
  const m6 = metrics();
  log(`S6 快速连切后 A 保持上滚位：${ok(Math.abs(m6.top - m1.top) < 40 && m6.max - m6.top > 200)} ｜ scrollTop=${m6.top}（期望≈${m1.top}）`);

  // 切回 A：报修点——应保持 A 离开时的位置（顶部附近），而不是跳回底部
  const trace2: string[] = [];
  const tick = window.setInterval(() => {
    const el = sc();
    if (!el) return;
    trace2.push(`${Math.round(performance.now())}: top=${Math.round(el.scrollTop)} max=${Math.round(el.scrollHeight - el.clientHeight)} h=${el.scrollHeight}`);
  }, 50);
  await clickSession(A);
  await sleep(500);
  window.clearInterval(tick);
  const m3 = metrics();
  const kept = Math.abs(m3.top - m1.top) < 40;
  log(`S3 切回 A 保持位置：scrollTop=${m3.top}（期望≈${m1.top}）保持 ${ok(kept)} · 不吸底 ${ok(m3.max - m3.top > 200)} ｜ 轨迹 ${trace2.slice(0, 10).join(' → ') || '（无 scroll 事件）'}`);

  // S7：双方都上滚交叉——B 也滚到中间，再 A↔B 来回，各自位置互不串
  sc()!.scrollTop = 800;
  sc()!.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(120);
  const m7a = metrics();
  await clickSession(B);
  await sleep(300);
  sc()!.scrollTop = 600;
  sc()!.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(120);
  const m7b = metrics();
  await clickSession(A);
  await sleep(400);
  const m7a2 = metrics();
  await clickSession(B);
  await sleep(400);
  const m7b2 = metrics();
  log(
    `S7 双方上滚交叉不串位：A≈800 ${ok(Math.abs(m7a2.top - m7a.top) < 40)} · B≈600 ${ok(Math.abs(m7b2.top - m7b.top) < 40)} ｜ A=${m7a2.top} B=${m7b2.top}`,
  );

  // 回归口径：A 底部发出新消息的吸底不受影响——点回底浮标后应吸底
  await clickSession(A);
  await sleep(300);
  const fab = [...document.querySelectorAll('.ant-float-btn')] as HTMLElement[];
  if (fab.length > 0) {
    fab[0].click();
    await sleep(200);
    const m4 = metrics();
    log(`S4 点回底浮标吸底：scrollTop=${m4.top} max=${m4.max} ${ok(m4.max - m4.top < 20)}`);
  } else {
    log(`S4 回底浮标未出现（atBottom 才不出现——若 S3 判定吸底则此处为 ❌）`);
  }
  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
}

window.__scrollRestoreH = { run, log };

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void run();
  }, []);
  return null;
}

const root = createRoot(document.getElementById('root')!);
const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
root.render(
  <QueryClientProvider client={queryClient}>
  <MemoryRouter initialEntries={[`/agent/s/${A}`]}>
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
        <div className="scene-bar">
          <span>切会话滚动保持走查</span>
          <button onClick={() => void run()}>重跑</button>
        </div>
        <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
          <AgentWorkbenchPage />
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
    <AutoRun />
  </MemoryRouter>,
  </QueryClientProvider>,
);
