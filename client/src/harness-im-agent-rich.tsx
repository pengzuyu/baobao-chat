/**
 * 走查夹具（临时不入库）：验证 2026-12-01「机器人对话模式图文混排与普通对话统一」——
 * ① agentMode 输入框=同一 contenteditable 混排编辑器（无 textarea/待发条，切模式编辑器
 *   节点不重挂）；② collectAgentPlan：文字投影+路径附件+携带 path 的 segs（DOM 顺序
 *   交错）；③ 本机提问气泡混排渲染（RichContent path 分支：文件卡/图片无 asset 降级）。
 * 直挂 MessageInput/useRichEditor/MessageBubble + im store，不经 ChatPage，无需凭据
 * （浏览器无 invoke：statAttachments/粘贴落盘走 error toast 属预期，assetUrlSafe 走降级）。
 */
import { useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Button, ConfigProvider, Space, Typography } from 'antd';
import { MessageBubble } from './features/im/components/MessageBubble';
import { useRichEditor } from './features/im/components/useRichEditor';
import { MessageInput } from './features/im/components/MessageInput';
import { useImStore } from './features/im/store/im';
import type { ContentSeg, Message } from './features/im/model/types';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

/* ── A. collectAgentPlan / insertPath 探针（useRichEditor 直用）── */
function ProbePanel() {
  const probe = useRichEditor();
  const hostRef = useRef<HTMLDivElement>(null);
  const run = () => {
    const plan = probe.collectAgentPlan();
    log(`A 收集：text=${JSON.stringify(plan.text)}`);
    log(`A segs=${JSON.stringify(plan.segs)}`);
    log(`A atts=${JSON.stringify(plan.atts)}`);
    const ok =
      plan.text === '前文后' &&
      plan.segs.length === 5 &&
      plan.segs[0].t === 'text' &&
      plan.segs[1].t === 'img' &&
      plan.segs[1].path === '/tmp/截图-a.png' &&
      plan.segs[2].t === 'text' &&
      plan.segs[3].t === 'file' &&
      plan.segs[3].path === '/tmp/季度报告.docx' &&
      plan.atts.length === 2 &&
      plan.atts[0].kind === 'image' &&
      plan.atts[1].kind === 'file';
    log(`A 断言（交错顺序/路径/kind）: ${ok ? '✅' : '❌'}`);
  };
  return (
    <div className="panel">
      <Typography.Title level={5}>A. useRichEditor 路径附件探针</Typography.Title>
      <Space wrap style={{ marginBottom: 8 }}>
        <Button
          data-testid="a-type"
          onClick={() => {
            probe.insertTextAtCaret('前');
            probe.insertPath({ path: '/tmp/截图-a.png', name: '截图-a.png', size: 1234, kind: 'image' });
            probe.insertTextAtCaret('文');
            probe.insertPath({ path: '/tmp/季度报告.docx', name: '季度报告.docx', size: 2048, kind: 'file' });
            probe.insertTextAtCaret('后');
          }}
        >
          组装混排（文字+路径图+文字+路径文件）
        </Button>
        <Button data-testid="a-collect" onClick={run}>
          collectAgentPlan 断言
        </Button>
        <Button data-testid="a-clear" onClick={() => probe.clear()}>
          清空
        </Button>
      </Space>
      <div ref={probe.edRef} contentEditable suppressContentEditableWarning data-testid="a-editor" style={{ minHeight: 60, border: '1px solid #ccc', borderRadius: 8, padding: 8, whiteSpace: 'pre-wrap' }} />
      <div ref={hostRef} />
    </div>
  );
}

/* ── B. MessageInput 机器人模式统一编辑器 ── */
function AgentInputPanel() {
  const [draft, setDraft] = useState('');
  const [agentMode, setAgentMode] = useState(true);
  const [lastSend, setLastSend] = useState('');
  return (
    <div className="panel">
      <Typography.Title level={5}>B. MessageInput agentMode（应无 textarea；编辑器与普通模式同款）</Typography.Title>
      <Space wrap style={{ marginBottom: 8 }}>
        <Button
          data-testid="b-assert-structure"
          onClick={() => {
            const rich = document.querySelector('[data-testid=b-rich-host] [data-testid=chat-input-rich]');
            const ta = document.querySelector('[data-testid=b-rich-host] [data-testid=chat-input-textarea]');
            const strip = document.querySelector('[data-testid=b-rich-host] .bbc-attachment-strip');
            log(`B 结构：rich编辑器=${rich ? '✅' : '❌'} textarea=${ta ? '❌ 仍存在' : '✅ 已退役'} 待发条=${strip ? '❌' : '✅ 无'}`);
          }}
        >
          结构断言
        </Button>
        <Button
          data-testid="b-assert-placeholder"
          onClick={() => {
            const spans = Array.from(document.querySelectorAll('[data-testid=b-rich-host] span[aria-hidden]'));
            const t = spans.map((s) => s.textContent).join('');
            log(`B 占位文案含「机器人提问」=${t.includes('向机器人提问') ? '✅' : `❌（${t}）`}`);
          }}
        >
          占位断言
        </Button>
        <Button
          data-testid="b-mark-node"
          onClick={() => {
            const rich = document.querySelector('[data-testid=b-rich-host] [data-testid=chat-input-rich]') as HTMLElement | null;
            if (rich) rich.dataset.keep = '1';
            log('B 已标记编辑器 DOM 节点（切模式后核对不重挂）');
          }}
        >
          标记编辑器节点
        </Button>
        <Button data-testid="b-toggle" onClick={() => setAgentMode((v) => !v)}>
          切换机器人模式（当前 {String(agentMode)}）
        </Button>
        <Button
          data-testid="b-assert-node"
          onClick={() => {
            const rich = document.querySelector('[data-testid=b-rich-host] [data-testid=chat-input-rich]') as HTMLElement | null;
            log(`B 编辑器节点未重挂=${rich?.dataset.keep === '1' ? '✅' : '❌'}`);
          }}
        >
          核对节点不重挂
        </Button>
      </Space>
      <div data-testid="b-rich-host">
        <MessageInput
          convId="c-agent"
          draft={draft}
          onDraftChange={setDraft}
          onSend={(text, atts, segs) => {
            setLastSend(JSON.stringify({ text, atts, segs: segs ?? null }));
            return true;
          }}
          onSendRich={() => true}
          replyTo={null}
          onCancelReply={() => undefined}
          editing={null}
          onCancelEdit={() => undefined}
          onEditSubmit={() => undefined}
          mentionCandidates={[]}
          agentMode={agentMode}
          onToggleAgentMode={() => setAgentMode((v) => !v)}
        />
      </div>
      <div style={{ marginTop: 8, fontSize: 12, color: '#555' }}>草稿回显：{draft || '（空）'}</div>
      <div style={{ marginTop: 4, fontSize: 12, color: '#555' }}>onSend 最近收参：{lastSend || '（未发送）'}</div>
    </div>
  );
}

/* ── C. 本机提问气泡混排渲染（path 段走 RichContent）── */
const CONV = 'c-q';
let seeded = false;
function BubblePanel() {
  const table = useImStore((s) => s.messagesByConv);
  const msgs = (table[CONV] ?? []).filter((m) => m.localState === 'local');
  if (!seeded) {
    seeded = true;
    const segs: ContentSeg[] = [
      { t: 'text', s: '帮我分析这份季度报告，重点看第三页：' },
      { t: 'img', file_id: '', name: '截图-b.png', path: '/tmp/截图-b.png' },
      { t: 'file', file_id: '', name: '季度报告.docx', size: 3145728, ext: 'docx', path: '/tmp/季度报告.docx' },
    ];
    useImStore.getState().appendLocalQuestion(CONV, '帮我分析这份季度报告，重点看第三页：', segs);
  }
  const m: Message | undefined = msgs[msgs.length - 1];
  return (
    <div className="panel">
      <Typography.Title level={5}>C. 本机提问气泡（seg.path 混排渲染）</Typography.Title>
      <Button
        data-testid="c-assert"
        onClick={() => {
          const rich = document.querySelector('[data-testid=c-host] [data-testid=rich-content]');
          const fileCard = document.querySelector('[data-testid=c-host] [data-testid=rich-file-card]');
          const imgErr = document.querySelector('[data-testid=c-host] [data-testid=rich-image-error]');
          const strip = document.querySelector('[data-testid=c-host] .bbc-attachment-strip');
          log(
            `C 渲染：rich-content=${rich ? '✅' : '❌'} 文件卡=${fileCard ? '✅' : '❌'} 图片降级错误卡=${imgErr ? '✅（浏览器无 asset 协议，预期降级）' : '❌'} 旧附件条=${strip ? '❌ 仍存在' : '✅ 无'}`,
          );
        }}
      >
        渲染断言
      </Button>
      <div data-testid="c-host" style={{ marginTop: 8 }}>
        {m ? (
          <MessageBubble message={m} mine myUid="u1" onRetry={() => undefined} />
        ) : (
          <span>（未播种）</span>
        )}
      </div>
    </div>
  );
}

function App() {
  return (
    <ConfigProvider>
      <ProbePanel />
      <AgentInputPanel />
      <BubblePanel />
      <pre id="log" />
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
