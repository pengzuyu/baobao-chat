/**
 * 走查夹具（2026-12-03，消息复制/编辑重发——工作台消息气泡悬停操作）：挂**真实**
 * AgentWorkbenchPage（MemoryRouter 定位 /agent/s/:id），store 预置两轮问答，桥的
 * rollbackMessage 替身计数（RT 物理删 WAL 不在浏览器内跑，回退=同步回执语义）。
 * 场景按 ?scene= 或顶栏切换：idle=会话空闲（悬停出复制+编辑）/ running=回合运行中
 * （悬停只有复制，无编辑）。断言写进 #log（✅/❌）；window.__h 暴露 apply/hover/edit
 * 供自动化驱动后截图。
 * 覆盖：hover 显隐（含编辑钮 canEdit 门控）/复制钮存在/编辑回填（清空原草稿后填充
 * +编辑提示条出现）/取消编辑/编辑发送（回退计数+本地流截断到目标前+新条目上屏+
 * 编辑态清场）/agent 回答悬停复制钮。
 */
declare global {
  interface Window {
    /** 错误收集（harness-agent-msg-edit.html 里 window.onerror 挂入） */
    __errs: string[];
    /** 自动化驱动入口（命名避开 harness-live-chips 的 __h——同名 declare global 冲突） */
    __msgEdit: {
      apply: (scene: string) => Promise<void>;
      hover: (rowIdx: number, kind: 'user' | 'answer') => Promise<void>;
      clickEdit: (rowIdx: number) => Promise<void>;
      log: (s: string) => void;
    };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { getAgentBridge } from './features/agent/bridge';
import { useAgentStore, draftKeyForSession, type StreamItem } from './features/agent/store/agent';
import type { AgentSessionMeta } from './features/agent/bridge/types';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const SID = 'sess-harness-edit';
const TITLE = '走查：消息编辑重发';
const NOW = Date.now();
const DRAFT_KEY = draftKeyForSession(SID);

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');

const mk = {
  user: (key: string, text: string, ageMs: number): StreamItem => ({ kind: 'user', key, text, ts: NOW - ageMs, turnDoneAt: NOW - ageMs + 30_000 }),
  agentText: (key: string, text: string, streaming: boolean): StreamItem => ({ kind: 'agentText', key, text, streaming }),
};

const ITEMS: StreamItem[] = [
  mk.user('u1', '第一问：把消息操作做出来', 120_000),
  mk.agentText('a1', '第一轮回答：方案已给出，气泡悬停出复制与编辑。', false),
  mk.user('u2', '第二问：继续完善细节', 60_000),
  mk.agentText('a2', '第二轮回答：细节已完善。', false),
];

let rollbackCalls = 0;
// 桥替身：回退只计数（RT 物理删 WAL 不在浏览器内跑；真实链路回执=刷新信号，
// 前端截断本地流同口径）；其余走 mock 剧本
getAgentBridge().rollbackMessage = async () => {
  rollbackCalls += 1;
  return undefined; // 无用量回执（真实链路带剩余 WAL 投影；store 保留现值）
};

const dom = {
  userRows: () => [...document.querySelectorAll('[data-testid="agent-user-row"]')],
  answerWraps: () => [...document.querySelectorAll('[data-testid="agent-answer-wrap"]')],
  inRow: (row: Element, testid: string) => row.querySelector(`[data-testid="${testid}"]`) as HTMLElement | null,
  fireHover: (el: Element) => {
    el.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    el.dispatchEvent(new MouseEvent('mouseenter'));
  },
  ta: () => document.querySelector('textarea[aria-label="Agent 会话输入框"]') as HTMLTextAreaElement | null,
  banner: () => [...document.querySelectorAll('div')].find((d) => d.textContent?.includes('正在编辑历史消息') && d.querySelector('button')),
  cancelButton: () => [...document.querySelectorAll('button')].find((b) => b.getAttribute('title')?.startsWith('取消编辑')),
  sendButton: () => [...document.querySelectorAll('button')].find((b) => (b.textContent ?? '').trim() === '发送') as HTMLButtonElement | null,
};

async function apply(scene: string) {
  if (!['idle', 'running'].includes(scene)) return;
  const status: AgentSessionMeta['status'] = scene === 'running' ? 'running' : 'idle';
  rollbackCalls = 0;
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    sessions: [{ id: SID, title: TITLE, workspace: '', mode: 'auto-edit', status, createdAt: NOW - 200_000, updatedAt: NOW, form: 'workbench' }],
    activeSessionId: SID,
    streams: { [SID]: ITEMS },
    historyLoadedBySession: { [SID]: true },
    runsBySession: { [SID]: [] },
    dockTabs: [],
    dockCollapsed: true,
    editTarget: null,
    drafts: {},
  });
  document.querySelectorAll<HTMLButtonElement>('.scene-bar button').forEach((b) => b.setAttribute('data-on', b.dataset.scene === scene ? '1' : '0'));
  await sleep(400);
}

async function runAll() {
  await sleep(600);
  await apply('idle');
  // 等页面自身的 selectSession→loadHistoryIfEmpty 落定（mock 回空不覆盖预置流，
  // historyLoadedBySession 已置 true 跳过拉取）
  const until = async (cond: () => boolean, ms = 8000) => {
    const t0 = performance.now();
    while (!cond() && performance.now() - t0 < ms) await sleep(100);
    return cond();
  };
  const rows = () => dom.userRows();
  const gotRows = await until(() => rows().length === 2);
  log(`S0 预置两轮渲染：${ok(gotRows)} （rows=${rows().length}）`);

  // S1 未悬停：操作条不渲染
  const copyBefore = rows()[0] ? dom.inRow(rows()[0], 'agent-user-copy') : null;
  log(`S1 未悬停无操作条：${ok(!copyBefore)}`);

  // S2 悬停第一条：复制+编辑都出现
  dom.fireHover(rows()[0]);
  const c1 = await until(() => !!dom.inRow(rows()[0], 'agent-user-copy') && !!dom.inRow(rows()[0], 'agent-user-edit'));
  log(`S2 悬停用户气泡：复制钮 ${ok(!!dom.inRow(rows()[0], 'agent-user-copy'))} · 编辑钮 ${ok(!!dom.inRow(rows()[0], 'agent-user-edit'))} ${c1 ? '' : '（未出现）'}`);

  // S3 悬停 agent 回答：复制钮出现（无编辑概念）
  dom.fireHover(dom.answerWraps()[0]);
  const ac = await until(() => !!dom.answerWraps()[0]?.querySelector('[data-testid="agent-answer-copy"]'));
  log(`S3 悬停回答：复制钮 ${ok(ac)} ${ac ? '' : '（未出现）'}`);
  (rows()[0] as HTMLElement).dispatchEvent(new MouseEvent('mouseleave'));

  // I1 点编辑：草稿整份替换（清空原草稿后填充）+ 编辑提示条出现
  useAgentStore.setState({ drafts: { [DRAFT_KEY]: { text: '原有草稿内容', attachments: [] } } });
  await sleep(120);
  dom.fireHover(rows()[0]);
  await sleep(120);
  (dom.inRow(rows()[0], 'agent-user-edit') as HTMLButtonElement | null)?.click();
  const filled = await until(() => dom.ta()?.value === '第一问：把消息操作做出来' && !!dom.banner());
  const et = useAgentStore.getState().editTarget;
  log(
    `I1 点编辑：输入框=原消息 ${ok(dom.ta()?.value === '第一问：把消息操作做出来')} · 原草稿被清 ${ok(!(dom.ta()?.value ?? '').includes('原有草稿'))} · 提示条 ${ok(!!dom.banner())} · editTarget ${ok(et?.userKey === 'u1')} ${filled ? '' : '（未就位）'}`,
  );

  // I2 取消编辑：编辑态与提示条清场，草稿保留填充内容（可自行改投）
  dom.cancelButton()?.click();
  const cleared = await until(() => !useAgentStore.getState().editTarget && !dom.banner());
  log(`I2 取消编辑：editTarget 清 ${ok(!useAgentStore.getState().editTarget)} · 提示条消失 ${ok(!dom.banner())} ${cleared ? '' : '（未清）'}`);

  // I3 编辑发送：回退计数=1、本地流截断到目标前（原第 1/2 轮 4 条→只剩新 user 1 条）、
  // 提示条消失、编辑态清场
  dom.fireHover(rows()[0]);
  await sleep(120);
  (dom.inRow(rows()[0], 'agent-user-edit') as HTMLButtonElement | null)?.click();
  await until(() => !!dom.banner());
  useAgentStore.getState().patchDraft(DRAFT_KEY, { text: '修改后的问题' });
  await sleep(120);
  dom.sendButton()?.click();
  const sent = await until(
    () => rollbackCalls === 1 && !useAgentStore.getState().editTarget && !dom.banner(),
  );
  const stream = useAgentStore.getState().streams[SID] ?? [];
  const firstItem = stream[0];
  log(
    `I3 编辑发送：回退调用 ${ok(rollbackCalls === 1)} · 流截断+新条上屏 ${ok(stream.length >= 1 && firstItem?.kind === 'user' && firstItem.text === '修改后的问题')} · 编辑态清场 ${ok(!useAgentStore.getState().editTarget)} · 提示条消失 ${ok(!dom.banner())} ${sent ? '' : '（未就位）'} ｜ 流头=${firstItem?.kind ?? '空'}:${firstItem?.kind === 'user' ? firstItem.text : ''}`,
  );

  // S4 running 场景：悬停只有复制（须先停止才可编辑）
  await apply('running');
  const rows4 = await until(() => dom.userRows().length === 2);
  dom.fireHover(dom.userRows()[0]);
  const noEdit = await until(() => !!dom.inRow(dom.userRows()[0], 'agent-user-copy') && !dom.inRow(dom.userRows()[0], 'agent-user-edit'));
  log(
    `S4 运行中悬停：复制钮 ${ok(!!dom.inRow(dom.userRows()[0], 'agent-user-copy'))} · 编辑钮隐藏 ${ok(!dom.inRow(dom.userRows()[0], 'agent-user-edit'))} ${rows4 && noEdit ? '' : '（未就位）'}`,
  );
  // S5 悬停后鼠标从气泡滑到操作条（跨 2px 缝隙）——操作条不应消失（2026-12-18 修复：
  // 此前条在悬停判定区外 2px，鼠标一离开气泡 leave 先触发条就没了，鼠标还没到按钮上）
  await apply('idle');
  await until(() => dom.userRows().length === 2);
  const row5 = dom.userRows()[0] as HTMLElement;
  dom.fireHover(row5);
  await until(() => !!dom.inRow(row5, 'agent-user-copy'));
  const bubble5 = row5.querySelector('[data-bbc-bubble]') as HTMLElement | null;
  const copy5 = dom.inRow(row5, 'agent-user-copy') as HTMLElement;
  const copyRect = copy5.getBoundingClientRect();
  const bubbleRect = bubble5?.getBoundingClientRect();
  const gapOk = !!bubbleRect && copyRect.top - bubbleRect.bottom >= 0 && copyRect.top - bubbleRect.bottom <= 3;
  log(`S5 判定区连续性：气泡底→复制钮顶 ${ok(gapOk)} gap=${bubbleRect ? copyRect.top - bubbleRect.bottom : '?'}px`);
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

window.__msgEdit = {
  apply,
  hover: async (rowIdx, kind) => {
    const el = kind === 'user' ? dom.userRows()[rowIdx] : dom.answerWraps()[rowIdx];
    if (el) dom.fireHover(el);
    await sleep(200);
  },
  clickEdit: async (rowIdx) => {
    (dom.inRow(dom.userRows()[rowIdx], 'agent-user-edit') as HTMLButtonElement | null)?.click();
    await sleep(200);
  },
  log,
};

const root = createRoot(document.getElementById('root')!);
const queryClient = new QueryClient();
root.render(
  <MemoryRouter initialEntries={[`/agent/s/${SID}`]}>
    <ConfigProvider theme={antdThemeFrom('light')}>
      <QueryClientProvider client={queryClient}>
        <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
          <div className="scene-bar">
            <span>消息复制/编辑重发走查 · 场景：</span>
            {['idle', 'running'].map((k) => (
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
      </QueryClientProvider>
    </ConfigProvider>
    <AutoRun />
  </MemoryRouter>,
);
