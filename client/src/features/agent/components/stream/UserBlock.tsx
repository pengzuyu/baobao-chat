/**
 * 用户消息气泡（D33 拍板 #1 修订 2026-11-17 二改：回归右对齐主色气泡——
 * 黑白反色：主色底+基色字，token 随 D27 主题/accent 切换联动；agent 侧保持平铺流）。
 * memo：流式期间 store 每 delta set，历史行跳过重渲。
 * 附件（2026-11-26）：文字段+附件段同气泡分段（图片网格/文件卡，见 AttachmentList）；
 * 历史回放条目同构渲染（WAL attachments 投影）。
 * 引用条（2026-12-01 机器人模式引用提问）：提问全文前置 quoteContext 文本标记
 * （RT user.text 原样落 WAL，工作台历史回放零协议改动可见）——此处解析剥离，
 * 渲染引用条（主色底上用半透明白反色），点击跳聊天页并定位原消息。
 * 悬停操作（2026-12-03 消息复制/编辑重发）：气泡左侧浮现复制/编辑图标
 * （复制=原文进剪贴板；编辑=回填输入框，发送时经 RT 回退此消息及其后回答）——
 * 仅工作台主时间线传入 onEditMessage 才有编辑入口，须会话空闲（运行中隐藏）。
 */

import { memo, useMemo, useRef, useState } from 'react';
import { theme, Tooltip } from 'antd';
import { useNavigate } from 'react-router-dom';
import { Check, Copy, Pencil, Bell } from 'lucide-react';
import { AttachmentList } from '../../../../shared/attachments/components';
import type { AttachmentMeta } from '../../../../shared/attachments';
import type { StreamItem } from '../../store/agent';
import { useImStore } from '../../../im/store/im';
import { splitQuoteBlock } from '../../../im/agent/quoteContext';

type UserItem = Extract<StreamItem, { kind: 'user' }>;

/** 悬浮图标钮（复制/编辑）：透明底小方钮，悬停换主题色 */
function IconAction({ label, onClick, children, accent }: { label: string; onClick: () => void; children: React.ReactNode; accent?: boolean }) {
  const { token } = theme.useToken();
  return (
    <Tooltip title={label} mouseEnterDelay={0.3}>
      <button
        type="button"
        aria-label={label}
        data-testid={label === '复制消息' ? 'agent-user-copy' : 'agent-user-edit'}
        onClick={onClick}
        onMouseEnter={(e) => {
          e.currentTarget.style.color = token.colorPrimary;
        }}
        onMouseLeave={(e) => {
          e.currentTarget.style.color = accent ? token.colorPrimary : token.colorTextTertiary;
        }}
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          width: 24,
          height: 24,
          padding: 0,
          border: 'none',
          borderRadius: 6,
          background: 'transparent',
          cursor: 'pointer',
          color: accent ? token.colorPrimary : token.colorTextTertiary,
        }}
      >
        {children}
      </button>
    </Tooltip>
  );
}

export const UserBlock = memo(function UserBlock({
  text,
  attachments,
  item,
  onEditMessage,
  canEdit = false,
  editing = false,
}: {
  text: string;
  attachments?: AttachmentMeta[];
  /** 本条完整条目（编辑回调定位用；与 onEditMessage 成对传入） */
  item?: UserItem;
  /** 编辑入口（2026-12-03 消息编辑重发）：仅工作台主时间线传入——右栏子 agent 流不传 */
  onEditMessage?: (item: UserItem) => void;
  /** 回合运行中=false（须先停止才可编辑：编辑发送会回退该消息及其后回答） */
  canEdit?: boolean;
  /** 本条正处编辑态（操作条常显+编辑钮高亮；提示条在输入框上方） */
  editing?: boolean;
}) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const [hovered, setHovered] = useState(false);
  const [copied, setCopied] = useState(false);
  const copyTimer = useRef<number | null>(null);
  const showActions = hovered || editing;
  const doCopy = () => {
    // 纯文本复制（MdCode 代码块同款：writeText + 1.5s 已复制反馈态）
    void navigator.clipboard.writeText(text).then(() => {
      setCopied(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopied(false), 1500);
    });
  };
  // 提问全文可能前置引用块（机器人模式引用提问）——剥离渲染为引用条，正文只显示问题
  const { quote, question } = useMemo(() => splitQuoteBlock(text), [text]);
  // D61 v2（2026-12-30）：系统/外部注入（进化事项通知、D56 外部事件）不是用户发言——
  // 左对齐系统通知卡渲染（非用户气泡，无复制/编辑/引用/排队 pill）：文本是事实指针
  // （事项号/事项会话 id/交付），结论由助手取回后在回复里说
  if (item?.source === 'external') {
    return (
      <div data-testid="agent-system-notice-row" style={{ display: 'flex', alignSelf: 'stretch' }}>
        <div
          style={{
            display: 'flex',
            alignItems: 'flex-start',
            gap: 6,
            marginTop: 8,
            padding: '6px 12px',
            borderRadius: token.borderRadiusLG,
            border: `1px solid ${token.colorBorderSecondary}`,
            background: token.colorFillQuaternary,
            color: token.colorTextSecondary,
            fontSize: token.fontSizeSM,
            lineHeight: 1.7,
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-word',
            minWidth: 0,
          }}
        >
          <Bell size={13} aria-hidden style={{ marginTop: 4, flexShrink: 0, color: token.colorTextTertiary }} />
          <div style={{ minWidth: 0 }}>{text}</div>
        </div>
      </div>
    );
  }
  /** 点击引用条：跳会话 + 定位（跨页定位经 store 交接，ChatPage 滚动 + 闪烁，
   *  同收藏页/搜索跳转同款机制）；已是本会话（聊天页内嵌区）时 navigate 同址无跳转，
   *  pendingLocate effect 照常消费定位 */
  const jumpQuote = () => {
    if (!quote) return;
    useImStore.getState().setPendingLocate({ convId: quote.convId, seq: quote.seq });
    navigate(`/im/c/${quote.convId}`);
  };
  return (
    <div
      data-testid="agent-user-row"
      style={{ display: 'flex', justifyContent: 'flex-end', alignSelf: 'stretch' }}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      {/* 操作条在气泡外的下方：容器的 paddingBottom 2 把缝隙纳入悬停判定区——
          鼠标从气泡滑到图标上不经过判定区外的空档，不会在半路消失；条 top 改 100% 视觉位置不变 */}
      <div style={{ position: 'relative', maxWidth: '88%', minWidth: 0, paddingBottom: 2 }}>
        {showActions ? (
          <div
            style={{
              position: 'absolute',
              right: 0,
              top: '100%',
              display: 'flex',
              alignItems: 'center',
              gap: 2,
            }}
          >
            <IconAction label={copied ? '已复制' : '复制消息'} onClick={doCopy}>
              {copied ? <Check size={13} aria-hidden /> : <Copy size={13} aria-hidden />}
            </IconAction>
            {item && onEditMessage && canEdit ? (
              <IconAction label="编辑重发（发送后回退此消息及其后的回答）" onClick={() => onEditMessage(item)} accent={editing}>
                <Pencil size={13} aria-hidden />
              </IconAction>
            ) : null}
          </div>
        ) : null}
        {item?.queued ? (
          <span
            data-testid="agent-user-queued-pill"
            title="后台轮还在跑：消息已收到，等当前轮收口后立刻起一轮回答"
            style={{
              position: 'absolute',
              right: -4,
              top: -9,
              padding: '0 7px',
              borderRadius: 999,
              fontSize: 11,
              lineHeight: '16px',
              whiteSpace: 'nowrap',
              background: token.colorBgContainer,
              color: token.colorWarning,
              border: `1px solid ${token.colorWarningBorder}`,
            }}
          >
            已收到 · 排队中
          </span>
        ) : null}
        <div
          data-bbc-bubble
          style={{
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
    </div>
  );
});
