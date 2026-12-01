/**
 * 走查夹具（临时不入库）：验证 2026-12-01 输入框自动聚焦——
 * ① 挂载即聚焦（进入聊天页面）：contenteditable 编辑器获得焦点；
 * ② 切机器人模式：textarea 获得焦点（光标末尾）；切回：编辑器重新获得焦点；
 * ③ 切会话（convId 变化）：编辑器重新获得焦点。
 * 直挂 MessageInput（stub 回调），不经 ChatPage，无需后端凭据。
 */
declare global {
  interface Window {
    /** 错误收集（harness-im-focus.html 里 window.onerror 挂入） */
    __errs: string[];
  }
}
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Button, ConfigProvider, Divider, Space, Typography } from 'antd';
import { MessageInput } from './features/im/components/MessageInput';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

/** 焦点判定：activeElement 的 testid（未聚焦=body） */
const activeTestId = (): string => {
  const el = document.activeElement as HTMLElement | null;
  return el?.getAttribute?.('data-testid') ?? el?.tagName.toLowerCase() ?? 'null';
};

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

function FocusPanel() {
  const [convId, setConvId] = useState('conv-A');
  const [agentMode, setAgentMode] = useState(false);
  const [draft, setDraft] = useState('');
  const started = useRef(false);

  useEffect(() => {
    if (started.current) return;
    started.current = true;
    void (async () => {
      await sleep(120);
      log(`C1 挂载即聚焦（进入会话）：${activeTestId() === 'chat-input-rich' ? '✅' : '❌'} active=${activeTestId()}`);

      // 切机器人模式：点左上角 bot 按钮（真实点击路径），随后 textarea 应自动聚焦
      (document.querySelector('[data-testid="agent-mode-btn"]') as HTMLButtonElement | null)?.click();
      await sleep(120);
      log(`C2 切机器人模式→textarea 聚焦：${activeTestId() === 'chat-input-textarea' ? '✅' : '❌'} active=${activeTestId()}`);

      // 切回普通模式：编辑器应自动聚焦
      (document.querySelector('[data-testid="agent-mode-btn"]') as HTMLButtonElement | null)?.click();
      await sleep(120);
      log(`C3 切回普通→编辑器聚焦：${activeTestId() === 'chat-input-rich' ? '✅' : '❌'} active=${activeTestId()}`);

      // 切会话：编辑器应重新聚焦
      setConvId('conv-B');
      await sleep(120);
      log(`C4 切会话→编辑器聚焦：${activeTestId() === 'chat-input-rich' ? '✅' : '❌'} active=${activeTestId()}`);

      log(window.__errs.length > 0 ? `页面错误：${window.__errs.join(' | ')}` : '页面零错误 ✅');
    })();
  }, []);

  return (
    <div className="panel">
      <Typography.Title level={5}>C. 输入框自动聚焦（进入会话/切机器人模式）</Typography.Title>
      <Space style={{ marginBottom: 8 }}>
        <Button size="small" onClick={() => setConvId((c) => (c === 'conv-A' ? 'conv-B' : 'conv-A'))}>手动切会话</Button>
        <Button size="small" onClick={() => setAgentMode((v) => !v)}>手动切机器人模式</Button>
      </Space>
      <MessageInput
        convId={convId}
        agentMode={agentMode}
        onToggleAgentMode={() => setAgentMode((v) => !v)}
        draft={draft}
        onDraftChange={setDraft}
        onSend={() => undefined}
        onSendRich={() => true}
        replyTo={null}
        onCancelReply={() => undefined}
        editing={null}
        onCancelEdit={() => undefined}
        onEditSubmit={() => undefined}
        mentionCandidates={[]}
      />
      <Divider style={{ margin: '12px 0 4px' }} />
      <span style={{ fontSize: 12, color: '#888' }}>当前焦点 testid：{activeTestId()}</span>
    </div>
  );
}

function App() {
  return (
    <ConfigProvider
      theme={{ token: { colorPrimary: '#1677ff' } }}
    >
      <FocusPanel />
      <div id="log" />
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
