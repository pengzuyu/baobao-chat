/**
 * 计划块（D42 §4.8，2026-12-02）：回合内「计划清单」的实时视图。
 * - 数据取本回合最后一次 `todo` 调用的参数（整表替换，最后一次即现状），不另发
 *   协议事件；`todo` 的工具卡不进过程区逐张显示（TurnBlock 抽出）
 * - 运行中展开；收口后全部完成折成一行「计划 5 项 · 全部完成」，留有未完成项则
 *   保持展开并标出停在哪几项——用户一眼看得到这一回合做完没做完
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

/** 从回合条目里取计划现状：最后一个 todo 调用的 items（坏条目跳过） */
export function planFromItems(items: StreamItem[]): PlanEntry[] {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const it = items[i];
    if (it.kind !== 'tool' || it.call.tool !== 'todo') continue;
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

export const PlanBlock = memo(function PlanBlock({ items, active }: { items: StreamItem[]; active: boolean }) {
  const { token } = theme.useToken();
  const entries = planFromItems(items);
  const summary = planSummaryText(entries);
  const allDone = entries.length > 0 && entries.every((e) => e.status === 'completed');
  // 用户没点过时按默认：运行中或有未完成项=展开，收口且全完成=折叠
  const [toggled, setToggled] = useState<boolean | null>(null);
  if (entries.length === 0) return null;
  const showList = toggled ?? (active || !allDone);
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
        <div style={{ display: 'flex', flexDirection: 'column', gap: 2, paddingInline: 22 }}>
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
      ) : null}
    </div>
  );
});
