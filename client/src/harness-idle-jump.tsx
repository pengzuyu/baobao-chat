/**
 * 走查夹具（2026-12-25 用户报修「agent 工作台聊天记录像定时刷新，跳回最早那轮到达顶部」）：
 * 挂真实 AgentWorkbenchPage（MemoryRouter），store 预置一条长会话流，**不做任何操作**，
 * 空闲观测 12s：
 * - S1 每 100ms 采样 scrollTop，记录跳变（|Δ|>40px）；任何自发跳变即 ❌
 * - S2 订阅 store，统计 streams[A] 引用替换次数（内容不变也算）——定位「谁换了 items」
 * - S3 MutationObserver 统计流容器被整体替换（childList 变动且失去 agent-stream 节点）
 *   的次数——定位「六态换树/容器重挂」
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
    __idleJumpH?: { run: () => Promise<void> };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { getAgentBridge } from './features/agent/bridge';
import { useAgentStore, type StreamItem } from './features/agent/store/agent';
import type { AgentEvent, AgentSessionMeta } from './features/agent/bridge/types';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import { useConnectionStore } from './shared/store/connection';
import './styles/tokens.css';
import './styles/global.css';

const A = 'sess-idle-a';
const NOW = Date.now();

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');

type ToolCall = Extract<AgentEvent, { type: 'toolCall' }>;
type ToolResult = Extract<AgentEvent, { type: 'toolResult' }>;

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

async function setup() {
  const bridge = getAgentBridge();
  bridge.listSessions = async () => [mkSession(A, '空闲观测会话（长流）')];
  bridge.loadHistory = async () => ({ items: [] });
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    sessions: [mkSession(A, '空闲观测会话（长流）')],
    streams: { [A]: streamA },
    historyLoadedBySession: { [A]: true },
    runsBySession: {},
    dockTabs: [],
    dockCollapsed: true,
  });
  useAgentStore.getState().selectSession(A);
  await sleep(600);
}

const dom = {
  scroller: () => document.querySelector('[data-testid="agent-stream"]') as HTMLElement | null,
};

async function run() {
  // 等页面自身 init 的 pullSessions 落定（mock 桥 250ms 延迟会晚于预置覆盖 store）
  let waited = 0;
  while (!document.querySelector('[data-testid="agent-stream"]') && waited < 60_000) {
    await sleep(200);
    waited += 200;
  }
  if (waited) log(`DBG 等页面挂载 ${waited}ms`);
  await setup();
  const sc = () => dom.scroller();
  if (!sc()) {
    log(`S0 滚动容器未找到 ❌`);
    return;
  }
  const metrics = () => {
    const el = sc()!;
    return { top: Math.round(el.scrollTop), max: el.scrollHeight - el.clientHeight };
  };
  const m0 = metrics();
  log(`S0 打开 A：scrollTop=${m0.top} max=${m0.max} 吸底 ${ok(m0.max - m0.top < 20)}`);

  // 上滚到中段（离底且非顶部）——用户报修场景的起始位置：浏览历史中
  sc()!.scrollTop = 600;
  sc()!.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(200);
  const mStart = metrics();

  // 订阅 store：streams[A] 引用被替换就记一笔（带来源栈）
  let refChanges = 0;
  const refStops: string[] = [];
  let lastRef = useAgentStore.getState().streams[A];
  const unsub = useAgentStore.subscribe((s) => {
    const cur = s.streams[A];
    if (cur !== lastRef) {
      lastRef = cur;
      refChanges += 1;
      if (refStops.length < 6) refStops.push(new Error('ref').stack?.split('\n').slice(2, 7).join(' <- ') ?? '?');
    }
  });
  // 流容器整体被替换（六态换树/重挂）即记一笔
  let remounts = 0;
  const body = document.body;
  const mo = new MutationObserver((muts) => {
    for (const m of muts) {
      for (const n of m.removedNodes) {
        if (n instanceof Element && (n.matches('[data-testid="agent-stream"]') || n.querySelector('[data-testid="agent-stream"]'))) {
          remounts += 1;
          break;
        }
      }
    }
  });
  mo.observe(body, { childList: true, subtree: true });

  // 空闲观测 12s：每 100ms 采样 scrollTop
  let prev = metrics().top;
  const jumps: string[] = [];
  const samples: number[] = [];
  const timer = window.setInterval(() => {
    const el = sc();
    if (!el) return;
    const t = Math.round(el.scrollTop);
    samples.push(t);
    if (Math.abs(t - prev) > 40) {
      jumps.push(`${Math.round(performance.now())}ms: ${prev}→${t}`);
    }
    prev = t;
  }, 100);

  await sleep(12_000);
  window.clearInterval(timer);
  unsub();
  mo.disconnect();
  const mEnd = metrics();

  log(`S1 空闲 12s 无自发滚动跳变：${ok(jumps.length === 0)} ｜ 起点=${mStart.top} 终点=${mEnd.top} 跳变=${jumps.length ? jumps.join(' | ') : '无'}`);
  log(`S2 空闲 12s streams[A] 引用稳定：${ok(refChanges === 0)} ｜ 替换次数=${refChanges}${refStops.length ? '\n      ' + refStops.join('\n      ') : ''}`);
  log(`S3 空闲 12s 流容器未被重挂：${ok(remounts === 0)} ｜ 重挂次数=${remounts}`);
  // ---- 第二阶段：回合运行中 + 用户上滚浏览历史（300ms 吸底轮询在岗）----
  // 用户报修「定时刷新跳到顶」：空闲态排除后，剩余唯一会在非用户操作下改
  // scrollTop 的机制是回合进行中的 300ms 跟随轮询——验证它不抢用户上滚位置
  sc()!.scrollTop = sc()!.scrollHeight;
  sc()!.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(200);
  useAgentStore.setState((s) => ({
    sessions: s.sessions.map((m) => (m.id === A ? { ...m, status: 'running' } : m)),
  }));
  log(`DBG 回合进行中：followDuringTurn 轮询在岗 status=${useAgentStore.getState().sessions.find((m) => m.id === A)?.status}`);
  await sleep(400);
  // 模拟用户上滚到中段（带手势戳——onWheel）
  sc()!.scrollTop = 900;
  sc()!.dispatchEvent(new WheelEvent('wheel', { bubbles: true }));
  sc()!.dispatchEvent(new Event('scroll', { bubbles: true }));
  await sleep(150);
  const mUp = metrics();
  log(`DBG 用户上滚到 ${mUp.top}（带手势）离底 ${ok(mUp.max - mUp.top > 200)}`);
  // 观测 4s：轮询不应改写 scrollTop（stick=false 时 follow 直接 return）
  let prev2 = metrics().top;
  const jumps2: string[] = [];
  const timer2 = window.setInterval(() => {
    const el = sc();
    if (!el) return;
    const t = Math.round(el.scrollTop);
    if (Math.abs(t - prev2) > 40) jumps2.push(`${Math.round(performance.now())}ms: ${prev2}→${t}`);
    prev2 = t;
  }, 100);
  await sleep(4000);
  window.clearInterval(timer2);
  const mUp2 = metrics();
  log(`S4 回合运行中用户上滚后 4s 无被拉走：${ok(jumps2.length === 0)} ｜ 起点=${mUp.top} 终点=${mUp2.top} 跳变=${jumps2.length ? jumps2.join(' | ') : '无'}`);
  useAgentStore.setState((s) => ({
    sessions: s.sessions.map((m) => (m.id === A ? { ...m, status: 'idle' } : m)),
  }));

  // ---- S5：WS 连接态翻转（真机心跳 30s/60s 半开判定 → offline → 重连 online）----
  // 工作台 streamState 直接吃 connStatus：ok↔offline 换 StateView 包裹层 → 流容器
  // 卸载重挂 → scrollTop 归零=「像刷新跳到顶」。这是代码里唯一周期性（心跳节拍）
  // 且能让流容器重挂的链路。2026-12-26 起 offline 不再进 streamState（面纱去掉，
  // 提示改页头小标签）——翻转对流零影响；degraded 仍走同层提示条，本场景照旧守着重挂
  await sleep(300);
  const before = sc();
  let remounts2 = 0;
  const mo2 = new MutationObserver((muts) => {
    for (const m of muts) {
      for (const n of m.removedNodes) {
        if (n instanceof Element && (n.matches('[data-testid="agent-stream"]') || n.querySelector('[data-testid="agent-stream"]'))) remounts2 += 1;
      }
    }
  });
  mo2.observe(document.body, { childList: true, subtree: true });
  const mB = metrics();
  useConnectionStore.getState().setStatus('offline');
  await sleep(400);
  const during = metrics();
  const veil = !!document.querySelector('[data-testid="agent-stream"]');
  // S5c（2026-12-26 口径）：offline 不叠面纱（无 div 带内联 backdrop-filter），提示=页头小标签
  const veilLike = [...document.querySelectorAll('div')].some((el) => (el as HTMLElement).style.backdropFilter !== '');
  const tagDuring = !!document.querySelector('[data-testid="agent-offline-tag"]');
  useConnectionStore.getState().setStatus('online');
  await sleep(400);
  mo2.disconnect();
  const mAfter = sc();
  const mA = metrics();
  log(`S5 WS offline→online 流容器不重挂：${ok(remounts2 === 0 && before === mAfter)} ｜ 重挂=${remounts2} 容器同一节点=${before === mAfter}`);
  log(`S5b 翻转后滚动位置保持：${ok(Math.abs(mA.top - mB.top) < 40)} ｜ 翻转前=${mB.top} 翻转后=${mA.top}（offline 期间容器存在=${veil} top=${during.top}）`);
  const tagAfter = !!document.querySelector('[data-testid="agent-offline-tag"]');
  log(`S5c offline 不叠面纱、页头出「离线」标签：${ok(!veilLike && tagDuring && !tagAfter)} ｜ 面纱=${veilLike} offline 标签=${tagDuring} online 标签=${tagAfter}`);

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
  document.title = 'DONE';
}

window.__idleJumpH = { run };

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
          <span>工作台空闲跳顶走查</span>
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
