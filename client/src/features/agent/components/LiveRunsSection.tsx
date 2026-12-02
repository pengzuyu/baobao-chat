/**
 * 动态入口分区：子任务（探查/专家/终端 run 列表；D43）。
 * - 数据=runsBySession（RunInfo，含 run_command background 转后台的终端任务）；重启后
 *   流里子任务卡不在时这里仍是回看入口——header「历史子任务」下拉（D33）随之并入
 *   本分区（同一数据源）
 * - 收起态：有运行中=「子任务 N 运行中」+ 图标脉冲；否则「子任务 N」低调态
 * - 面板：运行中在前、其余按时间倒序，最近 20 条（面板高度封顶，条目多时内部滚动）；
 *   点行=右坞打开该 run 过程（openRunTab——过程明细仍在右坞，这里只是现状摘要与入口）；
 *   运行中行带「取消」
 */

import { useMemo } from 'react';
import { Tag, Typography, theme } from 'antd';
import { Radar } from 'lucide-react';
import { Button } from '../../../shared/ui/Button';
import { useAgentStore } from '../store/agent';
import { RUN_KIND_LABELS, RUN_STATUS_LABELS, type RunInfo } from '../bridge/types';
import type { LiveSection } from './SessionLiveChips';

/** 面板最多列出的行数（原「历史子任务」下拉同上限） */
const MAX_ROWS = 20;

/** run 类型徽标色（专家=紫/终端=绿，探查默认；与右坞 tab 同口径） */
function runKindColor(kind: RunInfo['kind']): string | undefined {
  if (kind === 'expert') return 'purple';
  if (kind === 'terminal') return 'green';
  return undefined;
}

function formatDuration(ms: number): string {
  if (ms <= 0) return '';
  return ms >= 60_000 ? `${Math.round(ms / 60_000)}min` : ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${ms}ms`;
}

function RunsPanel({ sessionId, runs, onOpen }: { sessionId: string; runs: RunInfo[]; onOpen: () => void }) {
  const { token } = theme.useToken();
  const openRunTab = useAgentStore((st) => st.openRunTab);
  const cancelRun = useAgentStore((st) => st.cancelRun);
  // 运行中在前（先发起的在前），其余按时间倒序
  const sorted = useMemo(() => {
    const asc = (a: RunInfo, b: RunInfo) => a.createdAt - b.createdAt;
    const desc = (a: RunInfo, b: RunInfo) => b.createdAt - a.createdAt;
    return [...runs.filter((r) => r.status === 'running').sort(asc), ...runs.filter((r) => r.status !== 'running').sort(desc)];
  }, [runs]);
  const runStatusColor = (s: RunInfo['status']): string =>
    s === 'running' ? token.colorSuccess : s === 'failed' || s === 'interrupted' ? token.colorError : token.colorTextTertiary;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 1, padding: '2px 0 4px' }}>
      {sorted.slice(0, MAX_ROWS).map((r) => {
        const running = r.status === 'running';
        const title = r.summary || r.defRef.replace('builtin.', '') || r.id;
        return (
          // 行=左「点开过程」热区（antd text 按钮：hover 随主题）+ 右运行中「取消」
          <div key={r.id} style={{ display: 'flex', alignItems: 'center', gap: 2 }}>
            <Button
              variant="text"
              size="small"
              title={`查看过程 · run ${r.id}`}
              onClick={() => {
                openRunTab(sessionId, r.id, title);
                onOpen();
              }}
              style={{ flex: 1, minWidth: 0, height: 'auto', justifyContent: 'flex-start', padding: '5px 8px', fontSize: 12 }}
            >
              <span style={{ display: 'flex', alignItems: 'center', gap: 8, flex: 1, minWidth: 0 }}>
                <Tag color={runKindColor(r.kind)} style={{ marginInlineEnd: 0, fontSize: 10, lineHeight: '16px', paddingInline: 4, flexShrink: 0 }}>
                  {RUN_KIND_LABELS[r.kind]}
                </Tag>
                <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', color: token.colorTextSecondary }}>
                  {title}
                </span>
                <span style={{ flexShrink: 0, fontSize: 11, color: runStatusColor(r.status) }}>
                  {RUN_STATUS_LABELS[r.status]}
                  {r.etaActualMs > 0 ? ` ${formatDuration(r.etaActualMs)}` : ''}
                </span>
              </span>
            </Button>
            {running ? (
              <Typography.Link type="danger" style={{ fontSize: 12, paddingInline: 8, flexShrink: 0 }} onClick={() => cancelRun(r.id)}>
                取消
              </Typography.Link>
            ) : null}
          </div>
        );
      })}
      {runs.length > MAX_ROWS ? (
        <Typography.Text type="secondary" style={{ fontSize: 11, paddingInline: 10 }}>
          共 {runs.length} 条，仅显示最近 {MAX_ROWS} 条
        </Typography.Text>
      ) : null}
    </div>
  );
}

/** 子任务分区：无 run 记录返回 null（头部不出现） */
export function runsSection({ sessionId, runs }: { sessionId: string; runs: RunInfo[] }): LiveSection | null {
  if (runs.length === 0) return null;
  const running = runs.filter((r) => r.status === 'running').length;
  const text = running > 0 ? `子任务 ${running} 运行中` : `子任务 ${runs.length}`;
  return {
    key: 'runs',
    muted: running === 0,
    shrink: false,
    title: running > 0 ? `${running} 个子任务运行中 · 本会话共 ${runs.length} 条` : `本会话子任务 ${runs.length} 条`,
    icon: (
      <Radar
        size={13}
        aria-hidden
        strokeWidth={2.5}
        style={running > 0 ? { color: 'var(--bbc-primary)', animation: 'agc-pulse 0.9s steps(2) infinite' } : undefined}
      />
    ),
    label: <span className="agent-live-ellipsis">{text}</span>,
    panel: (close) => <RunsPanel sessionId={sessionId} runs={runs} onOpen={close} />,
  };
}
