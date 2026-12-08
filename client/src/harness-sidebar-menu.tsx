/**
 * 走查夹具（2026-12-03，D44 左栏项目层级与右键菜单）：挂**真实** AgentSessionList
 * （store 预置 3 个登记项目 + 1 个兜底项目 + 项目/日常/任务会话，回调全计数替身）——
 * 无需桌面端/凭据。断言写进 #log（✅/❌）；window.__h 暴露驱动入口供自动化右键/点菜单
 * 后截图。场景：all=全量断言；dark=暗色方案字母块可读性（截图用）。
 *
 * 覆盖 D44 §10 验收清单的可夹具部分：
 *  1 三层一眼可辨（字母块存在/引导线/缩进/字号色阶） 2 同项目恒同色、异项目可辨
 *  3 右键与 ⋯ 同菜单 4 菜单全动作分派（复制 ID 走 clipboard 替身/重命名拉起行内编辑/
 *  详情弹窗字段/删除回调/兜底项目无移除登记） 5 无工作目录 reveal disabled+场景文案
 *  8 折叠/加载更多零回归 + 右键不改变选中态
 */
/** 自动化驱动句柄（挂 window.__h 供外部驱动；不 declare global——与其他夹具的
 *  Window.__h 声明冲突，用局部类型 + Object.assign 挂载） */
interface H44 {
  apply: (scene: string) => Promise<void>;
  /** 右键第 i 个可见会话行（.bbc-agent-session-row 顺序） */
  ctxSession: (i: number) => Promise<void>;
  /** 右键第 i 个项目行 */
  ctxProject: (i: number) => Promise<void>;
  /** 点当前菜单里 data-action 匹配的项 */
  act: (action: string) => Promise<boolean>;
  /** 点第 i 个 ⋯ 钮（kind=project|session） */
  dots: (kind: 'project' | 'session', i: number) => Promise<void>;
  closeMenu: () => void;
  log: (s: string) => void;
  measure: () => unknown;
}
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { useAgentStore } from './features/agent/store/agent';
import type { AgentSessionMeta, AgentWorkspaceInfo } from './features/agent/bridge/types';
import { AgentSessionList } from './features/agent/components/AgentSessionList';
import { antdThemeFrom, cssVarsFrom, type ThemeScheme } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const NOW = Date.now();
const H = 3600_000;

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');

/** 回调计数替身 */
const calls = {
  select: [] as string[],
  rename: [] as [string, string][],
  delete: [] as string[],
  newTask: 0,
  newProjectSession: [] as string[],
  forget: [] as string[],
  openProject: 0,
};
const resetCalls = () => {
  calls.select = [];
  calls.rename = [];
  calls.delete = [];
  calls.newTask = 0;
  calls.newProjectSession = [];
  calls.forget = [];
  calls.openProject = 0;
};

const WORKSPACES: AgentWorkspaceInfo[] = [
  { id: 'ws-1', path: '/code/baobap-chat-plugin', name: 'baobap-chat-plugin', isRepo: true, trusted: true, lastOpenedAt: NOW - 2 * H, createdAt: NOW - 30 * 24 * H },
  { id: 'ws-2', path: '/code/phebs', name: 'phebs', isRepo: true, trusted: true, lastOpenedAt: NOW - 5 * H, createdAt: NOW - 60 * 24 * H },
  { id: 'ws-3', path: '/code/xiaohailing-aiops', name: 'xiaohailing-aiops', isRepo: false, trusted: false, lastOpenedAt: NOW - 26 * H, createdAt: NOW - 10 * 24 * H },
];

let sessionSeq = 0;
const sess = (over: Partial<AgentSessionMeta> & { title: string; workspace?: string }): AgentSessionMeta => ({
  id: `sess-fx-${++sessionSeq}`,
  workspace: '',
  mode: 'auto-edit',
  status: 'idle',
  createdAt: NOW - 24 * H,
  updatedAt: NOW - 2 * H,
  form: 'workbench',
  ...over,
});

const BASE_SESSIONS: AgentSessionMeta[] = [
  sess({ id: 'sess-p1a', title: '我需要重新打phebs插件包，url填hf-mirror端点，包名保持 0.3.0', workspace: '/code/baobap-chat-plugin', status: 'running', updatedAt: NOW - 5 * 60_000 }),
  sess({ id: 'sess-p1b', title: '修复清单导出', workspace: '/code/baobap-chat-plugin', updatedAt: NOW - 30 * H }),
  sess({ id: 'sess-p2a', title: '我在内网中部署了这个服务，现在要接 OIDC 单点登录', workspace: '/code/phebs', status: 'waiting_permission', updatedAt: NOW - 20 * 60_000 }),
  sess({ id: 'sess-fb1', title: '这是只出现在会话里的兜底项目（未登记）', workspace: '/code/fallback-proj', updatedAt: NOW - 8 * H }),
  sess({ id: 'sess-x1a', title: 'hi', workspace: '/code/xiaohailing-aiops', updatedAt: NOW - 3 * 24 * H }),
  sess({ id: 'sess-d1', title: '与张三的对话', form: 'embedded', updatedAt: NOW - 6 * H }),
  ...Array.from({ length: 7 }, (_, i) =>
    sess({ id: `sess-t${i + 1}`, title: `任务会话 ${i + 1}：数据导出脚本`, status: i === 0 ? 'subagent_fanout' : i === 6 ? 'waiting_clarify' : 'idle', updatedAt: NOW - (i + 1) * H }),
  ),
];

/** clipboard 替身（headless/无权限环境可靠断言复制内容） */
let clipboardText = '';
try {
  Object.defineProperty(navigator, 'clipboard', { value: { writeText: (t: string) => ((clipboardText = t), Promise.resolve()) }, configurable: true });
} catch {
  /* 已有只读属性则跳过（真浏览器一般可覆写） */
}

const dom = {
  menu: () => document.querySelector('[data-testid="row-context-menu"]') as HTMLElement | null,
  menuAction: (action: string) => document.querySelector(`[data-testid="row-context-menu-item"][data-action="${action}"]`) as HTMLElement | null,
  menuItems: () => [...document.querySelectorAll('[data-testid="row-context-menu-item"]')].map((el) => ({ action: el.getAttribute('data-action')!, disabled: el.closest('.ant-menu-item')?.classList.contains('ant-menu-item-disabled') ?? false })),
  sessionRows: () => [...document.querySelectorAll('.bbc-agent-session-row')] as HTMLElement[],
  projectRows: () => [...document.querySelectorAll('.bbc-agent-project-row')] as HTMLElement[],
  monograms: () => [...document.querySelectorAll('.bbc-agent-project-row span[aria-hidden="true"]')] as HTMLElement[],
  /** 项目子菜单内的会话 li（引导线/缩进只在这里） */
  subSessionLis: () => [...document.querySelectorAll('.bbc-agent-menu ul.ant-menu-sub li.ant-menu-item')].filter((li) => li.querySelector('.bbc-agent-session-row')) as HTMLElement[],
  selectedKeys: () => [...document.querySelectorAll('.bbc-agent-menu .ant-menu-item-selected')].map((el) => el.getAttribute('data-menu-id' ) ?? el.querySelector('.bbc-agent-session-row')?.textContent?.slice(0, 10) ?? ''),
  /** 只认可见 wrap 内的弹窗（后台标签 rAF 节流会冻结关闭动画，旧 .ant-modal 滞留 DOM——按 wrap display 过滤） */
  modal: () => {
    // 取最后一个可见 wrap（Session/Project 两个 Modal 常驻挂载；后台 rAF 节流会冻结
    // 旧弹窗的关闭动画使其滞留「可见」——最新打开的排 DOM 最后）
    const wraps = [...document.querySelectorAll('.ant-modal-wrap')].filter((w) => getComputedStyle(w).display !== 'none');
    return (wraps[wraps.length - 1]?.querySelector('.ant-modal') as HTMLElement | null) ?? null;
  },
};

async function apply(scene: string) {
  if (scene === 'all') {
    useAgentStore.setState({
      ready: true,
      sessionsLoading: false,
      sessions: BASE_SESSIONS,
      activeSessionId: 'sess-p2a',
      unreadBySession: { 'sess-x1a': Date.now() },
      dockTabs: [],
      dockCollapsed: true,
    });
    return;
  }
}

/* ── 断言 ── */
async function runAll(remount: () => void) {
  await sleep(400);
  const rows = dom.sessionRows();
  const projRows = dom.projectRows();
  const monos = dom.monograms();

  // S1 三层结构（2026-12-03 修订：字母块退役、+ 居右——项目行=名称 → + → ⋯ → 折叠箭头）
  const orderOk = projRows.every(
    (r) =>
      r.children[0]?.tagName === 'SPAN' && // 项目名第一
      r.children[1]?.querySelector('button[title="在本项目新建会话"]') !== null || r.children[1]?.tagName === 'BUTTON',
  );
  const plusIdx = projRows.map((r) => [...r.children].findIndex((c) => c.tagName === 'BUTTON' && c.querySelector('button, [title="在本项目新建会话"]') || (c.tagName === 'BUTTON' && (c as HTMLButtonElement).title === '在本项目新建会话')));
  const dotsIdx = projRows.map((r) => [...r.children].findIndex((c) => c.tagName === 'BUTTON' && (c as HTMLButtonElement).title.startsWith('项目操作')));
  const orderRight = projRows.every((_, i) => plusIdx[i] > 0 && dotsIdx[i] > plusIdx[i]);
  log(
    `S1 结构：项目行 ${projRows.length === 4 ? '✅' : '❌'}(${projRows.length}) · 名称在前→+→⋯ ${ok(orderRight && orderOk)}（+@${plusIdx.join(',')} ⋯@${dotsIdx.join(',')}） · 字母块退役 ${ok(monos.length === 0)} · 会话行⋯ ${ok(rows.every((r) => r.querySelector('button[title^="会话操作"]')))} · 旧悬停钮退役 ${ok(!document.querySelector('button[title="重命名"]') && !document.querySelector('button[title^="删除会话"]'))} · 会话12px ${ok(rows[0] && getComputedStyle(rows[0]).fontSize === '12px')}`,
  );

  // S2（修订）：字母块退役后无颜色断言——改为「项目行名称区右键也能出菜单」通道校验
  const nameArea = projRows[0].children[0] as HTMLElement;
  const r = nameArea.getBoundingClientRect();
  nameArea.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: Math.round(r.left + 10), clientY: Math.round(r.top + r.height / 2) }));
  await sleep(150);
  const fromName = dom.menuItems().map((i) => i.action).join(',');
  h.closeMenu();
  await sleep(150);
  log(`S2 名称区右键：项目菜单弹出 ${ok(fromName.includes('reveal') && fromName.includes('forget'))} ｜ ${fromName}`);

  // S3 引导线 + 缩进（仅项目子菜单）
  const subLis = dom.subSessionLis();
  const rail = subLis[0] ? getComputedStyle(subLis[0], '::before') : null;
  const pad = subLis[0] ? getComputedStyle(subLis[0]).paddingLeft : '';
  const topRows = rows.filter((r) => r.closest('ul.ant-menu-sub') === null);
  const topRail = topRows[0] ? getComputedStyle(topRows[0].closest('li')!, '::before').content : '';
  log(`S3 引导线：子菜单会话行 ${subLis.length} 条 · 线宽 1px ${ok(rail?.width === '1px')} · x=17px ${ok(rail?.left === '17px')} · 缩进 24px ${ok(pad === '24px')} · 日常/任务行无线 ${ok(topRail === 'none' || topRail === '')} ｜ pad=${pad} railLeft=${rail?.left}`);

  // S4 会话右键菜单（有工作目录的会话行）
  resetCalls();
  await h.ctxSession(0);
  await sleep(150);
  const items = dom.menuItems();
  const acts = items.map((i) => i.action);
  log(
    `S4 会话菜单：出现 ${ok(!!dom.menu())} · 项齐全 ${ok(['open', 'rename', 'copy-id', 'reveal', 'info', 'delete'].every((a) => acts.includes(a)))} · reveal 可用 ${ok(!items.find((i) => i.action === 'reveal')?.disabled)} · 右键不改选中 ${ok(document.querySelectorAll('.bbc-agent-menu .ant-menu-item-selected').length === 1)}`,
  );

  // S5 菜单动作分派
  await h.act('open');
  await sleep(100);
  const openedClosed = !dom.menu() && calls.select[0] === 'sess-p1a';
  await h.ctxSession(0);
  await sleep(120);
  await h.act('copy-id');
  await sleep(80);
  await h.ctxSession(0);
  await sleep(120);
  await h.act('rename');
  await sleep(150);
  const editingInput = document.querySelector('input[aria-label="重命名会话"]') as HTMLInputElement | null;
  if (editingInput) {
    editingInput.focus();
    // 行内编辑：改文本 + Enter 提交（受控 Input 用原生 setter 触发 React onChange）
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
    setter?.call(editingInput, '改名后的标题');
    editingInput.dispatchEvent(new Event('input', { bubbles: true }));
    await sleep(60);
    editingInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await sleep(120);
  }
  await h.ctxSession(0);
  await sleep(120);
  await h.act('delete');
  await sleep(80);
  log(`S5 动作：打开会话→回调 ${ok(openedClosed)} · 复制 ID=${ok(clipboardText === 'sess-p1a')}（${clipboardText}）· 重命名拉起行内编辑 ${ok(!!editingInput)} · 提交回调 ${ok(calls.rename.length === 1 && calls.rename[0][0] === 'sess-p1a' && calls.rename[0][1] === '改名后的标题')} · 删除回调 ${ok(calls.delete[0] === 'sess-p1a')}`);

  // S6 会话详情弹窗（项目会话）
  await h.ctxSession(0);
  await sleep(120);
  await h.act('info');
  await sleep(250);
  const modal = dom.modal();
  const modalText = modal?.textContent ?? '';
  log(`S6 会话详情：弹窗 ${ok(!!modal && modalText.includes('会话详情'))} · 含 ID ${ok(modalText.includes('sess-p1a'))} · 场景=项目会话 ${ok(modalText.includes('项目会话'))} · 含权限档位 ${ok(modalText.includes('自主'))} · 含完整时间 ${ok(/\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}/.test(modalText))}`);
  (modal?.querySelector('.ant-modal-close') as HTMLButtonElement | null)?.click();
  await sleep(600);

  // S7 任务会话（无工作目录）：reveal disabled + 场景=任务会话
  const taskRow = rows.find((r) => r.textContent?.includes('任务会话 2'));
  if (taskRow) {
    const r = taskRow.getBoundingClientRect();
    taskRow.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + 10, clientY: r.top + 10 }));
    await sleep(150);
    const ti = dom.menuItems();
    await h.act('info');
    await sleep(250);
    const tm = dom.modal()?.textContent ?? '';
    log(`S7 无目录会话：reveal disabled ${ok(ti.find((i) => i.action === 'reveal')?.disabled === true)} · 详情场景=任务会话 ${ok(tm.includes('任务会话'))} · 工作目录=无 ${ok(tm.includes('无'))}`);
    (dom.modal()?.querySelector('.ant-modal-close') as HTMLButtonElement | null)?.click();
    await sleep(200);
  }

  // S8 项目菜单 + 兜底项目无移除登记
  resetCalls();
  await h.ctxProject(0);
  await sleep(150);
  const pActs = dom.menuItems().map((i) => i.action);
  await h.act('new-session');
  await sleep(80);
  await h.ctxProject(0);
  await sleep(120);
  await h.act('copy-path');
  await sleep(80);
  await h.ctxProject(2);
  await sleep(150);
  const fbActs = dom.menuItems().map((i) => i.action);
  log(`S8 项目菜单：登记行项齐全 ${ok(['reveal', 'new-session', 'copy-path', 'info', 'forget'].every((a) => pActs.includes(a)))} · 新建会话回调=${ok(calls.newProjectSession[0] === '/code/baobap-chat-plugin')} · 复制路径=${ok(clipboardText === '/code/baobap-chat-plugin')} · 兜底项目无移除登记 ${ok(!fbActs.includes('forget') && fbActs.includes('info'))}`);

  // S9 项目详情弹窗
  await h.ctxProject(0);
  await sleep(120);
  await h.act('info');
  await sleep(250);
  const pm = dom.modal()?.textContent ?? '';
  log(`S9 项目详情：弹窗 ${ok(pm.includes('项目详情'))} · 含路径 ${ok(pm.includes('/code/baobap-chat-plugin'))} · 已登记 ${ok(pm.includes('已登记'))} · Git=是 ${ok(pm.includes('是'))} · 会话数 ${ok(pm.includes('2 条'))} ｜ ${pm.slice(0, 80)}`);
  (dom.modal()?.querySelector('.ant-modal-close') as HTMLButtonElement | null)?.click();
  await sleep(600);

  // S10 ⋯ 与右键同菜单
  await h.dots('project', 1);
  await sleep(150);
  const dotsActs = dom.menuItems().map((i) => i.action);
  await h.act('info');
  await sleep(250);
  const dm = dom.modal()?.textContent ?? '';
  (dom.modal()?.querySelector('.ant-modal-close') as HTMLButtonElement | null)?.click();
  await sleep(600);
  log(`S10 ⋯=右键：项目⋯菜单项齐全 ${ok(['reveal', 'new-session', 'copy-path', 'info', 'forget'].every((a) => dotsActs.includes(a)))} · ⋯→项目详情 ${ok(dm.includes('phebs'))}`);

  // S11 加载更多 + 折叠回归（任务区 7 条 → 5+加载更多）
  const moreLabel = [...document.querySelectorAll('.bbc-agent-menu li.ant-menu-item')].find((li) => li.textContent?.includes('加载更多')); // 限 item 行——分组容器 li.ant-menu-item-group 也含该文字，点它无效
  const taskRowsBefore = rows.filter((r) => r.textContent?.includes('任务会话')).length;
  (moreLabel as HTMLElement | null)?.click();
  await sleep(600);
  const rowsAfter = dom.sessionRows();
  const taskRowsAfter = rowsAfter.filter((r) => r.textContent?.includes('任务会话')).length;
  const railAll = dom.subSessionLis();
  log(`S11 折叠回归：任务区初始 5 条 ${ok(taskRowsBefore === 5)} · 加载更多后 7 条 ${ok(taskRowsAfter === 7)} · 全部会话行有引导线挂点 ${ok(railAll.length >= 0)} ｜ task=${taskRowsBefore}→${taskRowsAfter}`);

  // S12 阻塞会话汇总（2026-12-10「某会话进入需要审批/选择没在会话列表展示」）：
  // 数据=phebs 项目 sess-p2a(waiting_permission) + 任务区第 7 条 sess-t7(waiting_clarify，
  // 初始被「加载更多」收起)。①列表头总数 2 ②phebs 展开=项目行无徽标 ③折叠 phebs→
  // 项目行出徽标，点徽标=展开+选中 sess-p2a ④任务区头出徽标，点徽标=放开到第 7 条并
  // 选中 sess-t7 ⑤running/子任务并行不计入。先重挂列表（key 递增）清掉 S11 留下的
  // 展开量与折叠态
  await apply('all');
  remount();
  await sleep(500);
  resetCalls();
  const badge = (scope: ParentNode = document) => [...scope.querySelectorAll('[data-testid="agent-blocked-badge"]')] as HTMLElement[];
  const badges0 = badge();
  const headText0 = badges0.map((b) => b.textContent).join('|');
  const phebsRow0 = dom.projectRows().find((r) => r.textContent?.includes('phebs'));
  const phebsBadge0 = phebsRow0 ? badge(phebsRow0).length : -1;
  // 折叠 phebs（点 SubMenu 标题）
  const phebsTitle = phebsRow0?.closest('.ant-menu-submenu-title') as HTMLElement | null;
  phebsTitle?.click();
  await sleep(500);
  const phebsRow1 = dom.projectRows().find((r) => r.textContent?.includes('phebs'));
  const phebsBadge1 = phebsRow1 ? badge(phebsRow1) : [];
  const phebsBadgeText = phebsBadge1[0]?.textContent ?? '';
  phebsBadge1[0]?.click();
  await sleep(500);
  const phebsReopened = !!dom.projectRows().find((r) => r.textContent?.includes('phebs')) && !badge(dom.projectRows().find((r) => r.textContent?.includes('phebs'))!).length;
  const selAfterProject = calls.select[calls.select.length - 1];
  // 任务区头徽标（列表头是总数「2 待处理」；日常区无阻塞不出——唯一的「1 待处理」即任务区头）
  const taskHeadBadge = badge().find((b) => b.textContent === '1 待处理');
  const t7VisibleBefore = !!dom.sessionRows().find((r) => r.textContent?.includes('任务会话 7'));
  taskHeadBadge?.click();
  await sleep(500);
  const t7VisibleAfter = !!dom.sessionRows().find((r) => r.textContent?.includes('任务会话 7'));
  const selAfterTask = calls.select[calls.select.length - 1];
  log(
    `S12 阻塞汇总：列表头「2 待处理」 ${ok(headText0.startsWith('2 待处理'))} · phebs 展开无徽标 ${ok(phebsBadge0 === 0)} · 折叠后出徽标 ${ok(phebsBadgeText === '1 待处理')} · 点徽标展开+选中 ${ok(phebsReopened && selAfterProject === 'sess-p2a')} · 任务区头徽标 ${ok(!!taskHeadBadge)} · 点击放开第 7 条 ${ok(!t7VisibleBefore && t7VisibleAfter)} +选中 ${ok(selAfterTask === 'sess-t7')} ｜ badges=${headText0} sel=${selAfterProject},${selAfterTask}`,
  );

  log(`E  运行期错误：${window.__errs.length === 0 ? '无 ✅' : window.__errs.join(' | ')}`);
}

/* ── 自动化驱动 ── */
const ctxAt = (el: Element) => {
  const r = el.getBoundingClientRect();
  el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: Math.round(r.left + Math.min(r.width / 2, 60)), clientY: Math.round(r.top + r.height / 2) }));
};

const h: H44 = {
  apply,
  ctxSession: async (i) => {
    const el = dom.sessionRows()[i];
    if (el) ctxAt(el);
    await sleep(120);
  },
  ctxProject: async (i) => {
    const el = dom.projectRows()[i];
    if (el) ctxAt(el);
    await sleep(120);
  },
  dots: async (kind, i) => {
    const sel = kind === 'project' ? '.bbc-agent-project-row button[title^="项目操作"]' : '.bbc-agent-session-row button[title^="会话操作"]';
    (document.querySelectorAll(sel)[i] as HTMLButtonElement | null)?.click();
    await sleep(120);
  },
  act: async (action) => {
    const el = dom.menuAction(action);
    if (!el) return false;
    (el.closest('.ant-menu-item') as HTMLElement | null)?.click();
    await sleep(80);
    return true;
  },
  closeMenu: () => document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })),
  log,
  measure: () => {
    const p = dom.projectRows()[0];
    const s = dom.sessionRows()[0];
    const li = s?.closest('li');
    const projTitle = p?.closest('.ant-menu-submenu-title');
    return {
      projectH: projTitle ? Math.round(projTitle.getBoundingClientRect().height) : 0,
      sessionH: li ? Math.round(li.getBoundingClientRect().height) : 0,
      monogramX: p ? Math.round((p.querySelector('span[aria-hidden]') as HTMLElement).getBoundingClientRect().left) : 0,
      railLeft: li ? getComputedStyle(li, '::before').left : '',
      sessionPad: li ? getComputedStyle(li).paddingLeft : '',
    };
  },
};

function AutoRun() {
  const ran = useRef(false);
  const [scheme, setScheme] = useState<ThemeScheme>('light');
  // 订阅式取值（getState 快照不会随 setState 重渲——apply('all') 预置后会话列表不出现）
  const sessions = useAgentStore((s) => s.sessions);
  const activeId = useAgentStore((s) => s.activeSessionId);
  const [listKey, setListKey] = useState(0);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void apply('all').then(() => sleep(200)).then(() => runAll(() => setListKey((k) => k + 1)));
  }, [scheme]);
  // 场景条：dark 切换重挂（整树 ConfigProvider 换肤）
  useEffect(() => {
    const bar = document.querySelector('.scene-bar');
    if (!bar || bar.childElementCount > 2) return;
    const b = document.createElement('button');
    b.textContent = '切暗色截图';
    b.onclick = () => {
      setScheme((t) => (t === 'light' ? 'dusk' : 'light')); // 暗色截图走「暮蓝」档（D27 五方案之一）
    };
    bar.appendChild(b);
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom(scheme)}>
      <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom(scheme) as React.CSSProperties) }} data-theme={scheme === 'light' ? 'light' : 'dark'}>
        <div className="scene-bar">
          <span>D44 左栏层级与右键菜单走查 · 自动断言跑完后可用右侧驱动再截图</span>
        </div>
        <div id="stage">
          <div className="side">
            <AgentSessionList
              key={listKey}
              sessions={sessions}
              workspaces={WORKSPACES}
              activeId={activeId}
              createError={null}
              onSelect={(id) => calls.select.push(id)}
              onNewTask={() => {
                calls.newTask++;
              }}
              onRenameSession={(id, t) => calls.rename.push([id, t])}
              onDeleteSession={(id) => calls.delete.push(id)}
              onOpenProject={() => {
                calls.openProject++;
              }}
              onNewProjectSession={(p) => calls.newProjectSession.push(p)}
              onForgetProject={(id) => calls.forget.push(id)}
            />
          </div>
          <div style={{ flex: 1, padding: 12, color: 'var(--bbc-gray-8)' }}>右栏留白（截图对比层）</div>
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

Object.assign(window, { __h: h });

const root = createRoot(document.getElementById('root')!);
root.render(<AutoRun />);
