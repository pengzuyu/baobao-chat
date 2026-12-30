/**
 * 走查夹具（2026-12-03，门控对话框占位化）：挂**真实** AgentWorkbenchPage
 * （MemoryRouter 定位 /agent/s/:id），store 预置含未决审批/提问的流，桥的 interrupt
 * 替身计数并可按住不回传（模拟运行时 ≤1s 轮询窗口），放行时转发 mock 原实现
 * （=运行时回传 cancelled 镜像 + idle user-interrupt）。场景按 ?scene= 或顶栏切换：
 * permission=等待审批 / clarify=等待提问 / running=回合运行中无门控（对照）。
 * 断言写进 #log（✅/❌）；window.__gate 暴露 apply/collapse/stop/release/dim 供自动化
 * 驱动后截图。
 * 覆盖：门控期间 Composer 整条不渲染（输入框/模式/模型/用量/附件/发送全无）/
 * 对话框占位在消息滚动区下方（几何：滚动区底=对话框顶，任何滚动位置不遮挡）/
 * 吸底下最新输出与对话框不重叠/点停止：对话框即刻消失+输入框即刻回来（禁用态带
 * 停止）→ 运行时回传后恢复可输入/折叠：卡变矮流区变高，再点恢复原高度/折叠保留
 * 已选选项/矮窗口限高：卡 ≤ 容器一半、卡内滚动、标题栏常驻/running 对照 Composer 照常。
 */
declare global {
  interface Window {
    /** 错误收集（harness-gate-dock.html 里 window.onerror 挂入） */
    __errs: string[];
    /** 自动化驱动入口 */
    __gate: {
      apply: (scene: string) => Promise<void>;
      /** 折叠/展开（collapse 省略=切换） */
      collapse: (collapse?: boolean) => Promise<void>;
      /** 点对话框标题栏「停止」 */
      stop: () => Promise<void>;
      /** 放行被按住的 interrupt（=运行时回传） */
      release: () => Promise<void>;
      /** 调整页面区高度（矮窗口场景；px；缺省=撑满） */
      dim: (px: number | null) => void;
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
import { useAgentStore, type StreamItem } from './features/agent/store/agent';
import type { AgentSessionMeta } from './features/agent/bridge/types';
import { AgentWorkbenchPage } from './features/agent/pages/AgentWorkbenchPage';
import { useConnectionStore } from './shared/store/connection';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const SID = 'sess-harness-gate';
const TITLE = '走查：门控对话框';
const NOW = Date.now();
const GATE_CALL = 'call_gate1';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');
const r1 = (n: number) => Math.round(n * 10) / 10;

const mk = {
  user: (key: string, text: string, ageMs: number): StreamItem => ({ kind: 'user', key, text, ts: NOW - ageMs, turnDoneAt: NOW - ageMs + 30_000 }),
  agentText: (key: string, text: string): StreamItem => ({ kind: 'agentText', key, text, streaming: false }),
  reasoning: (key: string, text: string): StreamItem => ({ kind: 'reasoning', key, text, streaming: false }),
  tool: (key: string, callId: string, tool: string, args: Record<string, unknown>, result?: string): StreamItem => ({
    kind: 'tool',
    key,
    call: { type: 'toolCall', sessionId: SID, callId, tool, args, risk: 'low' as const, parallel: false, source: 'self' as const },
    result: result ? { type: 'toolResult', sessionId: SID, callId, ok: true, summary: result, truncated: false } : undefined,
  }),
};

/** 过程段（撑高流使可滚动——验证吸底下最新输出不被对话框遮挡；须长到折叠后
 *  流区仍可滚动，才能断言「折叠/展开后仍吸底」） */
const FILLER: StreamItem[] = Array.from({ length: 14 }, (_, i) =>
  mk.reasoning(
    `r${i + 1}`,
    `思考 ${i + 1}：先确认构建产物的目录结构与体积，再决定清理范围。上一轮构建日志显示 target/ 下 debug 与 release 两套产物并存，清理前需要核对是否有其它进程正在使用这些文件，避免误删正在写入的产物。`,
  ),
);

const COMMAND = 'rm -rf target && cargo build --release';
const itemsFor = (scene: string): StreamItem[] => {
  const head: StreamItem[] = [
    mk.user('u1', '帮我清理构建产物并重新构建', 120_000),
    mk.agentText('a1', '先看一下目录结构，再执行清理。'),
    mk.tool('t-call_x1', 'call_x1', 'list_dir', { path: '.' }, 'src/ target/ Cargo.toml'),
    ...FILLER,
  ];
  if (scene === 'permission') {
    return [
      ...head,
      mk.tool(`t-${GATE_CALL}`, GATE_CALL, 'run_command', { command: COMMAND }),
      {
        kind: 'permission',
        key: `p-pr-${GATE_CALL}`,
        request: {
          type: 'permissionRequest',
          sessionId: SID,
          requestId: `pr-${GATE_CALL}`,
          tool: 'run_command',
          risk: 'mid',
          reason: '删除类命令，不在白名单内',
          preview: { kind: 'command', command: COMMAND, cwd: '/Users/demo/project', dangerFlags: ['rm -rf'] },
          options: ['once', 'session', 'permanent'],
        },
        outcome: null,
      },
    ];
  }
  if (scene === 'clarify') {
    return [
      ...head,
      mk.tool(`t-${GATE_CALL}`, GATE_CALL, 'ask_user', { question: '清理范围' }),
      {
        kind: 'clarify',
        key: `q-${GATE_CALL}`,
        request: {
          type: 'clarifyRequest',
          sessionId: SID,
          questionId: `q-${GATE_CALL}`,
          question: '清理范围选哪种？',
          header: '清理范围',
          multiSelect: false,
          options: [
            { label: '只清 debug 产物', description: '保留 release 产物，构建最快' },
            { label: '只清 release 产物', description: '保留 debug 产物，日常调试不受影响' },
            { label: '全部清理', description: 'debug 与 release 都清，最彻底但重建最慢' },
            { label: '先不清理', description: '只做增量构建' },
          ],
        },
        answer: null,
      },
    ];
  }
  return head;
};

// ---- 桥替身：interrupt 计数 + 可按住（模拟运行时回传前的窗口），放行转发 mock 原实现 ----
// 夹具无后端：连接态置 online，免得工作台走 offline 六态壳（内容降透明+提示条）干扰截图
useConnectionStore.setState({ status: 'online', degradedText: null });
const bridge = getAgentBridge();
const origInterrupt = bridge.interrupt.bind(bridge);
let interruptCalls = 0;
let held: string | null = null;
let hold = false;
bridge.interrupt = async (sid: string) => {
  interruptCalls += 1;
  if (hold) {
    held = sid;
    return;
  }
  await origInterrupt(sid);
};

const dom = {
  page: () => document.getElementById('page') as HTMLElement | null,
  scroll: () => document.querySelector('[data-testid="agent-stream"]') as HTMLElement | null,
  dock: () => document.querySelector('[data-testid="gate-dock"]') as HTMLElement | null,
  card: () => document.querySelector('[data-testid="gate-card"]') as HTMLElement | null,
  toggle: () => document.querySelector('[data-testid="gate-toggle"]') as HTMLElement | null,
  body: () => document.querySelector('[data-testid="gate-body"]') as HTMLElement | null,
  stopBtn: () => document.querySelector('[data-testid="gate-stop"]') as HTMLButtonElement | null,
  ta: () => document.querySelector('textarea[aria-label="Agent 会话输入框"]') as HTMLTextAreaElement | null,
  composerButtons: () => [...document.querySelectorAll('button')].filter((b) => ['发送', '停止'].includes((b.textContent ?? '').trim()) || b.getAttribute('title')?.startsWith('切换权限模式')),
  guide: () => [...document.querySelectorAll('span')].find((s) => s.textContent?.includes('请在下方对话框中')),
  status: () => useAgentStore.getState().sessions.find((s) => s.id === SID)?.status,
};

async function apply(scene: string) {
  if (!['permission', 'clarify', 'running'].includes(scene)) return;
  const status: AgentSessionMeta['status'] = scene === 'permission' ? 'waiting_permission' : scene === 'clarify' ? 'waiting_clarify' : 'running';
  interruptCalls = 0;
  held = null;
  hold = true; // 默认按住：停止后的断言分「回传前窗口」「回传后」两步
  useAgentStore.setState({
    ready: true,
    sessionsLoading: false,
    sessions: [{ id: SID, title: TITLE, workspace: '', mode: 'auto-edit', status, createdAt: NOW - 200_000, updatedAt: NOW, form: 'workbench' }],
    activeSessionId: SID,
    streams: { [SID]: itemsFor(scene) },
    historyLoadedBySession: { [SID]: true },
    runsBySession: { [SID]: [] },
    dockTabs: [],
    dockCollapsed: true,
    editTarget: null,
    drafts: {},
  });
  document.querySelectorAll<HTMLButtonElement>('.scene-bar button[data-scene]').forEach((b) => b.setAttribute('data-on', b.dataset.scene === scene ? '1' : '0'));
  await sleep(500);
}

async function release() {
  hold = false;
  if (held) await origInterrupt(held);
  held = null;
  await sleep(200);
}

async function collapse(collapse?: boolean) {
  const t = dom.toggle();
  if (!t) return;
  const cur = t.getAttribute('aria-expanded') === 'false';
  if (collapse === undefined || collapse !== cur) t.click();
  await sleep(250);
}

function dim(px: number | null) {
  const p = dom.page();
  if (!p) return;
  // 定高时须退出伸缩（flex:1 的 basis=0 会压过 height）；恢复时显式写回
  // flex:1 的展开值——不能置空，置空=丢掉 React 写的内联 flex，页面区塌成内容高
  p.style.flex = px === null ? '1 1 0%' : 'none';
  p.style.height = px === null ? '' : `${px}px`;
}

async function runAll() {
  const until = async (cond: () => boolean, ms = 8000) => {
    const t0 = performance.now();
    while (!cond() && performance.now() - t0 < ms) await sleep(100);
    return cond();
  };
  await sleep(600);

  // ================= permission =================
  await apply('permission');
  const hasDock = await until(() => !!dom.dock() && !!dom.card());
  log(`P0 预置未决审批：对话框渲染 ${ok(hasDock)} · 卡数=1 ${ok(document.querySelectorAll('[data-testid="gate-card"]').length === 1)}`);

  // P1 Composer 整条不渲染
  const cb = dom.composerButtons();
  log(
    `P1 门控期间 Composer 不渲染：输入框 ${ok(!dom.ta())} · 模式/模型/用量区按钮 ${ok(!cb.some((b) => b.getAttribute('title')?.startsWith('切换权限模式')))} · 发送键 ${ok(!cb.some((b) => (b.textContent ?? '').trim() === '发送'))} · Composer 停止键 ${ok(!cb.some((b) => (b.textContent ?? '').trim() === '停止' && !b.hasAttribute('data-testid')))}`,
  );

  // P2 几何：对话框占位在滚动区下方，不重叠；内容层不再垫高
  const sc = dom.scroll();
  const dk = dom.dock();
  const geomOk = !!sc && !!dk && Math.abs(sc.getBoundingClientRect().bottom - dk.getBoundingClientRect().top) < 0.5;
  const padBottom = sc?.firstElementChild ? getComputedStyle(sc.firstElementChild).paddingBottom : '';
  log(
    `P2 占位不遮挡：滚动区底=对话框顶 ${ok(geomOk)} （${r1(sc?.getBoundingClientRect().bottom ?? -1)} vs ${r1(dk?.getBoundingClientRect().top ?? -1)}） · 滚动容器非 absolute ${ok(!!dk && getComputedStyle(dk).position === 'static')} · 内容层 padding-bottom=28 ${ok(padBottom === '28px')} （${padBottom}）`,
  );

  // P2b 允许/拒绝固定卡底（2026-12-18 用户口径）：在 gate-actions 层、不被卷进
  // gate-body 滚动层，完全可见恒可点
  const acts = () => document.querySelector('[data-testid="gate-actions"]') as HTMLElement | null;
  const body2 = dom.body()!;
  const a0 = acts();
  const inBodyScroller = !!a0 && !!body2.querySelector('[data-testid="gate-scrollable"]')?.contains(a0);
  const fullyVisible = !!a0 && a0.getBoundingClientRect().bottom <= dk!.getBoundingClientRect().bottom + 0.5;
  // 「允许/拒绝」全卡只出一行（2026-12-22 用户报修「两行」）：旧平铺按钮行随 footer
  // 形态漏删会残留在滚动层里，与固定底栏成对出现
  const allowBtns = [...dk!.querySelectorAll('button')].filter((b) => (b.textContent ?? '').replace(/\s+/g, '') === '允许');
  log(
    `P2b 允许/拒绝固定卡底：按钮层独立于滚动层 ${ok(!!a0 && !inBodyScroller)} · 完全可见 ${ok(fullyVisible)} · gate-scrollable 在位 ${ok(!!body2.querySelector('[data-testid="gate-scrollable"]'))} · 「允许」全卡仅一行 ${ok(allowBtns.length === 1)} （${allowBtns.length} 个）`,
  );

  // P3 吸底：最新输出（工具卡指引行）完整可见且在对话框上方
  const stuck = await until(() => {
    const s = dom.scroll();
    return !!s && s.scrollHeight - s.scrollTop - s.clientHeight < 2;
  });
  const g = dom.guide();
  const s3 = dom.scroll();
  const d3 = dom.dock();
  const gr = g?.getBoundingClientRect();
  log(
    `P3 吸底且最新输出在对话框上方：吸底 ${ok(stuck)} · 指引行可见 ${ok(!!gr && !!s3 && gr.top >= s3.getBoundingClientRect().top - 1 && gr.bottom <= s3.getBoundingClientRect().bottom + 1)} · 指引行在对话框顶之上 ${ok(!!gr && !!d3 && gr.bottom <= d3.getBoundingClientRect().top + 0.5)}`,
  );

  // P4 标题栏有停止；点停止：对话框即刻消失 + 输入框即刻回来（禁用态，带停止）——运行时尚未回传
  const stopInTitle = !!dom.stopBtn() && !!dom.card() && !!dom.card()!.contains(dom.stopBtn()!);
  dom.stopBtn()?.click();
  const gone = await until(() => !dom.dock() && !!dom.ta());
  const taAfter = dom.ta();
  const composerStop = dom.composerButtons().find((b) => (b.textContent ?? '').trim() === '停止' && !b.hasAttribute('data-testid'));
  log(
    `P4 点停止：标题栏停止键 ${ok(stopInTitle)} · interrupt 调用=1 ${ok(interruptCalls === 1)} · 对话框即刻消失 ${ok(!dom.dock())} · 输入框即刻回来 ${ok(!!taAfter)} · 禁用 ${ok(taAfter?.disabled === true)} · Composer 停止键在位 ${ok(!!composerStop)} · 状态仍 waiting（运行时未回传） ${ok(dom.status() === 'waiting_permission')} ${gone ? '' : '（未就位）'}`,
  );

  // P5 运行时回传（cancelled 镜像 + idle）：输入框恢复可输入，流尾落「已停止」
  await release();
  const taIdle = dom.ta();
  const stream = useAgentStore.getState().streams[SID] ?? [];
  const perm = stream.find((it) => it.kind === 'permission');
  log(
    `P5 运行时回传后：状态 idle ${ok(dom.status() === 'idle')} · 输入框可输入 ${ok(taIdle?.disabled === false)} · 审批条目落 cancelled ${ok(perm?.kind === 'permission' && perm.outcome?.decision === 'cancelled')} · 流尾「已停止」提示 ${ok(stream.some((it) => it.kind === 'system' && it.reason === 'user-interrupt'))}`,
  );

  // ================= clarify =================
  await apply('clarify');
  await until(() => !!dom.card());
  const c0 = dom.card()!.getBoundingClientRect().height;
  const sh0 = dom.scroll()!.clientHeight;

  // C1 折叠：卡变矮、流区变高；再点恢复
  const atBottom = () => {
    const s = dom.scroll()!;
    return s.scrollHeight - s.scrollTop - s.clientHeight < 2;
  };
  await collapse(true);
  const stuckCol = atBottom();
  const gapCol = Math.round(dom.scroll()!.scrollHeight - dom.scroll()!.scrollTop - dom.scroll()!.clientHeight);
  const cCol = dom.card()!.getBoundingClientRect().height;
  const shCol = dom.scroll()!.clientHeight;
  const bodyHidden = getComputedStyle(dom.body()!).display === 'none';
  await collapse(false);
  const cBack = dom.card()!.getBoundingClientRect().height;
  const shBack = dom.scroll()!.clientHeight;
  log(
    `C1 折叠/展开：折叠后卡变矮 ${ok(cCol < c0)} （${r1(c0)}→${r1(cCol)}） · 流区变高 ${ok(shCol > sh0)} （${sh0}→${shCol}） · 控件区隐藏 ${ok(bodyHidden)} · 展开恢复原高度 ${ok(Math.abs(cBack - c0) <= 1)} （${r1(cBack)}） · 流区还原 ${ok(shBack === sh0)}`,
  );
  // C1b 折叠/展开后仍吸底：对话框变矮流区变高（浏览器自动夹到最大值）、变矮
  // （GateDock RO 回调宿主页重新贴底）两条路径都不得让最新输出掉出视口
  const gapNow = () => {
    const s = dom.scroll()!;
    return Math.round(s.scrollHeight - s.scrollTop - s.clientHeight);
  };
  log(
    `C1b 折叠后仍吸底 ${ok(stuckCol)} （gap=${gapCol}） · 展开后仍吸底 ${ok(atBottom())} （gap=${gapNow()}，流区 ${dom.scroll()!.clientHeight}/${dom.scroll()!.scrollHeight}） · 流仍可滚动 ${ok(dom.scroll()!.scrollHeight > dom.scroll()!.clientHeight)}`,
  );

  // C2 折叠保留已选：选第 2 项 → 折叠 → 展开 → 仍选中
  const opt = (i: number) => document.querySelectorAll('[data-testid="gate-body"] [role="option"]')[i] as HTMLElement | null;
  opt(1)?.click();
  await sleep(120);
  const pickedBefore = opt(1)?.getAttribute('aria-selected') === 'true';
  await collapse(true);
  await collapse(false);
  log(`C2 折叠保留已选选项：选中 ${ok(pickedBefore)} · 展开后仍选中 ${ok(opt(1)?.getAttribute('aria-selected') === 'true')}`);

  // C2c 单选已选再点=取消选中（2026-12-30 用户报修：选中的选项取消不掉，有时候
  // 一个都不想选）：再点→无选中且提交钮禁用；改点他项=换选
  opt(1)?.click();
  await sleep(120);
  const nonePicked = [...document.querySelectorAll('[data-testid="gate-body"] [role="option"]')].every(
    (o) => o.getAttribute('aria-selected') !== 'true',
  );
  const submitCtl = [...document.querySelectorAll('button')].find(
    (b) => (b.textContent ?? '').trim() === '提交回答',
  ) as HTMLButtonElement | undefined;
  const submitDisabled = submitCtl?.disabled === true;
  opt(2)?.click();
  await sleep(120);
  const switched =
    opt(2)?.getAttribute('aria-selected') === 'true' && opt(1)?.getAttribute('aria-selected') !== 'true';
  log(
    `C2c 单选可取消选中：再点已选项→无选中 ${ok(nonePicked)} · 无选中且无补充时提交禁用 ${ok(submitDisabled)} · 改点他项换选 ${ok(switched)}`,
  );

  // C2b 未限高时底栏固定同样成立：补充输入+提交同行、滚动层只包选项区
  const freeRow0 = document.querySelector('[aria-label="补充说明"]') as HTMLElement | null;
  const lb0 = document.querySelector('[data-testid="gate-body"] [role="listbox"]') as HTMLElement | null;
  const scroller0 = lb0?.closest('[data-testid="gate-scrollable"]') as HTMLElement | null;
  log(
    `C2b 补充+提交固定卡底：补充输入在位 ${ok(!!freeRow0)} · 选项区即滚动层且不含补充行 ${ok(!!lb0 && !!scroller0 && scroller0 === lb0 && !scroller0.contains(freeRow0!))} · 提交钮与输入同行 ${ok(!!freeRow0?.parentElement?.textContent?.includes('提交回答'))}`,
  );

  // C3 矮窗口限高：页面区 480px → 展开态卡 ≤ 消息区一半，滚动收进内层滚动层
  // （2026-12-18 起 gate-body 不再自带滚动，内容层 gate-scrollable/选项区滚动，
  // 底栏固定），标题栏常驻可见
  dim(480);
  await sleep(350);
  const outer = dom.dock()!.parentElement!;
  const oh = outer.getBoundingClientRect().height;
  const ch = dom.card()!.getBoundingClientRect().height;
  const inner = document.querySelector('[data-testid="gate-scrollable"]') as HTMLElement | null;
  const tg = dom.toggle()!.getBoundingClientRect();
  const scr = dom.scroll()!.getBoundingClientRect();
  const cqh = typeof CSS !== 'undefined' && CSS.supports('height', '1cqh');
  // 页面区调矮=非对话框来源的流区变矮（窗口缩放同款）：宿主页 RO 观察的是滚动
  // 容器本身，同样应保持贴底
  log(
    `C3 矮窗口限高（cqh ${cqh ? '支持' : '不支持→跳过'}）：消息区高 ${r1(oh)} · 卡高 ${r1(ch)} ≤ 一半 ${ok(!cqh || ch <= oh / 2 + 1)} · 内层滚动 ${ok(!cqh || (!!inner && inner.scrollHeight > inner.clientHeight))} （inner ${inner?.clientHeight ?? -1}/${inner?.scrollHeight ?? -1}） · 标题栏在视口内 ${ok(tg.top >= 0 && tg.bottom <= window.innerHeight)} · 消息流仍有可视高度 ${ok(scr.height > 60)} （${r1(scr.height)}px） · 页面区调矮后仍吸底 ${ok(atBottom())} （gap=${gapNow()}）`,
  );
  // C3b 限高下固定底栏仍成立：补充输入+提交行、单选提示在滚动层之外、完全可见；
  // 且「其他/补充说明…」展开钮不再出现在滚动层里（footer 形态由 Input 替代）
  const freeRow = document.querySelector('[aria-label="补充说明"]') as HTMLElement | null;
  const scrollableEl = document.querySelector('[data-testid="gate-body"] [role="listbox"]')?.closest('[data-testid="gate-scrollable"]');
  const outsideScroll = !!freeRow && !scrollableEl?.contains(freeRow);
  const submitBtn = !!freeRow?.parentElement?.textContent?.includes('提交回答');
  const hintEl = [...document.querySelectorAll('[data-testid="gate-body"] span')].find((s) => (s.textContent ?? '').includes('可多选') || (s.textContent ?? '').includes('单选'));
  const hintVisible = !!hintEl && hintEl.getBoundingClientRect().bottom <= dom.card()!.getBoundingClientRect().bottom + 0.5;
  log(
    `C3b 限高下底栏固定：补充输入在滚动层外 ${ok(outsideScroll)} · 提交钮同行在位 ${ok(submitBtn)} · 单选/多选提示可见 ${ok(hintVisible)} · 选项 listbox 在滚动层内 ${ok(!!scrollableEl && scrollableEl.contains(document.querySelector('[data-testid="gate-body"] [role="listbox"]')!))}`,
  );
  dim(null);
  await sleep(250);

  // ================= running（对照）=================
  await apply('running');
  const taRun = await until(() => !!dom.ta());
  const cbRun = dom.composerButtons();
  log(
    `R1 running 对照：无对话框 ${ok(!dom.dock())} · Composer 照常 ${ok(taRun)} · 禁用（处理中） ${ok(dom.ta()?.disabled === true)} · Composer 停止键 ${ok(cbRun.some((b) => (b.textContent ?? '').trim() === '停止' && !b.hasAttribute('data-testid')))}`,
  );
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

window.__gate = {
  apply,
  collapse,
  stop: async () => {
    dom.stopBtn()?.click();
    await sleep(250);
  },
  release,
  dim,
  log,
};

const root = createRoot(document.getElementById('root')!);
const queryClient = new QueryClient();
root.render(
  <QueryClientProvider client={queryClient}>
    <MemoryRouter initialEntries={[`/agent/s/${SID}`]}>
      <ConfigProvider theme={antdThemeFrom('light')}>
        <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
          <div className="scene-bar">
            <span>门控对话框走查 · 场景：</span>
            {['permission', 'clarify', 'running'].map((k) => (
              <button key={k} data-scene={k} onClick={() => void apply(k)}>
                {k}
              </button>
            ))}
          </div>
          <div id="page" style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
            <AgentWorkbenchPage />
          </div>
          <pre id="log" />
        </div>
      </ConfigProvider>
      <AutoRun />
    </MemoryRouter>
  </QueryClientProvider>,
);
