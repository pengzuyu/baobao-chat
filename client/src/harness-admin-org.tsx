/**
 * 走查夹具（组织用户页交互重做）：挂**真实** OrgDirectoryPage + fetch 桩。
 *   S1 初始：组织树渲染（部门 + 用户叶子），右栏=全公司用户表
 *   S2 点部门：右栏切成员表 + 面包屑出部门链 + 添加成员按钮（旧「输入用户 ID」已退役）
 *   S3 点用户叶子：右栏切用户详情面板（非表格），显姓名/工号/所属组织/角色
 *   S4 拖用户到另一部门：pointerdown/move/up → POST /admin/org/users/{uid}/dept {dept_id}；
 *      树里用户叶子换到目标部门下 + 详情所属组织同步
 *   S5 拖用户到「全公司」根：dept_id=0（移出组织）
 *   S6 全公司表点姓名 → 用户详情面板
 *   S7 添加成员弹窗：搜索选人 → 提交 → POST /admin/org/depts/{id}/members (is_primary)
 *   S8 树行操作钮默认不出，hover 才出
 */
declare global {
  interface Window {
    __errs: string[];
    __ha: { moveCalls: Array<{ uid: string; dept_id: number }>; attachCalls: Array<{ deptId: string; body: Record<string, unknown> }> };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { OrgDirectoryPage } from './features/admin/pages/OrgDirectoryPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const t0 = performance.now();
const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `[${Math.round(performance.now() - t0)}ms] ${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
// headless 页面定时器被节流到秒级：改 rAF 轮询（不依赖 setTimeout，夹具才跑得快）
const sleep = (ms: number) =>
  new Promise<void>((res) => {
    const start = performance.now();
    const tick = () => (performance.now() - start >= ms ? res() : requestAnimationFrame(tick));
    requestAnimationFrame(tick);
  });
const ok = (c: boolean) => (c ? '✅' : '❌');
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(20);
  return cond();
};

/* ── 伪服务端：3 部门（研发部→前端组、测试部）+ 4 用户（1 个未分组） ── */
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
interface DirUser {
  uid: string;
  employee_no: string;
  display_name: string;
  org_path: string;
  dept_id?: string;
}
const DIR: DirUser[] = [
  { uid: 'u-01', employee_no: 'e01', display_name: '张三', org_path: '研发部', dept_id: '1' },
  { uid: 'u-02', employee_no: 'e02', display_name: '李四', org_path: '研发部/前端组', dept_id: '2' },
  { uid: 'u-03', employee_no: 'e03', display_name: '王五', org_path: '测试部', dept_id: '3' },
  { uid: 'u-04', employee_no: 'e04', display_name: '赵六', org_path: '' },
];
const moveCalls: Array<{ uid: string; dept_id: number }> = [];
const attachCalls: Array<{ deptId: string; body: Record<string, unknown> }> = [];

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
const adminRow = (u: DirUser) => ({
  id: u.uid,
  employee_no: u.employee_no,
  display_name: u.display_name,
  email: `${u.employee_no}@bbc.io`,
  status: 1,
  scopes: [],
  roles: [{ role_id: '1', role_name: '管理员' }],
});
window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  const path = u.pathname;
  const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
  // 换部门（拖拽）
  const move = path.match(/\/admin\/org\/users\/([^/]+)\/dept$/);
  if (move) {
    const uid = decodeURIComponent(move[1]);
    const deptId = Number(body.dept_id ?? 0);
    moveCalls.push({ uid, dept_id: deptId });
    const row = DIR.find((x) => x.uid === uid);
    if (row) {
      if (deptId === 0) {
        delete row.dept_id;
        row.org_path = '';
      } else {
        row.dept_id = String(deptId);
        row.org_path = deptId === 1 ? '研发部' : deptId === 2 ? '研发部/前端组' : '测试部';
      }
    }
    return envelope({ ok: true });
  }
  // 成员表 / 添加成员
  const members = path.match(/\/admin\/org\/depts\/([^/]+)\/members$/);
  if (members) {
    const deptId = decodeURIComponent(members[1]);
    if ((init?.method ?? 'GET') === 'GET') {
      const items = DIR.filter((x) => x.dept_id === deptId).map((x) => ({
        user_id: x.uid,
        name: x.display_name,
        employee_no: x.employee_no,
        email: `${x.employee_no}@bbc.io`,
        status: 1,
        is_primary: true,
      }));
      return envelope({ items });
    }
    attachCalls.push({ deptId, body });
    const row = DIR.find((x) => x.uid === String(body.user_id ?? ''));
    if (row && body.is_primary) row.dept_id = deptId;
    return envelope({ ok: true });
  }
  if (path.endsWith('/admin/org/tree')) return envelope({ items: TREE });
  if (path.endsWith('/org/users')) return envelope({ items: DIR, next_cursor: '' });
  if (path.endsWith('/admin/users')) {
    const kw = (u.searchParams.get('keyword') ?? '').toLowerCase();
    const items = DIR.map(adminRow).filter((x) => !kw || x.employee_no.toLowerCase().includes(kw) || x.display_name.includes(kw));
    return envelope({ items, has_more: false, next_cursor: '' });
  }
  return envelope({ items: [] });
}) as typeof window.fetch;

const $ = <T extends Element = HTMLElement>(sel: string) => document.querySelector(sel) as T | null;
const $$ = (sel: string) => Array.from(document.querySelectorAll(sel)) as HTMLElement[];
const treeRowOrder = () => $$('.ant-tree-treenode').map((r) => r.textContent ?? '');
const idxOfRow = (needle: string) => treeRowOrder().findIndex((t) => t.includes(needle));
const userLeaf = (uid: string) => $(`[data-testid="dir-node-user"][data-org-user="${uid}"]`);

/** 指针拖拽：pointerdown 在用户叶子 → move 超阈值 → 落到目标行 → up */
const pe = (el: Element, type: string, x: number, y: number) =>
  el.dispatchEvent(new PointerEvent(type, { clientX: x, clientY: y, bubbles: true, cancelable: true, pointerId: 1, isPrimary: true, button: 0, buttons: 1 }));
async function dragUserTo(uid: string, targetSel: string) {
  const src = userLeaf(uid);
  const tg = $(targetSel);
  if (!src || !tg) throw new Error(`drag src=${!!src} target=${!!tg}`);
  const sr = src.getBoundingClientRect();
  const tr = tg.getBoundingClientRect();
  const x0 = sr.left + 12;
  const y0 = sr.top + sr.height / 2;
  const x1 = tr.left + 12;
  const y1 = tr.top + tr.height / 2;
  // 真实交互靠 pointer capture（事件回目标到源叶子）；合成事件捕获失败，move/up 直接派发到树容器
  const pane = $('[data-testid="org-tree-pane"]')!;
  pe(src, 'pointerdown', x0, y0);
  pe(pane, 'pointermove', x0 + 8, y0); // 超 4px 阈值进拖动态
  await sleep(60);
  pe(pane, 'pointermove', x1, y1);
  // 进拖动态/落点高亮各要等一帧才反映到 DOM（headless 帧率极低）：
  // 等到幽灵出现且文案不再是「拖到组织上松手」再读
  await until(() => {
    const t = $('[data-testid="dir-drag-ghost"]')?.textContent ?? '';
    return t !== '' && !t.includes('拖到组织上松手');
  }, 5000);
  const ghostShown = !!$('[data-testid="dir-drag-ghost"]');
  const ghostText = $('[data-testid="dir-drag-ghost"]')?.textContent ?? '';
  pe(pane, 'pointerup', x1, y1);
  await sleep(600);
  return { ghostShown, ghostText };
}

async function runAll() {
  // S1
  await until(() => !!$('[data-testid="admin-users-table"]') && $$('[data-testid="dir-node-user"]').length === 4, 45000);
  const rows1 = $$('[data-testid="admin-users-table"] tbody tr').length;
  log(`S1 初始：树用户叶子 ${$$('[data-testid="dir-node-user"]').length}/4 ${ok($$('[data-testid="dir-node-user"]').length === 4)} · 右栏=全公司用户表 ${ok(!!$('[data-testid="admin-users-table"]'))}（${rows1} 行）· 面包屑全公司 ${ok(($('[data-testid="dir-breadcrumb"]')?.textContent ?? '').includes('全公司'))}`);

  // S2 点部门（研发部）
  const devRow = $('[data-org-drop="1"]');
  devRow?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await until(() => $$('[data-testid="dir-members-table"] tbody tr').length === 1, 8000);
  const mrows = $$('[data-testid="dir-members-table"] tbody tr').length;
  const crumb2 = $('[data-testid="dir-breadcrumb"]')?.textContent ?? '';
  log(
    `S2 点研发部：成员表 ${ok(!!$('[data-testid="dir-members-table"]'))}（${mrows}/1 行）${ok(mrows === 1)} · 用户表已卸 ${ok(!$('[data-testid="admin-users-table"]'))} · ` +
      `面包屑含研发部 ${ok(crumb2.includes('研发部'))} · 添加成员钮 ${ok(!!$('[data-testid="dir-add-member"]'))} · 旧 UID 输入框已退役 ${ok(!$('[data-testid="dir-attach-uid"]'))}`,
  );

  // S3 点用户叶子（张三）
  userLeaf('u-01')?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await until(() => !!$('[data-testid="dir-user-detail"]'), 8000);
  await until(() => !!$('[data-testid="user-detail-role-tag"]'), 5000); // 等详情查询落地（角色 Tag）
  const detail3 = $('[data-testid="dir-user-detail"]')?.textContent ?? '';
  log(
    `S3 点用户张三：详情面板 ${ok(!!$('[data-testid="dir-user-detail"]'))} · 无表格 ${ok(!$('[data-testid="dir-members-table"]') && !$('[data-testid="admin-users-table"]'))} · ` +
      `含姓名/工号/组织 ${ok(detail3.includes('张三') && detail3.includes('e01') && detail3.includes('研发部'))} · 角色 Tag ${ok(!!$('[data-testid="user-detail-role-tag"]'))} · ` +
      `面包屑末项=张三 ${ok(($('[data-testid="dir-breadcrumb"]')?.textContent ?? '').trim().endsWith('张三'))}`,
  );

  // S4 拖张三（研发部）到测试部
  const g4 = await dragUserTo('u-01', '[data-org-drop="3"]');
  const ghost4 = g4.ghostShown;
  const move4 = moveCalls[moveCalls.length - 1];
  const det4 = $('[data-testid="dir-user-detail"]')?.textContent ?? '';
  const order4 = treeRowOrder();
  log(
    `S4 拖到测试部：幽灵出现过 ${ok(ghost4)} · 松开后幽灵消失 ${ok(!$('[data-testid="dir-drag-ghost"]'))} · 请求 dept ${ok(move4?.uid === 'u-01' && move4?.dept_id === 3)}（${JSON.stringify(move4)}）· ` +
      `树里换到测试部下 ${ok(idxOfRow('张三') > idxOfRow('测试部') && idxOfRow('张三') < idxOfRow('赵六'))}（序：${order4.map((t) => t.slice(0, 6)).join('|')}）· ` +
      `详情所属组织同步 ${ok(det4.includes('测试部') && !det4.includes('研发部'))}`,
  );

  // S5 拖张三到「全公司」根 = 移出组织（dept_id 0）
  await sleep(600);
  const g5 = await dragUserTo('u-01', '[data-org-drop="all"]');
  const move5 = moveCalls[moveCalls.length - 1];
  await until(() => ($('[data-testid="dir-user-detail"]')?.textContent ?? '').includes('未挂组织'), 6000);
  const det5 = $('[data-testid="dir-user-detail"]')?.textContent ?? '';
  log(
    `S5 拖到全公司=移出：幽灵文案含移出 ${ok(g5.ghostText.includes('移出组织'))}（${g5.ghostText}）· 请求 dept_id=0 ${ok(move5?.uid === 'u-01' && move5?.dept_id === 0)}（${JSON.stringify(move5)}）· ` +
      `详情所属组织=未挂组织 ${ok(det5.includes('未挂组织'))} · 树叶子仍在 ${ok(!!userLeaf('u-01'))}`,
  );

  // S6 点全公司 → 用户表；点姓名 → 详情
  await sleep(1200); // 让拖拽后的 click 抑制定时器走完（headless 帧率极低）
  $('[data-testid="dir-node-all"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await until(() => $$('[data-testid="user-row-name"]').length === 4, 12000);
  const names = $$('[data-testid="user-row-name"]');
  names[1]?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await until(() => ($('[data-testid="dir-user-detail"]')?.textContent ?? '').includes('李四'), 8000);
  const det6 = $('[data-testid="dir-user-detail"]')?.textContent ?? '';
  log(`S6 表内点姓名进详情：${ok(!!$('[data-testid="dir-user-detail"]'))} · 显示 ${ok(det6.includes('李四') && det6.includes('e02'))}`);

  // S7 部门 → 添加成员弹窗：搜索选人提交
  $('[data-org-drop="1"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await until(() => !!$('[data-testid="dir-add-member"]'), 8000);
  $('[data-testid="dir-add-member"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  const modalRealRows = () => $$('[data-testid="dir-add-member-modal"] tbody tr').filter((tr) => !tr.classList.contains('ant-table-placeholder'));
  await until(() => !!$('[data-testid="dir-add-member-modal"]') && modalRealRows().length === 4, 12000);
  const modalRows = modalRealRows();
  const beforeSubmitDisabled = ($('[data-testid="dir-add-member-submit"]') as HTMLButtonElement | null)?.disabled ?? true;
  // 选最后一行（赵六 u-04，未分组）
  modalRows[modalRows.length - 1]?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await sleep(150);
  $('[data-testid="dir-add-member-submit"]')?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
  await until(() => attachCalls.length > 0, 8000);
  const modalClosed = await until(() => !$('[data-testid="dir-add-member-modal"]'), 8000);
  await until(() => $$('[data-testid="dir-members-table"] tbody tr').filter((tr) => !tr.classList.contains('ant-table-placeholder')).length === 1, 8000);
  const att = attachCalls[attachCalls.length - 1];
  const m7 = $$('[data-testid="dir-members-table"] tbody tr').filter((tr) => !tr.classList.contains('ant-table-placeholder')).length;
  const m7text = $('[data-testid="dir-members-table"] tbody')?.textContent ?? '';
  log(
    `S7 添加成员：弹窗行 ${modalRows.length}/4 ${ok(modalRows.length === 4)} · 未选时提交禁用 ${ok(beforeSubmitDisabled)} · ` +
      `提交到研发部 uid=${String(att?.body.user_id ?? '')} ${ok(att?.deptId === '1' && att?.body.user_id === 'u-04')} · 默认设为主部门 ${ok(att?.body.is_primary === true)} · ` +
      `弹窗关闭 ${ok(modalClosed && !$('[data-testid="dir-add-member-modal"]'))} · 成员表刷新为赵六（${m7} 行）${ok(m7 === 1 && m7text.includes('赵六'))}`,
  );

  // S8 树行操作钮 hover 才出（当前选中=研发部，测试部无操作钮；mouseenter 后出现）
  const q3 = () => $('[data-org-drop="3"]')?.querySelectorAll('button').length ?? -1;
  const idle3 = q3();
  // React 的 onMouseEnter/Leave 由 mouseover/mouseout 合成（直接派发 mouseenter 不触发）
  $('[data-org-drop="3"]')?.dispatchEvent(new MouseEvent('mouseover', { bubbles: true, relatedTarget: document.body }));
  await until(() => q3() === 3, 3000);
  const hov3 = q3();
  $('[data-org-drop="3"]')?.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: document.body }));
  await until(() => q3() === 0, 3000);
  const left3 = q3();
  log(`S8 行内操作钮 hover 显隐：默认无 ${ok(idle3 === 0)}（${idle3}）· hover 出现 ${ok(hov3 === 3)}（${hov3}）· 移出消失 ${ok(left3 === 0)}（${left3}）`);

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
  log('结果：完成');
  document.title = 'DONE';
}

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    window.__ha = { moveCalls, attachCalls };
    window.setTimeout(() => {
      if (document.title !== 'DONE') {
        log('⏰ 看门狗：流程未走完');
        document.title = 'DONE';
      }
    }, 110000);
    void sleep(300).then(() => runAll().catch((e) => log(`runAll 异常：${String(e)}`)));
  }, []);
  const queryClient = useRef(new QueryClient({ defaultOptions: { queries: { retry: false } } })).current;
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <QueryClientProvider client={queryClient}>
          <MemoryRouter initialEntries={['/admin/org']}>
            <Routes>
              <Route path="/admin/org" element={<OrgDirectoryPage />} />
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
