/**
 * 子 Agent 行（D16 类型 1 / P0-4 → 2026-11-26 行式重做）：
 * 与 ToolBlock 同款单行——主题色图标（六套 accent 联动）+ 任务摘要 + 状态 +
 * 「查看过程」入口。
 * - running：图标 Spin 脉冲着色 + 左侧主题色呼吸条（agc-pulse，全局动画）+ 实时
 *   进度（2026-12-12「第 N 步 · 工具 参数」，取 sideStreams[runId] 的工具条目——
 *   此前运行中只有一行「探查中」，task.wait 期间主流零输出、长跑子 agent 看着像卡死）
 * - done/fail：静态状态字
 * - 取消按钮=头行小链接（running 时）
 * 2026-12-26 用户口径：行内不再展开结果摘要——主 agent 发给子 agent 的完整任务
 * 提示词、过程明细与结果只在右栏 run 过程 tab 看（点「查看过程」）。
 * runId=持久 r-{seq}（agent_run 审计行关联）。
 * D26-O6：subagent-card/delegate-card 输入行类退役——内联 token + antd Spin。
 */

import { memo, useMemo } from 'react';
import { Spin, Typography, theme } from 'antd';
import { Radar } from 'lucide-react';
import { useAgentStore } from '../store/agent';
import type { StreamItem } from '../store/agent';
import type { RunInfo } from '../bridge/types';
import { classifyTool, toolHeadParam } from './stream/toolFamilies';

type SubagentItem = Extract<StreamItem, { kind: 'subagent' }>;

/** 空流常量（selector 稳定返回：无条目时不随渲染新建引用） */
const EMPTY_SIDE: StreamItem[] = [];
const EMPTY_RUNS: RunInfo[] = [];

/** 运行中实时进度（2026-12-12）：完成步数 + 最近一次工具「词 动词 参数」单行。
 *  探查/通用子任务的过程明细本来就在 sideStreams（右坞数据源）——行内只取
 *  计数与最近工具，不复制过程；无工具（派发初期/思考起步）不出进度段 */
function useProgress(runId: string): string {
  const side = useAgentStore((st) => st.sideStreams[runId]) ?? EMPTY_SIDE;
  return useMemo(() => {
    let steps = 0;
    let lastTool: Extract<StreamItem, { kind: 'tool' }> | null = null;
    for (const it of side) {
      if (it.kind === 'tool') {
        steps += 1;
        lastTool = it;
      }
    }
    if (!lastTool) return '';
    const meta = classifyTool(lastTool.call.tool);
    const param = toolHeadParam(lastTool.call.tool, lastTool.call.args);
    return `第 ${steps} 步 · ${meta.label}${param ? ` ${param}` : ''}`;
  }, [side]);
}

export const SubagentCard = memo(function SubagentCard({ item }: { item: SubagentItem }) {
  const { token } = theme.useToken();
  const cancelRun = useAgentStore((st) => st.cancelRun);
  const openRunTab = useAgentStore((st) => st.openRunTab);
  const progress = useProgress(item.runId);
  // 运行态文案按 run 真实类型：优先直播 spawn 事件自带的 kind（2026-12-18 起随
  // 事件下发，不依赖 agent_run 行——行缺失/滞后时也能出对的「执行中/探查中」），
  // 旧事件缺省时回落 runs.list 的类型，再没有就回退探查中
  const dbKind = useAgentStore(
    (st) => (st.runsBySession[item.sessionId] ?? EMPTY_RUNS).find((r) => r.id === item.runId)?.kind,
  );
  const runKind = item.kindName ?? dbKind;
  const runningText = runKind === 'general_purpose' ? '执行中' : '探查中';

  const running = item.status === 'running';

  const statusNode =
    running ? (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
        <Spin size="small" aria-hidden />
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {runningText}
        </Typography.Text>
        {progress ? (
          <Typography.Text
            type="secondary"
            ellipsis
            data-testid="bbc-subagent-progress"
            style={{ fontSize: 12, maxWidth: 360 }}
            title={progress}
          >
            {progress}
          </Typography.Text>
        ) : null}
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
