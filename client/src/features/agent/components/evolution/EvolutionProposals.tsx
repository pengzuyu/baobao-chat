/**
 * 提案 Tab（D57）：提案列表（state.proposals）+ 机会池 + 右侧 Drawer（正文 MarkdownText、
 * 关联决策、采纳/暂缓/拒绝、「继续讨论」预填到底部输入）。
 */

import { useEffect, useMemo, useState } from 'react';
import { Alert, Drawer, Space, Spin, Tag, Typography } from 'antd';
import { MessageSquarePlus } from 'lucide-react';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import { evolutionReadDoc, type Decision, type EvolutionDetail, type ProposalMeta } from '../../bridge/evolution';
import { EvoCard, OPPORTUNITY_META, OPPORTUNITY_TERMINAL, OpportunityKindTag, ProposalTag, clip, fmtTime } from './shared';

const USER_ACTIONS: { status: 'accepted' | 'deferred' | 'rejected'; label: string; danger?: boolean }[] = [
  { status: 'accepted', label: '采纳' },
  { status: 'deferred', label: '暂缓' },
  { status: 'rejected', label: '拒绝', danger: true },
];

function ProposalRow({ p, active, onClick }: { p: ProposalMeta; active: boolean; onClick: () => void }) {
  return (
    <div
      role="button"
      tabIndex={0}
      data-testid={`evolution-proposal-row-${p.id}`}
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
        alignItems: 'baseline',
      }}
    >
      <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, flexShrink: 0 }}>
        {p.id}
      </Typography.Text>
      <Typography.Text style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: p.title }}>
        {p.title}
      </Typography.Text>
      <ProposalTag status={p.status} />
    </div>
  );
}

export function EvolutionProposals({ detail, onDiscuss, openProposalId }: {
  detail: EvolutionDetail;
  onDiscuss: (prefill: string) => void;
  /** 从全览跳转时自动打开的提案 */
  openProposalId?: string | null;
}) {
  const setProposalStatus = useEvolutionStore((s) => s.setProposalStatus);
  const [selectedId, setSelectedId] = useState<string | null>(openProposalId ?? null);
  const [content, setContent] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const selected = useMemo(() => detail.state.proposals.find((p) => p.id === selectedId) ?? null, [detail.state.proposals, selectedId]);
  // 外部指定（?proposal=）变化时同步打开
  useEffect(() => {
    if (openProposalId) setSelectedId(openProposalId);
  }, [openProposalId]);
  const linkedDecision = useMemo<Decision | undefined>(
    () => (selected ? detail.decisions.find((d) => d.proposalId === selected.id) : undefined),
    [detail.decisions, selected],
  );

  // 打开抽屉读正文（proposal.md）；status 变化时正文可能已改版（rev 变），重读
  useEffect(() => {
    if (!selected) {
      setContent(null);
      return;
    }
    let disposed = false;
    setLoading(true);
    void evolutionReadDoc(detail.project.workspaceId, 'proposal', selected.id)
      .then((c) => {
        if (!disposed) setContent(c);
      })
      .catch((e) => {
        if (!disposed) setContent(`（读取失败：${e instanceof Error ? e.message : String(e)}）`);
      })
      .finally(() => {
        if (!disposed) setLoading(false);
      });
    return () => {
      disposed = true;
    };
  }, [detail.project.workspaceId, selected?.id, selected?.rev]);

  const act = async (p: ProposalMeta, status: 'accepted' | 'deferred' | 'rejected') => {
    setBusy(true);
    setError(null);
    try {
      await setProposalStatus(detail.project.workspaceId, p.id, status);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  // 列表排序：待你定夺（final）在前，其余按 updatedAt 倒序
  const proposals = useMemo(
    () =>
      [...detail.state.proposals].sort((a, b) => {
        const fa = a.status === 'final' ? 0 : 1;
        const fb = b.status === 'final' ? 0 : 1;
        if (fa !== fb) return fa - fb;
        return (b.updatedAt ?? 0) - (a.updatedAt ?? 0);
      }),
    [detail.state.proposals],
  );
  const activeOpps = useMemo(() => detail.state.opportunities.filter((o) => !OPPORTUNITY_TERMINAL.has(o.status)), [detail.state.opportunities]);
  const closedOpps = useMemo(() => detail.state.opportunities.filter((o) => OPPORTUNITY_TERMINAL.has(o.status)), [detail.state.opportunities]);

  return (
    <div data-testid="evolution-tab-proposals" style={{ maxWidth: 860 }}>
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 12 }} /> : null}
      <EvoCard title={`提案（${proposals.length}）`} testId="evolution-proposals-card">
        {proposals.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            还没有提案——负责人研究机会后，成形的方向会在这里出现，定稿后等你定夺。
          </Typography.Text>
        ) : (
          <Space direction="vertical" size={2} style={{ width: '100%' }}>
            {proposals.map((p) => (
              <ProposalRow
                key={p.id}
                p={p}
                active={p.id === selectedId}
                onClick={() => setSelectedId(p.id)}
              />
            ))}
          </Space>
        )}
      </EvoCard>

      <EvoCard title={`机会池（${activeOpps.length} 进行中 / ${closedOpps.length} 已关闭）`} testId="evolution-opportunity-pool">
        {detail.state.opportunities.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            还没有登记机会。
          </Typography.Text>
        ) : (
          <Space direction="vertical" size={4} style={{ width: '100%' }}>
            {activeOpps.map((o) => (
              <OpportunityLine key={o.id} o={o} proposals={detail.state.proposals} onOpenProposal={setSelectedId} />
            ))}
            {closedOpps.length ? (
              <>
                <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11, paddingTop: 6 }}>
                  已关闭
                </Typography.Text>
                {closedOpps.map((o) => (
                  <OpportunityLine key={o.id} o={o} proposals={detail.state.proposals} onOpenProposal={setSelectedId} />
                ))}
              </>
            ) : null}
          </Space>
        )}
      </EvoCard>

      <Drawer
        open={selected !== null}
        width={620}
        title={
          selected ? (
            <Space>
              <span>{selected.title}</span>
              <ProposalTag status={selected.status} />
            </Space>
          ) : (
            ''
          )
        }
        onClose={() => setSelectedId(null)}
        destroyOnClose
        footer={
          selected ? (
            <Space wrap>
              {USER_ACTIONS.map((a) => (
                <Button
                  key={a.status}
                  size="small"
                  variant={selected.status === a.status ? 'primary' : 'secondary'}
                  danger={a.danger && selected.status !== a.status}
                  disabled={busy}
                  onClick={() => void act(selected, a.status)}
                >
                  {a.label}
                </Button>
              ))}
              <div style={{ flex: 1 }} />
              <Button
                size="small"
                icon={<MessageSquarePlus size={13} />}
                onClick={() => {
                  onDiscuss(`关于提案 ${selected.id}「${clip(selected.title, 40)}」：`);
                  setSelectedId(null);
                }}
              >
                继续讨论
              </Button>
            </Space>
          ) : null
        }
      >
        {loading ? (
          <Spin size="small" />
        ) : content ? (
          <div style={{ fontSize: 13 }}>
            <MarkdownText text={content} />
          </div>
        ) : null}
        {linkedDecision ? (
          <div style={{ marginTop: 16, paddingTop: 12, borderTop: '1px solid rgba(127,127,127,0.2)' }}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>关联决策</Typography.Text>
            <div style={{ marginTop: 4 }}>
              <Tag color="orange">{linkedDecision.id}</Tag>
              {linkedDecision.title}
            </div>
          </div>
        ) : null}
      </Drawer>
    </div>
  );
}

function OpportunityLine({ o, proposals, onOpenProposal }: {
  o: EvolutionDetail['state']['opportunities'][number];
  proposals: ProposalMeta[];
  onOpenProposal: (id: string) => void;
}) {
  const meta = OPPORTUNITY_META[o.status] ?? { color: 'default', text: o.status };
  const linked = proposals.find((p) => p.opportunityId === o.id);
  const gray = OPPORTUNITY_TERMINAL.has(o.status);
  return (
    <div style={{ fontSize: 13, display: 'flex', gap: 6, alignItems: 'baseline', opacity: gray ? 0.6 : 1 }}>
      <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, flexShrink: 0 }}>
        {o.id}
      </Typography.Text>
      <Typography.Text style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: o.title }} type={gray ? 'secondary' : undefined}>
        {o.title}
      </Typography.Text>
      <Tag color={meta.color}>{meta.text}</Tag>
      <OpportunityKindTag kind={o.kind} />
      {linked ? (
        <Tag color="purple" style={{ cursor: 'pointer' }} onClick={() => onOpenProposal(linked.id)}>
          {linked.id}
        </Tag>
      ) : null}
      {o.updatedAt ? (
        <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0 }}>
          {fmtTime(o.updatedAt)}
        </Typography.Text>
      ) : null}
    </div>
  );
}
