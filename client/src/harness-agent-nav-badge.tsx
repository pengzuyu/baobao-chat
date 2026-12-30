/**
 * 走查夹具（D62 2026-12-30，一级导航 Agent 项待处理角标 + 在跑呼吸点）：挂**真实** MainLayout
 * （初始路由 /im——正是报修场景「用户在消息页聊天，agent 有需要我处理的却感知不到」），
 * harness-fake-tauri 桩 session_list / evolution_list；window.fetch 空壳。
 * 断言写进 #log（✅/❌）：
 *   S1 红色合计角标：阻塞会话 2（waiting_permission + waiting_clarify）+ 进化需要决定 3
 *      （待定夺 1 + 提案 1 + 事项等你决定 1）= 5——挂载即拉（MainLayout 兜 init/loadList）
 *   S2 在跑呼吸点：可见运行（任务 + 事项会话）点亮图标右下主色点；project-lead 后台轮
 *      不点亮（selectRunningCount=2，lead 排除——反断言）
 *   S3 只剩 project-lead 在跑 → 呼吸点消失（静默口径）
 *   S4 处理掉一个阻塞会话 → 角标 5→4 实时
 *   S5 任务栏/dock 应用角标不含 agent 待处理（口径不动：win_set_badge 恒 IM+通知=0）
 * 跑法：node out/build-harness.mjs src/harness-agent-nav-badge.tsx out/harness-agent-nav-badge.js &&
 *       node out/cdp-run-nofreeze.mjs "$PWD/out/harness-agent-nav-badge.html" 90
 */
import './harness-fake-tauri';
import { setFakeInvoke, callsOf } from './harness-fake-tauri';

import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { MainLayout } from './app/MainLayout';
import { useAgentStore, selectRunningCount } from './features/agent/store/agent';
import { useAuthStore } from './features/auth/store/auth';
import type { AuthUser } from './features/auth/api/auth';
import type { AgentSessionMeta } from './features/agent/bridge/types';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(50);
  return cond();
};
const ok = (c: boolean) => (c ? '✅' : '❌');

/* ── 数据：会话五条（阻塞 2 / 可见在跑 2 / project-lead 在跑 1）+ 进化一个项目 ── */
const NOW = Date.now();
const meta = (id: string, status: AgentSessionMeta['status'], origin?: string, form?: 'embedded' | 'workbench'): AgentSessionMeta => ({
  id,
  title: `会话 ${id}`,
  workspace: '/tmp/p',
  mode: 'auto-edit',
  status,
  form,
  origin,
  createdAt: NOW - 1000,
  updatedAt: NOW,
});
let SESSIONS: AgentSessionMeta[] = [
  meta('sess-wp', 'waiting_permission', undefined, 'workbench'),
  meta('sess-wc', 'waiting_clarify', undefined, 'embedded'),
  meta('sess-run', 'running', undefined, 'workbench'),
  meta('sess-issue', 'running', 'project-issue', 'workbench'),
  meta('sess-lead', 'running', 'project-lead', 'workbench'),
];
const EVO_PROJECT = {
  workspaceId: 'ws-1', workspacePath: '/p/alpha', name: 'Alpha', vision: '', tendency: 3,
  mode: 'auto-edit' as const, model: null, scope: { externalResearch: false, sessionHistory: true },
  status: 'sleeping' as const, enabled: true, initializedAt: NOW - 86_400_000,
  nextWakeup: null, lastRound: null, noActionStreak: 0, activeRoundId: null, activeSessionId: null,
  attention: { pendingDecisions: 1, finalProposals: 1 },
  // D62：事项等你决定并入「需要决定」合计
  issueStats: { processing: 0, judging: 0, waiting: 1 },
  createdAt: NOW - 86_400_000, updatedAt: NOW,
};
setFakeInvoke((cmd) => {
  if (cmd === 'session_list') return Promise.resolve({ items: SESSIONS });
  if (cmd === 'evolution_list') return Promise.resolve({ projects: [EVO_PROJECT] });
  if (cmd === 'workspace_list') return Promise.resolve({ workspaces: [] });
  // viewRegistry 严格版：直接返回数组本体（{} 会让 buildViewRegistry 迭代报错）
  if (cmd === 'plugin_list_local') return Promise.resolve([]);
  return Promise.resolve({});
});

/* ── 探针 ── */
const agentBadge = (): string | null => {
  // rc-menu 的 data-menu-id 带 uuid 前缀，用后缀匹配 /agent 项
  const li = document.querySelector('li[data-menu-id$="-/agent"]');
  return li?.querySelector('.ant-badge-count')?.textContent ?? null;
};
const runningDot = () => !!document.querySelector('[data-testid="agent-nav-running-dot"]');

async function runAll() {
  const me: AuthUser = { uid: 'u-me', name: '走查员', perms: [] };
  useAuthStore.setState({ user: me, token: 'harness-token' });

  // S1 红色合计角标 = 阻塞 2 + 进化需要决定 3 = 5（挂载即拉：IM 页也有数据）
  const s1 = await until(() => agentBadge() === '5');
  log(`S1 合计角标：阻塞 2 + 进化需要决定 3 = 5 ${ok(s1)}（实际=${agentBadge()}）`);

  // S2 在跑呼吸点：可见运行（任务+事项）点亮；lead 不点亮（selectRunningCount=2）
  const s2 = runningDot();
  const runningN = selectRunningCount(useAgentStore.getState());
  log(`S2 在跑呼吸点：点亮 ${ok(s2)} · selectRunningCount=2（lead 排除） ${ok(runningN === 2)}（实际=${runningN}）`);

  // S3 只剩 project-lead 在跑 → 呼吸点消失（后台轮刻意静默）
  useAgentStore.setState({
    sessions: [SESSIONS[0], SESSIONS[1], { ...SESSIONS[4] }],
  });
  SESSIONS = [SESSIONS[0], SESSIONS[1], SESSIONS[4]];
  const s3 = await until(() => !runningDot());
  log(`S3 只剩 lead 在跑：呼吸点消失 ${ok(s3)}`);

  // S4 处理掉一个阻塞会话（waiting_clarify → idle）→ 角标 5→4 实时
  useAgentStore.setState({
    sessions: [{ ...SESSIONS[0] }, { ...SESSIONS[1], status: 'idle' as const }, { ...SESSIONS[2] }],
  });
  const s4 = await until(() => agentBadge() === '4');
  log(`S4 阻塞会话解决：角标 5→4 ${ok(s4)}（实际=${agentBadge()}）`);

  // S5 应用角标口径不动：agent 待处理不进任务栏/dock 角标（IM 未读 0 + 通知 0 → 恒 0，
  // 此时 Agent 项红色角标=4 形成对照）
  const appBadge = callsOf('win_set_badge').map((c) => (c.args as { count?: number }).count ?? 0);
  const s5 = appBadge.length > 0 && appBadge.every((n) => n === 0);
  log(`S5 任务栏角标不含 agent 待处理（IM+通知=0 恒 0，Agent 项=${agentBadge()}） ${ok(s5)}（序列=[${appBadge.join(',')}]）`);

  log(`E  运行期错误：${(window as unknown as { __errs: string[] }).__errs?.length === 0 ? '无 ✅' : (window as unknown as { __errs: string[] }).__errs?.join(' | ')}`);
  log('RESULT done');
  document.title = 'DONE';
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void sleep(400).then(runAll);
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter initialEntries={['/im']}>
            <Routes>
              <Route element={<MainLayout />}>
                <Route path="/im" element={<div style={{ padding: 24 }}>消息页占位（走查：人在 IM，Agent 角标也该亮）</div>} />
                <Route path="/agent" element={<div style={{ padding: 24 }}>Agent 工作台占位</div>} />
              </Route>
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
