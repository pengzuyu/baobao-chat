/**
 * 走查夹具：右坞 tab 条（antd editable-card）关闭钮可点性（2026-12-21 用户报修
 * 「tab 关闭按钮要让 title 显示全才能点击到，否则点不到」）。
 * 长标题 tab 在 400px / 280px / 760px 宽的坞里逐档铺开：量每个 tab 的宽度、标题是否
 * 截断、关闭钮矩形是否在 nav 可视区内、关闭钮中心点 elementFromPoint 是否命中它自己。
 * headless：--headless=new --disable-gpu --no-sandbox --allow-file-access-from-files
 *           --virtual-time-budget=15000 --dump-dom file://…/dock-tabs.html
 */
import { installFakeTauri, setFakeInvoke } from './harness-fake-tauri';

installFakeTauri();

import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import { AgentRightDock } from './features/agent/components/AgentRightDock';
import { useAgentStore } from './features/agent/store/agent';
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

const SID = 's1';
// 真机形态：子任务 tab 的 title=taskDigest（60 字）
const LONG = '仓库根：/Users/x/Documents/trae_projects/baobao-work。只调查、不改代码：定位子 agent 派发卡的渲染入口，列出 file:line';
const TITLES = [LONG, `A ${LONG.slice(0, 40)}`, `B ${LONG.slice(0, 50)}`, `C ${LONG.slice(0, 30)}`, '短标题', `D ${LONG.slice(0, 45)}`];

const sess: AgentSessionMeta = {
  id: SID,
  title: '会话',
  workspace: '',
  mode: 'auto-edit',
  status: 'idle',
  createdAt: NOW,
  updatedAt: NOW,
  form: 'workbench',
};
const RUNS: RunInfo[] = TITLES.map((_, i) => ({
  id: `r${i}`,
  sessionId: SID,
  rootSessionId: '',
  parentRunId: '',
  parentCallId: '',
  kind: 'probe',
  defRef: 'builtin.probe',
  status: 'done',
  etaHintMs: 0,
  etaActualMs: 1200,
  summary: '',
  createdAt: NOW - 5000,
  startedAt: NOW - 5000,
  endedAt: NOW - 1000,
}));

const qk = new QueryClient({ defaultOptions: { queries: { retry: false } } });

/** 场景：n 个子任务 tab、坞宽 width、激活第 active 个 */
const SCENES: Array<{ n: number; width: number; active: number }> = [
  { n: 1, width: 400, active: 0 },
  { n: 2, width: 400, active: 0 },
  { n: 2, width: 400, active: 1 },
  { n: 3, width: 400, active: 0 },
  { n: 4, width: 400, active: 0 },
  { n: 2, width: 280, active: 0 },
  { n: 3, width: 280, active: 0 },
  { n: 4, width: 760, active: 1 },
];

function applyScene(s: { n: number; width: number; active: number }) {
  useAgentStore.setState({
    sessions: [sess],
    activeSessionId: SID,
    dockTabs: TITLES.slice(0, s.n).map((title, i) => ({ type: 'subagent' as const, key: `subagent:r${i}`, sessionId: SID, runId: `r${i}`, title })),
    dockActiveBySession: { [SID]: `subagent:r${s.active}` },
    dockCollapsed: false,
  });
}

/** 关闭钮三态：命中区矩形、图标是否在 nav 可视区内、图标中心点 elementFromPoint 命中谁
 *  （可视判图标（svg）不判命中区：命中区外扩 4px，贴 nav 边缘时允许被裁掉外扩部分） */
function closeBtnState(tab: HTMLElement, navWrap: DOMRect | undefined) {
  const btn = tab.querySelector<HTMLElement>('.ant-tabs-tab-remove');
  const b = btn?.getBoundingClientRect();
  const icon = btn?.querySelector('svg')?.getBoundingClientRect() ?? b;
  if (!b || b.width === 0 || b.height === 0 || !icon) return { b: undefined as DOMRect | undefined, hit: 'no-btn' as const, visible: false };
  const visible = !!navWrap && icon.right <= navWrap.right + 0.5 && icon.left >= navWrap.left - 0.5 && icon.top >= navWrap.top - 6 && icon.bottom <= navWrap.bottom + 6;
  const el = visible ? document.elementFromPoint(icon.left + icon.width / 2, icon.top + icon.height / 2) : null;
  const hit = el ? (btn!.contains(el) ? 'SELF' : `${el.tagName.toLowerCase()}.${(el.className || '').toString().split(' ')[0]}`) : 'null';
  return { b, hit, visible };
}

function measure(dock: HTMLElement) {
  const navWrap = dock.querySelector('.ant-tabs-nav-wrap')?.getBoundingClientRect();
  const tabs = Array.from(dock.querySelectorAll<HTMLElement>('.ant-tabs-tab'));
  const more = [...dock.querySelectorAll<HTMLElement>('.ant-tabs-nav-operations')].find((el) => !el.classList.contains('ant-tabs-nav-operations-hidden'));
  const lines: string[] = [];
  lines.push(`  nav-wrap ${navWrap ? `${navWrap.left | 0}..${navWrap.right | 0}` : '-'}  tab 数 ${tabs.length}  「…」下拉 ${more ? '有' : '无'}`);
  for (const tab of tabs) {
    const r = tab.getBoundingClientRect();
    const labelSpan = tab.querySelector<HTMLElement>('.ant-tabs-tab-btn > span > span:not(.ant-tag)');
    const { b, hit, visible } = closeBtnState(tab, navWrap);
    const truncated = !!labelSpan && labelSpan.scrollWidth > labelSpan.clientWidth + 1;
    const active = tab.classList.contains('ant-tabs-tab-active');
    lines.push(
      `  ${tab.getAttribute('data-node-key')} ${active ? '[active]' : ''} tab ${r.left | 0}..${r.right | 0} w=${r.width | 0} 标题${truncated ? '截断' : '全显'}(label ${labelSpan?.clientWidth ?? '-'}px) 关闭钮 ${b ? `${b.left | 0}..${b.right | 0} w=${b.width | 0} h=${b.height | 0}` : '-'} 可视=${visible ? 'Y' : 'N'} 命中=${hit}`,
    );
  }
  return lines.join('\n');
}

async function run(setWidth: (w: number) => void) {
  await sleep(1000);
  log('—— 关闭钮可点性 ——');
  let allOk = true;
  let clipped = 0;
  /** 已到 80px 地板仍放不下 → rc-tabs 溢出下拉接管（antd 标准行为，不计失败） */
  let floorOverflow = 0;
  let truncatedTabs = 0;
  for (const s of SCENES) {
    applyScene(s);
    setWidth(s.width);
    await sleep(500);
    const dock = document.getElementById('dock')!;
    log(`${s.n} 个 tab · 坞宽 ${s.width} · 激活第 ${s.active + 1} 个:`);
    log(measure(dock));
    const navWrap = dock.querySelector('.ant-tabs-nav-wrap')?.getBoundingClientRect();
    for (const tab of dock.querySelectorAll<HTMLElement>('.ant-tabs-tab')) {
      const labelSpan = tab.querySelector<HTMLElement>('.ant-tabs-tab-btn > span > span:not(.ant-tag)');
      if (labelSpan && labelSpan.scrollWidth > labelSpan.clientWidth + 1) truncatedTabs++;
      const { hit, visible } = closeBtnState(tab, navWrap);
      if (hit === 'no-btn') continue;
      const atFloor = tab.getBoundingClientRect().width <= 81;
      if (!visible) {
        clipped++;
        if (atFloor) floorOverflow++;
      }
      if ((!visible && !atFloor) || (visible && hit !== 'SELF')) allOk = false;
    }
  }
  log(`${ok(allOk)} 关闭钮可视且中心点命中自己（未到地板被裁 ${clipped - floorOverflow} 个；到 80px 地板交溢出下拉 ${floorOverflow} 个；标题截断 ${truncatedTabs} 个）`);
  const errs = (window as unknown as { __errs: string[] }).__errs;
  log(errs.length ? `❌ 运行期报错 ${errs.length} 条: ${errs[0]}` : '✅ 运行期零报错');
  document.title = 'DONE';
}

function App() {
  const ran = useRef(false);
  const [width, setWidth] = useState(400);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    setFakeInvoke((cmd) => {
      if (cmd === 'plugin_list_local') return [];
      if (cmd === 'agent_runs_list') return { items: [] };
      throw new Error(`夹具未配置命令: ${cmd}`);
    });
    void run(setWidth);
  }, []);
  return (
    <QueryClientProvider client={qk}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <MemoryRouter initialEntries={['/']}>
          <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light', 'blue') as React.CSSProperties) }} data-theme="light">
            <div id="stage" style={{ padding: 8 }}>
              <div id="dock" style={{ width, height: 320, display: 'flex', flexDirection: 'column', border: '1px solid #ddd' }}>
                <AgentRightDock session={sess} runs={RUNS} />
              </div>
            </div>
            <pre id="log" style={{ flex: 1, overflow: 'auto', background: '#111', color: '#0f0', fontSize: 12, margin: 0, padding: '6px 12px' }} />
          </div>
        </MemoryRouter>
      </ConfigProvider>
    </QueryClientProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
