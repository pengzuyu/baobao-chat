/**
 * 事项详情抽屉（D57 v5 契约 §2/§5/§9）：事项是 v5 的核心对象，点标题进这里。
 * 分区：当前状态（三维 + nextStep + pauseReason）/「用户要求」清单（已消化标记）/
 *       「解决计划」（plan.steps 勾选态）/「执行进展」（project_worker_recent 最近 5 条 + 刷新）/
 *       任务（queued·claim 态）/ 关联（机会·提案·决策，点开走 v4 的抽屉与页签）
 * 底部动作条与事项卡同源（IssueActionBar）。
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { Alert, Drawer, Space, Spin, Tag, Typography } from 'antd';
import { CheckSquare, CircleDashed, MonitorPlay, RefreshCw, Square } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { Button } from '../../../../shared/ui/Button';
import {
  projectWorkerRecent,
  type IssueAction,
  type ProjectProgressLine,
} from '../../bridge/evolution';
import { IssueActionBar } from './IssueActionBar';
import { CLAIM_STATE_META, TASK_STATUS_META, stateLine, type IssueVM, type IssueV5Action } from './issue';
import { fmtTime } from './shared';

function Section({ title, testId, extra, children }: { title: string; testId: string; extra?: ReactNode; children: ReactNode }) {
  return (
    <div data-testid={testId} style={{ marginBottom: 14 }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>{title}</Typography.Text>
        <div style={{ flex: 1 }} />
        {extra}
      </div>
      <div style={{ marginTop: 4 }}>{children}</div>
    </div>
  );
}

function PlanStepIcon({ status }: { status: string }) {
  if (status === 'done') return <CheckSquare size={14} color="#52c41a" />;
  if (status === 'doing') return <CircleDashed size={14} color="#1677ff" />;
  return <Square size={14} color="rgba(127,127,127,0.6)" />;
}

export function EvolutionIssueDrawer({ workspaceId, issue, busy, onClose, onAction, onV5, onOpenOpportunity, onOpenProposal, onOpenTab }: {
  workspaceId: string;
  issue: IssueVM | null;
  busy: boolean;
  onClose: () => void;
  onAction: (a: IssueAction) => void;
  onV5: (a: IssueV5Action) => void;
  onOpenOpportunity: (opportunityId: string) => void;
  onOpenProposal: (proposalId: string) => void;
  onOpenTab: () => void;
}) {
  const navigate = useNavigate();
  const [lines, setLines] = useState<ProjectProgressLine[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const issueId = issue?.id ?? null;
  const taskId = issue?.taskId ?? null;

  const load = useCallback(
    async (tid: string) => {
      setLoading(true);
      setError(null);
      try {
        setLines(await projectWorkerRecent(workspaceId, tid, 5));
      } catch (e) {
        setLines([]);
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        setLoading(false);
      }
    },
    [workspaceId],
  );

  // 打开事项时拉一次最近进展（契约 §9：project_worker_recent 默认 5 条）
  useEffect(() => {
    if (taskId) void load(taskId);
    else setLines([]);
  }, [issueId, taskId, load]);

  const reqs = issue?.requirements ?? [];
  const steps = issue?.plan?.steps ?? [];
  const tasks = issue?.tasks ?? [];

  return (
    <Drawer
      open={issue !== null}
      width={620}
      title={
        issue ? (
          <Space size={8} wrap>
            <span>{issue.title}</span>
            <Tag style={{ marginInlineEnd: 0 }}>{issue.id}</Tag>
            <Tag color={issue.stageColor} style={{ marginInlineEnd: 0 }}>{issue.stageText}</Tag>
            {/* D57 v7：事项会话不在左栏（origin=project-issue），这里是它的唯一入口 */}
            {issue.sessionId ? (
              <Button
                size="small"
                variant="secondary"
                data-testid={`evolution-issue-process-${issue.id}`}
                onClick={() => navigate(`/agent/s/${issue.sessionId}`)}
              >
                <MonitorPlay size={13} style={{ marginRight: 4 }} />
                看过程
              </Button>
            ) : null}
          </Space>
        ) : ''
      }
      onClose={onClose}
      destroyOnClose
      footer={issue ? <IssueActionBar vm={issue} busy={busy} onAction={onAction} onV5={onV5} /> : null}
    >
      {issue ? (
        <div data-testid="evolution-issue-drawer">
          {/* 当前状态：三维 + 下一步 + 暂停原因 */}
          <Section title="当前状态" testId="evolution-issue-drawer-state">
            <Typography.Text strong data-testid="evolution-issue-drawer-state-line">{stateLine(issue)}</Typography.Text>
            <Space size={6} style={{ marginTop: 6 }} wrap>
              {issue.priority === 'high' ? <Tag color="red">高优先</Tag> : null}
              {issue.kind ? <Tag>{issue.kind}</Tag> : null}
              {issue.source ? <Tag>来自 {issue.source}</Tag> : null}
              {issue.updatedAt ? <Typography.Text type="secondary" style={{ fontSize: 11 }}>更新于 {fmtTime(issue.updatedAt)}</Typography.Text> : null}
            </Space>
            <div style={{ marginTop: 6, fontSize: 13 }} data-testid="evolution-issue-drawer-next">
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>下一步：</Typography.Text>
              {issue.nextStep || '（未安排）'}
            </div>
            {issue.pauseReason ? (
              <div style={{ marginTop: 4, fontSize: 13 }} data-testid="evolution-issue-drawer-pause-reason">
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>暂停原因：</Typography.Text>
                {issue.pauseReason}
              </div>
            ) : null}
            {issue.summary ? (
              <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginTop: 6, marginBottom: 0 }}>
                {issue.summary}
              </Typography.Paragraph>
            ) : null}
          </Section>

          {/* 用户要求（追加式；consumed=已被计划消化） */}
          <Section title={`用户要求（${reqs.length}）`} testId="evolution-issue-drawer-requirements">
            {reqs.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>还没有补充要求。</Typography.Text>
            ) : (
              <Space direction="vertical" size={4} style={{ width: '100%' }}>
                {reqs.map((r, i) => (
                  <div key={`${r.at}-${i}`} data-testid={`evolution-issue-requirement-${i}`} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 13 }}>
                    <Tag color={r.consumed ? 'green' : 'gold'} style={{ marginInlineEnd: 0, flexShrink: 0 }} data-testid={`evolution-issue-requirement-${i}-flag`}>
                      {r.consumed ? '已消化' : '待消化'}
                    </Tag>
                    <span style={{ flex: 1, minWidth: 0 }}>{r.text}</span>
                    <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0 }}>{fmtTime(r.at)}</Typography.Text>
                  </div>
                ))}
              </Space>
            )}
          </Section>

          {/* 解决计划：勾选态（done=绿勾 / doing=进行中 / todo=空框） */}
          <Section title={`解决计划（${steps.length} 步）`} testId="evolution-issue-drawer-plan">
            {steps.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>负责人还没给出解决计划。</Typography.Text>
            ) : (
              <Space direction="vertical" size={4} style={{ width: '100%' }}>
                {steps.map((s) => (
                  <div key={s.id} data-testid={`evolution-issue-plan-step-${s.id}`} data-status={s.status} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 13 }}>
                    <PlanStepIcon status={s.status} />
                    <span style={{ flex: 1, minWidth: 0, textDecoration: s.status === 'done' ? 'line-through' : undefined, opacity: s.status === 'done' ? 0.65 : 1 }}>
                      {s.title}
                    </span>
                  </div>
                ))}
              </Space>
            )}
          </Section>

          {/* 执行进展：project_worker_recent 最近 5 条 */}
          <Section
            title="执行进展"
            testId="evolution-issue-drawer-progress"
            extra={
              <Button
                size="small"
                variant="text"
                icon={<RefreshCw size={12} />}
                loading={loading}
                disabled={!taskId}
                onClick={() => taskId && void load(taskId)}
                data-testid="evolution-issue-progress-refresh"
                title="重新读取最近进展"
              >
                刷新
              </Button>
            }
          >
            {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 6 }} /> : null}
            {!taskId ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>还没有任务在跑。</Typography.Text>
            ) : loading && lines.length === 0 ? (
              <Spin size="small" />
            ) : lines.length === 0 ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>（暂无进展记录）</Typography.Text>
            ) : (
              <Space direction="vertical" size={2} style={{ width: '100%' }}>
                {lines.map((l, i) => (
                  <div key={`${l.at}-${i}`} data-testid={`evolution-issue-progress-line-${i}`} style={{ display: 'flex', gap: 8, fontSize: 12 }}>
                    <Typography.Text type="secondary" style={{ flexShrink: 0 }}>{fmtTime(l.at)}</Typography.Text>
                    <Tag style={{ marginInlineEnd: 0, flexShrink: 0 }}>{l.kind}</Tag>
                    <span style={{ flex: 1, minWidth: 0, whiteSpace: 'pre-wrap' }}>{l.text}</span>
                  </div>
                ))}
              </Space>
            )}
          </Section>

          {/* 任务（queue 定义层 + claim 运行态） */}
          {tasks.length ? (
            <Section title={`任务（${tasks.length}）`} testId="evolution-issue-drawer-tasks">
              <Space direction="vertical" size={4} style={{ width: '100%' }}>
                {tasks.map((t) => {
                  const claim = issue.claims.find((c) => c.taskId === t.id);
                  const st = TASK_STATUS_META[t.status] ?? { text: t.status, color: 'default' };
                  const cs = claim ? CLAIM_STATE_META[claim.state] : null;
                  return (
                    <div key={t.id} data-testid={`evolution-issue-task-${t.id}`} style={{ display: 'flex', gap: 8, alignItems: 'baseline', fontSize: 12 }}>
                      <Typography.Text type="secondary" style={{ fontFamily: 'monospace', flexShrink: 0 }}>{t.id}</Typography.Text>
                      <Tag color={st.color} style={{ marginInlineEnd: 0 }}>{st.text}</Tag>
                      {cs ? <Tag color={cs.color} style={{ marginInlineEnd: 0 }} data-testid={`evolution-issue-task-claim-${t.id}`}>{cs.text}</Tag> : null}
                      <span style={{ flex: 1, minWidth: 0 }}>{t.goal || t.kind}</span>
                    </div>
                  );
                })}
              </Space>
            </Section>
          ) : null}

          {/* 关联：v4 的对象继续可挂 */}
          {issue.refs.opportunityId || issue.refs.proposalId || issue.refs.decisionId ? (
            <Section title="关联" testId="evolution-issue-drawer-links">
              <Space size={6} wrap>
                {issue.refs.opportunityId ? (
                  <Button size="small" variant="secondary" onClick={() => onOpenOpportunity(issue.refs.opportunityId as string)} data-testid="evolution-issue-link-opportunity">
                    机会 {issue.refs.opportunityId}
                  </Button>
                ) : null}
                {issue.refs.proposalId ? (
                  <Button size="small" variant="secondary" onClick={() => onOpenProposal(issue.refs.proposalId as string)} data-testid="evolution-issue-link-proposal">
                    提案 {issue.refs.proposalId}
                  </Button>
                ) : null}
                {issue.refs.decisionId ? (
                  <Button size="small" variant="secondary" onClick={onOpenTab} data-testid="evolution-issue-link-decision">
                    决策 {issue.refs.decisionId}
                  </Button>
                ) : null}
              </Space>
            </Section>
          ) : null}
        </div>
      ) : null}
    </Drawer>
  );
}
