/**
 * 走查夹具（临时不入库）：验证 2026-12-26「子 agent 派发展示收口」——
 * A. 工作台回合（运行中平铺）：成功的 spawn_subagents 工具卡不出（子任务行各自代表，
 *    不再列 tasks JSON）；子任务行无行内展开（结果/提示词只在右坞看）、「查看过程」仍在、取消仍在
 * B. 收口统计行：「N 个子agent」照计、派发调用不计「次工具执行」
 * C. 派发失败（参数错）的 spawn 卡照旧出——看得出为什么没派出去
 * D. IM 卡 stages 投影同口径：成功派发不出行、失败出行
 * E. store：subagentSpawn 侧栏流种子=完整任务提示词（task），主流子任务行=60 字摘要
 * F. 右坞 run 过程 tab：顶部用户条目=完整提示词全文；失败 run 出「失败：…」结果说明，
 *    完成 run（流里有最终报告）不重复出结果块
 * headless：--headless=new --disable-gpu --no-sandbox --allow-file-access-from-files
 *           --virtual-time-budget=15000 --dump-dom file://…/subagent-row.html
 */
import { installFakeTauri, setFakeInvoke } from './harness-fake-tauri';

installFakeTauri();

import { StrictMode, useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import { agentStatsText } from './shared/components/AgentProcessCard';
import { stagesFromStream } from './features/im/agent/embedded';
import { TurnBlock } from './features/agent/components/stream/TurnBlock';
import { AgentRightDock } from './features/agent/components/AgentRightDock';
import { useAgentStore, type StreamItem } from './features/agent/store/agent';
import type { AgentSessionMeta, RunInfo } from './features/agent/bridge/types';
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
const NOW = Date.now();

// ---- 夹具数据 ----
const SID = 's1';
const FULL_TASK =
  '仓库根：/Users/x/Documents/trae_projects/baobao-work。只调查、不改代码：定位子 agent 派发卡的渲染入口，列出 file:line，并说明回合统计的口径从哪里来。【尾部标记 END】';
const DIGEST = FULL_TASK.slice(0, 60);
const INLINE_SUMMARY = 'RESULT_SUMMARY_MUST_NOT_RENDER_INLINE';

const user = (key: string, text: string): StreamItem => ({ kind: 'user', key, text, ts: NOW - 60_000, turnDoneAt: NOW - 1000, llmCalls: 3 });
const spawn = (key: string, ok: boolean, summary: string): StreamItem => ({
  kind: 'tool',
  key: `t-${key}`,
  call: { type: 'toolCall', sessionId: SID, callId: key, tool: 'spawn_subagents', args: { tasks: [{ kind: 'explorer', task: FULL_TASK }, { kind: 'general_purpose', task: '另一个任务' }] }, risk: 'low', parallel: false, source: 'self' },
  result: { type: 'toolResult', sessionId: SID, callId: key, ok, summary, truncated: false },
});
const sub = (runId: string, status: 'running' | 'done' | 'failed'): StreamItem => ({
  kind: 'subagent',
  key: `sa-${runId}`,
  sessionId: SID,
  runId,
  taskDigest: DIGEST,
  status,
  summary: INLINE_SUMMARY,
});
const text = (key: string, s: string): StreamItem => ({ kind: 'agentText', key, text: s, streaming: false });

const A_ITEMS: StreamItem[] = [
  user('u1', '帮我查派发卡渲染入口'),
  spawn('c-spawn-ok', true, '并行子任务结果：2/2 项成功'),
  sub('r-1', 'running'),
  sub('r-2', 'done'),
  text('a1', '结论正文 MARKER_A'),
];
const C_ITEMS: StreamItem[] = [user('u1', '派一个坏参数'), spawn('c-spawn-bad', false, 'spawn_subagents：tasks[0] 需同时给出 kind 与 task'), text('a1', '没派出去')];

const sess = (id: string): AgentSessionMeta => ({
  id,
  title: '会话',
  workspace: '',
  mode: 'auto-edit',
  status: 'idle',
  createdAt: NOW,
  updatedAt: NOW,
  form: 'workbench',
});
const run = (id: string, status: RunInfo['status'], summary: string): RunInfo => ({
  id,
  sessionId: id === 'r-done' ? 's-done' : 's-fail',
  rootSessionId: '',
  parentRunId: '',
  parentCallId: '',
  kind: 'probe',
  defRef: 'builtin.probe',
  status,
  etaHintMs: 0,
  etaActualMs: 4200,
  summary,
  createdAt: NOW - 5000,
  startedAt: NOW - 5000,
  endedAt: NOW - 800,
});
const RUNS: RunInfo[] = [run('r-done', 'done', 'FINAL_REPORT_MARKER 的摘要前 400 字'), run('r-fail', 'failed', '模型调用失败：401 invalid api key')];

const qk = new QueryClient({ defaultOptions: { queries: { retry: false } } });

function Providers({ children }: { children: React.ReactNode }) {
  return (
    <QueryClientProvider client={qk}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <MemoryRouter initialEntries={['/']}>{children}</MemoryRouter>
      </ConfigProvider>
    </QueryClientProvider>
  );
}

const leaves = (root: ParentNode, marker: string): Element[] =>
  Array.from(root.querySelectorAll('*')).filter((el) => el.children.length === 0 && (el.textContent ?? '').includes(marker));
const countLeaves = (root: ParentNode, marker: string): number => leaves(root, marker).length;

async function runAssertions() {
  await sleep(1200);
  // ---- A. 运行中平铺 ----
  const a = document.getElementById('A')!;
  log('—— A. 运行中回合：成功派发不出卡、子任务行无展开 ——');
  log(`${ok(!a.textContent?.includes('派发子 agent') && !a.textContent?.includes('"kind"') && !a.textContent?.includes('tasks:'))} A1 主流无「派发子 agent」卡、无 tasks JSON`);
  log(`${ok(countLeaves(a, '子任务') === 2)} A2 子任务行 2 条（调到哪个子 agent 就展示那个）: ${countLeaves(a, '子任务')}`);
  log(`${ok(countLeaves(a, '查看过程') === 2)} A3 「查看过程」入口 2 个: ${countLeaves(a, '查看过程')}`);
  log(`${ok(countLeaves(a, '取消') === 1)} A3b 「取消」只在运行中的行（1 个）: ${countLeaves(a, '取消')}`);
  log(`${ok(a.querySelectorAll('button[title="展开摘要"]').length === 0 && !a.textContent?.includes(INLINE_SUMMARY) && !a.textContent?.includes('run r-'))} A4 子任务行无展开钮、行内不渲染结果摘要/run 号`);
  // 点子任务摘要文字不展开任何东西
  const digestEl = leaves(a, DIGEST.slice(0, 30))[0] as HTMLElement | undefined;
  const before = a.querySelectorAll('*').length;
  digestEl?.click();
  await sleep(100);
  log(`${ok(a.querySelectorAll('*').length === before && !a.textContent?.includes(INLINE_SUMMARY))} A5 点摘要文字无反应（结果只在右坞看）`);

  // ---- B. 收口统计 ----
  const b = document.getElementById('B')!;
  log('—— B. 收口统计：派发不计工具执行 ——');
  const bText = b.textContent ?? '';
  log(`${ok(bText.includes('2 个子agent') && !bText.includes('次工具执行'))} B1 统计行「2 个子agent」在、无「次工具执行」: ${/用时[^✓]*?个子agent/.exec(bText)?.[0] ?? bText.slice(0, 80)}`);

  // ---- C. 派发失败照旧出卡 ----
  const c = document.getElementById('C')!;
  log('—— C. 派发失败：卡照旧 ——');
  log(`${ok(!!c.textContent?.includes('派发子 agent') && !!c.textContent?.includes('失败'))} C1 失败的 spawn 卡在（动作词+失败态）`);

  // ---- D. IM stages ----
  log('—— D. IM stages 投影 ——');
  const sd = stagesFromStream(A_ITEMS).stages;
  const sd2 = stagesFromStream(C_ITEMS).stages;
  const statsA = agentStatsText(sd, 4200, { llmCalls: 3 });
  log(`${ok(sd.filter((s) => s.t === 'tool').length === 2 && sd.every((s) => s.name !== 'spawn_subagents'))} D1 成功派发不进行、子任务行 2 条: ${sd.map((s) => s.name ?? s.t).join(',')}`);
  log(`${ok(sd2.some((s) => s.name === 'spawn_subagents' && s.status === 'fail'))} D2 失败派发照旧进行（fail 态）`);
  log(`${ok(!statsA.includes('次工具执行') && statsA.includes('2 个子agent'))} D3 统计文案同口径: ${statsA}`);

  // ---- E. store 播种 ----
  log('—— E. store：侧栏流种子=完整提示词 ——');
  setFakeInvoke((cmd) => {
    if (cmd === 'agent_runs_list') return { items: [] };
    if (cmd === 'plugin_list_local') return [];
    throw new Error(`夹具未配置命令: ${cmd}`);
  });
  useAgentStore.getState().handleEvent({ type: 'subagentSpawn', sessionId: 'sE', runId: 'rE', taskDigest: DIGEST, task: FULL_TASK, toolSubset: [] });
  const st = useAgentStore.getState();
  const seed = st.sideStreams['rE']?.[0];
  const card = (st.streams['sE'] ?? []).find((it) => it.kind === 'subagent');
  log(`${ok(seed?.kind === 'user' && seed.text === FULL_TASK)} E1 侧栏流首条=完整任务原文（含尾部标记）: ${seed?.kind === 'user' ? seed.text.length : '-'}`);
  log(`${ok(card?.kind === 'subagent' && card.taskDigest === DIGEST)} E2 主流子任务行摘要仍 60 字: ${card?.kind === 'subagent' ? card.taskDigest.length : '-'}`);

  // ---- F. 右坞 ----
  const done = document.getElementById('F-done')!;
  const fail = document.getElementById('F-fail')!;
  log('—— F. 右坞过程 tab ——');
  log(`${ok(!!done.textContent?.includes(FULL_TASK) && !!done.textContent?.includes('FINAL_REPORT_MARKER'))} F1 完成 run：顶部用户条目=完整提示词全文 + 最终报告在`);
  log(`${ok(done.querySelectorAll('[data-testid="bbc-dock-run-result"]').length === 0)} F2 完成 run 不重复出结果块`);
  log(`${ok(!!fail.textContent?.includes(FULL_TASK))} F3 失败 run：完整提示词全文在`);
  const note = fail.querySelector('[data-testid="bbc-dock-run-result"]');
  log(`${ok(!!note && !!note.textContent?.includes('失败：模型调用失败：401'))} F4 失败 run 出结果说明: ${note?.textContent ?? '-'}`);

  const errs = (window as unknown as { __errs: string[] }).__errs;
  log(errs.length ? `❌ 运行期报错 ${errs.length} 条: ${errs[0]}` : '✅ 运行期零报错');
  document.title = 'DONE';
}

function App() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    // 右坞场景：两个会话各一个子任务 tab（完成/失败），侧栏流预置
    useAgentStore.setState({
      sessions: [sess('s-done'), sess('s-fail')],
      dockTabs: [
        { type: 'subagent', key: 'subagent:r-done', sessionId: 's-done', runId: 'r-done', title: DIGEST },
        { type: 'subagent', key: 'subagent:r-fail', sessionId: 's-fail', runId: 'r-fail', title: DIGEST },
      ],
      dockActiveBySession: { 's-done': 'subagent:r-done', 's-fail': 'subagent:r-fail' },
      dockCollapsed: false,
      sideStreams: {
        'r-done': [
          { kind: 'user', key: 'su-r-done', text: FULL_TASK, ts: NOW },
          { kind: 'agentText', key: 'sat-1', text: '最终报告：FINAL_REPORT_MARKER 入口在 TurnBlock.tsx。', streaming: false },
        ],
        'r-fail': [
          { kind: 'user', key: 'su-r-fail', text: FULL_TASK, ts: NOW },
          {
            kind: 'tool',
            key: 't-1',
            call: { type: 'toolCall', sessionId: 's-fail', callId: 'c-1', tool: 'read_file', args: { path: '/a.rs' }, risk: 'low', parallel: false, source: 'self' },
            result: { type: 'toolResult', sessionId: 's-fail', callId: 'c-1', ok: true, summary: '42 行', truncated: false },
          },
        ],
      },
    });
    void runAssertions();
  }, []);
  return (
    <Providers>
      <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light', 'blue') as React.CSSProperties) }} data-theme="light">
        <div id="stage" style={{ flex: 1, minHeight: 0, display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 8, padding: 8, overflow: 'hidden' }}>
          <div id="A" style={{ overflow: 'auto', border: '1px solid #ddd', padding: 6 }}>
            <TurnBlock user={A_ITEMS[0] as Extract<StreamItem, { kind: 'user' }>} items={A_ITEMS.slice(1)} active onRespond={() => undefined} />
          </div>
          <div id="B" style={{ overflow: 'auto', border: '1px solid #ddd', padding: 6 }}>
            <TurnBlock user={A_ITEMS[0] as Extract<StreamItem, { kind: 'user' }>} items={A_ITEMS.slice(1)} active={false} onRespond={() => undefined} />
          </div>
          <div id="C" style={{ overflow: 'auto', border: '1px solid #ddd', padding: 6 }}>
            <TurnBlock user={C_ITEMS[0] as Extract<StreamItem, { kind: 'user' }>} items={C_ITEMS.slice(1)} active onRespond={() => undefined} />
          </div>
          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 8, minHeight: 0 }}>
            <div id="F-done" style={{ display: 'flex', flexDirection: 'column', border: '1px solid #ddd', minHeight: 0 }}>
              <AgentRightDock session={sess('s-done')} runs={RUNS} />
            </div>
            <div id="F-fail" style={{ display: 'flex', flexDirection: 'column', border: '1px solid #ddd', minHeight: 0 }}>
              <AgentRightDock session={sess('s-fail')} runs={RUNS} />
            </div>
          </div>
        </div>
        <pre id="log" style={{ height: 200, overflow: 'auto', background: '#111', color: '#0f0', fontSize: 12, margin: 0, padding: '6px 12px' }} />
      </div>
    </Providers>
  );
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
