/**
 * 走查夹具（2026-12-28「会话清理推荐」）：挂**真实** SessionCleanupCard，桥的
 * sessionStorage / cleanupSessions 换替身（内存表），store 预置 7 条会话：
 *   - s-old（40 天，4MB）/ s-mid（20 天，2MB）/ s-recent（10 天，1MB）/
 *     s-fresh（1 天）/ s-run（40 天但 running）/ s-issue（40 天，origin=project-issue）
 *     / s-ended（60 天，ended，空会话 0 字节）
 * 断言：
 *   C1 默认 14 天：候选 = 超过 14 天未活动的用户会话（s-ended/s-old/s-mid 三条，最久在前）
 *   C2 运行中会话与项目进化内部会话（origin）永不进候选
 *   C3 切 7 天 → 4 条（多 s-recent）；切 30 天 → 2 条（s-ended/s-old）
 *   C4 默认全选；取消一行 → 已选数/字节同步；全选勾回
 *   C5 确认弹窗：取消不删；确认后调 cleanupSessions（带 3 个 id）→ 会话从 store 消失、
 *      toast 出「已清理 3 个会话，本地数据库 … → …」、重扫后候选为空
 * 断言写进 #log（✅/❌），末尾打「结果：」供 cdp-run.mjs 收尾。
 */
declare global {
  interface Window {
    __errs: string[];
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { getAgentBridge } from './features/agent/bridge';
import type { AgentSessionMeta, SessionCleanupResult, SessionStorageItem } from './features/agent/bridge/types';
import { useAgentStore } from './features/agent/store/agent';
import { SessionCleanupCard } from './features/agent/components/SessionCleanupCard';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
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
const until = async (cond: () => boolean, ms = 6000) => {
  const t0 = performance.now();
  while (!cond()) {
    if (performance.now() - t0 > ms) return false;
    await sleep(40);
  }
  return true;
};

const NOW = Date.now();
const DAY = 86_400_000;
const MB = 1024 * 1024;

const mkSess = (id: string, title: string, ageDays: number, extra: Partial<AgentSessionMeta> = {}): AgentSessionMeta => ({
  id,
  title,
  workspace: '',
  mode: 'auto-edit',
  status: 'idle',
  form: 'workbench',
  createdAt: NOW - ageDays * DAY,
  updatedAt: NOW - ageDays * DAY,
  ...extra,
});

const SEED: AgentSessionMeta[] = [
  mkSess('s-old', '很久以前查过的目录结构', 40, { workspace: '/code/phebs' }),
  mkSess('s-mid', '上上周修的那个构建错误', 20),
  mkSess('s-recent', '10 天前问的一个问题', 10),
  mkSess('s-fresh', '昨天聊的', 1),
  mkSess('s-run', '正在跑的会话（不该进推荐）', 40, { status: 'running' }),
  mkSess('s-issue', '[事项] I-001 项目进化内部会话', 40, { origin: 'project-issue' }),
  mkSess('s-ended', '已结束的旧会话（空会话）', 60, { status: 'ended' }),
];

const STORAGE: SessionStorageItem[] = [
  { id: 's-old', events: 120, bytes: 4 * MB },
  { id: 's-mid', events: 60, bytes: 2 * MB },
  { id: 's-recent', events: 30, bytes: 1 * MB },
  { id: 's-fresh', events: 8, bytes: MB / 2 },
  { id: 's-run', events: 4, bytes: 100 * 1024 },
  { id: 's-issue', events: 999, bytes: 50 * MB },
  { id: 's-ended', events: 0, bytes: 0 },
];

let storageItems: SessionStorageItem[] = [...STORAGE];
const cleanupCalls: string[][] = [];
const bridge = getAgentBridge();
bridge.sessionStorage = async () => storageItems;
bridge.cleanupSessions = async (ids: string[]): Promise<SessionCleanupResult> => {
  cleanupCalls.push(ids);
  storageItems = storageItems.filter((it) => !ids.includes(it.id));
  return { deleted: [...ids], failed: [], vacuum: { beforeBytes: 125 * MB, afterBytes: 121 * MB } };
};

const rows = () => [...document.querySelectorAll<HTMLElement>('[data-testid="cleanup-row"]')];
const rowIds = () => rows().map((r) => r.dataset.id ?? '');
const seg = (text: string) => [...document.querySelectorAll<HTMLElement>('.ant-segmented-item')].find((el) => el.textContent?.trim() === text);
const btnByText = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => (b.textContent ?? '').includes(text));
const cardText = () => document.querySelector('[data-testid="session-cleanup-card"]')?.textContent ?? '';

async function runAll() {
  // C1 默认 14 天：三条候选，最久在前
  await until(() => rows().length > 0);
  const ids14 = rowIds();
  log(
    `C1 默认 14 天候选 ${ok(JSON.stringify(ids14) === JSON.stringify(['s-ended', 's-old', 's-mid']))} ｜ ${JSON.stringify(ids14)}`,
  );

  // C2 运行中（s-run）与进化内部会话（s-issue）不在候选里
  log(`C2 运行中/进化内部会话被排除 ${ok(!ids14.includes('s-run') && !ids14.includes('s-issue'))}`);

  // C3 切阈值
  seg('7 天')?.click();
  await until(() => rows().length === 4);
  const ids7 = rowIds();
  log(`C3a 切 7 天 → 4 条（含 s-recent） ${ok(ids7.length === 4 && ids7.includes('s-recent'))} ｜ ${JSON.stringify(ids7)}`);
  seg('30 天')?.click();
  await until(() => rows().length === 2);
  const ids30 = rowIds();
  log(`C3b 切 30 天 → 2 条（s-ended/s-old） ${ok(JSON.stringify(ids30) === JSON.stringify(['s-ended', 's-old']))} ｜ ${JSON.stringify(ids30)}`);
  seg('14 天')?.click();
  await until(() => rows().length === 3);

  // C4 默认全选 → 取消一行 → 全选勾回
  const sel0 = cardText().includes('已选 3 个');
  const firstCb = rows()[0]?.querySelector<HTMLInputElement>('input[type="checkbox"]');
  firstCb?.click();
  const sel1 = await until(() => cardText().includes('已选 2 个'));
  log(`C4 默认全选 ${ok(sel0)} · 取消一行后已选 2 ${ok(sel1)}`);
  rows()[0]?.querySelector<HTMLInputElement>('input[type="checkbox"]')?.click();
  await until(() => cardText().includes('已选 3 个'));

  // C5 确认弹窗：先取消（不删）再确认
  btnByText('删除所选')?.click();
  const modalUp = await until(() => !!document.querySelector('.ant-modal-confirm'));
  const modalTitle = document.querySelector('.ant-modal-confirm-title')?.textContent ?? '';
  btnByText('取 消')?.click();
  btnByText('取消')?.click();
  await until(() => !document.querySelector('.ant-modal-confirm'));
  log(`C5a 弹窗出现且取消不删 ${ok(modalUp && modalTitle.includes('删除这 3 个会话') && cleanupCalls.length === 0)} ｜ title=${modalTitle}`);

  btnByText('删除所选')?.click();
  await until(() => !!document.querySelector('.ant-modal-confirm'));
  const okBtn = document.querySelector<HTMLButtonElement>('.ant-modal-confirm-btns .ant-btn-dangerous');
  okBtn?.click();
  const done = await until(() => cleanupCalls.length === 1 && useAgentStore.getState().sessions.length === 4);
  const callIds = cleanupCalls[0] ?? [];
  const toastShown = await until(() => (document.querySelector('.ant-message')?.textContent ?? '').includes('已清理'), 4000);
  const toast = document.querySelector('.ant-message')?.textContent ?? '';
  await until(() => rows().length === 0);
  log(
    `C5b 确认后清理 ${ok(done && JSON.stringify([...callIds].sort()) === JSON.stringify(['s-ended', 's-mid', 's-old']))} · store 剩 4 条 ${ok(useAgentStore.getState().sessions.length === 4)} · toast ${ok(toastShown && toast.includes('已清理 3 个会话') && toast.includes('125 MB → 121 MB'))} ｜ toast=${toast}`,
  );
  const emptyHint = cardText().includes('没有超过 14 天未活动的会话');
  log(`C5c 重扫后候选为空 ${ok(rows().length === 0 && emptyHint)}`);

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
  log(`结果：${window.__errs.length === 0 ? 'ALL PASS' : 'FAIL'}`);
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

useAgentStore.setState({
  ready: true,
  sessionsLoading: false,
  sessions: SEED,
});

const root = createRoot(document.getElementById('root')!);
root.render(
  <MemoryRouter initialEntries={['/agent/settings']}>
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ padding: 16, maxWidth: 760, ...(cssVarsFrom('light') as React.CSSProperties) }}>
        <SessionCleanupCard />
      </div>
    </ConfigProvider>
    <AutoRun />
  </MemoryRouter>,
);
