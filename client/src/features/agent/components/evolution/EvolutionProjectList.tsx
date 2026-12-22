/**
 * 左栏项目列表（D57）：按 store.projects 渲染，底部「未开启」分组；搜索框按名称/路径过滤。
 */

import { useMemo, useState } from 'react';
import { Input, Typography } from 'antd';
import { Search } from 'lucide-react';
import { useEvolutionStore } from '../../store/evolution';
import type { EvolutionProjectView } from '../../bridge/evolution';
import { StatusDot, nextText } from './shared';

function Row({ p, active, onClick }: { p: EvolutionProjectView; active: boolean; onClick: () => void }) {
  const pending = p.attention?.pendingDecisions ?? 0;
  return (
    <div
      role="button"
      tabIndex={0}
      data-testid={`evolution-project-row-${p.workspaceId}`}
      onClick={onClick}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') onClick();
      }}
      style={{
        padding: '8px 10px',
        borderRadius: 8,
        cursor: 'pointer',
        background: active ? 'rgba(127,127,127,0.12)' : undefined,
        display: 'flex',
        gap: 8,
        alignItems: 'flex-start',
      }}
    >
      <div style={{ paddingTop: 6 }}>
        <StatusDot status={p.status} />
      </div>
      <div style={{ minWidth: 0, flex: 1 }}>
        <Typography.Text strong ellipsis style={{ display: 'block', fontSize: 13 }} title={p.name}>
          {p.name}
        </Typography.Text>
        <Typography.Text type="secondary" style={{ fontSize: 11, display: 'block', whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }} title={p.workspacePath}>
          {p.status === 'disabled'
            ? '未开启'
            : `${p.activeRoundId ? '1 个 Agent · ' : ''}${pending} 待决策 · ${nextText(p)}`}
        </Typography.Text>
      </div>
    </div>
  );
}

export function EvolutionProjectList({ currentId, onSelect }: { currentId?: string; onSelect: (id: string) => void }) {
  const projects = useEvolutionStore((s) => s.projects);
  const [q, setQ] = useState('');

  const { enabled, disabled } = useMemo(() => {
    const kw = q.trim().toLowerCase();
    const filtered = kw
      ? projects.filter((p) => p.name.toLowerCase().includes(kw) || p.workspacePath.toLowerCase().includes(kw))
      : projects;
    return {
      enabled: filtered.filter((p) => p.status !== 'disabled'),
      disabled: filtered.filter((p) => p.status === 'disabled'),
    };
  }, [projects, q]);

  return (
    <div
      data-testid="evolution-project-list"
      style={{ width: 260, flexShrink: 0, borderRight: '1px solid rgba(127,127,127,0.2)', display: 'flex', flexDirection: 'column', minHeight: 0 }}
    >
      <div style={{ padding: '10px 10px 6px' }}>
        <Input
          allowClear
          size="small"
          prefix={<Search size={13} />}
          placeholder="搜索项目"
          value={q}
          onChange={(e) => setQ(e.target.value)}
        />
      </div>
      <div style={{ flex: 1, overflow: 'auto', padding: '0 6px' }}>
        {enabled.length === 0 && disabled.length === 0 ? (
          <Typography.Text type="secondary" style={{ display: 'block', padding: 12, fontSize: 12 }}>
            {projects.length === 0 ? '工作台还没有登记项目' : '没有匹配的项目'}
          </Typography.Text>
        ) : null}
        {enabled.map((p) => (
          <Row key={p.workspaceId} p={p} active={p.workspaceId === currentId} onClick={() => onSelect(p.workspaceId)} />
        ))}
        {disabled.length ? (
          <>
            <Typography.Text type="secondary" style={{ display: 'block', padding: '10px 10px 4px', fontSize: 11 }}>
              未开启（{disabled.length}）
            </Typography.Text>
            {disabled.map((p) => (
              <Row key={p.workspaceId} p={p} active={p.workspaceId === currentId} onClick={() => onSelect(p.workspaceId)} />
            ))}
          </>
        ) : null}
      </div>
    </div>
  );
}
