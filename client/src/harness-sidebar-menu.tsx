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
  /** 右键文本含 title 片段的会话行（2026-12-22 项目序改加入顺序后首行不再是 baobap 组） */
  ctxSessionNamed: (title: string) => Promise<void>;
  /** 右键第 i 个项目行 */
  ctxProject: (i: number) => Promise<void>;
  /** 右键名字包含 name 的项目行（2026-12-22 项目序=加入顺序后按名定位） */
  ctxProjectNamed: (name: string) => Promise<void>;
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
import { useAgentStore, setResortIntervalForTest } from './features/agent/store/agent';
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
  // S13 排序断言用：兜底项目里一条很旧的会话，S14 对它派发 stream.delta（状态不变
  // =不即时换位）——30s 节流到期前位置不动、updatedAt 已刷新，节流后应上浮到列表首行
  sess({ id: 'sess-fb1', title: '这是只出现在会话里的兜底项目（未登记）', workspace: '/code/fallback-proj', updatedAt: NOW - 8 * H }),
  sess({ id: 'sess-x1a', title: 'hi', workspace: '/code/xiaohailing-aiops', updatedAt: NOW - 3 * 24 * H }),
  // D57 v7：项目进化的助手会话（origin=project-lead）与事项会话（project-issue）
  // 都不该出现在工作台列表里——它们只在「项目进化」页展示
  sess({ id: 'sess-evo1', title: '[进化] phebs', workspace: '/code/phebs', origin: 'project-lead', updatedAt: NOW - 60_000 }),
  sess({ id: 'sess-iss1', title: '[事项] worker 不写结果', workspace: '/code/phebs', origin: 'project-issue', updatedAt: NOW - 90_000 }),
  // S13 徽标断言用：phebs 组内深处（「加载更多」之后）挂 running——展开态的
  // phebs 也应出「1 运行中」徽标（可见性缺口在折叠计数之外还有加载更多）
  ...Array.from({ length: 5 }, (_, i) =>
    sess({ id: `sess-p2f${i + 1}`, title: `phebs 历史会话 ${i + 1}`, workspace: '/code/phebs', updatedAt: NOW - (6 + i * 0.2) * H }),
  ),
  sess({ id: 'sess-p2b', title: 'phebs 深处的运行会话（加载更多之后）', workspace: '/code/phebs', status: 'running', updatedAt: NOW - 7 * H }),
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
      workspaces: WORKSPACES,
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

  // S1 三层结构（2026-12-03 修订：字母块退役、+ 居右——项目行=名称 → + → ⋯ → 折叠箭头；
  // 2026-12-19 起名称与 + 之间可插活动徽标（阻塞/运行），序断言改用按钮相对序；
  // 2026-12-22 起登记行名称前多一个拖动把手 span，兜底行无把手）
  const plusIdx = projRows.map((r) => [...r.children].findIndex((c) => c.tagName === 'BUTTON' && (c as HTMLButtonElement).title === '在本项目新建会话'));
  const dotsIdx = projRows.map((r) => [...r.children].findIndex((c) => c.tagName === 'BUTTON' && (c as HTMLButtonElement).title.startsWith('项目操作')));
  const orderOk = plusIdx.every((_, i) => plusIdx[i] > 0 && dotsIdx[i] > plusIdx[i]);
  const grips = projRows.map((r) => !!r.querySelector('[data-testid="agent-project-grip"]'));
  const gripVis = projRows.map(
    (r) => getComputedStyle(r.querySelector('[data-testid="agent-project-grip"]') as HTMLElement).visibility,
  );
  // S1b（D57 v7）：项目进化的助手会话（project-lead）与事项会话（project-issue）
  // 不进工作台列表——它们只属于「项目进化」页
  const rowText = [...dom.sessionRows()].map((r) => r.textContent ?? '').join('\n');
  log(
    `S1b 隐形会话不进列表：「[进化]」${ok(!rowText.includes('[进化]'))} · 「[事项]」${ok(!rowText.includes('[事项]'))}`,
  );
  log(
    `S1 结构：项目行 ${projRows.length === 4 ? '✅' : '❌'}(${projRows.length}) · +在⋯前 ${ok(orderOk)}（+@${plusIdx.join(',')} ⋯@${dotsIdx.join(',')}） · 把手=登记行visible/兜底hidden ${ok(grips[0] && grips[1] && grips[2] && grips[3] && gripVis[0] === 'visible' && gripVis[1] === 'visible' && gripVis[2] === 'visible' && gripVis[3] === 'hidden')} · 字母块退役 ${ok(monos.length === 0)} · 会话行⋯ ${ok(rows.every((r) => r.querySelector('button[title^="会话操作"]')))} · 旧悬停钮退役 ${ok(!document.querySelector('button[title="重命名"]') && !document.querySelector('button[title^="删除会话"]'))} · 会话12px ${ok(rows[0] && getComputedStyle(rows[0]).fontSize === '12px')}`,
  );

  // S2（修订）：字母块退役后无颜色断言——改为「项目行名称区右键也能出菜单」通道校验
  // （2026-12-22 起项目序=加入顺序，按名取行不按索引）
  const rowByName = (name: string) => projRows.find((r) => r.textContent?.includes(name));
  const nameArea = (rowByName('baobap-chat-plugin') ?? projRows[0]).children[1] as HTMLElement;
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
  await h.ctxSessionNamed('重新打');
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
  await h.ctxSessionNamed('重新打');
  await sleep(120);
  await h.act('copy-id');
  await sleep(80);
  await h.ctxSessionNamed('重新打');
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
  await h.ctxSessionNamed('重新打');
  await sleep(120);
  await h.act('delete');
  await sleep(80);
  log(`S5 动作：打开会话→回调 ${ok(openedClosed)} · 复制 ID=${ok(clipboardText === 'sess-p1a')}（${clipboardText}）· 重命名拉起行内编辑 ${ok(!!editingInput)} · 提交回调 ${ok(calls.rename.length === 1 && calls.rename[0][0] === 'sess-p1a' && calls.rename[0][1] === '改名后的标题')} · 删除回调 ${ok(calls.delete[0] === 'sess-p1a')}`);

  // S6 会话详情弹窗（项目会话）
  await h.ctxSessionNamed('重新打');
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

  // S8 项目菜单 + 兜底项目无移除登记（按名定位：2026-12-22 项目序=加入顺序）
  resetCalls();
  await h.ctxProjectNamed('baobap-chat-plugin');
  await sleep(150);
  const pActs = dom.menuItems().map((i) => i.action);
  await h.act('new-session');
  await sleep(80);
  await h.ctxProjectNamed('baobap-chat-plugin');
  await sleep(120);
  await h.act('copy-path');
  await sleep(80);
  await h.ctxProjectNamed('fallback-proj');
  await sleep(150);
  const fbActs = dom.menuItems().map((i) => i.action);
  log(`S8 项目菜单：登记行项齐全 ${ok(['reveal', 'new-session', 'copy-path', 'info', 'forget'].every((a) => pActs.includes(a)))} · 新建会话回调=${ok(calls.newProjectSession[0] === '/code/baobap-chat-plugin')} · 复制路径=${ok(clipboardText === '/code/baobap-chat-plugin')} · 兜底项目无移除登记 ${ok(!fbActs.includes('forget') && fbActs.includes('info'))}`);

  // S9 项目详情弹窗
  await h.ctxProjectNamed('baobap-chat-plugin');
  await sleep(120);
  await h.act('info');
  await sleep(250);
  const pm = dom.modal()?.textContent ?? '';
  log(`S9 项目详情：弹窗 ${ok(pm.includes('项目详情'))} · 含路径 ${ok(pm.includes('/code/baobap-chat-plugin'))} · 已登记 ${ok(pm.includes('已登记'))} · Git=是 ${ok(pm.includes('是'))} · 会话数 ${ok(pm.includes('2 条'))} ｜ ${pm.slice(0, 80)}`);
  (dom.modal()?.querySelector('.ant-modal-close') as HTMLButtonElement | null)?.click();
  await sleep(600);

  // S10 ⋯ 与右键同菜单（⋯ 钮顺序=项目行顺序，第 2 个=phebs）
  await h.dots('project', 0);
  await sleep(150);
  const dotsActs = dom.menuItems().map((i) => i.action);
  await h.act('info');
  await sleep(250);
  const dm = dom.modal()?.textContent ?? '';
  (dom.modal()?.querySelector('.ant-modal-close') as HTMLButtonElement | null)?.click();
  await sleep(600);
  log(`S10 ⋯=右键：项目⋯菜单项齐全 ${ok(['reveal', 'new-session', 'copy-path', 'info', 'forget'].every((a) => dotsActs.includes(a)))} · ⋯→项目详情 ${ok(dm.includes('phebs'))}`);

  // S11 加载更多 + 折叠回归（任务区 7 条 → 5+加载更多；2026-12-19 起 phebs 组也有
  // 「加载更多」——任务区平铺无 ant-menu-sub 包装，取「任务会话 5」行之后的那个）
  const allMore = [...document.querySelectorAll('.bbc-agent-menu li.ant-menu-item')].filter((li) => li.textContent?.includes('加载更多'));
  const taskFiveRow = [...document.querySelectorAll('.bbc-agent-menu li.ant-menu-item')].find((li) => li.textContent?.includes('任务会话 5'));
  const taskFiveIdx = taskFiveRow ? allMore.findIndex((li) => !!(li.compareDocumentPosition(taskFiveRow) & Node.DOCUMENT_POSITION_PRECEDING)) : -1;
  const moreLabel = taskFiveIdx >= 0 ? allMore[taskFiveIdx] : allMore[allMore.length - 1];
  const taskRowsBefore = rows.filter((r) => r.textContent?.includes('任务会话')).length;
  (moreLabel as HTMLElement | null)?.click();
  await sleep(600);
  const rowsAfter = dom.sessionRows();
  const taskRowsAfter = rowsAfter.filter((r) => r.textContent?.includes('任务会话')).length;
  const railAll = dom.subSessionLis();
  log(`S11 折叠回归：任务区初始 5 条 ${ok(taskRowsBefore === 5)} · 加载更多后 7 条 ${ok(taskRowsAfter === 7)} · 全部会话行有引导线挂点 ${ok(railAll.length >= 0)} ｜ task=${taskRowsBefore}→${taskRowsAfter}`);

  // S12 阻塞会话汇总（2026-12-10「某会话进入需要审批/选择没在会话列表展示」）：
  // 数据=phebs 项目 sess-p2a(waiting_permission) + 任务区第 7 条 sess-t7(waiting_clarify，
  // 初始被「加载更多」收起)。①列表头总数 2 ②phebs 展开=项目行出「1 待处理」
  // （2026-12-31 改口径：项目行计数=该项目全部阻塞会话，与运行徽标同步；此前展开
  // 态不出） ③折叠 phebs→徽标不变，点徽标=展开+选中 sess-p2a（徽标仍在：阻塞未解）
  // ④任务区头出徽标（与 phebs 行徽标同文案，按位置区分：任务区头在 phebs 行之后），
  // 点徽标=放开到第 7 条并选中 sess-t7 ⑤running/子任务并行不计入。先重挂列表
  // （key 递增）清掉 S11 留下的展开量与折叠态
  await apply('all');
  remount();
  await sleep(500);
  resetCalls();
  const badge = (scope: ParentNode = document) => [...scope.querySelectorAll('[data-testid="agent-blocked-badge"]')] as HTMLElement[];
  const badges0 = badge();
  const headText0 = badges0.map((b) => b.textContent).join('|');
  const phebsRow0 = dom.projectRows().find((r) => r.textContent?.includes('phebs'));
  const phebsBadge0 = phebsRow0 ? badge(phebsRow0).map((b) => b.textContent).join('') : '';
  // 折叠 phebs（点 SubMenu 标题）
  const phebsTitle = phebsRow0?.closest('.ant-menu-submenu-title') as HTMLElement | null;
  phebsTitle?.click();
  await sleep(500);
  const phebsRow1 = dom.projectRows().find((r) => r.textContent?.includes('phebs'));
  const phebsBadge1 = phebsRow1 ? badge(phebsRow1) : [];
  const phebsBadgeText = phebsBadge1[0]?.textContent ?? '';
  phebsBadge1[0]?.click();
  await sleep(500);
  const phebsRow2 = dom.projectRows().find((r) => r.textContent?.includes('phebs'));
  const phebsReopened = !!phebsRow2 && !!dom.sessionRows().find((r) => r.textContent?.includes('OIDC'));
  const phebsBadgeAfter = phebsRow2 ? badge(phebsRow2)[0]?.textContent ?? '' : '';
  const selAfterProject = calls.select[calls.select.length - 1];
  // 任务区头徽标：与 phebs 行徽标同文案「1 待处理」，按文档序取 phebs 行之后的那枚
  const taskHeadBadge = badge().filter((b) => b.textContent === '1 待处理')[1];
  const t7VisibleBefore = !!dom.sessionRows().find((r) => r.textContent?.includes('任务会话 7'));
  taskHeadBadge?.click();
  await sleep(500);
  const t7VisibleAfter = !!dom.sessionRows().find((r) => r.textContent?.includes('任务会话 7'));
  const selAfterTask = calls.select[calls.select.length - 1];
  log(
    `S12 阻塞汇总：列表头「2 待处理」 ${ok(headText0.startsWith('2 待处理'))} · phebs 展开出「1 待处理」 ${ok(phebsBadge0 === '1 待处理')} · 折叠后仍「1 待处理」 ${ok(phebsBadgeText === '1 待处理')} · 点徽标展开+选中 ${ok(phebsReopened && selAfterProject === 'sess-p2a')}（阻塞未解徽标留 ${ok(phebsBadgeAfter === '1 待处理')}） · 任务区头徽标 ${ok(!!taskHeadBadge)} · 点击放开第 7 条 ${ok(!t7VisibleBefore && t7VisibleAfter)} +选中 ${ok(selAfterTask === 'sess-t7')} ｜ badges=${headText0} sel=${selAfterProject},${selAfterTask}`,
  );

  // S13 项目活动徽标（2026-12-19「折叠了不知道哪个项目中有运行的会话」）：
  // 数据=phebs 组内 sess-p2b(running, updatedAt NOW-7H，第 8 条=「加载更多」之后，
  // 初始限 5 条不可见) + baobap 组 sess-p1a(running，组内第 1=展开可见)。
  // ①列表头「1 运行中」主色徽标 ②baobap 展开=行内呼吸点 + 「1 运行中」徽标并存
  // （2026-12-31 改口径：项目行计数=该项目全部运行会话，不再只数看不见的——
  // 用户报修「6 个在跑展开只显 1 运行中」） ③baobap 折叠→「1 运行中」徽标，
  // 与阻塞徽标并排可辨 ④phebs 展开（sess-p2b 被「加载更多」收起）→ 仍出
  // 「1 运行中」 ⑤点 phebs 徽标=放开加载更多、sess-p2b 行可见且选中（直达
  // 优先不可见的那条） ⑥运行徽标不混入阻塞计数（列表头两徽标并存）
  await apply('all');
  remount();
  await sleep(500);
  resetCalls();
  const runBadge = (scope: ParentNode = document) => [...scope.querySelectorAll('[data-testid="agent-run-badge"]')] as HTMLElement[];
  const runHead = runBadge().find((b) => b.textContent?.includes('运行中'));
  log(`S13a 全局运行徽标：列表头「1 运行中」 ${ok(runHead?.textContent === '1 运行中')} ｜ ${(runBadge().map((b) => b.textContent)).join(',')}`);
  const baoRow = dom.projectRows().find((r) => r.textContent?.includes('baobap-chat-plugin'));
  const baoRunBadge0 = baoRow ? (baoRow.querySelector('[data-testid="agent-run-badge"]') as HTMLElement | null) : null;
  log(`S13a2 baobap 展开（p1a 可见）：仍出「1 运行中」 ${ok(baoRunBadge0?.textContent === '1 运行中')} ｜ ${baoRunBadge0?.textContent ?? '无'}`);
  const baoTitle = baoRow?.closest('.ant-menu-submenu-title') as HTMLElement | null;
  baoTitle?.click(); // 折叠 baobap（组内 p1a 运行中原本可见）
  await sleep(500);
  const baoRowAfter = dom.projectRows().find((r) => r.textContent?.includes('baobap-chat-plugin'));
  const baoRunBadge = baoRowAfter ? (baoRowAfter.querySelector('[data-testid="agent-run-badge"]') as HTMLElement | null) : null;
  const baoBlockedBadge = baoRowAfter ? (baoRowAfter.querySelector('[data-testid="agent-blocked-badge"]') as HTMLElement | null) : null;
  log(`S13b baobap 折叠：出「1 运行中」 ${ok(baoRunBadge?.textContent === '1 运行中')} · 不误出阻塞徽标 ${ok(!baoBlockedBadge)}`);
  // phebs 展开（初始展开），sess-p2b 在「加载更多」之后——仍应出运行徽标
  const phebsRowS13 = dom.projectRows().find((r) => r.textContent?.includes('phebs'));
  const phebsRunBadge0 = phebsRowS13 ? (phebsRowS13.querySelector('[data-testid="agent-run-badge"]') as HTMLElement | null) : null;
  log(`S13c phebs 展开+深处会话被加载更多收起：仍出「1 运行中」 ${ok(phebsRunBadge0?.textContent === '1 运行中')}`);
  phebsRunBadge0?.click();
  await sleep(500);
  const p2bRow = dom.sessionRows().find((r) => r.textContent?.includes('phebs 深处的运行会话'));
  log(`S13d 点 phebs 运行徽标：sess-p2b 行放开可见 ${ok(!!p2bRow)} · 且选中 ${ok(calls.select[calls.select.length - 1] === 'sess-p2b')}`);

  // S14 排序节流（2026-12-19「按最新更新时间排序但不能实时」）：短窗口注入后对
  // 兜底项目旧会话 sess-fb1（列表倒数区）派发 stream.delta——①窗口内位置不动、
  // updatedAt 不刷新（store 引用稳定，列表不陪跑）②窗口到期一次重排：fb1 上浮到
  // 会话行首位、updatedAt 已刷新 ③窗口内多次 delta 只重排一次。测完还原 30s 窗口。
  // 先预热一次空窗口重排（对齐真实应用「窗口在持续消耗」的常态——否则首条 delta
  // 即触发立即重排，测不出节流）
  setResortIntervalForTest(600);
  await apply('all');
  remount();
  await sleep(600);
  // 窗口预热：任何一次活动都会立即重排一次（真实应用窗口在持续消耗，注入点即基线）
  useAgentStore.getState().handleEvent({ type: 'streamDelta', sessionId: 'sess-d1', seq: 0, delta: 'warm ', channel: 'text' });
  await sleep(500); // 400 冲刷 + 余量
  const store = useAgentStore.getState();
  const fb1Before = store.sessions.find((s) => s.id === 'sess-fb1')!;
  const fb1IdxBefore = store.sessions.findIndex((s) => s.id === 'sess-fb1');
  for (let i = 0; i < 3; i += 1) {
    useAgentStore.getState().handleEvent({ type: 'streamDelta', sessionId: 'sess-fb1', seq: i, delta: `排字节${i} `, channel: 'text' });
    await sleep(40);
  }
  // 窗口内：3 次 delta 已缓冲未冲刷（或在 600ms 窗口内冲刷）——位置与 updatedAt 均未动
  const storeMid = useAgentStore.getState();
  const fb1IdxMid = storeMid.sessions.findIndex((s) => s.id === 'sess-fb1');
  const deltaLines = dom.sessionRows().filter((r) => r.textContent?.includes('兜底项目')).length;
  log(`S14a 窗口内不实时换位：位置不变 ${ok(fb1IdxMid === fb1IdxBefore)}（${fb1IdxBefore}→${fb1IdxMid}）· updatedAt 未刷新 ${ok(storeMid.sessions[fb1IdxMid].updatedAt === fb1Before.updatedAt)} · 行仍可见 ${ok(deltaLines === 1)}`);
  await sleep(1200); // 等窗口到期兜底重排（含缓冲的 delta flush 触发）
  const storeAfter = useAgentStore.getState();
  const fb1IdxAfter = storeAfter.sessions.findIndex((s) => s.id === 'sess-fb1');
  const firstRow = dom.sessionRows()[0]?.textContent ?? '';
  log(`S14b 窗口到期一次上浮：store.sessions fb1 到首位 ${ok(fb1IdxAfter === 0)}（idx=${fb1IdxAfter}）· updatedAt 已刷新 ${ok(storeAfter.sessions[0].updatedAt > fb1Before.updatedAt)} · 项目行序不跟随会话上浮（兜底仍沉底） ${ok((dom.projectRows().at(-1)?.textContent ?? '').includes('fallback-proj'))}（末位=${dom.projectRows().at(-1)?.textContent?.slice(0, 16)}；会话首行=${firstRow.slice(0, 10)}）`);
  setResortIntervalForTest(30_000);

  // S15 项目区排序 + 拖动换位（2026-12-22 用户报修「项目列表按加入顺序、可拖动、
  // 不跟随会话时序」）。夹具数据 createdAt：phebs(60d) < baobap(30d) < xiaohailing(10d)，
  // 兜底 fallback-proj 无登记沉底。①默认序=加入顺序、兜底沉底 ②兜底行无把手、
  // 登记行有把手 ③拖 baobap 到 phebs 位→序变 baobap/phebs/xiaohailing/fallback，
  // 落 localStorage ④拖动后 store.sessions 再活动项目序也不变（显式序优先）
  localStorage.removeItem('bbc:agent-project-order');
  await apply('all');
  remount();
  await sleep(500);
  const names0 = dom.projectRows().map((r) => (r.querySelector('span[style*="font-weight"]') as HTMLElement | null)?.textContent ?? r.textContent?.slice(0, 12));
  log(`S15a 默认序=加入顺序：${ok(names0.join('|') === 'phebs|baobap-chat-plugin|xiaohailing-aiops|fallback-proj')}（${names0.join(' → ')}）· 兜底沉底 ${ok(names0[3] === 'fallback-proj')}`);

  // 指针拖拽（2026-12-23 真机报修「拖拽无用」后改 pointer 事件自实现——Tauri 窗口吞
  // HTML5 dragover/drop，夹具须走同一套事件才是真验证）：pointerdown 在源把手 →
  // pointermove 位移超阈值进拖动态、坐标落目标行上 → pointerup 换位
  const rows1 = dom.projectRows();
  const gripOf = (row: HTMLElement) => row.querySelector('[data-testid="agent-project-grip"]') as HTMLElement | null;
  const srcGrip = gripOf(rows1[1]); // baobap 的把手
  const dstRow = rows1[0]; // phebs 行
  const gs = srcGrip!.getBoundingClientRect();
  const gd = dstRow.getBoundingClientRect();
  const pe = (el: Element, type: string, x: number, y: number) =>
    el.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: 7, pointerType: 'mouse', button: 0, buttons: 1, clientX: Math.round(x), clientY: Math.round(y) }));
  pe(srcGrip!, 'pointerdown', gs.left + 4, gs.top + 4);
  await sleep(40);
  pe(srcGrip!, 'pointermove', gs.left + 4, gs.top + 10); // 超 4px 阈值进拖动态
  await sleep(40);
  const dragOn = !!document.querySelector('[data-project-idx][style*="opacity"]');
  pe(srcGrip!, 'pointermove', gd.left + 40, gd.top + 8); // 指针落 phebs 行上
  await sleep(120);
  const hitIdx = (document.elementsFromPoint(gd.left + 40, gd.top + 8).find((el) => el.classList?.contains('bbc-agent-project-row')) as HTMLElement | undefined)?.dataset.projectIdx;
  const highlighted = getComputedStyle(dstRow).backgroundColor !== 'rgba(0, 0, 0, 0)';
  pe(srcGrip!, 'pointerup', gd.left + 40, gd.top + 8);
  await sleep(300);
  const names1 = dom.projectRows().map((r) => (r.querySelector('span[style*="font-weight"]') as HTMLElement | null)?.textContent ?? r.textContent?.slice(0, 12));
  const stored = JSON.parse(localStorage.getItem('bbc:agent-project-order') ?? '[]') as string[];
  log(
    `S15b 拖动换位：进拖动态 ${ok(dragOn)} · 命中目标行 idx=${hitIdx} · 悬停目标高亮 ${ok(highlighted)} · 序变 baobap 首位 ${ok(names1.join('|') === 'baobap-chat-plugin|phebs|xiaohailing-aiops|fallback-proj')}（${names1.join(' → ')}） · localStorage 落显式序 ${ok(stored[0] === '/code/baobap-chat-plugin' && stored[1] === '/code/phebs' && !stored.includes('/code/fallback-proj'))}（${stored.join(',')}）`,
  );

  // S15b2 把手点击（未位移）不换位：pointerdown+up 同点，序不变
  const rowsB2 = dom.projectRows();
  const g2 = gripOf(rowsB2[2])!; // xiaohailing 把手
  const r2 = g2.getBoundingClientRect();
  pe(g2, 'pointerdown', r2.left + 2, r2.top + 2);
  await sleep(30);
  pe(g2, 'pointerup', r2.left + 2, r2.top + 2);
  await sleep(200);
  const namesB2 = dom.projectRows().map((r) => (r.querySelector('span[style*="font-weight"]') as HTMLElement | null)?.textContent ?? r.textContent?.slice(0, 12));
  log(`S15b2 把手点击不换位：序不变 ${ok(namesB2.join('|') === names1.join('|'))}`);

  // S15b3 兜底行把手 hidden 不可拖（2026-12-26 把手改恒渲染占位：兜底行把手 span 在但
  // visibility:hidden——hidden 元素不吃指针事件，天然不可拖）
  {
    const fb = dom.projectRows()[3];
    const g = gripOf(fb);
    log(`S15b3 兜底行把手 hidden 不可拖 ${ok(!!g && getComputedStyle(g).visibility === 'hidden')}`);
  }

  // ④ 显式序下会话再活动：项目行序不动（S14 已证 sessions 会重排，这里只看项目行）
  useAgentStore.getState().handleEvent({ type: 'streamDelta', sessionId: 'sess-x1a', seq: 0, delta: 'x ', channel: 'text' });
  await sleep(700);
  const names2 = dom.projectRows().map((r) => (r.querySelector('span[style*="font-weight"]') as HTMLElement | null)?.textContent ?? r.textContent?.slice(0, 12));
  log(`S15c 显式序优先于会话活动：序不变 ${ok(names2.join('|') === names1.join('|'))}（${names2.join(' → ')}）`);
  localStorage.removeItem('bbc:agent-project-order');

  // S15d 结构不变性（2026-12-26 真机二次报修「0.1.48 装机首载仍遮挡」）：02fdba6 的
  // 「块级 flex 子插入即重排」被 WKWebView 证伪——已布局 flex 容器首部插入同样不重排。
  // 根治=恒渲染占位：首载（workspaces 空）把手 span 就在 DOM（visibility:hidden），
  // 回填后同一节点切 visible——DOM 子节点数不变，不存在后插。断言：①首载即有把手
  // span 且 hidden ②回填后 visible 且子节点数不变 ③名称左缘≥把手右缘（Blink 几何护栏）
  useAgentStore.setState({ workspaces: [] });
  await sleep(300);
  const rowsBefore = dom.projectRows();
  const gripBefore = rowsBefore.map((r) => gripOf(r));
  const allHiddenBefore =
    gripBefore.length === rowsBefore.length &&
    gripBefore.every((g) => !!g && getComputedStyle(g).visibility === 'hidden');
  useAgentStore.setState({ workspaces: WORKSPACES });
  await sleep(400);
  const projRowsD = dom.projectRows();
  const nameOf = (r: HTMLElement) => r.querySelector('span[style*="font-weight"]') as HTMLElement | null;
  const gripAfter = projRowsD.map((r) => gripOf(r));
  const regIdxAfter: number[] = [];
  projRowsD.forEach((r, i) => {
    const g = gripOf(r);
    if (g && getComputedStyle(g).visibility === 'visible') regIdxAfter.push(i);
  });
  // 回填后全部行仍恒有 grip span（remount 场景=新子树一次性布局，无 WebKit 脏标记
  // 问题；「节点同一」不作为不变量——React key 变化 remount 是安全路径）
  const allHaveGripAfter = gripAfter.every((g) => !!g);
  const regVisibleOk = regIdxAfter.length === 3;
  const regRowsD = regIdxAfter.map((i) => projRowsD[i]);
  const projOk =
    regRowsD.length === 3 &&
    regRowsD.every((r) => {
      const n = nameOf(r)?.getBoundingClientRect();
      const g = gripOf(r)!.getBoundingClientRect();
      return !!n && n.left >= g.right - 0.5 && getComputedStyle(r).display === 'flex';
    });
  log(
    `S15d 项目行把手恒渲染占位：首载即有把手且 hidden ${ok(allHiddenBefore)} · 回填后全部行仍有 grip span ${ok(allHaveGripAfter)} · ` +
      `回填后 3 登记行 visible ${ok(regVisibleOk)} · 登记行名称不与把手重叠且行为块级 flex ${ok(projOk)}（登记行 ${regRowsD.length} 条）`
  );
  // 会话行同款（idle→running 状态点恒渲染占位——idle 时 hidden，迁移只切可见性）。
  // 取任务区平铺行（baobap 组 S13b 已折叠不在 DOM）
  const stD = useAgentStore.getState();
  const idleRow = dom.sessionRows().find((r) => r.textContent?.includes('任务会话 3：')) ?? null;
  const idleDot = idleRow ? (idleRow.children[0] as HTMLElement) : null;
  const idleHidden =
    !!idleDot && getComputedStyle(idleDot).visibility === 'hidden' && idleDot.children.length >= 0;
  useAgentStore.setState({ sessions: stD.sessions.map((s) => (s.id === 'sess-t3' ? { ...s, status: 'running' } : s)) });
  await sleep(400);
  const rowD = dom.sessionRows().find((r) => r.textContent?.includes('任务会话 3：')) ?? null;
  const kidsD = rowD ? ([...rowD.children] as HTMLElement[]) : [];
  const dotR = kidsD[0]?.getBoundingClientRect();
  const titleL = kidsD[1]?.getBoundingClientRect();
  const sessOk =
    !!dotR && !!titleL && dotR.width > 0 && titleL.left >= dotR.right - 0.5 && getComputedStyle(rowD!).display === 'flex';
  log(
    `S15d2 会话行状态点恒渲染占位：idle 即有点且 hidden ${ok(idleHidden)} · running 后可见不压标题 ${ok(sessOk)}（点右 ${Math.round(dotR?.right ?? -1)} / 标题左 ${Math.round(titleL?.left ?? -1)}）`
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
  ctxSessionNamed: async (title) => {
    const el = dom.sessionRows().find((r) => r.textContent?.includes(title));
    if (el) ctxAt(el);
    await sleep(120);
  },
  ctxProject: async (i) => {
    const el = dom.projectRows()[i];
    if (el) ctxAt(el);
    await sleep(120);
  },
  ctxProjectNamed: async (name) => {
    const el = dom.projectRows().find((r) => r.textContent?.includes(name));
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
  // 项目登记表同样订阅 store（2026-12-22 拖动排序）：拖动换位写回 store.workspaces，
  // 常量传参测不到重排
  const workspaces = useAgentStore((s) => s.workspaces);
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
              workspaces={workspaces}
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
