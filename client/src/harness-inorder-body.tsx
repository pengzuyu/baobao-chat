/**
 * 走查夹具（临时不入库）：验证 2026-12-03「正文按序下铺 + 思考单行 ticker 两端统一」——
 * A. 工作台运行中：多步正文留在顺序位置（不拎底替代）、当前正文带光标、底部答案块不存在；
 *    思考流式=单行 ticker（无全文展开）、完毕=折叠只留标题行。
 * B. 工作台收口：折叠行+最终回答常开（仅一份），中间正文随过程折叠、展开可见。
 * C. IM 卡运行中（AgentProcessCard live）：结论段按序就地渲染（末段带光标），
 *    思考=单行 ticker；收口（done）：过程折叠、最终结论常开卡底。
 * 直挂 TurnBlock/AgentProcessCard，不经页面/store，无需凭据。断言挂载后自动跑。
 */
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { TurnBlock } from './features/agent/components/stream/TurnBlock';
import { AgentProcessCard, type AgentCardBody } from './shared/components/AgentProcessCard';
import type { StreamItem } from './features/agent/store/agent';
import type { PermissionDecision } from './features/agent/components/PermissionCard';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

/* ── 构造 StreamItem 的最小工厂 ── */
const user = (text: string, extra: Partial<Extract<StreamItem, { kind: 'user' }>> = {}): StreamItem => ({
  kind: 'user', key: 'u0', text, ts: Date.now() - 60_000, ...extra,
});
const think = (key: string, text: string, streaming: boolean): StreamItem => ({ kind: 'reasoning', key, text, streaming });
const text = (key: string, s: string, streaming = false): StreamItem => ({ kind: 'agentText', key, text: s, streaming });
const tool = (key: string, name: string, ok: boolean | undefined): StreamItem => ({
  kind: 'tool',
  key,
  call: { type: 'toolCall', sessionId: 's', callId: key, tool: name, args: { query: 'x' }, risk: 'low', parallel: false, source: 'self' },
  result: ok === undefined ? undefined : { type: 'toolResult', sessionId: 's', callId: key, ok, summary: 'ok', truncated: false },
});

/* ── DOM 断言小工具 ── */
/** 含指定文本的最深叶子（MarkdownText/卡片文本都归一为叶子判定） */
function leavesWith(root: ParentNode, marker: string): Element[] {
  return Array.from(root.querySelectorAll('*')).filter(
    (el) => el.children.length === 0 && (el.textContent ?? '').includes(marker),
  );
}
function orderedBefore(a: Element, b: Element): boolean {
  return (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
}

/* ── A+B. 工作台 TurnBlock ── */
const A_ITEMS: StreamItem[] = [
  user('多步正文按序下铺', { llmCalls: 4 }),
  think('r1', '先搜广播相关实现。\n第二步要读文件确认。', false),
  text('t1', '第一步中间正文：先定位指令广播的实现位置。'),
  tool('c1', 'grep_files', true),
  think('r2', '正在阅读 InstructTools.java 的广播入口……找到 sendBroadcast 调用链。', true),
  text('t2', '第二步正文流式中：广播入口在 InstructTools.sendBroadcast，定时任务侧没有接线。', true),
  tool('c2', 'read_file', undefined),
];
const B_ITEMS: StreamItem[] = [
  user('收口折叠样例', { turnDoneAt: Date.now() - 1000, llmCalls: 3 }),
  think('r1', '先看仓库结构。', false),
  text('t1', '收口中间正文：这条应随过程折叠。'),
  tool('c1', 'grep_files', true),
  text('t2', '收口最终回答正文：只有这一份常开在底部。'),
];
const noopRespond = (_d: PermissionDecision) => undefined;

function WorkbenchPanel() {
  const runRef = useRef(false);
  useEffect(() => {
    if (runRef.current) return;
    runRef.current = true;
    setTimeout(() => {  // rAF 在后台标签页会被暂停，断言用 setTimeout 驱动
      const run = document.querySelector('[data-testid=a-host]')!;
      // A1 正文按序：t1 在工具行前、t2 在工具行后、t2 在 t1 之后
      const l1 = leavesWith(run, '第一步中间正文');
      const l2 = leavesWith(run, '第二步正文流式中');
      const lg = leavesWith(run, '搜内容');
      const lr = leavesWith(run, '读取');
      const okOrder = l1.length === 1 && l2.length === 1 && lg.length >= 1 && lr.length >= 1
        && orderedBefore(l1[0], lg[0]) && orderedBefore(lg[0], l2[0]) && orderedBefore(l2[0], lr[0]);
      log(`A1 正文按序（t1→搜内容→t2→读取）: ${okOrder ? '✅' : `❌ l1=${l1.length} lg=${lg.length} l2=${l2.length} lr=${lr.length}`}`);
      // A2 运行中无底部答案块（不拎底）、当前正文只有一份
      const bottom = run.querySelectorAll('[data-testid=agent-answer-wrap]').length;
      log(`A2 运行中底部答案块=${bottom === 0 ? '✅ 不存在' : '❌ 仍拎底'}，当前正文份数=${l2.length === 1 ? '✅ 1' : '❌'}`);
      // A3 当前正文带流式光标（AnswerInPlace），中间正文弱化（MidText 左边框）
      const cursor = l2[0]?.closest('div')?.parentElement?.querySelector('span[aria-hidden]') != null;
      let weakened = false;
      for (let el = l1[0]?.parentElement; el && el !== run; el = el.parentElement) {
        if ((el.getAttribute('style') ?? '').includes('border-left')) { weakened = true; break; }
      }
      log(`A3 当前正文流式光标=${cursor ? '✅' : '❌'} 中间正文弱化=${weakened ? '✅' : '❌'}`);
      // A4 思考两端统一：流式=单行 ticker（有 .rb-ticker、无展开全文），完毕=折叠只留标题
      const tickers = run.querySelectorAll('.rb-ticker');
      const titles = Array.from(run.querySelectorAll('button')).filter((b) => {
        const t = b.textContent ?? '';
        return t.includes('思考过程') || t.includes('思考中');
      });
      // 思考块（ReasoningBlock 根 div）内不应有展开全文 pre（MarkdownText 的代码 pre 除外域）
      const preInThink = Array.from(run.querySelectorAll('pre')).some((pre) => !!pre.closest('div')?.querySelector('button')?.textContent?.includes('思考'));
      const tickerText = tickers[0]?.textContent ?? '';
      log(`A4 ticker=${tickers.length === 1 ? '✅ 1 条（仅流式段）' : `❌ ${tickers.length}`} 思考全文展开=${preInThink ? '❌' : '✅ 无'} 标题行=${titles.length === 2 ? '✅ 2（完毕+流式）' : `❌ ${titles.length}`} ticker 显示当前行=${tickerText.includes('InstructTools') ? '✅' : `❌（${tickerText}）`}`);

      const done = document.querySelector('[data-testid=b-host]')!;
      // B1 收口：折叠行+最终回答常开且仅一份，中间正文默认不可见
      const answer = done.querySelectorAll('[data-testid=agent-answer-wrap]');
      const midVisible = leavesWith(done, '收口中间正文').length;
      const foldRow = Array.from(done.querySelectorAll('button')).some((b) => (b.textContent ?? '').includes('次LLM调用'));
      log(`B1 折叠行=${foldRow ? '✅' : '❌'} 最终回答=${answer.length === 1 && (answer[0].textContent ?? '').includes('收口最终回答正文') ? '✅ 仅一份' : `❌ ${answer.length}`} 中间正文默认隐藏=${midVisible === 0 ? '✅' : '❌'}`);
      // B2 点折叠行展开：中间正文可见
      (Array.from(done.querySelectorAll('button')).find((b) => (b.textContent ?? '').includes('次LLM调用')) as HTMLButtonElement | undefined)?.click();
      setTimeout(() => {
        const midAfter = leavesWith(done, '收口中间正文').length;
        log(`B2 展开过程可见中间正文=${midAfter >= 1 ? '✅' : '❌'}`);
        log('走查完成');
      }, 300);
    }, 300);
  }, []);
  return (
    <>
      <div className="panel">
        <h5 style={{ margin: '0 0 8px' }}>A. 工作台运行中（active）：正文按序下铺+思考 ticker</h5>
        <div data-testid="a-host">
          <TurnBlock user={A_ITEMS[0] as Extract<StreamItem, { kind: 'user' }>} items={A_ITEMS.slice(1)} active onRespond={noopRespond} />
        </div>
      </div>
      <div className="panel">
        <h5 style={{ margin: '0 0 8px' }}>B. 工作台收口：折叠行+最终回答常开</h5>
        <div data-testid="b-host">
          <TurnBlock user={B_ITEMS[0] as Extract<StreamItem, { kind: 'user' }>} items={B_ITEMS.slice(1)} active={false} onRespond={noopRespond} />
        </div>
      </div>
    </>
  );
}

/* ── C. IM 卡 AgentProcessCard ── */
const C_RUNNING: AgentCardBody = {
  kind: 'embedded_agent',
  status: 'running',
  stages: [
    { t: 'thinking', digest: '先搜广播实现。\n再对照定时任务工具面。', streaming: true },
    { t: 'tool', name: 'grep_files', status: 'ok', ms: 496, summary: '命中 3 处', command: 'grep -r broadcast' },
    { t: 'conclusion', md: '卡内第一步结论：广播只在指令通道。' },
    { t: 'thinking', digest: '确认定时任务侧没有接线。', streaming: false },
    { t: 'tool', name: 'read_file', status: 'running' },
    { t: 'conclusion', md: '卡内最终段结论：当前设计不允许定时任务调用广播。' },
  ],
  started_at: Date.now() - 30_000,
};
const C_DONE: AgentCardBody = {
  kind: 'embedded_agent',
  status: 'done',
  stages: [
    { t: 'thinking', digest: '先搜实现。' },
    { t: 'tool', name: 'grep_files', status: 'ok', ms: 400, summary: 'ok' },
    { t: 'conclusion', md: '收口中间结论：这条应折叠。' },
    { t: 'conclusion', md: '收口最终结论：只有这一份常开卡底。' },
  ],
  started_at: Date.now() - 60_000,
  ended_at: Date.now() - 1000,
};

function ImCardPanel() {
  const runRef = useRef(false);
  useEffect(() => {
    if (runRef.current) return;
    runRef.current = true;
    setTimeout(() => {  // rAF 在后台标签页会被暂停，断言用 setTimeout 驱动
      const run = document.querySelector('[data-testid=c-host]')!;
      // C1 结论按序：中间结论在工具行之间、最终段最后、各只有一份
      const mid = leavesWith(run, '卡内第一步结论');
      const last = leavesWith(run, '卡内最终段结论');
      const tool2 = leavesWith(run, 'read_file');
      const okOrder = mid.length === 1 && last.length === 1 && tool2.length >= 1 && orderedBefore(mid[0], tool2[0]) && orderedBefore(tool2[0], last[0]);
      log(`C1 结论按序就地（中→工具→末）各一份: ${okOrder ? '✅' : `❌ mid=${mid.length} last=${last.length}`}`);
      // C2 末段流式光标 + 思考单行 ticker（仅 streaming 段）
      const cursor = last[0]?.closest('div')?.parentElement?.querySelector('span[aria-hidden]') != null
        || last[0]?.closest('div')?.querySelector('span[aria-hidden]') != null;
      const tickers = run.querySelectorAll('.rb-ticker');
      log(`C2 末段光标=${cursor ? '✅' : '❌'} ticker=${tickers.length === 1 ? '✅ 1（仅流式思考段）' : `❌ ${tickers.length}`}（另一段思考完毕应折叠）`);
      const done = document.querySelector('[data-testid=d-host]')!;
      // D 收口卡：过程折叠（中间结论不可见）、最终结论常开一份；展开可见
      const foldedHidden = leavesWith(done, '收口中间结论').length === 0;
      const finals = leavesWith(done, '收口最终结论');
      log(`D1 收口卡过程折叠=${foldedHidden ? '✅' : '❌'} 最终结论常开=${finals.length === 1 ? '✅' : `❌ ${finals.length}`}`);
      const toggle = Array.from(done.querySelectorAll('button')).find((b) => (b.textContent ?? '').includes('已深度思考')) as HTMLButtonElement | undefined;
      toggle?.click();
      setTimeout(() => {
        const midAfter = leavesWith(done, '收口中间结论').length;
        log(`D2 展开过程可见中间结论=${midAfter >= 1 ? '✅' : '❌'}`);
        log('走查完成');
      }, 300);
    }, 300);
  }, []);
  return (
    <>
      <div className="panel">
        <h5 style={{ margin: '0 0 8px' }}>C. IM 卡运行中（live）：结论就地+思考 ticker</h5>
        <div data-testid="c-host">
          <AgentProcessCard body={C_RUNNING} live testId="c-card" />
        </div>
      </div>
      <div className="panel">
        <h5 style={{ margin: '0 0 8px' }}>D. IM 卡收口（done）：过程折叠+结论常开</h5>
        <div data-testid="d-host">
          <AgentProcessCard body={C_DONE} testId="d-card" />
        </div>
      </div>
    </>
  );
}

function App() {
  return (
    <ConfigProvider>
      <WorkbenchPanel />
      <ImCardPanel />
      <pre id="log" />
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
