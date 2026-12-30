/**
 * 左栏项目列表（D57；v8 2026-12-30 改卡片式并收窄）：每个项目一张卡，卡片上就是
 * 这个项目的整体状态——主状态点 + 名称 + 主状态（运行中/休眠/已暂停/等你决策/已停止/未开启）+
 * 下次唤醒相对时间 + 并存状态 chips（D62 2026-12-30：「需要决定 N」= 待定夺+提案+事项等你决定
 * 合并一个橙 chip；「事项运行 N」= 处理中+评估中蓝 chip 带呼吸点——多状态可并存，如
 * 休眠+需要决定+事项运行同时出现）。底部仍是「未开启」分组。
 * - 卡片只做导航：点一下切到该项目（全览三栏跟着换）；搜索框按名称/路径过滤
 * - 宽度 208（原 260）：用户口径「左边项目栏缩小一点」，把宽度让给右边的推进面板
 */

import { useMemo, useState } from 'react';
import { Input, Tag, Typography, theme } from 'antd';
import { Search } from 'lucide-react';
import { useEvolutionStore } from '../../store/evolution';
import type { EvolutionProjectView } from '../../bridge/evolution';
import { IssueRunChip, STATUS_META, StatusDot, nextText, projectNeedCount, projectStopped } from './shared';

function Row({ p, active, onClick }: { p: EvolutionProjectView; active: boolean; onClick: () => void }) {
  const { token } = theme.useToken();
  const need = projectNeedCount(p);
  const issueRun = (p.issueStats?.processing ?? 0) + (p.issueStats?.judging ?? 0);
  const stopped = projectStopped(p);
  const st = STATUS_META[p.status] ?? { color: 'default', text: p.status };
  return (
    <div
      role="button"
      tabIndex={0}
      data-testid={`evolution-project-row-${p.workspaceId}`}
      data-active={active ? '1' : '0'}
      onClick={onClick}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') onClick();
      }}
      title={`${p.name}\n${p.workspacePath}`}
      className="evo-project-card"
      style={{
        padding: '8px 10px',
        marginBottom: 6,
        borderRadius: 10,
        cursor: 'pointer',
        border: `1px solid ${active ? token.colorPrimaryBorder : 'rgba(127,127,127,0.18)'}`,
        background: active ? token.colorPrimaryBg : token.colorBgContainer,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
        <StatusDot status={p.status} stopped={stopped} />
        <Typography.Text strong ellipsis style={{ flex: 1, minWidth: 0, fontSize: 13 }}>
          {p.name}
        </Typography.Text>
      </div>
      <div style={{ display: 'flex', alignItems: 'center', gap: 4, marginTop: 4, minWidth: 0 }}>
        <Typography.Text
          type="secondary"
          ellipsis
          style={{ flex: 1, minWidth: 0, fontSize: 11, lineHeight: '16px' }}
          data-testid={`evolution-project-sub-${p.workspaceId}`}
        >
          {p.status === 'disabled'
            ? stopped
              ? '已停止 · 点开可重新开启'
              : '未开启 · 点开可开启进化'
            : `${st.text} · ${nextText(p)}`}
        </Typography.Text>
      </div>
      {need || issueRun ? (
        <div style={{ display: 'flex', alignItems: 'center', gap: 4, marginTop: 5, flexWrap: 'wrap' }}>
          {need ? (
            <Tag
              color="orange"
              data-testid={`evolution-project-need-${p.workspaceId}`}
              title={`待定夺 ${p.attention?.pendingDecisions ?? 0} · 提案 ${p.attention?.finalProposals ?? 0} · 事项等你决定 ${p.issueStats?.waiting ?? 0}`}
              style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '16px', padding: '0 5px' }}
            >
              需要决定 {need}
            </Tag>
          ) : null}
          <IssueRunChip p={p} testId={`evolution-project-issuerun-${p.workspaceId}`} />
        </div>
      ) : null}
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
      style={{ width: 208, flexShrink: 0, borderRight: '1px solid rgba(127,127,127,0.2)', display: 'flex', flexDirection: 'column', minHeight: 0 }}
    >
      <div style={{ padding: '10px 8px 6px' }}>
        <Input
          allowClear
          size="small"
          prefix={<Search size={13} />}
          placeholder="搜索项目"
          value={q}
          onChange={(e) => setQ(e.target.value)}
        />
      </div>
      <div style={{ flex: 1, overflow: 'auto', padding: '0 8px 10px' }}>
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
            <Typography.Text type="secondary" style={{ display: 'block', padding: '8px 2px 6px', fontSize: 11 }}>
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
