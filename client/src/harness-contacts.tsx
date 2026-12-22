/**
 * 走查夹具（2026-12-22，通讯录拖宽/全量翻页）：挂**真实** ContactsPage + fetch 桩
 * （/org/tree 两部门、/org/users 25 人分页返回：首页 20 条 + next_cursor，再 5 条）。
 * 回归用户报修两条：
 *   S1 初始：树把 25 人全渲染进来（翻页拉齐；服务端曾因 repo limit 归一只回 20 人）
 *   S2 按住分界把手-松开（不带位移的重渲）：展开态与用户行保持不变
 *      —— 受控 expandedKeys 里缺根 dept-root 时，任何重渲都会整棵树塌成「全公司」一行
 *   S3 拖宽 +40px：不发请求、不重挂、不塌、左栏变宽
 *   S4 拖窄 -30px：同上
 * 断言写进 #log（✅/❌），cdp-run.mjs 等「结果：」。
 */
declare global {
  interface Window {
    __errs: string[];
    __hc: { userCalls: () => number };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { ContactsPage } from './features/contacts/pages/ContactsPage';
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
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(20);
  return cond();
};

/* ── 伪服务端：25 人 / 两部门（含一子部门），/org/users 按 limit+cursor 翻页 ── */
const TREE = [
  {
    id: '1',
    parent_id: '0',
    name: '研发部',
    sort: 0,
    path: '/1/',
    children: [{ id: '2', parent_id: '1', name: '前端组', sort: 0, path: '/1/2/', children: [] }],
  },
  { id: '3', parent_id: '0', name: '测试部', sort: 1, path: '/3/', children: [] },
];
const USER_TOTAL = 25;
const USERS = Array.from({ length: USER_TOTAL }, (_, i) => {
  const n = i + 1;
  const dept = i < 10 ? { id: '1', path: '研发部' } : i < 18 ? { id: '2', path: '研发部/前端组' } : i < 24 ? { id: '3', path: '测试部' } : null;
  return {
    uid: `u-${String(n).padStart(2, '0')}`,
    employee_no: `e${String(n).padStart(2, '0')}`,
    display_name: `用户${n}`,
    org_path: dept ? dept.path : '',
    dept_id: dept ? dept.id : undefined,
    signature: '',
  };
});
let userCalls = 0;
const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  void init;
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  if (u.pathname.endsWith('/org/tree')) return envelope({ items: TREE });
  if (u.pathname.endsWith('/org/users')) {
    userCalls += 1;
    const limit = Number(u.searchParams.get('limit') ?? 20) || 20;
    const cursor = u.searchParams.get('cursor') ?? '';
    const start = cursor ? USERS.findIndex((x) => x.employee_no === cursor) + 1 : 0;
    const page = USERS.slice(start, start + limit);
    const next = start + limit < USERS.length ? page[page.length - 1]?.employee_no ?? '' : '';
    await sleep(120); // 让翻页可观测（真机也有网络耗时）
    return envelope({ items: page, next_cursor: next });
  }
  return envelope({});
}) as typeof window.fetch;

/** 树量测：展开分支数 / 用户行数 / 加载文案 */
const openCount = () => document.querySelectorAll('.ant-tree-switcher_open').length;
const userRowCount = () => document.querySelectorAll('[data-testid="contacts-user-row"]').length;
const hasLoading = () => (document.getElementById('root')?.textContent ?? '').includes('加载中');
const treeEl = () => document.querySelector('.ant-tree');
const paneWidth = () =>
  (document.querySelector('[data-testid="split-handle"]') as HTMLElement | null)?.previousElementSibling?.getBoundingClientRect()
    .width ?? 0;

/** 派发指针拖拽（React 委托在 root 容器：事件须冒泡；move/up 落在 document 上） */
async function dragHandle(dx: number) {
  const handle = document.querySelector('[data-testid="split-handle"]') as HTMLElement | null;
  if (!handle) throw new Error('分界把手不存在');
  const r = handle.getBoundingClientRect();
  const x0 = r.left + r.width / 2;
  const y0 = r.top + Math.min(120, r.height / 2);
  const opt = (x: number) => ({ clientX: x, clientY: y0, bubbles: true, cancelable: true, pointerId: 1, isPrimary: true, button: 0, buttons: 1 });
  handle.dispatchEvent(new PointerEvent('pointerdown', opt(x0)));
  const steps = 8;
  for (let i = 1; i <= steps; i += 1) {
    document.dispatchEvent(new PointerEvent('pointermove', opt(x0 + (dx * i) / steps)));
    await sleep(16);
  }
  document.dispatchEvent(new PointerEvent('pointerup', opt(x0 + dx)));
  await sleep(250);
}

async function runAll() {
  // S1 初始：翻页拉齐全量用户
  const ready = await until(() => userRowCount() > 0, 8000);
  await sleep(800); // 等第二次翻页落地
  const rows0 = userRowCount();
  const opened0 = openCount();
  const tree0 = treeEl();
  const calls0 = userCalls;
  log(`S1 初始：树渲染 ${ok(ready && rows0 === USER_TOTAL)} 用户行=${rows0}/${USER_TOTAL} · 展开分支=${opened0} · /org/users 调用=${calls0}`);

  // S2 按住-松开不移动（只触发一次重渲）：树不得塌
  await dragHandle(0);
  const rows2 = userRowCount();
  const opened2 = openCount();
  log(
    `S2 按住-松开：展开态保持 ${ok(opened2 === opened0 && opened0 > 0)}（${opened0}→${opened2}）· 用户行 ${rows2}/${USER_TOTAL} ${ok(rows2 === USER_TOTAL)}`,
  );

  // S3 拖宽 +40px
  const w0 = paneWidth();
  await dragHandle(40);
  const rows3 = userRowCount();
  const opened3 = openCount();
  const calls3 = userCalls;
  log(
    `S3 拖宽 +40px：请求不重发 ${ok(calls3 === calls0)}（calls ${calls0}→${calls3}）· 树不重挂 ${ok(treeEl() === tree0)} · ` +
      `无加载文案 ${ok(!hasLoading())} · 展开态不变 ${ok(opened3 === opened0)}（${opened0}→${opened3}）· 用户行 ${rows3}/${USER_TOTAL} ${ok(rows3 === USER_TOTAL)} · 左栏宽 ${Math.round(w0)}→${Math.round(paneWidth())} ${ok(paneWidth() > w0)}`,
  );

  // S4 拖窄 -30px
  await dragHandle(-30);
  const rows4 = userRowCount();
  const opened4 = openCount();
  log(
    `S4 拖窄 -30px：请求不重发 ${ok(userCalls === calls3)}（calls ${calls3}→${userCalls}）· 展开态不变 ${ok(opened4 === opened0)}（${opened0}→${opened4}）· 用户行 ${rows4}/${USER_TOTAL} ${ok(rows4 === USER_TOTAL)}`,
  );

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
  log('结果：完成');
}

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    window.__hc = { userCalls: () => userCalls };
    void sleep(300).then(() => runAll().catch((e) => log(`runAll 异常：${String(e)}`)));
  }, []);
  const queryClient = useRef(new QueryClient({ defaultOptions: { queries: { retry: false } } })).current;
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter initialEntries={['/contacts']}>
            <Routes>
              <Route path="/contacts" element={<ContactsPage />} />
            </Routes>
          </MemoryRouter>
        </QueryClientProvider>
        <pre id="log" style={{ maxHeight: 260, overflow: 'auto' }} />
      </div>
    </ConfigProvider>
  );
}

const root = createRoot(document.getElementById('root')!);
root.render(<AutoRun />);
