/**
 * 记账归并行（D42 §4.6，2026-12-02）：记忆保存/移除、台账增量（模型主动调工具）与
 * 自动轨记忆回执（record 条目）不进过程区，回合末归并成一条安静的折叠行
 * 「记录 N 条 · 移除 K 条 · 台账 +M」——记账不该是用户最后看到的东西，也不该
 * 混在工具流里抬高「工具执行」数。点开列出每条标题：用户看得到 agent 记了什么，
 * 记错了可当场让 agent 忘掉。
 */

import { memo, useState } from 'react';
import { theme } from 'antd';
import { Brain, ChevronRight } from 'lucide-react';
import { parseToolArgs } from '../../bridge/types';
import type { StreamItem } from '../../store/agent';

interface RecordEntry {
  kind: 'save' | 'forget' | 'ledger';
  /** 清单行里的动作词 */
  label: string;
  title: string;
  failed: boolean;
  /** 自动轨写入（非模型主动调用） */
  auto: boolean;
}

/** 记账条目 → 清单（折叠行计数与展开列表同一来源） */
export function recordEntries(items: StreamItem[]): RecordEntry[] {
  const out: RecordEntry[] = [];
  for (const it of items) {
    if (it.kind === 'record') {
      out.push({
        kind: 'save',
        label: it.updated ? '更新' : '新增',
        title: it.title,
        failed: false,
        auto: true,
      });
      continue;
    }
    if (it.kind !== 'tool') continue;
    const done = it.result !== undefined;
    const ok = it.result?.ok === true;
    const summary = it.result?.summary ?? '';
    if (it.call.tool === 'memory_save') {
      const args = parseToolArgs(it.call.args);
      const title = typeof args.title === 'string' && args.title ? args.title : '(无标题)';
      // 引擎回执「记忆已更新 / 已写入」区分原地更新与新增
      out.push({
        kind: 'save',
        label: !done ? '写入中' : ok ? (summary.includes('更新') ? '更新' : '新增') : '未成功',
        title,
        failed: done && !ok,
        auto: false,
      });
    } else if (it.call.tool === 'memory_forget') {
      const args = parseToolArgs(it.call.args);
      out.push({
        kind: 'forget',
        label: !done ? '移除中' : ok ? '移除' : '未成功',
        title: typeof args.contains === 'string' ? args.contains : '',
        failed: done && !ok,
        auto: false,
      });
    } else if (it.call.tool === 'progress_update') {
      out.push({
        kind: 'ledger',
        label: '台账',
        title: !done ? '更新中' : summary.split('\n')[0] || '已合并',
        failed: done && !ok,
        auto: false,
      });
    }
  }
  return out;
}

/** 折叠行文案；没有任何可显示的记账时返回 null */
export function recordSummary(entries: RecordEntry[]): string | null {
  const saves = entries.filter((e) => e.kind === 'save' && !e.failed).length;
  const removes = entries.filter((e) => e.kind === 'forget' && !e.failed).length;
  const ledgers = entries.filter((e) => e.kind === 'ledger' && !e.failed).length;
  const failed = entries.filter((e) => e.failed).length;
  const parts = [
    saves > 0 ? `记录 ${saves} 条` : null,
    removes > 0 ? `移除 ${removes} 条` : null,
    ledgers > 0 ? `台账 +${ledgers}` : null,
    failed > 0 ? `${failed} 条未成功` : null,
  ].filter((p): p is string => p !== null);
  return parts.length > 0 ? parts.join(' · ') : null;
}

export const RecordRow = memo(function RecordRow({ items }: { items: StreamItem[] }) {
  const { token } = theme.useToken();
  const [open, setOpen] = useState(false);
  const entries = recordEntries(items);
  const summary = recordSummary(entries);
  if (!summary) return null;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0 }}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        title={open ? '收起记录' : '查看本回合 agent 记下的内容'}
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 6,
          width: 'fit-content',
          padding: '2px 8px 2px 4px',
          border: 'none',
          background: 'transparent',
          cursor: 'pointer',
          fontSize: 12,
          color: token.colorTextTertiary,
          borderRadius: 6,
        }}
      >
        <ChevronRight
          size={12}
          aria-hidden
          style={{ transform: open ? 'rotate(90deg)' : 'none', transition: 'transform .2s', color: token.colorTextQuaternary }}
        />
        <Brain size={12} aria-hidden style={{ color: token.colorTextQuaternary }} />
        <span>{summary}</span>
      </button>
      {open ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 2, paddingInline: 22, fontSize: 12 }}>
          {entries.map((e, i) => (
            <div
              key={i}
              style={{
                display: 'flex',
                gap: 8,
                alignItems: 'baseline',
                minWidth: 0,
                color: e.failed ? token.colorError : token.colorTextSecondary,
              }}
            >
              <span style={{ flex: 'none', minWidth: 44, color: token.colorTextQuaternary }}>
                {e.label}
                {e.auto ? '·自动' : ''}
              </span>
              <span style={{ wordBreak: 'break-word' }}>{e.title}</span>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
});
