/**
 * 计划块（D42 §4.8，2026-12-02）：回合内「计划清单」的**收口记录**视图。
 * - D43（2026-12-02）起运行中的实时视图迁到会话动态入口（LivePlanSection，头部右上角
 *   固定可见）——此前计划块挂在回合内，后续输出一推就出视口，「当前目标」看不到；
 *   回合收口后这里留一份该回合的计划与完成情况（历史），TurnBlock 只在收口后渲染
 * - 数据取本回合最后一次**被接受**的 `todo` 调用的参数（参数非法被拒的那次跳过：
 *   RT 未替换计划，否则被拒的版本会被当成现状）；不另发协议事件
 * - 收口后全部完成折成一行「计划 5 项 · 全部完成」，留有未完成项则保持展开并
 *   标出停在哪几项
 * - 回合重开回放：`tool.call` 行本来就落本地事件，历史回放同样能还原
 */

import { memo, useState } from 'react';
import { theme } from 'antd';
import { Circle, CircleCheck, CircleDashed, ListChecks } from 'lucide-react';
import { parseToolArgs } from '../../bridge/types';
import type { StreamItem } from '../../store/agent';

export type PlanEntry = {
  content: string;
  status: 'pending' | 'in_progress' | 'completed';
};

/** 从条目里取计划现状：最后一次**被接受**的 todo 调用的 items（坏条目跳过）。
 *  动态条传全会话流=会话级现状；回合内计划块传本回合条目=该回合的计划 */
export function planFromItems(items: StreamItem[]): PlanEntry[] {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const it = items[i];
    if (it.kind !== 'tool' || it.call.tool !== 'todo') continue;
    // 参数非法被拒（Blocked，result.ok=false）的那次不是现状——RT 未替换计划，往前找
    if (it.result?.ok === false) continue;
    const args = parseToolArgs(it.call.args);
    const raw = Array.isArray(args.items) ? (args.items as unknown[]) : [];
    return raw.flatMap((v) => {
      if (!v || typeof v !== 'object') return [];
      const o = v as { content?: unknown; status?: unknown };
      const content = typeof o.content === 'string' ? o.content : '';
      const status =
        o.status === 'completed' || o.status === 'in_progress' || o.status === 'pending'
          ? o.status
          : 'pending';
      return content ? [{ content, status }] : [];
    });
  }
  return [];
}

/** 一行摘要：全完成 / 完成与未完成各多少 */
export function planSummaryText(entries: PlanEntry[]): string {
  if (entries.length === 0) return '';
  const done = entries.filter((e) => e.status === 'completed').length;
  const open = entries.length - done;
  return open === 0
    ? `计划 ${entries.length} 项 · 全部完成`
    : `计划 ${entries.length} 项 · ${done} 完成 · ${open} 未完成`;
}

/** 计划条目列表（回合内计划块与动态条计划面板共用；D43 抽出） */
export const PlanEntryList = memo(function PlanEntryList({ entries }: { entries: PlanEntry[] }) {
  const { token } = theme.useToken();
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
      {entries.map((e, i) => {
        const Icon = e.status === 'completed' ? CircleCheck : e.status === 'in_progress' ? CircleDashed : Circle;
        const iconColor =
          e.status === 'completed'
            ? token.colorSuccess
            : e.status === 'in_progress'
              ? token.colorPrimary
              : token.colorTextQuaternary;
        return (
          <div
            key={i}
            style={{
              display: 'flex',
              gap: 6,
              alignItems: 'baseline',
              minWidth: 0,
              color: e.status === 'completed' ? token.colorTextTertiary : token.colorText,
            }}
          >
            <Icon size={12} aria-hidden style={{ position: 'relative', top: 2, flex: 'none', color: iconColor }} />
            <span style={{ textDecoration: e.status === 'completed' ? 'line-through' : undefined, wordBreak: 'break-word' }}>
              {e.content}
            </span>
          </div>
        );
      })}
    </div>
  );
});

export const PlanBlock = memo(function PlanBlock({ items }: { items: StreamItem[] }) {
  const { token } = theme.useToken();
  const entries = planFromItems(items);
  const summary = planSummaryText(entries);
  const allDone = entries.length > 0 && entries.every((e) => e.status === 'completed');
  // 用户没点过时按默认：有未完成项=展开，全完成=折叠
  const [toggled, setToggled] = useState<boolean | null>(null);
  if (entries.length === 0) return null;
  const showList = toggled ?? !allDone;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0, fontSize: 12 }}>
      <button
        type="button"
        onClick={() => setToggled(!showList)}
        title={showList ? '收起计划' : '展开计划'}
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 6,
          width: 'fit-content',
          padding: '2px 8px 2px 4px',
          border: 'none',
          background: 'transparent',
          cursor: 'pointer',
          color: token.colorTextSecondary,
          borderRadius: 6,
        }}
      >
        <ListChecks size={12} aria-hidden style={{ color: token.colorTextTertiary }} />
        <span style={{ color: allDone ? token.colorSuccess : token.colorTextSecondary }}>{summary}</span>
      </button>
      {showList ? (
        <div style={{ paddingInline: 22 }}>
          <PlanEntryList entries={entries} />
        </div>
      ) : null}
    </div>
  );
});
