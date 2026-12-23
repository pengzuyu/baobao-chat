/**
 * 机会抽屉（D57 v3 契约 §4）：problem / evidence 逐条（`path:line` 可点定位，复用 PathReveal）/
 * expected_value / risks / 研究笔记（research/<O-id>.md）+ 操作「补充」「现在就做」「不要这个」。
 * - 补充 = chat 发「补充 O-xxx：…」（弹输入）；现在就做 = chat 发「先做 O-xxx」
 * - 不要这个 = reject 带必填理由（evolution_reject_opportunity，壳侧命令待主线提供）
 */

import { useEffect, useMemo, useState } from 'react';
import { Alert, Drawer, Input, Modal, Space, Spin, Tag, Typography } from 'antd';
import { MessageSquarePlus, Play, X } from 'lucide-react';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { WorkspaceProvider } from '../../../../shared/components/workspaceContext';
import { PathRevealAttach, PathRevealRegion } from '../../../../shared/components/PathReveal';
import { parsePathToken } from '../../../../shared/components/pathToken';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import { evolutionReadDoc, type Opportunity, type ProposalMeta } from '../../bridge/evolution';
import { OPPORTUNITY_TERMINAL, OpportunityKindTag, fmtTime } from './shared';

/** 一条证据里的 `path:line` 记号 → 可点芯片（最多 3 个；其余原样） */
const EVIDENCE_PATH_MAX = 3;
const TRAILING_PUNCT = /[.,;:!?，。；：！？）)]+$/;

function EvidenceLine({ text }: { text: string }) {
  const segs = useMemo(() => text.split(/(\s+)/), [text]);
  let used = 0;
  return (
    <>
      {segs.map((seg, i) => {
        if (used >= EVIDENCE_PATH_MAX || /^\s*$/.test(seg)) return <span key={i}>{seg}</span>;
        const stripped = seg.replace(/^`|`$/g, '');
        const trail = TRAILING_PUNCT.exec(stripped)?.[0] ?? '';
        const raw = trail ? stripped.slice(0, -trail.length) : stripped;
        if (!parsePathToken(raw)) return <span key={i}>{seg}</span>;
        used += 1;
        return (
          <span key={i}>
            <PathRevealAttach raw={raw}>{raw}</PathRevealAttach>
            {trail}
          </span>
        );
      })}
    </>
  );
}

function LabeledList({ label, items, testId }: { label: string; items?: string[]; testId: string }) {
  if (!items?.length) return null;
  return (
    <div style={{ marginBottom: 12 }} data-testid={testId}>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>{label}</Typography.Text>
      <ul style={{ margin: '4px 0 0', paddingInlineStart: 18, fontSize: 13 }}>
        {items.map((s, i) => (
          <li key={i} style={{ marginBottom: 2, whiteSpace: 'pre-wrap' }}>
            {testId === 'evolution-opp-evidence' ? <EvidenceLine text={s} /> : s}
          </li>
        ))}
      </ul>
    </div>
  );
}

function ResearchNotes({ workspaceId, oppId }: { workspaceId: string; oppId: string }) {
  const [content, setContent] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  useEffect(() => {
    let disposed = false;
    setLoading(true);
    void evolutionReadDoc(workspaceId, 'research', oppId)
      .then((c) => {
        if (!disposed) setContent(c ?? '');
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
  }, [workspaceId, oppId]);
  return (
    <div data-testid="evolution-opp-research" style={{ marginBottom: 12 }}>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>研究笔记</Typography.Text>
      <div style={{ marginTop: 4, padding: '6px 10px', borderLeft: '2px solid rgba(127,127,127,0.25)', fontSize: 13 }}>
        {loading ? <Spin size="small" /> : content?.trim() ? <MarkdownText text={content} /> : <Typography.Text type="secondary" style={{ fontSize: 12 }}>（暂无研究笔记）</Typography.Text>}
      </div>
    </div>
  );
}

export function EvolutionOpportunityDrawer({ workspaceId, workspacePath, opp, proposals, onClose, onOpenProposal, onChat }: {
  workspaceId: string;
  workspacePath: string;
  opp: Opportunity | null;
  proposals: ProposalMeta[];
  onClose: () => void;
  onOpenProposal: (proposalId: string) => void;
  onChat: (text: string) => Promise<unknown>;
}) {
  const rejectOpportunity = useEvolutionStore((s) => s.rejectOpportunity);
  const [supplementOpen, setSupplementOpen] = useState(false);
  const [supplement, setSupplement] = useState('');
  const [rejectOpen, setRejectOpen] = useState(false);
  const [rejectReason, setRejectReason] = useState('');
  const [rejectError, setRejectError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 切换机会时重置弹层
  useEffect(() => {
    setSupplementOpen(false);
    setSupplement('');
    setRejectOpen(false);
    setRejectReason('');
    setRejectError(null);
    setError(null);
  }, [opp?.id]);

  const linked = useMemo(() => (opp ? proposals.filter((x) => x.opportunityId === opp.id) : []), [proposals, opp]);
  const closed = opp ? OPPORTUNITY_TERMINAL.has(opp.status) : true;

  const send = async (text: string) => {
    setBusy(true);
    setError(null);
    try {
      await onChat(text);
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const submitSupplement = async () => {
    const t = supplement.trim();
    if (!t) return;
    setSupplementOpen(false);
    await send(`补充 ${opp!.id}：${t}`);
  };

  const submitReject = async () => {
    if (!opp) return;
    const reason = rejectReason.trim();
    if (!reason) {
      setRejectError('请写一下理由——负责人据此不再提同方向');
      return;
    }
    setBusy(true);
    setRejectError(null);
    try {
      await rejectOpportunity(workspaceId, opp.id, reason);
      setRejectOpen(false);
    } catch (e) {
      setRejectError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <Drawer
        open={opp !== null}
        width={560}
        title={opp ? <Space><span>{opp.title}</span><Tag>{opp.id}</Tag></Space> : ''}
        onClose={onClose}
        destroyOnClose
        footer={
          opp && !closed ? (
            <Space wrap>
              <Button size="small" icon={<MessageSquarePlus size={13} />} disabled={busy} onClick={() => setSupplementOpen(true)} data-testid="evolution-opp-supplement">
                补充
              </Button>
              <Button size="small" variant="secondary" icon={<Play size={13} />} disabled={busy} onClick={() => void send(`先做 ${opp.id}`)} data-testid="evolution-opp-do-now">
                现在就做
              </Button>
              <Button size="small" variant="text" danger disabled={busy} icon={<X size={13} />} onClick={() => setRejectOpen(true)} data-testid="evolution-opp-reject">
                不要这个
              </Button>
            </Space>
          ) : null
        }
      >
        {opp ? (
          <WorkspaceProvider workspace={workspacePath}>
            <PathRevealRegion>
              {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 10 }} /> : null}
              <Space size={6} style={{ marginBottom: 10 }} wrap>
                <OpportunityKindTag kind={opp.kind} />
                <Tag color="blue">{opp.status}</Tag>
                {opp.updatedAt ? <Typography.Text type="secondary" style={{ fontSize: 11 }}>{fmtTime(opp.updatedAt)}</Typography.Text> : null}
              </Space>
              <div style={{ marginBottom: 12 }} data-testid="evolution-opp-problem">
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>问题</Typography.Text>
                <div style={{ marginTop: 4, fontSize: 13, whiteSpace: 'pre-wrap' }}>{opp.problem?.trim() || '（还没有问题描述）'}</div>
              </div>
              <LabeledList label="证据" items={opp.evidence} testId="evolution-opp-evidence" />
              <LabeledList label="预期收益" items={opp.expectedValue ? [opp.expectedValue] : undefined} testId="evolution-opp-expected" />
              <LabeledList label="风险" items={opp.risks} testId="evolution-opp-risks" />
              <LabeledList label="备选" items={opp.alternatives} testId="evolution-opp-alternatives" />
              <LabeledList label="待确认" items={opp.unknowns} testId="evolution-opp-unknowns" />
              <ResearchNotes workspaceId={workspaceId} oppId={opp.id} />
              {linked.length ? (
                <div style={{ marginBottom: 12 }} data-testid="evolution-opp-linked">
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>已成形提案</Typography.Text>
                  <Space size={4} style={{ marginTop: 4 }} wrap>
                    {linked.map((x) => (
                      <Tag key={x.id} color="purple" style={{ cursor: 'pointer' }} onClick={() => onOpenProposal(x.id)}>{x.id} · {x.title}</Tag>
                    ))}
                  </Space>
                </div>
              ) : null}
              {opp.reason ? (
                <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }}>关闭理由：{opp.reason}</Typography.Text>
              ) : null}
            </PathRevealRegion>
          </WorkspaceProvider>
        ) : null}
      </Drawer>

      <Modal
        open={supplementOpen}
        title={`补充 ${opp?.id ?? ''}：告诉负责人你还知道什么`}
        okText="发送"
        okButtonProps={{ loading: busy, disabled: !supplement.trim(), 'data-testid': 'evolution-opp-supplement-ok' }}
        cancelText="取消"
        onCancel={() => {
          if (!busy) setSupplementOpen(false);
        }}
        onOk={() => void submitSupplement()}
        destroyOnClose
      >
        <Input.TextArea
          data-testid="evolution-opp-supplement-input"
          rows={3}
          autoSize={{ minRows: 2, maxRows: 6 }}
          placeholder="例如：这块上次踩过坑，原因是…；可以参考 xxx 的做法"
          value={supplement}
          disabled={busy}
          onChange={(e) => setSupplement(e.target.value)}
        />
      </Modal>

      <Modal
        open={rejectOpen}
        title="不要这个机会——告诉负责人为什么"
        okText="确认"
        okButtonProps={{ danger: true, loading: busy, 'data-testid': 'evolution-opp-reject-ok' }}
        cancelText="再想想"
        onCancel={() => {
          if (!busy) setRejectOpen(false);
        }}
        onOk={() => void submitReject()}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>理由必填：负责人据此不再提同方向。</Typography.Paragraph>
        <Input.TextArea
          data-testid="evolution-opp-reject-reason"
          rows={3}
          value={rejectReason}
          disabled={busy}
          onChange={(e) => {
            setRejectReason(e.target.value);
            if (rejectError) setRejectError(null);
          }}
        />
        {rejectError ? <Alert type="error" showIcon message={rejectError} style={{ marginTop: 8 }} /> : null}
      </Modal>
    </>
  );
}
