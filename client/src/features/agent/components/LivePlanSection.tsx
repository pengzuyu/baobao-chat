/**
 * 动态入口分区：计划（D42 §4.8 计划清单的实时视图；D43 从回合内迁入）。
 * - 数据=当前会话**全流**最后一次被接受的 todo 调用（planFromItems 与回合内计划块
 *   同一函数）——会话级现状，不随回合滚动；上一回合留下的计划下一回合继续可见
 *   （与 RT 侧 plan.rs「会话内整表替换」同作用域）
 * - 收起态：计数摘要 + 正在做的那一项（「当前目标」）；全部完成=低调态
 *   （绿勾灰字，仍是回看入口，直到被新计划覆盖）
 * - chip 文本两段：计数段定宽不缩、当前项段可缩省略号（头部空间紧张时先省当前项的
 *   尾巴，计数不丢；全文在悬停提示与面板里）
 * - 面板：完整清单（PlanEntryList，与回合内计划块同款行）
 */

import { CircleCheck, ListChecks } from 'lucide-react';
import { Typography } from 'antd';
import { PlanEntryList, planFromItems, planSummaryText, type PlanEntry } from './stream/PlanBlock';
import type { LiveSection } from './SessionLiveChips';
import type { StreamItem } from '../store/agent';

function PlanPanel({ entries, summary }: { entries: PlanEntry[]; summary: string }) {
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 8, fontSize: 12, padding: '4px 8px 6px' }}>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        {summary}
      </Typography.Text>
      <PlanEntryList entries={entries} />
    </div>
  );
}

/** 计划分区：无计划返回 null（头部不出现） */
export function planSection({ items }: { items: StreamItem[] }): LiveSection | null {
  const entries = planFromItems(items);
  if (entries.length === 0) return null;
  const allDone = entries.every((e) => e.status === 'completed');
  const current = entries.find((e) => e.status === 'in_progress');
  const summary = planSummaryText(entries);
  const currentText = !allDone && current ? `正在「${current.content}」` : '';
  return {
    key: 'plan',
    muted: allDone,
    title: currentText ? `${summary} · ${currentText}` : summary,
    icon: allDone ? (
      <CircleCheck size={13} aria-hidden style={{ color: 'var(--bbc-success)' }} />
    ) : (
      <ListChecks size={13} aria-hidden />
    ),
    label: (
      <>
        <span style={{ flexShrink: 0 }}>{summary}</span>
        {currentText ? <span className="agent-live-ellipsis agent-live-current">{` · ${currentText}`}</span> : null}
      </>
    ),
    panel: () => <PlanPanel entries={entries} summary={summary} />,
  };
}
