/**
 * 用户消息气泡（D33 拍板 #1 修订 2026-11-17 二改：回归右对齐主色气泡——
 * 黑白反色：主色底+基色字，token 随 D27 主题/accent 切换联动；agent 侧保持平铺流）。
 * memo：流式期间 store 每 delta set，历史行跳过重渲。
 * 附件（2026-11-26）：文字段+附件段同气泡分段（图片网格/文件卡，见 AttachmentList）；
 * 历史回放条目同构渲染（WAL attachments 投影）。
 * 引用条（2026-12-01 机器人模式引用提问）：提问全文前置 quoteContext 文本标记
 * （RT user.text 原样落 WAL，工作台历史回放零协议改动可见）——此处解析剥离，
 * 渲染引用条（主色底上用半透明白反色），点击跳聊天页并定位原消息。
 */

import { memo, useMemo } from 'react';
import { theme } from 'antd';
import { useNavigate } from 'react-router-dom';
import { AttachmentList } from '../../../../shared/attachments/components';
import type { AttachmentMeta } from '../../../../shared/attachments';
import { useImStore } from '../../../im/store/im';
import { splitQuoteBlock } from '../../../im/agent/quoteContext';

export const UserBlock = memo(function UserBlock({ text, attachments }: { text: string; attachments?: AttachmentMeta[] }) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  // 提问全文可能前置引用块（机器人模式引用提问）——剥离渲染为引用条，正文只显示问题
  const { quote, question } = useMemo(() => splitQuoteBlock(text), [text]);
  /** 点击引用条：跳会话 + 定位（跨页定位经 store 交接，ChatPage 滚动 + 闪烁，
   *  同收藏页/搜索跳转同款机制）；已是本会话（聊天页内嵌区）时 navigate 同址无跳转，
   *  pendingLocate effect 照常消费定位 */
  const jumpQuote = () => {
    if (!quote) return;
    useImStore.getState().setPendingLocate({ convId: quote.convId, seq: quote.seq });
    navigate(`/im/c/${quote.convId}`);
  };
  return (
    <div style={{ display: 'flex', justifyContent: 'flex-end', alignSelf: 'stretch' }}>
      <div
        style={{
          maxWidth: '88%',
          padding: '8px 12px',
          borderRadius: token.borderRadiusLG,
          borderTopRightRadius: 2,
          fontSize: token.fontSize,
          lineHeight: 1.7,
          wordBreak: 'break-word',
          minWidth: 0,
          whiteSpace: 'pre-wrap',
          background: token.colorPrimary,
          color: token.colorBgBase,
        }}
      >
        {quote ? (
          <div
            title="查看原消息"
            data-testid="agent-user-quote"
            role="button"
            tabIndex={0}
            onClick={jumpQuote}
            onKeyDown={(e) => e.key === 'Enter' && jumpQuote()}
            style={{
              background: 'rgba(255,255,255,0.18)',
              borderLeft: '3px solid rgba(255,255,255,0.85)',
              borderRadius: 4,
              padding: '4px 8px',
              marginBottom: 4,
              cursor: 'pointer',
              maxWidth: 360,
            }}
          >
            <div style={{ fontSize: 12, fontWeight: 500 }}>{quote.sender}</div>
            <div style={{ fontSize: 12, opacity: 0.85, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{quote.digest}</div>
          </div>
        ) : null}
        {attachments && attachments.length > 0 ? <AttachmentList attachments={attachments} /> : null}
        {question}
      </div>
    </div>
  );
});
