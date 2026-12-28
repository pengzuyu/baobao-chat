/**
 * 「全部事项」页签（D57 v5 / M5）：把四区里分散的事项压成一屏列表，跨区一眼看完。
 * - 顶部筛选：阶段（全部/进行中/等你决定/已完成/已取消，判据同全览的 issueZone）/
 *   优先级（全部/高/中/低）/ 关键词（匹配标题·现状·下一步）/ 只看在干的（处理中/评估中）
 * - 列表顺序由 useProjectIssues 统一（优先级 → 更新时间），本页不再重排
 * - 每行：优先级小标 + 事项号 + 标题 + 实时态徽标（处理中/评估中，与状态标签簇分开显示）
 *   + 三维状态（阶段·运行态·结果）+ 下一步 + 最后更新
 *   + 行尾项目指令（暂停/恢复/关闭/重新打开，按 v5ActionsOf 出钮）；点行开事项详情抽屉
 * - 数据与全览同一份（useProjectIssues → project_issues，失败回落 evolution_get.issues）；
 *   老壳回落（vm.v5=false）时不出指令钮，详情抽屉里的 v4 动作统一下钻到提案/决策页签
 */

import { useMemo, useState } from 'react';
import { Alert, Input, Modal, Segmented, Space, Switch, Tag, Typography, message, theme } from 'antd';
import { MonitorPlay, Search } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { Button } from '../../../../shared/ui/Button';
import {
  projectIssueClose,
  projectIssuePause,
  projectIssuePriority,
  projectIssueReopen,
  projectIssueRequirement,
  projectIssueResume,
  projectTaskAdjust,
  projectTaskStop,
  type EvolutionDetail,
  type IssueAction,
} from '../../bridge/evolution';
import { EvolutionIssueDrawer } from './EvolutionIssueDrawer';
import { V5_ACTION_TEXT, issueZone, runStateTagOf, stateLine, v5ActionsOf, type IssueVM, type IssueV5Action } from './issue';
import { LiveBadge, fmtRelative } from './shared';

type StageFilter = 'all' | 'active' | 'awaiting' | 'done' | 'ended';
type PriorityFilter = 'all' | 'high' | 'normal' | 'low';

const STAGE_OPTIONS: { label: string; value: StageFilter }[] = [
  { label: '全部', value: 'all' },
  { label: '进行中', value: 'active' },
  { label: '等你决定', value: 'awaiting' },
  { label: '已完成', value: 'done' },
  { label: '已取消', value: 'ended' },
];

const PRIORITY_OPTIONS: { label: string; value: PriorityFilter }[] = [
  { label: '全部', value: 'all' },
  { label: '高', value: 'high' },
  { label: '中', value: 'normal' },
  { label: '低', value: 'low' },
];

/** 行尾只出这四条项目指令（停止任务/补充要求/优先级走详情抽屉） */
const ROW_ACTIONS: IssueV5Action[] = ['pause', 'resume', 'close', 'reopen'];

const ACTION_TEXT: Record<string, string> = V5_ACTION_TEXT;

function RowActions({ vm, busy, onAct }: { vm: IssueVM; busy: boolean; onAct: (a: IssueV5Action) => void }) {
  const actions = v5ActionsOf(vm).filter((a) => ROW_ACTIONS.includes(a));
  if (!actions.length) return null;
  return (
    <Space size={4} wrap onClick={(e) => e.stopPropagation()}>
      {actions.map((a) => (
        <Button
          key={a}
          size="small"
          variant="secondary"
          danger={a === 'close'}
          disabled={busy}
          onClick={() => onAct(a)}
          data-testid={`evolution-all-${a}-${vm.id}`}
        >
          {ACTION_TEXT[a]}
        </Button>
      ))}
    </Space>
  );
}

export function EvolutionIssues({ detail, issues, onReload, onOpenTab, onOpenProposal }: {
  detail: EvolutionDetail;
  /** 事项全量（与全览同一份，来自 useProjectIssues） */
  issues: IssueVM[];
  onReload: () => Promise<void>;
  onOpenTab: (t: 'decisions' | 'proposals') => void;
  onOpenProposal: (id: string) => void;
}) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const [stage, setStage] = useState<StageFilter>('all');
  const [priority, setPriority] = useState<PriorityFilter>('all');
  const [keyword, setKeyword] = useState('');
  const [onlyRunning, setOnlyRunning] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  const [adjustFor, setAdjustFor] = useState<{ issue: IssueVM; taskId: string } | null>(null);
  const [adjustText, setAdjustText] = useState('');
  const [adjustError, setAdjustError] = useState<string | null>(null);
  const workspaceId = detail.project.workspaceId;

  const filtered = useMemo(() => {
    const kw = keyword.trim().toLowerCase();
    return issues.filter((i) => {
      if (stage !== 'all' && issueZone(i) !== stage) return false;
      if (priority !== 'all' && i.priority !== priority) return false;
      if (onlyRunning && !i.live) return false;
      if (kw) {
        const hay = `${i.title}\n${i.summary}\n${i.nextStep}`.toLowerCase();
        if (!hay.includes(kw)) return false;
      }
      return true;
    });
  }, [issues, stage, priority, keyword, onlyRunning]);

  const sendDirective = async (vm: IssueVM, a: IssueV5Action) => {
    if (a === 'adjust') {
      if (!vm.taskId) return;
      setAdjustText('');
      setAdjustError(null);
      setAdjustFor({ issue: vm, taskId: vm.taskId });
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (a === 'pause') await projectIssuePause(workspaceId, vm.id);
      else if (a === 'resume') await projectIssueResume(workspaceId, vm.id);
      else if (a === 'close') await projectIssueClose(workspaceId, vm.id);
      else if (a === 'reopen') await projectIssueReopen(workspaceId, vm.id);
      else if (a === 'stop_task' && vm.runningTaskId) await projectTaskStop(workspaceId, vm.runningTaskId);
      message.success(`已发送指令：${V5_ACTION_TEXT[a]} ${vm.id}`);
      await onReload();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const submitAdjust = async () => {
    if (!adjustFor) return;
    const t = adjustText.trim();
    if (!t) {
      setAdjustError('写一句要补充的要求（会直接投递给正在干活的 worker）');
      return;
    }
    setBusy(true);
    setAdjustError(null);
    try {
      await projectTaskAdjust(workspaceId, adjustFor.taskId, t);
      message.success(`已把补充要求投递给 ${adjustFor.taskId}`);
      setAdjustFor(null);
      await onReload();
    } catch (e) {
      setAdjustError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 改优先级（壳直写 issues.json，立即生效 + 记一条时间线） */
  const changePriority = async (vm: IssueVM, priority: 'high' | 'normal' | 'low') => {
    setBusy(true);
    setError(null);
    try {
      await projectIssuePriority(workspaceId, vm.id, priority);
      message.success(`已把 ${vm.id} 的优先级改为${priority === 'high' ? '高' : priority === 'low' ? '低' : '中'}`);
      await onReload();
    } catch (e) {
      message.error(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  /** 补充要求（写进要求列表 + 送进事项会话）；失败往上抛给抽屉弹框展示 */
  const addRequirement = async (vm: IssueVM, text: string) => {
    setBusy(true);
    setError(null);
    try {
      await projectIssueRequirement(workspaceId, vm.id, text);
      message.success(`已给 ${vm.id} 补上要求`);
      await onReload();
    } finally {
      setBusy(false);
    }
  };

  /** 老壳回落的 v4 动作：本页只做下钻（完整交互在全览） */
  const onLegacyAction = (vm: IssueVM) => (a: IssueAction) => {
    if (a === 'decide') onOpenTab('decisions');
    else if (vm.refs.proposalId) onOpenProposal(vm.refs.proposalId);
    else onOpenTab('decisions');
  };

  const openIssue = openId ? issues.find((i) => i.id === openId) ?? null : null;

  const rowOf = (vm: IssueVM) => {
    const zone = issueZone(vm);
    const prioTag = vm.priority === 'high'
      ? <Tag color="red" style={{ marginInlineEnd: 0 }} data-testid={`evolution-all-priority-${vm.id}`}>高</Tag>
      : vm.priority === 'low'
        ? <Tag style={{ marginInlineEnd: 0 }} data-testid={`evolution-all-priority-${vm.id}`}>低</Tag>
        : <Tag color="blue" style={{ marginInlineEnd: 0 }} data-testid={`evolution-all-priority-${vm.id}`}>中</Tag>;
    return (
      <div
        key={vm.id}
        data-testid={`evolution-all-row-${vm.id}`}
        data-issue-id={vm.id}
        data-zone={zone}
        data-priority={vm.priority}
        onClick={() => setOpenId(vm.id)}
        style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 8, padding: '8px 12px', cursor: 'pointer' }}
      >
        <div style={{ display: 'flex', gap: 8, alignItems: 'baseline', flexWrap: 'wrap' }}>
          {prioTag}
          <Typography.Text type="secondary" style={{ fontFamily: 'monospace', fontSize: 12, flexShrink: 0 }} data-testid={`evolution-all-id-${vm.id}`}>
            {vm.id}
          </Typography.Text>
          <Typography.Text strong style={{ flex: 1, minWidth: 160 }} ellipsis={{ tooltip: vm.title }}>
            <a onClick={() => setOpenId(vm.id)} data-testid={`evolution-all-open-${vm.id}`} style={{ color: 'inherit', cursor: 'pointer' }}>
              {vm.title}
            </a>
          </Typography.Text>
          {/* 2026-12-31：实时态（处理中/评估中）单独一条，不跟状态标签簇混在一起 */}
          <LiveBadge live={vm.live} testId={`evolution-all-live-${vm.id}`} />
          <Space size={4} wrap data-testid={`evolution-all-state-${vm.id}`} title={stateLine(vm)}>
            <Tag color={vm.stageColor} style={{ marginInlineEnd: 0 }}>{vm.stageText}</Tag>
            {(() => {
              const run = runStateTagOf(vm);
              return run ? <Tag color={run.color} style={{ marginInlineEnd: 0, fontSize: 11 }}>{run.text}</Tag> : null;
            })()}
            {vm.outcomeText ? <Tag color={vm.outcomeColor} style={{ marginInlineEnd: 0, fontSize: 11 }}>{vm.outcomeText}</Tag> : null}
          </Space>
          <RowActions vm={vm} busy={busy} onAct={(a) => void sendDirective(vm, a)} />
          {/* D57 v7：事项会话不进左栏，列表行给一个直达「看过程」的口子 */}
          {vm.sessionId ? (
            <Button
              size="small"
              variant="secondary"
              data-testid={`evolution-all-process-${vm.id}`}
              onClick={(e) => {
                e.stopPropagation();
                navigate(`/agent/s/${vm.sessionId}`);
              }}
            >
              <MonitorPlay size={13} style={{ marginRight: 4 }} />
              看过程
            </Button>
          ) : null}
        </div>
        <div style={{ display: 'flex', gap: 8, marginTop: 4, alignItems: 'baseline' }}>
          <Typography.Text style={{ fontSize: 12, color: token.colorTextSecondary, flex: 1, minWidth: 0 }} ellipsis={{ tooltip: vm.nextStep }} data-testid={`evolution-all-next-${vm.id}`}>
            下一步：{vm.nextStep || '—'}
          </Typography.Text>
          <Typography.Text style={{ fontSize: 12, color: token.colorTextQuaternary, flexShrink: 0 }} data-testid={`evolution-all-updated-${vm.id}`}>
            {fmtRelative(vm.updatedAt)}
          </Typography.Text>
        </div>
      </div>
    );
  };

  return (
    <div data-testid="evolution-tab-issues">
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 10 }} /> : null}

      <div style={{ display: 'flex', gap: 10, alignItems: 'center', flexWrap: 'wrap', marginBottom: 10 }}>
        <div data-testid="evolution-all-filter-stage">
          <Segmented size="small" value={stage} onChange={(v) => setStage(v as StageFilter)} options={STAGE_OPTIONS} />
        </div>
        <div data-testid="evolution-all-filter-priority">
          <Segmented size="small" value={priority} onChange={(v) => setPriority(v as PriorityFilter)} options={PRIORITY_OPTIONS} />
        </div>
        <Input
          size="small"
          allowClear
          prefix={<Search size={13} />}
          placeholder="搜标题 / 现状 / 下一步"
          value={keyword}
          onChange={(e) => setKeyword(e.target.value)}
          style={{ width: 220 }}
          data-testid="evolution-all-search"
        />
        <Space size={6}>
          <Switch size="small" checked={onlyRunning} onChange={setOnlyRunning} data-testid="evolution-all-running-toggle" />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>只看在干的（处理中/评估中）</Typography.Text>
        </Space>
        <div style={{ flex: 1, minWidth: 0 }} />
        <Typography.Text type="secondary" style={{ fontSize: 12 }} data-testid="evolution-all-count">
          共 {issues.length} 项 · 筛出 {filtered.length} 项
        </Typography.Text>
      </div>

      {issues.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 13 }} data-testid="evolution-all-empty">
          还没有事项——在下面直接告诉助手要做什么
        </Typography.Text>
      ) : filtered.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 13 }} data-testid="evolution-all-empty">
          没有匹配的事项——换个阶段/优先级，或清掉搜索词
        </Typography.Text>
      ) : (
        <Space direction="vertical" size={8} style={{ width: '100%' }}>
          {filtered.map(rowOf)}
        </Space>
      )}

      <EvolutionIssueDrawer
        workspaceId={workspaceId}
        issue={openIssue}
        busy={busy}
        onClose={() => setOpenId(null)}
        onAction={(a) => (openIssue ? onLegacyAction(openIssue)(a) : undefined)}
        onV5={(a) => {
          if (!openIssue) return;
          setOpenId(null);
          void sendDirective(openIssue, a);
        }}
        onPriority={(p) => (openIssue ? changePriority(openIssue, p) : undefined)}
        onRequirement={(text) => (openIssue ? addRequirement(openIssue, text) : Promise.resolve())}
        onOpenOpportunity={() => onOpenTab('decisions')}
        onOpenProposal={(id) => onOpenProposal(id)}
        onOpenTab={() => onOpenTab('decisions')}
      />

      <Modal
        open={adjustFor !== null}
        title={`补充要求：${adjustFor?.issue.id ?? ''}「${adjustFor?.issue.title ?? ''}」`}
        okText="投递"
        okButtonProps={{ loading: busy, 'data-testid': 'evolution-all-adjust-ok' }}
        cancelText="取消"
        onCancel={() => {
          if (!busy) setAdjustFor(null);
        }}
        onOk={() => void submitAdjust()}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
          补充要求会直接给正在干的 worker（{adjustFor?.taskId}）：它还在跑就作为运行中的补充指令，已结束则记一条待办指令。
        </Typography.Paragraph>
        <Input.TextArea
          data-testid="evolution-all-adjust-input"
          rows={3}
          autoSize={{ minRows: 2, maxRows: 6 }}
          value={adjustText}
          disabled={busy}
          onChange={(e) => {
            setAdjustText(e.target.value);
            if (adjustError) setAdjustError(null);
          }}
        />
        {adjustError ? <Alert type="error" showIcon message={adjustError} style={{ marginTop: 8 }} /> : null}
      </Modal>
    </div>
  );
}
