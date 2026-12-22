/**
 * 走查夹具：项目进化页（D57）。真实 EvolutionPage + 假 Tauri IPC（harness-fake-tauri）。
 * 断言：列表加载/自动选中/全览渲染/决策定夺参数名/未开启项目开启引导（evolution_get 拒也不影响）/
 * trace 事件追加/角标刷新/工作台列表过滤 [进化] 会话/
 * v2 提案卡：四段式四字段/补充一句话 evolution_comment 参数/「方向不对」理由框空理由被拦。
 * 跑法：node out/build-harness.mjs src/harness-evolution.tsx out/harness-evolution.js &&
 *       node out/cdp-run-nofreeze.mjs "$PWD/out/harness-evolution.html" 90
 */
import './harness-fake-tauri';
import './styles/tokens.css';
import './styles/global.css';
import { setFakeInvoke, emit, callsOf, resetCalls } from './harness-fake-tauri';
import { StrictMode, useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { EvolutionPage } from './features/agent/pages/EvolutionPage';
import { AgentSessionList } from './features/agent/components/AgentSessionList';
import type { AgentSessionMeta } from './features/agent/bridge/types';
import { ConfigProvider } from 'antd';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import { useEvolutionStore } from './features/agent/store/evolution';

const log = (s: string) => {
  const el = document.getElementById('log')!;
  el.textContent = `${el.textContent ?? ''}${s}\n`;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function waitFor(cond: () => boolean, ms = 8000) {
  const t0 = Date.now();
  while (!cond()) {
    if (Date.now() - t0 > ms) return false;
    await sleep(50);
  }
  return true;
}
let pass = 0;
let fail = 0;
function check(name: string, ok: boolean, extra?: unknown) {
  if (ok) {
    pass += 1;
    log(`✅ ${name}`);
  } else {
    fail += 1;
    log(`❌ ${name} ${extra !== undefined ? JSON.stringify(extra) : ''}`);
  }
}

const NOW = Date.now();
const P_ENABLED = {
  workspaceId: 'ws-1', workspacePath: '/p/alpha', name: 'Alpha', vision: '成为最好用的工具', tendency: 3,
  mode: 'auto-edit', model: null, scope: { externalResearch: false, sessionHistory: true },
  status: 'sleeping', enabled: true, initializedAt: NOW - 86_400_000,
  nextWakeup: { mode: 'after', at: NOW + 3 * 3_600_000, afterSeconds: 21_600, reason: '等测试跑完', focus: '性能', decisionIds: [] },
  lastRound: { at: NOW - 3_600_000, outcome: 'researched', summary: '读了模块 A，发现两处可优化', sessionId: 's1' },
  noActionStreak: 0, activeRoundId: null, activeSessionId: null,
  attention: { pendingDecisions: 2, finalProposals: 1 },
  sessionCount: 4, lastOpenedAt: NOW, isRepo: true, createdAt: NOW - 10 * 86_400_000, updatedAt: NOW,
};
const P_DISABLED = { ...P_ENABLED, workspaceId: 'ws-2', name: 'Beta', status: 'disabled', enabled: false, nextWakeup: null, lastRound: null, attention: { pendingDecisions: 0, finalProposals: 0 } };
const DECISION = {
  id: 'D-001', title: '缓存层用 Caffeine 还是手写？', whyUser: '两条路都可行，影响依赖面',
  options: [
    { label: '引入 Caffeine', description: '成熟稳定', tradeoff: '多一个依赖' },
    { label: '手写 LRU', description: '零依赖', tradeoff: '要自己维护并发正确性' },
  ],
  recommendation: 0, note: '', opportunityId: 'O-001', proposalId: null, status: 'pending', resolution: null, createdAt: NOW, resolvedAt: null,
};
const DETAIL = {
  project: P_ENABLED,
  state: {
    version: 1, updatedAt: NOW, counters: { opportunity: 1, proposal: 1, decision: 1 },
    opportunities: [{ id: 'O-001', title: '热点查询加缓存', kind: 'performance', source: 'code', status: 'evaluating', goal: '', problem: '', evidence: [], expectedValue: '', alternatives: [], risks: [], unknowns: [], reason: '', createdAt: NOW, updatedAt: NOW }],
    proposals: [{
      id: 'P-001', opportunityId: 'O-001', title: '缓存提案', status: 'shaping', note: '', rev: 1, createdAt: NOW, updatedAt: NOW,
      scenario: '同时开着 6 个项目的会话时，列表混在一起找不到当前项目的会话',
      current: '按时间排序，项目名只在悬停提示里',
      approach: '项目为一级、会话为二级；折叠态显示「N 运行中」角标',
      cost: '列表高度增加；折叠后新会话不易被注意',
      userVisible: true, directionDecisionId: 'D-002', researchRef: 'O-001',
      userComments: [{ at: NOW - 60_000, text: '折叠态要能看到待处理数，光看运行中不够', consumedRound: null }],
      reviews: [{ at: NOW - 120_000, runId: 'agent-r1', roundId: 'er-2', verdict: 'approve', objections: ['折叠后新会话不易被注意'], addressed: ['折叠态加「新」角标'] }],
    }],
    roundEnd: null,
  },
  decisions: [
    DECISION,
    { ...DECISION, id: 'D-000', title: '旧决策', status: 'resolved', resolvedAt: NOW - 1000, resolution: { optionIndex: 1, text: null, note: null, at: NOW - 1000 } },
    {
      ...DECISION, id: 'D-002', title: '会话列表按项目分组还是按状态分组？', whyUser: '改变列表观感', proposalId: 'P-001',
      options: [
        { label: '项目分组', description: '项目为一级', tradeoff: '列表变长' },
        { label: '按状态分组', description: '运行中/待处理/空闲', tradeoff: '项目边界模糊' },
      ],
      recommendation: 0, status: 'pending',
    },
  ],
  rounds: [
    { id: 'er-1', projectId: 'ws-1', trigger: 'init', startedAt: NOW - 7_200_000, finishedAt: NOW - 7_100_000, outcome: 'researched', summary: '初始化完成', reason: '', sessionId: 's1', finished: true, nextWakeup: null, agents: [] },
    { id: 'er-2', projectId: 'ws-1', trigger: 'scheduled', startedAt: NOW - 3_600_000, finishedAt: NOW - 3_500_000, outcome: 'no_action', summary: '', reason: '', sessionId: 's1', finished: true, nextWakeup: null, agents: [] },
  ],
  docs: { goals: '目标一：稳定\n目标二：快', principles: '不破坏接口', overview: '概览正文', capabilities: '能力正文', roadmap: '## 路线' },
};

setFakeInvoke((cmd, args) => {
  switch (cmd) {
    case 'evolution_list':
      return Promise.resolve({ projects: [P_ENABLED, P_DISABLED] });
    case 'evolution_get':
      if (args.workspaceId === 'ws-1') return Promise.resolve(DETAIL);
      return Promise.reject('项目未开启进化');
    case 'evolution_decide':
      return Promise.resolve({ decision: { ...DECISION, status: 'resolved', resolution: { optionIndex: args.optionIndex, text: args.text, note: args.note, at: NOW } } });
    case 'evolution_enable':
      return Promise.resolve({ project: { ...P_DISABLED, status: 'initializing', enabled: true } });
    case 'evolution_read_doc':
      return Promise.resolve({ content: args.name === 'proposal' ? '提案正文' : args.name === 'research' ? '## 研究\n缓存命中率实测 62%' : '' });
    case 'evolution_comment':
      return Promise.resolve({
        proposal: {
          ...DETAIL.state.proposals[0], status: 'shaping',
          userComments: [...(DETAIL.state.proposals[0] as { userComments: unknown[] }).userComments, { at: NOW, text: args.text, consumedRound: null }],
        },
      });
    case 'evolution_reject_proposal':
      return Promise.resolve({ proposal: { ...DETAIL.state.proposals[0], status: 'rejected', note: String(args.reason) } });
    case 'evolution_set_proposal_status':
      return Promise.resolve({ proposal: { ...DETAIL.state.proposals[0], status: args.status } });
    case 'plugin:event|listen':
    case 'plugin:event|unlisten':
      return Promise.resolve(1);
    default:
      return Promise.reject(`fake ipc 未配置：${cmd}`);
  }
});

function SessionHarness() {
  const sessions: AgentSessionMeta[] = [
    { id: 'a', title: '[进化] Alpha', workspace: '', mode: 'auto-edit', status: 'idle', createdAt: NOW, updatedAt: NOW, form: 'workbench' },
    { id: 'b', title: '正常会话', workspace: '', mode: 'auto-edit', status: 'idle', createdAt: NOW, updatedAt: NOW, form: 'workbench' },
  ];
  return (
    <div data-testid="session-list-host">
      <AgentSessionList
        sessions={sessions}
        workspaces={[]}
        activeId={null}
        createError={null}
        onSelect={() => {}}
        onNewTask={() => {}}
        onRenameSession={() => {}}
        onDeleteSession={() => {}}
        onOpenProject={() => {}}
        onNewProjectSession={() => {}}
        onForgetProject={() => {}}
      />
    </div>
  );
}

function Harness() {
  const [route, setRoute] = useState('/agent/evolution');
  const nav = (r: string) => setRoute(r);
  useEffect(() => {
    document.title = 'boot';
    void (async () => {
      // S1 列表 + 二级导航
      await waitFor(() => callsOf('evolution_list').length >= 1);
      check('S1a evolution_list 调用', callsOf('evolution_list').length >= 1);
      const navTexts = [...document.querySelectorAll('.ant-menu-horizontal .ant-menu-title-content')].map((e) => e.textContent ?? '');
      check('S1b 二级导航含「项目进化实验」', navTexts.some((t) => t.includes('项目进化') && t.includes('实验')), navTexts);
      await waitFor(() => document.querySelector('.ant-menu-horizontal .ant-badge-count') !== null, 4000);
      const badge = document.querySelector('.ant-menu-horizontal .ant-badge-count')?.textContent;
      check('S1c 角标=待决策总数 2', badge?.trim() === '2', badge);

      // S2 自动选中首个已开启项目并拉详情
      await waitFor(() => callsOf('evolution_get').length >= 1);
      check('S2 evolution_get(ws-1)', callsOf('evolution_get').some((c) => c.args.workspaceId === 'ws-1'), callsOf('evolution_get').map((c) => c.args));
      await waitFor(() => document.querySelector('[data-testid="evolution-status-card"]') !== null);
      check('S2b 全览状态卡渲染', !!document.querySelector('[data-testid="evolution-tab-overview"]'));

      // S3 全览内容
      const ov = document.querySelector('[data-testid="evolution-tab-overview"]')?.textContent ?? '';
      check('S3a 愿景', ov.includes('成为最好用的工具'));
      check('S3b 上次结论', ov.includes('读了模块 A'));
      check('S3c 下次唤醒相对时间 3h 后', ov.includes('3h后') || ov.includes('3h 后'), ov.slice(0, 200));
      check('S3d 决策卡标题', ov.includes('缓存层用 Caffeine') || ov.includes('缓存层'), ov.slice(0, 400));
      const list = document.querySelector('[data-testid="evolution-project-list"]')?.textContent ?? '';
      check('S3e 左栏含未开启分组', list.includes('未开启') && list.includes('Beta'), list);

      // S4 决策定夺：切到决策页签 → 选第 2 项 → 确认
      nav('/agent/evolution/ws-1?tab=decisions');
      await waitFor(() => document.querySelector('[data-testid="evolution-tab-decisions"]') !== null);
      (document.querySelector('[data-testid="evolution-decision-option-1"]') as HTMLElement | null)?.click();
      await sleep(100);
      const buttons = [...document.querySelectorAll('[data-testid="evolution-tab-decisions"] button')] as HTMLButtonElement[];
      const confirm = buttons.find((b) => b.textContent?.includes('确认决定'));
      check("S4a 确认按钮可用", !!confirm && confirm.disabled === false, confirm?.disabled);
      resetCalls();
      confirm?.click();
      await waitFor(() => callsOf('evolution_decide').length >= 1);
      const d = callsOf('evolution_decide')[0];
      check('S4b decide 参数名=契约', d && d.args.workspaceId === 'ws-1' && d.args.decisionId === 'D-001' && d.args.action === 'resolve' && d.args.optionIndex === 1, d?.args);
      await waitFor(() => callsOf('evolution_list').length >= 1 && callsOf('evolution_get').length >= 1, 3000);
      check('S4c 决策后重拉列表+详情', callsOf('evolution_list').length >= 1 && callsOf('evolution_get').length >= 1, { list: callsOf('evolution_list').length, get: callsOf('evolution_get').length });

      // S5 未开启项目：evolution_get 拒 → 开启引导卡
      resetCalls();
      useEvolutionStore.setState({ trace: [] });
      nav('/agent/evolution/ws-2');
      await waitFor(() => document.querySelector('[data-testid="evolution-enable-form"]') !== null);
      check('S5a 开启引导卡', !!document.querySelector('[data-testid="evolution-enable-form"]'));
      resetCalls();
      (document.querySelector('[data-testid="evolution-enable-submit"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_enable').length >= 1);
      const e = callsOf('evolution_enable')[0];
      check('S5b enable 嵌套 input 含 workspaceId', e && (e.args.input as Record<string, unknown>)?.workspaceId === 'ws-2' && typeof (e.args.input as Record<string, unknown>)?.tendency === 'number', e?.args);

      // S6 trace 事件 → 回到 ws-1 Agent 团队页签
      nav('/agent/evolution/ws-1?tab=agents');
      await waitFor(() => document.querySelector('[data-testid="evolution-trace-card"]') !== null);
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'tool.call', sessionId: 's1', callId: 'c1', tool: 'run_command', args: { cmd: 'ls' } });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'tool.result', sessionId: 's1', callId: 'c1', ok: true, summary: 'a.rs', durationMs: 12 });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'subagent.trace', sessionId: 's1', subId: 'agent-1', item: { kind: 'tool_call', call_id: 'c9', tool: 'read_file', args_masked: '{"path":"x"}' } });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'subagent.trace', sessionId: 's1', subId: 'agent-1', item: { kind: 'tool_result', call_id: 'c9', ok: true, summary: 'ok', duration_ms: 5 } });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'stream.delta', sessionId: 's1', delta: '先看', channel: 'text' });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'stream.delta', sessionId: 's1', delta: '目录', channel: 'text' });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-2', type: 'stream.delta', sessionId: 's9', delta: '别的项目', channel: 'text' });
      await sleep(200);
      const tr = useEvolutionStore.getState().trace;
      check('S6a trace 条数=6（非当前项目丢弃）', tr.length === 6, tr.length);
      check('S6b tool_result 按 callId 回查工具名', tr[1].kind === 'tool_result' && tr[1].tool === 'run_command', tr[1]);
      check('S6c subagent.trace item.kind 识别', tr[2].kind === 'tool_call' && tr[2].tool === 'read_file' && (tr[2].argsMasked ?? '').includes('path'), tr[2]);
      const traceText = document.querySelector('[data-testid="evolution-trace-card"]')?.textContent ?? '';
      check('S6d 渲染 run_command + 合并文本「先看目录」', traceText.includes('run_command') && traceText.includes('先看目录'), traceText.slice(0, 200));

      // S7 project_changed → 列表更新 + 角标
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, attention: { pendingDecisions: 0, finalProposals: 1 } } });
      await waitFor(() => document.querySelector('.ant-menu-horizontal .ant-badge-count') === null, 3000);
      check('S7 角标随 project_changed 归零消失', document.querySelector('.ant-menu-horizontal .ant-badge-count') === null);

      // S9 v2 提案卡四段式：提案页签 → 打开 P-001 → 四字段标 + 内容 + 行内 •1/✓1 小标 + 方向征询内嵌
      nav('/agent/evolution/ws-1?tab=proposals');
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-row-P-001"]') !== null);
      const rowText = document.querySelector('[data-testid="evolution-proposal-row-P-001"]')?.textContent ?? '';
      check('S9a 列表行小标 •1（待消化补充）与 ✓1（评审通过）', rowText.includes('•1') && rowText.includes('✓1'), rowText);
      (document.querySelector('[data-testid="evolution-proposal-row-P-001"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-fourpart"]') !== null);
      const four = ['场景', '现状', '方案', '代价'].map((l) => document.querySelector(`[data-testid="evolution-proposal-section-${l}"]`)?.textContent ?? '');
      check('S9b 四段式卡渲染四个字段标', four.every((t) => t.length > 0), four);
      check('S9c 四段内容在场', four[0].includes('6 个项目') && four[2].includes('项目为一级') && four[3].includes('列表高度增加'), four);
      check('S9d 已有补充显「待消化」', (document.querySelector('[data-testid="evolution-proposal-comment"]')?.textContent ?? '').includes('待消化'));
      check('S9e 方向征询内嵌（pending 两选项）', !!document.querySelector('[data-testid="evolution-proposal-direction-option-0"]') && !!document.querySelector('[data-testid="evolution-proposal-direction-option-1"]'));
      // 技术细节折叠：展开后读 research 并渲染
      (document.querySelector('[data-testid="evolution-proposal-research"] > a') as HTMLElement | null)?.click();
      await waitFor(() => (document.querySelector('[data-testid="evolution-proposal-research"]')?.textContent ?? '').includes('62%'), 4000);
      check('S9f 技术细节展开读 research', (document.querySelector('[data-testid="evolution-proposal-research"]')?.textContent ?? '').includes('62%'));

      // S10 补充一句话 → evolution_comment 参数名=契约
      resetCalls();
      const ci = document.querySelector('[data-testid="evolution-proposal-comment-input"]') as HTMLInputElement | null;
      if (ci) {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(ci, '折叠态要显示待处理数');
        ci.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      const send = document.querySelector('[data-testid="evolution-proposal-comment-send"]') as HTMLButtonElement | null;
      check('S10a 填写后发送钮可用', !!send && send.disabled === false, send?.disabled);
      resetCalls();
      send?.click();
      await waitFor(() => callsOf('evolution_comment').length >= 1);
      const c = callsOf('evolution_comment')[0];
      check('S10b evolution_comment 参数=契约', c && c.args.workspaceId === 'ws-1' && c.args.proposalId === 'P-001' && c.args.text === '折叠态要显示待处理数', c?.args);
      await waitFor(() => document.querySelectorAll('[data-testid="evolution-proposal-comment"]').length >= 2, 4000);
      check('S10c 补充后列表就地刷新（2 条）', document.querySelectorAll('[data-testid="evolution-proposal-comment"]').length >= 2);

      // S11 「方向不对」→ 理由框：空理由被拦；填理由 → evolution_reject_proposal
      resetCalls();
      (document.querySelector('[data-testid="evolution-proposal-reject"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-reject-reason"]') !== null);
      check('S11a 点「方向不对」弹理由框', !!document.querySelector('[data-testid="evolution-proposal-reject-reason"]'));
      (document.querySelector('[data-testid="evolution-proposal-reject-ok"]') as HTMLElement | null)?.click();
      await sleep(150);
      const modalText = document.querySelector('.ant-modal')?.textContent ?? '';
      check('S11b 空理由被拦（不出 IPC、弹提示）', callsOf('evolution_reject_proposal').length === 0 && modalText.includes('请写一下理由'), { calls: callsOf('evolution_reject_proposal').length, modal: modalText.slice(0, 120) });
      const ta = document.querySelector('[data-testid="evolution-proposal-reject-reason"]') as HTMLTextAreaElement | null;
      if (ta) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(ta, '近期不做这块');
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      (document.querySelector('[data-testid="evolution-proposal-reject-ok"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_reject_proposal').length >= 1);
      const r = callsOf('evolution_reject_proposal')[0];
      check('S11c 填理由后 evolution_reject_proposal 参数=契约', r && r.args.workspaceId === 'ws-1' && r.args.proposalId === 'P-001' && r.args.reason === '近期不做这块', r?.args);
      await waitFor(() => (document.querySelector('[data-testid="evolution-proposal-row-P-001"]')?.textContent ?? '').includes('已拒绝'), 4000);
      check('S11d 拒绝后列表行状态=已拒绝', (document.querySelector('[data-testid="evolution-proposal-row-P-001"]')?.textContent ?? '').includes('已拒绝'));

      log(`RESULT pass=${pass} fail=${fail}`);
      document.title = 'DONE';
    })();
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter key={route} initialEntries={[route]}>
        <div style={cssVarsFrom('light') as React.CSSProperties} data-theme="light">
        <div style={{ height: 600 }}>
          <Routes>
            <Route path="/agent/evolution" element={<EvolutionPage />} />
            <Route path="/agent/evolution/:workspaceId" element={<EvolutionPage />} />
          </Routes>
        </div>
        <div style={{ height: 200, borderTop: '1px solid #ccc' }}>
          <SessionHarness />
        </div>
        </div>
      </MemoryRouter>
    </QueryClientProvider>
    </ConfigProvider>
  );
}

// S8 工作台列表过滤：挂载后查 DOM
setTimeout(() => {
  const t = document.querySelector('[data-testid="session-list-host"]')?.textContent ?? '';
  check('S8 会话列表剔除 [进化] 会话、保留正常会话', !t.includes('[进化]') && t.includes('正常会话'), t.slice(0, 200));
}, 2500);

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Harness />
  </StrictMode>,
);
