/**
 * 走查夹具（2026-12-03，空会话空态输入）：挂**真实** AgentWorkbenchPage，预置空流会话
 * 与不同 status，验证居中输入区（emptyComposeNode）的可用性与提示完整性：
 *   idle=真空会话（应可输入无禁用）/ running=流空但状态 running（现状：禁用+not-allowed）
 *   ended/error=终态（「会话不死」应可输入）/ none=无选中会话（StateView 引导）
 *   compose=/agent/new 任务新建页（AgentComposeView，独立实现应可用）
 * 量测：textarea disabled 类、placeholder 文本、提示文字是否被容器顶裁（小高度窗口）、
 * cursor 样式。断言写进 #log；window.__h 暴露 apply/measure 供自动化驱动。
 */
declare global {
  interface Window {
    __errs: string[];
    /** 夹具专用命名（__h 已被 harness-live-chips 全局声明占用，全局声明必须同型） */
    __he: { apply: (scene: string) => Promise<void>; measure: () => unknown; log: (s: string) => void; nav: (to: string) => void };
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, useNavigate } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { useAgentStore } from './features/agent/store/agent';
import { useConnectionStore } from './shared/store/connection';
import { getAgentBridge } from './features/agent/bridge';
import type { SessionStatus } from './features/agent/bridge/types';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const SID = 'sess-harness-empty';
const NOW = Date.now();

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean | undefined) => (c ? '✅' : '❌');

/** 项目区数据=workspaces（init 时 loadWorkspaces 异步回填，setState 会被盖）：
 *  emptyList 场景用桥替身恒回空，其它场景恢复 mock 原函数 */
const bridge = getAgentBridge();
const rawListWorkspaces = bridge.listWorkspaces.bind(bridge);
bridge.listWorkspaces = async () => rawListWorkspaces();

const SCENES: Record<string, { status: SessionStatus; route: string }> = {
  idle: { status: 'idle', route: `/agent/s/${SID}` },
  running: { status: 'running', route: `/agent/s/${SID}` },
  ended: { status: 'ended', route: `/agent/s/${SID}` },
  error: { status: 'error', route: `/agent/s/${SID}` },
  none: { status: 'idle', route: '/agent/s/none' },
  compose: { status: 'idle', route: '/agent/new' },
  /** 左栏三分区会话列表全空（2026-12-03：空提示无禁用光标+折行读全；任务区无提示行） */
  emptyList: { status: 'idle', route: '/agent/s/none' },
  /** 项目行布局（2026-12-03 走查拍板：无字母块；行右 名称→+→⋯→折叠箭头） */
  projRow: { status: 'idle', route: '/agent/s/none' },
};

function probe(textarea: HTMLTextAreaElement | null) {
  if (!textarea) return { exists: false as const };
  const cls = textarea.className;
  const style = getComputedStyle(textarea);
  return {
    exists: true as const,
    disabled: cls.includes('ant-input-disabled') || textarea.disabled,
    placeholder: textarea.getAttribute('placeholder') ?? '',
    cursor: style.cursor,
  };
}

/** 居中容器顶部是否把内容顶裁（justifyContent:center + overflow 的经典陷阱）：
 *  滚动容器 scrollTop 恒 0 时第一屏外的顶部内容滚不回来 */
function clipProbe() {
  const wrap = document.querySelector('section > div[style*="justifyContent: center"]') as HTMLElement | null;
  if (!wrap) return { wrap: false };
  const first = wrap.firstElementChild as HTMLElement | null;
  const box = wrap.getBoundingClientRect();
  const fbox = first?.getBoundingClientRect();
  return {
    wrap: true,
    // 顶部内容上缘高于容器上缘=被裁（flex 居中溢出方向上不可滚动）
    clippedTop: !!fbox && fbox.top < box.top - 1,
    gapTop: fbox && box ? Math.round(box.top - fbox.top) : 0,
    contentH: Math.round(wrap.scrollHeight),
    boxH: Math.round(box.height),
  };
}

async function apply(scene: string) {
  const s = SCENES[scene];
  if (!s) return;
  const emptyList = scene === 'emptyList';
  const projRow = scene === 'projRow';
  bridge.listWorkspaces = emptyList ? (async () => []) : (async () => rawListWorkspaces());
  // 左栏六态壳依赖连接态：夹具默认 offline，须置在线才渲染三分区列表
  useConnectionStore.setState({ status: 'online', reconnectAttempt: 0, degradedText: null });
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    // emptyList 场景连项目登记也清空（workspaces），覆盖项目区「还没有项目」空提示
    workspaces: emptyList ? [] : useAgentStore.getState().workspaces,
    sessions: emptyList || projRow ? [] : [{ id: SID, title: '走查：空会话输入', workspace: '', mode: 'auto-edit', status: s.status, createdAt: NOW - 100_000, updatedAt: NOW, form: 'workbench' }],
    activeSessionId: emptyList || projRow || scene === 'none' ? null : SID,
    streams: emptyList || projRow || scene === 'none' ? {} : { [SID]: [] },
    historyLoadedBySession: emptyList || projRow || scene === 'none' ? {} : { [SID]: true },
    runsBySession: {},
    dockTabs: [],
    dockCollapsed: true,
    editTarget: null,
  });
  window.__he.nav(s.route);
  document.querySelectorAll<HTMLButtonElement>('.scene-bar button').forEach((b) => b.setAttribute('data-on', b.dataset.scene === scene ? '1' : '0'));
  if (emptyList) await useAgentStore.getState().loadWorkspaces(); // 走桥替身回空，防异步回填盖掉清空
  await sleep(400);
  const ta = document.querySelector('textarea') as HTMLTextAreaElement | null;
  const p = probe(ta);
  const clip = clipProbe();
  const sendBtn = [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === '发 送' || b.textContent?.trim() === '发送') as HTMLButtonElement | undefined;
  switch (scene) {
    case 'idle':
      log(`S1 idle 空会话：textarea 禁用 ${ok(p.exists && !p.disabled)} · placeholder「${p.placeholder}」 · cursor=${p.cursor} · 发送钮可点 ${ok(sendBtn && !sendBtn.disabled)}`);
      break;
    case 'running':
      log(`S2 running 流空：textarea 禁用 ${ok(p.exists && p.disabled)} · placeholder「${p.placeholder}」 · cursor=${p.cursor}`);
      break;
    case 'ended':
      log(`S3 ended 终态：textarea 禁用 ${ok(p.exists && !p.disabled)}（会话不死应可输入） · placeholder「${p.placeholder}」`);
      break;
    case 'error':
      log(`S4 error 终态：textarea 禁用 ${ok(p.exists && !p.disabled)}（会话不死应可输入） · placeholder「${p.placeholder}」`);
      break;
    case 'none':
      log(`S5 无选中会话：textarea ${ok(!p.exists)}（StateView 引导态无输入框）`);
      break;
    case 'compose': {
      const ta2 = document.querySelector('textarea') as HTMLTextAreaElement | null;
      const p2 = probe(ta2);
      log(`S6 /agent/new 任务新建页：textarea 禁用 ${ok(p2.exists && !p2.disabled)} · placeholder「${p2.placeholder}」 · 顶部裁剪 ${ok(!clip.clippedTop)} ${JSON.stringify(clip)}`);
      break;
    }
    case 'emptyList': {
      // 左栏空提示探针：antd disabled 类不存在（无禁用光标）、折行高度>一行、任务区无提示行
      const items = [...document.querySelectorAll('.ant-menu-item, .ant-menu-item-group-list > li')];
      const hintEl = items.find((el) => (el.textContent ?? '').includes('还没有项目')) as HTMLElement | undefined;
      const hintRect = hintEl?.getBoundingClientRect();
      const taskHint = [...document.querySelectorAll('.ant-menu-item, li')].find((el) => (el.textContent ?? '').includes('新建任务会话；子任务'));
      const taskHead = [...document.querySelectorAll('li, .ant-menu-item-group-title')].find((el) => (el.textContent ?? '').trim() === '任务');
      const plusInTaskHead = taskHead?.querySelector('button') != null;
      log(
        `S7 左栏空列表：项目提示存在 ${ok(!!hintEl)} · 无 disabled 类 ${ok(hintEl ? !hintEl.className.includes('disabled') : false)} · 折行(高度>30px) ${ok((hintRect?.height ?? 0) > 30)} h=${Math.round(hintRect?.height ?? 0)} · 任务区旧提示已去掉 ${ok(!taskHint)} · 任务组头+新建钮仍在 ${ok(!!taskHead && plusInTaskHead)}`,
      );
      break;
    }
    case 'projRow': {
      const rows = [...document.querySelectorAll('.bbc-agent-project-row')];
      const first = rows[0] as HTMLElement | undefined;
      const order = first ? [...first.querySelectorAll('button')].map((b) => (b.querySelector('.lucide-plus') ? '+' : b.querySelector('.lucide-more-horizontal') ? '⋯' : '?')) : [];
      // 图标簇间距（2026-12-03 用户走查「+ ⋯ 分太开、离折叠箭头太远」）：
      // + → ⋯ 缝隙 ≤8px、⋯ → 箭头缝隙 ≤8px（箭头=li 内 .ant-menu-submenu-arrow）
      let gaps: { plusToMore: number; moreToArrow: number } | null = null;
      if (first) {
        const li = first.closest('li');
        const plus = first.querySelector('.lucide-plus')?.closest('button')?.getBoundingClientRect();
        const more = first.querySelector('.lucide-more-horizontal')?.closest('button')?.getBoundingClientRect();
        const arrow = li?.querySelector('.ant-menu-submenu-arrow')?.getBoundingClientRect();
        if (plus && more && arrow) {
          gaps = { plusToMore: Math.round(more.left - plus.right), moreToArrow: Math.round(arrow.left - more.right) };
        }
      }
      log(
        `S8 项目行：行数 ${ok(rows.length > 0)}（${rows.length}） · 无字母块 ${ok(first ? !first.querySelector('span[aria-hidden]') : false)} · 行右顺序=名称,${order.join(',')} ${ok(order.join(',') === '+,⋯')} · 图标簇紧(${gaps ? `+→⋯:${gaps.plusToMore}px ⋯→箭头:${gaps.moreToArrow}px` : 'n/a'}) ${ok(!!gaps && gaps.plusToMore <= 8 && gaps.moreToArrow <= 8)} · 折叠箭头最右 ${ok(first ? first.getBoundingClientRect().right + 30 >= (first.closest('li')?.getBoundingClientRect().right ?? 0) : false)}`,
      );
      break;
    }
  }
  if (scene === 'idle' || scene === 'running') {
    log(`   顶部裁剪探针：${JSON.stringify(clip)}`);
  }
}

async function runAll() {
  await sleep(400);
  for (const scene of ['emptyList', 'projRow', 'idle', 'running', 'ended', 'error', 'none', 'compose']) await apply(scene);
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

window.__he = { apply, measure: clipProbe, log, nav: () => undefined };

/** MemoryRouter 内部驱动：暴露 navigate 给夹具场景切换 */
function NavDriver() {
  const nav = useNavigate();
  useEffect(() => {
    window.__he.nav = nav;
  }, [nav]);
  return null;
}

const root = createRoot(document.getElementById('root')!);
root.render(
  <MemoryRouter initialEntries={['/agent/s/' + SID]}>
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
        <div className="scene-bar">
          <span>空会话输入走查 · 场景：</span>
          {Object.keys(SCENES).map((k) => (
            <button key={k} data-scene={k} onClick={() => void apply(k)}>
              {k}
            </button>
          ))}
        </div>
        <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
          <AgentWorkbenchPage />
          <NavDriver />
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
    <AutoRun />
  </MemoryRouter>,
);
