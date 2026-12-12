/**
 * 子 Agent 行（D16 类型 1 / P0-4 → 2026-11-26 行式重做）：
 * 与 ToolBlock 同款单行——主题色图标（六套 accent 联动）+ 任务摘要 + 状态 +
 * 「查看过程」入口。
 * - running：图标 Spin 脉冲着色 + 左侧主题色呼吸条（agc-pulse，全局动画）
 * - done/fail：静态状态字
 * - 取消按钮=头行小链接（running 时）
 * 2026-12-26 用户口径：行内不再展开结果摘要——主 agent 发给子 agent 的完整任务
 * 提示词、过程明细与结果只在右栏 run 过程 tab 看（点「查看过程」）。
 * runId=持久 r-{seq}（agent_run 审计行关联）。
 * D26-O6：subagent-card/delegate-card 输入行类退役——内联 token + antd Spin。
 */

import { memo } from 'react';
import { Spin, Typography, theme } from 'antd';
import { Radar } from 'lucide-react';
import { useAgentStore } from '../store/agent';
import type { StreamItem } from '../store/agent';

type SubagentItem = Extract<StreamItem, { kind: 'subagent' }>;

export const SubagentCard = memo(function SubagentCard({ item }: { item: SubagentItem }) {
  const { token } = theme.useToken();
  const cancelRun = useAgentStore((st) => st.cancelRun);
  const openRunTab = useAgentStore((st) => st.openRunTab);

  const running = item.status === 'running';

  const statusNode =
    running ? (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
        <Spin size="small" aria-hidden />
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          探查中
        </Typography.Text>
      </span>
    ) : item.status === 'done' ? (
      <Typography.Text type="success" style={{ fontSize: 12 }}>
        完成
      </Typography.Text>
    ) : (
      <Typography.Text type="danger" style={{ fontSize: 12 }}>
        失败
      </Typography.Text>
    );

  return (
    <div style={{ alignSelf: 'stretch', minWidth: 0, display: 'flex', alignItems: 'stretch', gap: 6 }}>
      {/* 运行中左侧主题色呼吸条（agc-pulse 全局动画；落定退场） */}
      {running ? (
        <span
          aria-hidden
          style={{ width: 2, borderRadius: 999, flexShrink: 0, background: token.colorPrimary, animation: 'agc-pulse 0.9s steps(2) infinite' }}
        />
      ) : null}
      <div style={{ flex: 1, minWidth: 0, display: 'flex', alignItems: 'center', gap: 4 }}>
        {/* 子任务图标：主题色（六套 accent 切换即随变；显眼+呼吸脉冲）。左留 20px
            （12 chevron + 8 gap）与工具行图标对齐——本行无展开箭头 */}
        <Radar
          size={14}
          aria-hidden
          strokeWidth={2.5}
          style={{
            flexShrink: 0,
            marginLeft: 20,
            color: token.colorPrimary,
            animation: running ? 'agc-pulse 0.9s steps(2) infinite' : undefined,
          }}
        />
        <Typography.Text type="secondary" style={{ fontSize: 12, flexShrink: 0 }}>
          子任务
        </Typography.Text>
        <Typography.Text ellipsis title={item.taskDigest} style={{ minWidth: 0, fontSize: 12, color: token.colorTextSecondary }}>
          {item.taskDigest}
        </Typography.Text>
        <span style={{ display: 'inline-flex', alignItems: 'center', flexShrink: 0 }}>{statusNode}</span>
        {/* D33：查看过程 → 右栏内容坞（会话归属=本卡所在主会话；点击才建 tab）。
            任务提示词全文/过程/结果都在那里 */}
        <Typography.Link
          style={{ fontSize: 12, paddingInline: 8, flexShrink: 0 }}
          onClick={() => openRunTab(item.sessionId, item.runId, item.taskDigest)}
        >
          查看过程
        </Typography.Link>
        {running ? (
          <Typography.Link
            type="danger"
            style={{ fontSize: 12, paddingInline: 4, flexShrink: 0 }}
            onClick={() => cancelRun(item.runId)}
          >
            取消
          </Typography.Link>
        ) : null}
      </div>
    </div>
  );
});
