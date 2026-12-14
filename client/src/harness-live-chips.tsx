/**
 * 走查夹具（2026-12-02，D43 会话动态入口——头部右上角 chip）：挂**真实** AgentWorkbenchPage（MemoryRouter
 * 定位 /agent/s/:id），store 预置会话流与 run 记录，桥的 listRuns 替身回夹具——无需
 * 桌面端/凭据。场景按 ?scene= 或顶栏切换：
 *   running=回合进行中（计划有进行项+子任务运行中）/ done=收口全完成 / open=收口留未完成
 *   / rejected=最后一次 todo 被拒（应回落到前一次被接受）/ none=无计划无子任务
 * 断言写进 #log（✅/❌）；window.__h 暴露 apply/openChip 供自动化驱动后截图。
 */
declare global {
  interface Window {
    /** 错误收集（harness-live-strip.html 里 window.onerror 挂入） */
    __errs: string[];
    /** 自动化驱动入口 */
    __h: { apply: (scene: string) => Promise<void>; openChip: (i: number) => Promise<void>; log: (s: string) => void; measure: () => unknown };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { getAgentBridge } from './features/agent/bridge';
import { useAgentStore, type StreamItem } from './features/agent/store/agent';
import type { AgentEvent, AgentSessionMeta, RunInfo } from './features/agent/bridge/types';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const SID = 'sess-harness-live';
const TITLE = '走查：会话动态入口';
const NOW = Date.now();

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
const mk = {
  user: (done: boolean): StreamItem => ({ kind: 'user', key: 'u1', text: '把会话动态条做出来，计划要固定可见', ts: NOW - 90_000, ...(done ? { turnDoneAt: NOW - 30_000 } : {}) }),
  reasoning: (text: string): StreamItem => ({ kind: 'reasoning', key: 'r1', text, streaming: false }),
  tool: (callId: string, tool: string, args: Record<string, unknown>, result?: { ok: boolean; summary: string }): StreamItem =>
    ({
      kind: 'tool',
      key: `t-${callId}`,
      call: { type: 'toolCall', sessionId: SID, callId, tool, args, risk: 'low' } as ToolCall,
      result: result ? ({ type: 'toolResult', sessionId: SID, callId, ok: result.ok, summary: result.summary, truncated: false } as ToolResult) : undefined,
    }) as StreamItem,
  subagent: (runId: string, digest: string, status: 'running' | 'done' | 'failed'): StreamItem =>
    ({ kind: 'subagent', key: `s-${runId}`, sessionId: SID, runId, taskDigest: digest, status }) as StreamItem,
  agentText: (text: string, streaming: boolean): StreamItem => ({ kind: 'agentText', key: 'a1', text, streaming }) as StreamItem,
};

const PLAN_ITEMS = (current: 'completed' | 'in_progress' | 'pending') => [
  { content: '读 TurnBlock 看计划块挂在哪', status: 'completed' },
  { content: '定位 PlanBlock 渲染点', status: 'completed' },
  { content: '改 TurnBlock:349 加 !active', status: current },
  { content: '验证 tsc 与 vite build', status: 'pending' },
  { content: '浏览器走查动态条三态', status: 'pending' },
];

const mkRun = (i: number, kind: RunInfo['kind'], status: RunInfo['status'], summary: string, ageMs: number, tookMs: number): RunInfo => ({
  id: `${kind === 'terminal' ? 'terminal' : 'agent'}-${String.fromCharCode(97 + (i % 26)).repeat(32)}`,
  sessionId: SID,
  rootSessionId: SID,
  parentRunId: 'main',
  parentCallId: `c${i}`,
  kind,
  defRef: `builtin.${kind}`,
  status,
  etaHintMs: 0,
  etaActualMs: status === 'running' ? 12_000 : tookMs,
  summary,
  createdAt: NOW - ageMs,
  startedAt: NOW - ageMs,
  ...(status === 'running' ? {} : { endedAt: NOW - ageMs + tookMs }),
});
const DIGEST_RUNNING = '搜 header 吸顶先例与右坞折叠入口';
/** 21 条=超面板上限 20，验「仅显示最近 20 条」脚注 */
const mkRuns = (withRunning: boolean): RunInfo[] => [
  mkRun(0, 'probe', withRunning ? 'running' : 'done', DIGEST_RUNNING, 12_000, 48_000),
  mkRun(1, 'terminal', 'done', 'cargo test --workspace', 300_000, 61_000),
  mkRun(2, 'expert', 'failed', '审阅 TurnBlock 改动', 200_000, 9_000),
  ...Array.from({ length: 18 }, (_, i) => mkRun(3 + i, 'probe', 'done', `探查 ${i + 1}：找第 ${i + 1} 处引用`, 400_000 + i * 60_000, 8_000)),
];

const SCENES: Record<string, { status: AgentSessionMeta['status']; items: StreamItem[]; runs: RunInfo[] }> = {
  running: {
    status: 'running',
    runs: mkRuns(true),
    items: [
      mk.user(false),
      mk.reasoning('先看现状：计划块挂在 TurnBlock 里，后续输出会把它推出视口……'),
      mk.tool('c1', 'read_file', { path: 'client/src/features/agent/components/stream/TurnBlock.tsx' }, { ok: true, summary: '442 行' }),
      mk.tool('c2', 'todo', { items: PLAN_ITEMS('in_progress') }, { ok: true, summary: '计划已更新（5 项：已完成 2 · 进行中 1 · 待办 2）' }),
      mk.subagent(mkRuns(true)[0].id, DIGEST_RUNNING, 'running'),
      mk.tool('c3', 'edit_file', { path: 'TurnBlock.tsx', edits: 1 }),
      mk.agentText('计划块已改为收口后才渲染，运行中的视图在动态条。接着验证构建……', true),
    ],
  },
  done: {
    status: 'idle',
    runs: mkRuns(false),
    items: [
      mk.user(true),
      mk.tool('c1', 'todo', { items: PLAN_ITEMS('completed').map((p) => ({ ...p, status: 'completed' })) }, { ok: true, summary: '计划已更新（5 项：已完成 5）' }),
      mk.subagent(mkRuns(false)[0].id, DIGEST_RUNNING, 'done'),
      mk.agentText('动态条已落地：计划与子任务在 header 下固定可见，历史子任务入口并入了子任务分区。', false),
    ],
  },
  open: {
    status: 'idle',
    runs: mkRuns(false),
    items: [
      mk.user(true),
      mk.tool('c1', 'todo', { items: PLAN_ITEMS('pending') }, { ok: true, summary: '计划已更新（5 项：已完成 2 · 待办 3）' }),
      mk.agentText('前两步做完了，后面的等你确认位置再继续。', false),
    ],
  },
  rejected: {
    status: 'running',
    runs: [],
    items: [
      mk.user(false),
      mk.tool('c1', 'todo', { items: PLAN_ITEMS('in_progress') }, { ok: true, summary: '计划已更新' }),
      // 被拒的一次（参数非法）：不该成为现状
      mk.tool('c2', 'todo', { items: [{ content: '【被拒版本】这条不该出现', status: 'in_progress' }] }, { ok: false, summary: '[被阻止 8002] todo 参数非法' }),
      mk.agentText('继续做第三步……', true),
    ],
  },
  none: {
    status: 'idle',
    runs: [],
    items: [mk.user(true), mk.agentText('这个会话没有计划也没有子任务，动态条整行不该出现。', false)],
  },
};

let fixtureRuns: RunInfo[] = [];
/** 头部高度基线（无 chip 场景量得）：有 chip 时须相等——chip 不占内容区高度 */
let headerBaseline = 0;
// 桥替身：run 列表回夹具（mock 剧本无 run 记录）；其余走 mock
getAgentBridge().listRuns = async () => fixtureRuns;

const dom = {
  chips: () => [...document.querySelectorAll('.agent-live-chip')].map((el) => el.textContent?.trim() ?? ''),
  planButtons: () => [...document.querySelectorAll('button[title="收起计划"], button[title="展开计划"]')],
  /** 会话头部（标题含 TITLE 的那个）：高度 + chip 是否在头部内（位置口径=头部右上角） */
  header: () => {
    const h = [...document.querySelectorAll('header')].find((el) => el.textContent?.includes(TITLE)) as HTMLElement | undefined;
    return h ? { h: Math.round(h.getBoundingClientRect().height), inside: h.querySelectorAll('.agent-live-chip').length } : { h: 0, inside: -1 };
  },
  /** 可见面板的尺寸（右对齐向左展开：右缘不出屏；高度封顶 260） */
  popoverBoxes: () =>
    dom.popovers().map((el) => {
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.left), right: Math.round(r.right), y: Math.round(r.top), w: Math.round(r.width), h: Math.round(r.height), inner: (el.querySelector('div[style*="overflow-y"]') as HTMLElement | null)?.scrollHeight ?? 0 };
    }),
  popovers: () => [...document.querySelectorAll('.ant-popover')].filter((el) => !el.classList.contains('ant-popover-hidden')),
  click: async (i: number) => {
    (document.querySelectorAll('.agent-live-chip')[i] as HTMLButtonElement | null)?.click();
    await sleep(120);
  },
};

async function apply(scene: string) {
  const s = SCENES[scene];
  if (!s) return;
  fixtureRuns = s.runs;
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    sessions: [{ id: SID, title: TITLE, workspace: '', mode: 'auto-edit', status: s.status, createdAt: NOW - 100_000, updatedAt: NOW, form: 'workbench' }],
    activeSessionId: SID,
    streams: { [SID]: s.items },
    historyLoadedBySession: { [SID]: true },
    runsBySession: { [SID]: s.runs },
    dockTabs: [],
    dockCollapsed: true,
  });
  document.querySelectorAll<HTMLButtonElement>('.scene-bar button').forEach((b) => b.setAttribute('data-on', b.dataset.scene === scene ? '1' : '0'));
  await sleep(300);
  const chips = dom.chips();
  const plans = dom.planButtons();
  const hd = dom.header();
  switch (scene) {
    case 'running':
      log(
        `S1 running：计划 chip 带进行项 ${ok(chips[0]?.includes('正在「改 TurnBlock:349 加 !active」') ?? false)} · 子任务运行中 ${ok(chips[1] === '子任务 1 运行中')} · 流内无计划块 ${ok(plans.length === 0)} · chip 在头部内 ${ok(hd.inside === 2)} · 头部高度=基线 ${ok(headerBaseline > 0 && hd.h === headerBaseline)} ｜ ${JSON.stringify(chips)} h=${hd.h}`,
      );
      break;
    case 'done':
      log(
        `S2 done：计划低调「全部完成」 ${ok(chips[0]?.startsWith('计划 5 项 · 全部完成') ?? false)} · 子任务低调计数 ${ok(chips[1] === '子任务 21')} · 流内无计划块 ${ok(plans.length === 0)} ｜ ${JSON.stringify(chips)}`,
      );
      break;
    case 'open':
      log(
        `S3 open：chip 无「正在」 ${ok(chips[0] === '计划 5 项 · 2 完成 · 3 未完成')} · 流内无计划块 ${ok(plans.length === 0)} ｜ ${JSON.stringify(chips)}`,
      );
      break;
    case 'rejected':
      log(
        `S4 rejected：回落到被接受版本 ${ok(chips[0]?.includes('正在「改 TurnBlock:349 加 !active」') ?? false)} · 不含被拒版本 ${ok(!(chips[0]?.includes('被拒版本') ?? false))} ｜ ${JSON.stringify(chips)}`,
      );
      break;
    case 'none':
      headerBaseline = hd.h;
      log(`S5 none：chip 不出现 ${ok(chips.length === 0)} · 头部基线 ${ok(hd.h > 0)} ｜ chips=${chips.length} h=${hd.h}`);
      break;
  }
}

/** 场景自动跑一遍 + 运行中场景的面板交互 */
async function runAll() {
  // 等页面自身的 selectSession→loadHistoryIfEmpty 回填落定（首次打开流为空会拉一次
  // 历史；mock 回空）——否则夹具预置的流被它晚到的空结果盖掉（首轮 S1 假阴性）
  await sleep(600);
  for (const scene of Object.keys(SCENES)) await apply(scene);
  await apply('running');
  // 内嵌浏览器对后台页节流动画帧/定时器——按条件轮询，不用固定 sleep（否则抓到进出场动画中途）
  const until = async (cond: () => boolean, ms = 8000) => {
    const t0 = performance.now();
    while (!cond() && performance.now() - t0 < ms) await sleep(100);
    return cond();
  };
  await dom.click(0);
  const i1 = await until(() => dom.popovers().length === 1 && ((dom.popovers()[0] as HTMLElement | undefined)?.textContent ?? '').includes('读 TurnBlock'));
  const planBox = dom.popoverBoxes()[0];
  log(`I1 点计划 chip → 计划面板 1 个：${ok(i1)} · 高度≤260 ${ok((planBox?.h ?? 9e9) <= 260)} （${JSON.stringify(planBox)}）`);
  await dom.click(1);
  const i2 = await until(() => dom.popovers().length === 1 && ((dom.popovers()[0] as HTMLElement | undefined)?.textContent ?? '').includes('探查'));
  const runBox = dom.popoverBoxes()[0];
  log(`I2 再点子任务 → 只剩子任务面板：${ok(i2)} · 右缘不出屏 ${ok((runBox?.right ?? 9e9) <= innerWidth)} · 高度≤260 ${ok((runBox?.h ?? 9e9) <= 260)} （${JSON.stringify(runBox)}）`);
  const pop = dom.popovers()[0] as HTMLElement | undefined;
  const rows = pop ? pop.querySelectorAll('button[title^="查看过程"]').length : 0;
  log(`I3 子任务面板行数=20（上限，面板内滚动）：${ok(rows === 20)} （${rows}）`);
  (pop?.querySelector('button[title^="查看过程"]') as HTMLButtonElement | null | undefined)?.click();
  const i4 = await until(() => useAgentStore.getState().dockTabs.length === 1 && dom.popovers().length === 0);
  log(`I4 点行 → 右坞 tab 1 个、面板收起：${ok(i4)} （tabs=${useAgentStore.getState().dockTabs.length} popovers=${dom.popovers().length}）`);
  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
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

window.__h = {
  apply,
  openChip: dom.click,
  log,
  /** 头部布局探针：是否溢出 + 各段宽度（窄视口下验收缩） */
  measure: () => {
    const h = [...document.querySelectorAll('header')].find((el) => el.textContent?.includes(TITLE)) as HTMLElement | null;
    if (!h) return null;
    const r = (el: Element | null | undefined) => (el ? Math.round(el.getBoundingClientRect().width) : 0);
    const chips = [...h.querySelectorAll('.agent-live-chip')];
    return {
      headerW: r(h),
      overflow: h.scrollWidth > h.clientWidth,
      headerH: Math.round(h.getBoundingClientRect().height),
      titleW: r(h.firstElementChild),
      chips: chips.map((c) => ({ w: r(c), textW: r(c.querySelector('.agent-live-ellipsis')), textScroll: (c.querySelector('.agent-live-ellipsis') as HTMLElement | null)?.scrollWidth ?? 0, text: (c.textContent || '').slice(0, 12) })),
    };
  },
};

const root = createRoot(document.getElementById('root')!);
root.render(
  <MemoryRouter initialEntries={[`/agent/s/${SID}`]}>
    <QueryClientProvider client={new QueryClient()}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
          <div className="scene-bar">
            <span>D43 会话动态入口走查 · 场景：</span>
            {Object.keys(SCENES).map((k) => (
              <button key={k} data-scene={k} onClick={() => void apply(k)}>
                {k}
              </button>
            ))}
          </div>
          <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
            <AgentWorkbenchPage />
          </div>
          <pre id="log" />
        </div>
      </ConfigProvider>
    </QueryClientProvider>
    <AutoRun />
  </MemoryRouter>,
);
