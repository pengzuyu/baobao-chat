/**
 * 提案 Tab（D57）：提案列表（state.proposals）+ 机会池 + 右侧 Drawer。
 * v2（D57 §3.5/§3.6/§5.1）：详情区=四段式卡（场景/现状/方案/代价）+「技术细节」折叠（research 笔记）
 * +「你的补充」共创区（evolution_comment）+ 内嵌方向征询卡 +「方向不对」弹理由框。
 * V1 提案（无 scenario）仍整文 MarkdownText 渲染 proposal.md。
 */

import { useEffect, useMemo, useState } from 'react';
import { Alert, Drawer, Input, Modal, Space, Spin, Tag, Typography } from 'antd';
import { Check, ChevronDown, ChevronRight, MessageSquarePlus, Send } from 'lucide-react';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { Button } from '../../../../shared/ui/Button';
import { useImeGuard } from '../../../../shared/hooks/useImeGuard';
import { useEvolutionStore } from '../../store/evolution';
import {
  evolutionReadDoc,
  type Decision,
  type EvolutionDetail,
  type ProposalMeta,
  type UserComment,
} from '../../bridge/evolution';
import { EvoCard, ImplementInfo, OPPORTUNITY_META, OPPORTUNITY_TERMINAL, OpportunityKindTag, ProposalTag, clip, fmtTime } from './shared';

/** 可写补充的提案阶段（final 后改不了四段式，只能定夺） */
const COMMENTABLE: ReadonlySet<string> = new Set(['draft', 'shaping', 'reviewing']);
/** 四段式字段顺序与中文标名 */
const SECTIONS: { key: 'scenario' | 'current' | 'approach' | 'cost'; label: string }[] = [
  { key: 'scenario', label: '场景' },
  { key: 'current', label: '现状' },
  { key: 'approach', label: '方案' },
  { key: 'cost', label: '代价' },
];
/** 四段各 ≤200 字（与工具层校验同口径），超出截断给展开 */
const SECTION_CLIP = 200;
const SECTION_INDENT = 44;

function ProposalRow({ p, active, onClick }: { p: ProposalMeta; active: boolean; onClick: () => void }) {
  const pendingComments = (p.userComments ?? []).filter((c) => !c.consumedRound).length;
  const approved = (p.reviews ?? []).filter((r) => r.verdict === 'approve').length;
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
      {pendingComments > 0 ? (
        <Typography.Text type="warning" style={{ fontSize: 11, flexShrink: 0 }} title={`${pendingComments} 条补充待负责人消化`}>
          •{pendingComments}
        </Typography.Text>
      ) : null}
      {approved > 0 ? (
        <Typography.Text type="success" style={{ fontSize: 11, flexShrink: 0 }} title={`${approved} 次评审通过`}>
          ✓{approved}
        </Typography.Text>
      ) : null}
    </div>
  );
}

/** 四段式一段：灰色小标 + 内容；超 200 字截断，给「展开」切全文 */
function SectionLine({ label, text }: { label: string; text: string }) {
  const [expanded, setExpanded] = useState(false);
  const long = text.length > SECTION_CLIP;
  return (
    <div data-testid={`evolution-proposal-section-${label}`} style={{ display: 'flex', gap: 8, alignItems: 'baseline', marginBottom: 8 }}>
      <Typography.Text type="secondary" style={{ fontSize: 12, width: SECTION_INDENT - 8, flexShrink: 0 }}>
        {label}
      </Typography.Text>
      <div style={{ flex: 1, minWidth: 0, fontSize: 13, whiteSpace: 'pre-wrap' }}>
        {expanded || !long ? text : clip(text, SECTION_CLIP)}
        {long ? (
          <a onClick={() => setExpanded((v) => !v)} style={{ marginLeft: 6, fontSize: 12 }}>
            {expanded ? '收起' : '展开'}
          </a>
        ) : null}
      </div>
    </div>
  );
}

/** 「▸ 技术细节（research）」折叠：展开才读 research/<id>.md（evolutionReadDoc），MarkdownText 渲染 */
/** researchRef 不能叫 ref：React 把 JSX 上的 ref 当保留 prop，函数组件收不到 */
function ResearchFold({ workspaceId, researchRef }: { workspaceId: string; researchRef: string }) {
  const [open, setOpen] = useState(false);
  const [content, setContent] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  useEffect(() => {
    if (!open || content !== null) return;
    let disposed = false;
    setLoading(true);
    void evolutionReadDoc(workspaceId, 'research', researchRef)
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
  }, [workspaceId, researchRef, open, content]);

  return (
    <div data-testid="evolution-proposal-research" style={{ marginBottom: 12 }}>
      <a onClick={() => setOpen((v) => !v)} style={{ fontSize: 13, display: 'inline-flex', alignItems: 'center', gap: 4 }}>
        {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        技术细节（research）
      </a>
      {open ? (
        <div style={{ marginTop: 8, padding: '8px 12px', borderLeft: '2px solid rgba(127,127,127,0.25)', fontSize: 13 }}>
          {loading ? (
            <Spin size="small" />
          ) : content ? (
            <MarkdownText text={content} />
          ) : (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>（暂无研究笔记）</Typography.Text>
          )}
        </div>
      ) : null}
    </div>
  );
}

function CommentLine({ c }: { c: UserComment }) {
  const consumed = !!c.consumedRound;
  return (
    <div data-testid="evolution-proposal-comment" style={{ fontSize: 13, display: 'flex', gap: 8, alignItems: 'baseline' }}>
      <Typography.Text style={{ flex: 1, minWidth: 0, whiteSpace: 'pre-wrap' }}>「{c.text}」</Typography.Text>
      <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0 }}>
        {fmtTime(c.at).slice(5)}
      </Typography.Text>
      <Typography.Text type={consumed ? 'success' : 'warning'} style={{ fontSize: 11, flexShrink: 0 }}>
        {consumed ? '✓ 已消化' : '• 待消化'}
      </Typography.Text>
    </div>
  );
}

/** 「你的补充」区：已写补充列表（时间 + 文本 + 消化状态）+ 底部一句话输入（仅 draft/shaping/reviewing） */
function CommentsBlock({ workspaceId, p }: { workspaceId: string; p: ProposalMeta }) {
  const comment = useEvolutionStore((s) => s.comment);
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const canComment = COMMENTABLE.has(p.status);
  const comments = p.userComments ?? [];
  // IME 三态守卫（useImeGuard v3）：中文候选确认的 Enter 不发送
  const { imeEnterDecision, imeCompositionProps } = useImeGuard();

  const submit = async () => {
    const t = text.trim();
    if (!t) return;
    setBusy(true);
    setError(null);
    try {
      await comment(workspaceId, p.id, t);
      setText('');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div data-testid="evolution-proposal-comments" style={{ marginTop: 12, paddingTop: 10, borderTop: '1px solid rgba(127,127,127,0.2)' }}>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>你的补充</Typography.Text>
      {comments.length ? (
        <Space direction="vertical" size={6} style={{ width: '100%', marginTop: 6 }}>
          {comments.map((c, i) => (
            <CommentLine key={i} c={c} />
          ))}
        </Space>
      ) : null}
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginTop: 8 }} /> : null}
      {canComment ? (
        <Space.Compact style={{ width: '100%', marginTop: 8 }}>
          <Input
            data-testid="evolution-proposal-comment-input"
            placeholder="补充一句…"
            value={text}
            disabled={busy}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== 'Enter' || e.shiftKey) return;
              // IME 三态（useImeGuard v3）：ime=组合中交给输入法；swallow=确认键余波吞掉
              const d = imeEnterDecision(e.nativeEvent);
              if (d === 'swallow') {
                e.preventDefault();
                return;
              }
              if (d !== 'send') return;
              e.preventDefault();
              void submit();
            }}
            {...imeCompositionProps}
          />
          <Button
            data-testid="evolution-proposal-comment-send"
            variant="secondary"
            icon={<Send size={13} />}
            loading={busy}
            disabled={!text.trim()}
            onClick={() => void submit()}
          >
            发送
          </Button>
        </Space.Compact>
      ) : (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 6 }}>
          已定稿的提案不能再补充，可通过「继续讨论」或定夺表达意见。
        </Typography.Text>
      )}
    </div>
  );
}

/** 方向征询内嵌（kind=direction 的决策卡）：pending=选项单选 + 确认；resolved=显示所选 */
function DirectionAsk({ workspaceId, d }: { workspaceId: string; d: Decision }) {
  const decide = useEvolutionStore((s) => s.decide);
  const [choice, setChoice] = useState<number | null>(d.recommendation ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const confirm = async () => {
    if (choice === null) return;
    setBusy(true);
    setError(null);
    try {
      await decide(workspaceId, d.id, { action: 'resolve', optionIndex: choice });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const chosen = d.status === 'resolved' ? (d.resolution?.optionIndex ?? null) : null;
  return (
    <div data-testid="evolution-proposal-direction" style={{ marginTop: 12, paddingTop: 10, borderTop: '1px solid rgba(127,127,127,0.2)' }}>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>方向征询</Typography.Text>
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginTop: 6 }} /> : null}
      {d.status === 'pending' ? (
        <>
          <Space direction="vertical" size={4} style={{ width: '100%', marginTop: 6 }}>
            {d.options.map((o, i) => {
              const picked = choice === i;
              return (
                <div
                  key={i}
                  role="button"
                  tabIndex={0}
                  data-testid={`evolution-proposal-direction-option-${i}`}
                  onClick={() => setChoice(i)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') setChoice(i);
                  }}
                  style={{
                    display: 'flex',
                    gap: 6,
                    alignItems: 'baseline',
                    padding: '4px 8px',
                    borderRadius: 6,
                    cursor: 'pointer',
                    background: picked ? 'rgba(22,119,255,0.06)' : undefined,
                    fontSize: 13,
                  }}
                >
                  <span style={{ width: 12, flexShrink: 0, color: 'var(--ant-color-primary, #1677ff)' }}>
                    {picked ? '●' : '○'}
                  </span>
                  <Typography.Text strong={picked} style={{ fontSize: 13 }}>{o.label}</Typography.Text>
                  {d.recommendation === i ? <Tag color="gold" style={{ fontSize: 11, marginInlineEnd: 0 }}>推荐</Tag> : null}
                </div>
              );
            })}
          </Space>
          <Button
            data-testid="evolution-proposal-direction-confirm"
            variant="primary"
            size="small"
            loading={busy}
            disabled={choice === null}
            style={{ marginTop: 8 }}
            onClick={() => void confirm()}
          >
            确认
          </Button>
        </>
      ) : (
        <div style={{ marginTop: 6, fontSize: 13, display: 'flex', gap: 6, alignItems: 'baseline' }}>
          <Check size={13} color="#52c41a" />
          <span>
            已选：{chosen !== null ? d.options[chosen]?.label ?? `选项 ${chosen + 1}` : d.resolution?.text ?? d.resolution?.note ?? '（自由决定）'}
          </span>
        </div>
      )}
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
  const rejectProposal = useEvolutionStore((s) => s.rejectProposal);
  const implement = useEvolutionStore((s) => s.implement);
  const [selectedId, setSelectedId] = useState<string | null>(openProposalId ?? null);
  const [content, setContent] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 「方向不对」理由框
  const [rejectOpen, setRejectOpen] = useState(false);
  const [rejectReason, setRejectReason] = useState('');
  const [rejectError, setRejectError] = useState<string | null>(null);
  // v2 四段式提案的 proposal.md 整文默认折叠为「查看原文」
  const [rawOpen, setRawOpen] = useState(false);

  const selected = useMemo(() => detail.state.proposals.find((p) => p.id === selectedId) ?? null, [detail.state.proposals, selectedId]);
  // 外部指定（?proposal=）变化时同步打开
  useEffect(() => {
    if (openProposalId) setSelectedId(openProposalId);
  }, [openProposalId]);
  const linkedDecision = useMemo<Decision | undefined>(
    () => (selected ? detail.decisions.find((d) => d.proposalId === selected.id) : undefined),
    [detail.decisions, selected],
  );
  // v2 内嵌的方向征询卡（userVisible 时才找）
  const directionDecision = useMemo<Decision | undefined>(
    () =>
      selected?.userVisible && selected.directionDecisionId
        ? detail.decisions.find((d) => d.id === selected.directionDecisionId)
        : undefined,
    [detail.decisions, selected],
  );
  // v2 四段式提案：scenario 在场即按四段式渲染，不再整文渲染 proposal.md
  const isFourPart = !!selected?.scenario;
  const researchRef = selected?.researchRef || selected?.opportunityId;

  // 切换提案时重置理由框/原文折叠态
  useEffect(() => {
    setRejectOpen(false);
    setRejectReason('');
    setRejectError(null);
    setRawOpen(false);
  }, [selectedId]);

  // 读正文（proposal.md）：V1 提案打开即读；v2 四段式只在用户点「查看原文」时读。
  // status 变化时正文可能已改版（rev 变），重读
  useEffect(() => {
    if (!selected) {
      setContent(null);
      return;
    }
    if (isFourPart && !rawOpen) return;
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
  }, [detail.project.workspaceId, selected?.id, selected?.rev, isFourPart, rawOpen]);

  const act = async (p: ProposalMeta, status: 'accepted' | 'deferred') => {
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

  /** v3：final 提案「采纳并实施」→ 实施轮（隔离分支，不合入） */
  const runImplement = async (p: ProposalMeta) => {
    setBusy(true);
    setError(null);
    try {
      await implement(detail.project.workspaceId, p.id);
    } finally {
      setBusy(false);
    }
  };

  const submitReject = async () => {
    if (!selected) return;
    const reason = rejectReason.trim();
    if (!reason) {
      setRejectError('请写一下理由——它会进「已否决清单」，负责人据此不再提同方向');
      return;
    }
    setBusy(true);
    setRejectError(null);
    try {
      await rejectProposal(detail.project.workspaceId, selected.id, reason);
      setRejectOpen(false);
    } catch (e) {
      setRejectError(e instanceof Error ? e.message : String(e));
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
              {selected.status === 'final' ? (
                <Button size="small" disabled={busy} onClick={() => void runImplement(selected)} data-testid="evolution-proposal-implement">
                  采纳并实施
                </Button>
              ) : null}
              <Button
                size="small"
                variant={selected.status === 'accepted' ? 'primary' : 'secondary'}
                disabled={busy || selected.status === 'implemented'}
                onClick={() => void act(selected, 'accepted')}
              >
                采纳
              </Button>
              <Button
                size="small"
                variant={selected.status === 'deferred' ? 'primary' : 'secondary'}
                disabled={busy}
                onClick={() => void act(selected, 'deferred')}
              >
                暂缓
              </Button>
              <Button
                data-testid="evolution-proposal-reject"
                size="small"
                variant="secondary"
                danger={selected.status !== 'rejected'}
                disabled={busy || selected.status === 'rejected'}
                onClick={() => {
                  setRejectReason('');
                  setRejectError(null);
                  setRejectOpen(true);
                }}
              >
                方向不对
              </Button>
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
        ) : null}
        {isFourPart && selected ? (
          <div data-testid="evolution-proposal-fourpart" style={{ fontSize: 13 }}>
            {SECTIONS.map((sec) => (
              <SectionLine key={sec.key} label={sec.label} text={(selected[sec.key] ?? '').trim() || '—'} />
            ))}
            {selected.status === 'implemented' ? <div style={{ marginBottom: 10 }}><ImplementInfo p={selected} /></div> : null}
            <ResearchFold workspaceId={detail.project.workspaceId} researchRef={researchRef ?? selected.opportunityId} />
          </div>
        ) : null}
        {!isFourPart && content ? (
          <div style={{ fontSize: 13 }}>
            <MarkdownText text={content} />
          </div>
        ) : null}
        {isFourPart && rawOpen && content ? (
          <div style={{ fontSize: 13, marginTop: 8, paddingTop: 8, borderTop: '1px dashed rgba(127,127,127,0.25)' }}>
            <MarkdownText text={content} />
          </div>
        ) : null}
        {isFourPart ? (
          <a
            data-testid="evolution-proposal-raw-toggle"
            onClick={() => setRawOpen((v) => !v)}
            style={{ fontSize: 12, display: 'inline-flex', alignItems: 'center', gap: 4 }}
          >
            {rawOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
            {rawOpen ? '收起原文' : '查看原文（proposal.md）'}
          </a>
        ) : null}
        {selected ? <CommentsBlock workspaceId={detail.project.workspaceId} p={selected} /> : null}
        {selected?.userVisible && directionDecision ? (
          <DirectionAsk workspaceId={detail.project.workspaceId} d={directionDecision} />
        ) : selected?.userVisible ? (
          <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 10 }}>
            涉及用户可见变化，负责人会先来问方向。
          </Typography.Text>
        ) : null}
        {linkedDecision && linkedDecision.id !== selected?.directionDecisionId ? (
          <div style={{ marginTop: 16, paddingTop: 12, borderTop: '1px solid rgba(127,127,127,0.2)' }}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>关联决策</Typography.Text>
            <div style={{ marginTop: 4 }}>
              <Tag color="orange">{linkedDecision.id}</Tag>
              {linkedDecision.title}
            </div>
          </div>
        ) : null}
      </Drawer>

      <Modal
        open={rejectOpen}
        title="这个方向不对——告诉负责人为什么"
        okText="确认拒绝"
        okButtonProps={{ danger: true, loading: busy, 'data-testid': 'evolution-proposal-reject-ok' }}
        cancelText="再想想"
        onCancel={() => {
          if (!busy) setRejectOpen(false);
        }}
        onOk={() => void submitReject()}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
          理由必填：它会进「已否决清单」，负责人据此不再提同方向的提案。
        </Typography.Paragraph>
        <Input.TextArea
          data-testid="evolution-proposal-reject-reason"
          rows={3}
          autoSize={{ minRows: 2, maxRows: 6 }}
          placeholder="例如：我们近期不做这块；代价太大；已有别的方案在推进…"
          value={rejectReason}
          disabled={busy}
          onChange={(e) => {
            setRejectReason(e.target.value);
            if (rejectError) setRejectError(null);
          }}
        />
        {rejectError ? <Alert type="error" showIcon message={rejectError} style={{ marginTop: 8 }} /> : null}
      </Modal>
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
