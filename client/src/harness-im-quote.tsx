/**
 * 走查夹具（临时不入库）：验证 2026-12-01「机器人模式引用上下文」——
 * ① quoteContext：构建/解析 round trip（含多行 digest 压平、无标记放过）；
 * ② roundQuestion* 内核：引用块剥离+【上下文】/【补充说明】指令场景共存；
 * ③ KV 恢复链路：seed 含 reply 的轮次记录 → restoreAgentRounds → 提问气泡
 *    ext.reply_digest 重建（引用条数据源）；
 * ④ UserBlock：标记文本渲染引用条+剥离正文；点击引用条 → setPendingLocate +
 *    navigate（MemoryRouter 内断言路由变化与 store 交接）。
 * IndexedDB（localMetaSet/Get）浏览器环境原生可用，免打桩。
 */
import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Button, ConfigProvider, Space, Typography } from 'antd';
import { MemoryRouter, useLocation } from 'react-router-dom';
import { UserBlock } from './features/agent/components/stream/UserBlock';
import { buildQuoteBlock, splitQuoteBlock, type QuoteRef } from './features/im/agent/quoteContext';
import { roundQuestionFullOf, roundQuestionOf, roundReplyOf, restoreAgentRounds } from './features/im/agent/embedded';
import { localMetaSet } from './shared/api/localdb';
import { useImStore } from './features/im/store/im';
import type { StreamItem } from './features/agent/store/agent';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

/* ── ① quoteContext round trip ── */
function runQuoteContext() {
  const ref: QuoteRef = { convId: 'c1', seq: 42, sender: '同事甲', digest: '第一行\n第二行 摘要' };
  const full = `${buildQuoteBlock(ref)}帮我总结这份材料`;
  const c1 = full.startsWith('[引用消息 conv=c1 seq=42]\n同事甲：第一行 第二行 摘要\n\n帮我总结这份材料');
  const parsed = splitQuoteBlock(full);
  const c2 = parsed.quote?.convId === 'c1' && parsed.quote?.seq === 42 && parsed.quote?.sender === '同事甲' && parsed.quote?.digest === '第一行 第二行 摘要';
  const c3 = parsed.question === '帮我总结这份材料';
  const plain = splitQuoteBlock('普通问题不带标记');
  const c4 = plain.quote === null && plain.question === '普通问题不带标记';
  log(`1 构建=${c1 ? '✅' : '❌'} 解析=${c2 ? '✅' : '❌'} 剥离=${c3 ? '✅' : '❌'} 无标记放过=${c4 ? '✅' : '❌'}`);
  return full;
}

/* ── ② roundQuestion* 内核 ── */
function userItem(text: string): StreamItem {
  return { kind: 'user', key: 'u-test', text, ts: Date.now() } as StreamItem;
}
function runRoundQuestions(full: string) {
  const items = [userItem(full)];
  const c1 = roundQuestionFullOf(items) === '帮我总结这份材料';
  const c2 = roundReplyOf(items)?.seq === 42 && roundReplyOf(items)?.sender === '同事甲';
  const cmd = roundQuestionFullOf([userItem('【上下文】继续')]);
  const c3 = cmd === '' && roundReplyOf([userItem('【上下文】继续')]) === null;
  const supp = roundQuestionFullOf([userItem('【补充说明】换个角度再答')]);
  const c4 = supp === '换个角度再答';
  const head = roundQuestionOf([userItem(`${buildQuoteBlock({ convId: 'c1', seq: 1, sender: '甲', digest: '很长'.repeat(30) })}问题`)]);
  const c5 = !!head && head.length <= 31 && !head.includes('[引用消息');
  log(`2 全文剥离=${c1 ? '✅' : `❌（${roundQuestionFullOf(items)}）`} 引用解析=${c2 ? '✅' : '❌'} 纯指令=${c3 ? '✅' : '❌'} 补充说明=${c4 ? '✅' : '❌'} 卡头30字=${c5 ? '✅' : `❌（${head}）`}`);
}

/* ── ③ KV 恢复链路：含 reply 记录 → 恢复气泡引用条 ── */
async function runRestore() {
  const convId = 'c-restore';
  const record = {
    clientMsgId: 'round-1',
    question: '帮我总结这份材料',
    reply: { convId, seq: 42, sender: '同事甲', digest: '原消息摘要' },
    body: { kind: 'embedded_agent', session_id: 's1', status: 'done', stages: [], question: '帮我总结这份材料' },
    ts: Date.now(),
  };
  await localMetaSet(`agent_rounds:${convId}`, [record]);
  await restoreAgentRounds(convId, 'u-me');
  const msgs = useImStore.getState().messagesByConv[convId] ?? [];
  const q = msgs.find((m) => m.clientMsgId === 'round-1-q');
  const d = q?.ext?.reply_digest;
  const c1 = !!d && d.seq === 42 && d.sender_name === '同事甲' && d.digest === '原消息摘要';
  const c2 = !!q && (q.body as { text?: string }).text === '帮我总结这份材料';
  const card = msgs.find((m) => m.clientMsgId === 'round-1');
  const c3 = !!card && card.type === 'agent_card';
  log(`3 恢复气泡引用条=${c1 ? '✅' : '❌'} 问题正文=${c2 ? '✅' : '❌'} 过程卡=${c3 ? '✅' : '❌'}`);
}

/* ── ④ UserBlock 渲染+跳转（Location 探针回显路由） ── */
function LocationProbe() {
  const loc = useLocation();
  (window as unknown as { __route?: string }).__route = loc.pathname;
  return null;
}
function UserBlockPanel() {
  const full = `${buildQuoteBlock({ convId: 'c-jump', seq: 7, sender: '同事乙', digest: '被引用的消息内容' })}这是什么意思？`;
  return (
    <MemoryRouter initialEntries={['/agent/s/x']}>
      <LocationProbe />
      <UserBlock text={full} />
      <UserBlock text="普通工作台提问（无引用）" />
    </MemoryRouter>
  );
}
function runUserBlockAssert() {
  const bar = document.querySelector('[data-testid=agent-user-quote]');
  const text = bar?.textContent ?? '';
  const c1 = !!bar && text.includes('同事乙') && text.includes('被引用的消息内容');
  const bubbles = Array.from(document.querySelectorAll('[data-testid=agent-user-quote]'));
  const c2 = bubbles.length === 1; // 无引用提问不渲染引用条
  (bar as HTMLElement | null)?.click();
  return { c1, c2 };
}

function App() {
  const [full, setFull] = useState('');
  return (
    <ConfigProvider>
      <div className="panel">
        <Typography.Title level={5}>①②③ 引用块/轮次内核/KV 恢复</Typography.Title>
        <Space wrap>
          <Button
            data-testid="run-core"
            onClick={() => {
              const f = runQuoteContext();
              runRoundQuestions(f);
              setFull(f);
              void runRestore();
            }}
          >
            跑核心断言
          </Button>
        </Space>
      </div>
      <div className="panel">
        <Typography.Title level={5}>④ UserBlock 引用条渲染+点击跳转</Typography.Title>
        <UserBlockPanel />
        <Button
          data-testid="run-ub-assert"
          onClick={() => {
            const { c1, c2 } = runUserBlockAssert();
            setTimeout(() => {
              const route = (window as unknown as { __route?: string }).__route;
              const loc = useImStore.getState().pendingLocate;
              log(`4 引用条渲染=${c1 ? '✅' : '❌'} 无引用不出条=${c2 ? '✅' : '❌'} 跳转=${route === '/im/c/c-jump' ? '✅' : `❌（${route}）`} 定位交接=${loc && loc.convId === 'c-jump' && loc.seq === 7 ? '✅' : '❌'}`);
            }, 50);
          }}
        >
          断言引用条+跳转
        </Button>
        {full ? <div style={{ fontSize: 12, color: '#888', marginTop: 8 }}>发给 Agent 的全文见控制台</div> : null}
      </div>
      <div className="panel">
        <Button data-testid="err-check" onClick={() => log(`页面错误=${(window as unknown as { __errs: string[] }).__errs.length === 0 ? '✅ 无' : `❌ ${(window as unknown as { __errs: string[] }).__errs.join(' | ')}`}`)}>
          错误检查
        </Button>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
