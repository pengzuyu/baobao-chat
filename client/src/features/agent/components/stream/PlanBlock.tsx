/**
 * 计划共享件（D42 §4.8 / D43）：`planFromItems` / `planSummaryText` / `PlanEntryList`，
 * 会话动态入口（LivePlanSection，头部右上角）的计划分区用。
 * 回合内计划记录块（原 `PlanBlock`）已删（2026-12-26 用户：右上角已有计划 chip，
 * 聊天记录里不用每次有计划就显示一遍）——todo 工具卡仍不进过程区（TurnBlock 过滤）。
 */

import { memo } from 'react';
import { theme } from 'antd';
import { Circle, CircleCheck, CircleDashed } from 'lucide-react';
import { parseToolArgs } from '../../bridge/types';
import type { StreamItem } from '../../store/agent';

export type PlanEntry = {
  content: string;
  status: 'pending' | 'in_progress' | 'completed';
};

/** 从条目里取计划现状：最后一次**被接受**的 todo 调用的 items（坏条目跳过）。
 *  动态条传全会话流=会话级现状 */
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

/** 计划条目列表（动态条计划面板） */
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
