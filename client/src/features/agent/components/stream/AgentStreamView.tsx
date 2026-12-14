/**
 * 平铺消息流渲染器（D33 §3.5）：条目分组（user 开回合）→ UserBlock 平铺块 +
 * TurnBlock 回合容器。工作台中栏与右栏「运行详情」共用（子 agent 过程流与
 * 主时间线同款渲染，拍板 #3「与主 agent 一样，但不在一个窗口」的落点）。
 * active=末回合运行中（中栏按会话状态传；侧栏 run 流按 run 状态传）。
 */

import { Fragment, useMemo } from 'react';
import { WorkspaceProvider, useResolveWorkspace } from '../../../../shared/components/workspaceContext';
import { useAuthStore } from '../../../auth/store/auth';
import type { StreamItem } from '../../store/agent';
import { useAgentStore } from '../../store/agent';
import type { PermissionDecision } from '../PermissionCard';
import { UserBlock } from './UserBlock';
import { TurnBlock, renderStreamItems } from './TurnBlock';
import { TypingState } from '../TypingState';

type UserItem = Extract<StreamItem, { kind: 'user' }>;

/** 流条目 → 回合分组：user 条目开回合，其后条目全部归入；首个 user 前的散条进 head。
 *  补充行（D49 steer：带 steer 标记的 user 条目）不开回合——按序归入当前回合 items
 *  （无当前回合 → head）：「user 条目开回合」只对回合起点提问成立，否则运行中
 *  发的补充会把当前回合切两段、active 态与回合统计错位 */
export function groupTurns(items: StreamItem[]): { head: StreamItem[]; turns: Array<{ user: UserItem; items: StreamItem[] }> } {
  const head: StreamItem[] = [];
  const turns: Array<{ user: UserItem; items: StreamItem[] }> = [];
  let cur: { user: UserItem; items: StreamItem[] } | null = null;
  for (const it of items) {
    if (it.kind === 'user' && !it.steer) {
      cur = { user: it, items: [] };
      turns.push(cur);
      continue;
    }
    if (cur) cur.items.push(it);
    else head.push(it);
  }
  return { head, turns };
}

export interface AgentStreamViewProps {
  items: StreamItem[];
  onRespond: (d: PermissionDecision) => void;
  /** 末回合运行中（收口折叠↔平铺全显示切换）；缺省 false（历史/侧栏终态） */
  active?: boolean;
  /** 回合「发送到聊天」入口（2026-11-20）：仅工作台主时间线传入——右栏子 agent
   *  流不传（子 agent 回答回流主对话，不独立分享） */
  onShareTurn?: (user: UserItem, items: StreamItem[]) => void;
  /** 回合续跑入口（2026-12-02）：仅工作台主时间线传入，只挂到末回合的收尾卡
   *  （右栏子 agent 流不传） */
  onRetry?: () => void;
  /** 消息编辑入口（2026-12-03 消息编辑重发）：仅工作台主时间线传入——悬停用户
   *  气泡显示编辑图标，点击回填输入框，发送时回退该消息及其后全部回答 */
  onEditMessage?: (user: UserItem) => void;
  /** 回合运行中=false——须先停止才可编辑（编辑发送会回退历史） */
  canEditMessages?: boolean;
  /** 当前编辑态指向的用户条目 key（该气泡操作条常显+编辑钮高亮） */
  editingUserKey?: string;
  /** 流归属的会话（错误卡「换模型」动作切的是它；缺省不出该动作） */
  sessionId?: string;
}

export function AgentStreamView({ items, onRespond, active = false, onShareTurn, onRetry, onEditMessage, canEditMessages = false, editingUserKey, sessionId }: AgentStreamViewProps) {
  const { head, turns } = useMemo(() => groupTurns(items), [items]);
  // 输出定位（2026-12-10）：流归属会话的工作目录——正文里相对路径的解析基准
  // （右栏子 agent 流与主会话同 workspace；空 workspace 会话回落用户工作空间；
  // sessionId 缺省=仅绝对路径可定位）
  const sessionWorkspace = useAgentStore((s) => (sessionId ? s.sessions.find((x) => x.id === sessionId)?.workspace : undefined));
  const uid = useAuthStore((s) => s.user?.uid);
  const workspace = useResolveWorkspace(sessionWorkspace, uid);
  return (
    <WorkspaceProvider workspace={workspace}>
      {/* 首个 user 前的散条（历史残留事件流；正常为空） */}
      {head.length > 0 ? <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>{renderStreamItems(head, onRespond)}</div> : null}
      {turns.map((t, i) => (
        <Fragment key={t.user.key}>
          <UserBlock
            text={t.user.text}
            attachments={t.user.attachments}
            item={t.user}
            onEditMessage={onEditMessage}
            canEdit={canEditMessages}
            editing={editingUserKey === t.user.key}
          />
          <TurnBlock
            user={t.user}
            items={t.items}
            active={i === turns.length - 1 && active}
            onRespond={onRespond}
            onRetry={i === turns.length - 1 ? onRetry : undefined}
            onShare={onShareTurn}
            sessionId={sessionId}
          />
        </Fragment>
      ))}
      {/* 运行中但尚无回合可挂载（回合启动阶段）→ 独立打点 */}
      {active && turns.length === 0 ? <TypingState text="Agent 正在处理" /> : null}
    </WorkspaceProvider>
  );
}
