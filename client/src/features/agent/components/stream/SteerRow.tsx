/**
 * 补充指令行（D49 steer：回合运行中发送的消息按补充受理——不打断在跑回合、步界
 * 注入）：作为过程区的一种行类型按 items 原序渲染（与工具卡同列，位置保序；收口后
 * 随过程折叠）。右对齐虚线边框 + 右上「补充」pill，pill 随 RT 通知翻「已生效」/
 * 「未处理」（steerPillText 单源）；不可编辑（「编辑重发」对补充行=普通新消息）。
 * memo：流式期间 store 每 delta set，未变行跳过重渲。
 */

import { memo } from 'react';
import { theme } from 'antd';
import type { StreamItem } from '../../store/agent';
import { steerPillText } from '../../store/agent';

type SteerItem = Extract<StreamItem, { kind: 'user' }>;

/** pill 悬停说明：按 RT 通知状态三态 */
const PILL_TITLE = {
  injected: '运行期间发送，已注入当前回答',
  dropped: '运行期间发送，未处理：本轮已停止或中断，可继续追问',
  pending: '运行期间发送，已受理：等当前工具结束后注入',
} as const;

export const SteerRow = memo(function SteerRow({ item }: { item: SteerItem }) {
  const { token } = theme.useToken();
  const state = item.steer?.state;
  return (
    <div data-testid="agent-steer-row" data-steer-state={state ?? 'pending'} style={{ display: 'flex', justifyContent: 'flex-end', alignSelf: 'stretch' }}>
      <div
        style={{
          position: 'relative',
          maxWidth: '88%',
          minWidth: 0,
          marginTop: 8,
          padding: '6px 12px',
          borderRadius: token.borderRadiusLG,
          border: `1px dashed ${token.colorPrimary}`,
          background: token.colorPrimaryBg,
          color: token.colorText,
          fontSize: token.fontSize,
          lineHeight: 1.7,
          whiteSpace: 'pre-wrap',
          wordBreak: 'break-word',
        }}
      >
        <span
          data-testid="agent-steer-pill"
          title={PILL_TITLE[state ?? 'pending']}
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
            color: state === 'dropped' ? token.colorTextTertiary : token.colorPrimary,
            border: `1px solid ${state === 'dropped' ? token.colorBorder : token.colorPrimaryBorder}`,
          }}
        >
          {steerPillText(state)}
        </span>
        {item.text}
      </div>
    </div>
  );
});
