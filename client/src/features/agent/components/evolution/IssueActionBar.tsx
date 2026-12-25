/**
 * 事项动作条（D57 v5 契约 §9）：v4 的动作（去定夺/采纳并实施/补充一句/不要这个/建议定夺）
 * + v5 的项目指令（暂停/恢复/关闭/重新打开/停止任务/补充要求）。
 * 事项卡与详情抽屉共用一份，按 v5ActionsOf 出钮。
 */

import { Space, Tooltip } from 'antd';
import type { ReactNode } from 'react';
import { MessageSquare, MessageSquarePlus, Pause, Play, Power, RotateCcw, Square } from 'lucide-react';
import { Button } from '../../../../shared/ui/Button';
import type { IssueAction } from '../../bridge/evolution';
import { V5_ACTION_TEXT, type IssueVM, type IssueV5Action, v5ActionsOf } from './issue';

const V5_ICONS: Record<IssueV5Action, ReactNode> = {
  pause: <Pause size={13} />,
  resume: <Play size={13} />,
  close: <Power size={13} />,
  reopen: <RotateCcw size={13} />,
  stop_task: <Square size={12} />,
  adjust: <MessageSquare size={13} />,
  requirement: <MessageSquarePlus size={13} />,
};

const V5_HINTS: Partial<Record<IssueV5Action, string>> = {
  pause: '先不做：让它停着，直到你点「恢复」',
  resume: '让它接着干（负责人 / 事项会话重新推进）',
  close: '不再推进这件事（可重新打开）',
  stop_task: '立即中断正在跑的执行体',
  adjust: '正在跑的执行体投一句补充指令',
  requirement: '给这张事项补一条要求（写进要求列表并送进事项会话）',
};

export function IssueActionBar({ vm, busy, onAction, onV5 }: {
  vm: IssueVM;
  busy: boolean;
  onAction: (a: IssueAction) => void;
  onV5: (a: IssueV5Action) => void;
}) {
  const has = (a: IssueAction) => (vm.actions ?? []).includes(a);
  const proposalId = vm.refs.proposalId;
  const v5 = v5ActionsOf(vm);
  return (
    <Space size={4} wrap>
      {has('decide') ? (
        <Button size="small" disabled={busy} onClick={() => onAction('decide')} data-testid={`evolution-issue-decide-${vm.id}`}>
          去定夺
        </Button>
      ) : null}
      {has('implement') && proposalId ? (
        <Button size="small" loading={busy} onClick={() => onAction('implement')} data-testid={`evolution-implement-${proposalId}`}>
          采纳并实施
        </Button>
      ) : null}
      {has('comment') ? (
        <Button size="small" variant="secondary" disabled={busy} onClick={() => onAction('comment')} data-testid={`evolution-issue-comment-${vm.id}`}>
          补充一句
        </Button>
      ) : null}
      {has('reject') ? (
        <Button size="small" variant="text" danger disabled={busy} onClick={() => onAction('reject')} data-testid={`evolution-issue-reject-${vm.id}`}>
          不要这个
        </Button>
      ) : null}
      {has('suggest_accept') ? (
        <Button size="small" loading={busy} onClick={() => onAction('suggest_accept')} data-testid={`evolution-issue-suggest-accept-${vm.id}`}>
          采纳为机会
        </Button>
      ) : null}
      {has('suggest_dismiss') ? (
        <Button size="small" variant="text" disabled={busy} onClick={() => onAction('suggest_dismiss')} data-testid={`evolution-issue-suggest-dismiss-${vm.id}`}>
          忽略
        </Button>
      ) : null}
      {v5.map((a) => {
        const hint = V5_HINTS[a];
        const btn = (
          <Button
            key={a}
            size="small"
            variant={a === 'stop_task' ? 'text' : 'secondary'}
            danger={a === 'stop_task' || a === 'close'}
            icon={V5_ICONS[a]}
            disabled={busy}
            onClick={() => onV5(a)}
            data-testid={`evolution-issue-${a.replace('_task', '')}-${vm.id}`}
          >
            {V5_ACTION_TEXT[a]}
          </Button>
        );
        return hint ? (
          <Tooltip key={a} title={hint}>
            {btn}
          </Tooltip>
        ) : (
          btn
        );
      })}
    </Space>
  );
}
