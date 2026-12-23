/**
 * 事项全量的唯一数据入口（D57 v5 契约 §2）：「全览」与「全部事项」两个页签共用这一份 ——
 * - 数据源 = project_issues（v5 全量事项 + 壳合成的 claims 运行态）
 * - 失败回落 evolution_get 的 issues（v4 派生视图；旧壳没有 project_issues 这个命令）
 * - 映射成渲染用 IssueVM（见 issue.ts），v5 事项的 v4 动作靠关联对象推
 * - 统一按「优先级 → 更新时间」排序（两处展示同一顺序，不各自排）
 * 刷新时机：壳的详情（evolution_get，节流）每变一次就重拉，进展/三维状态跟着壳的写操作走。
 */

import { useCallback, useEffect, useMemo, useState } from 'react';
import { projectIssues, type EvolutionDetail, type IssueAction, type ProjectIssue } from '../../bridge/evolution';
import { vmFromIssueView, vmFromProjectIssue, type IssueVM } from './issue';

const PRIORITY_RANK = { high: 0, normal: 1, low: 2 } as const;

/** v4 动作：决策卡→去定夺；挂了机会/提案→补充与不要这个；关联提案 final→采纳并实施 */
function withActions(i: IssueVM, proposals: EvolutionDetail['state']['proposals']): IssueVM {
  if (!i.v5) return i;
  const actions: IssueAction[] = [];
  if (i.refs.decisionId) actions.push('decide');
  if (i.refs.opportunityId || i.refs.proposalId) actions.push('comment', 'reject');
  const prop = i.refs.proposalId ? proposals.find((x) => x.id === i.refs.proposalId) : undefined;
  if (prop?.status === 'final') actions.push('implement');
  return { ...i, actions };
}

export function useProjectIssues(detail: EvolutionDetail | undefined): { issues: IssueVM[]; reload: () => Promise<void> } {
  const workspaceId = detail?.project.workspaceId;
  // null = 壳没给 project_issues（旧壳或读取失败）→ 回落 detail.issues
  const [v5Issues, setV5Issues] = useState<ProjectIssue[] | null>(null);

  const reload = useCallback(async () => {
    if (!workspaceId) {
      setV5Issues(null);
      return;
    }
    try {
      setV5Issues(await projectIssues(workspaceId));
    } catch {
      setV5Issues(null);
    }
  }, [workspaceId]);

  // 换项目先清空：别把上一个项目的事项串到新项目上
  useEffect(() => {
    setV5Issues(null);
  }, [workspaceId]);

  // detail 每次（节流）刷新后重拉事项
  useEffect(() => {
    void reload();
  }, [reload, detail]);

  const proposals = detail?.state.proposals;
  const issues = useMemo(() => {
    const list = v5Issues ? v5Issues.map(vmFromProjectIssue) : (detail?.issues ?? []).map(vmFromIssueView);
    return list
      .map((i) => withActions(i, proposals ?? []))
      .sort((a, b) => (PRIORITY_RANK[a.priority] ?? 1) - (PRIORITY_RANK[b.priority] ?? 1) || b.updatedAt - a.updatedAt);
    // detail 整体换引用即重算（issues 与 proposals 都来自它）
  }, [v5Issues, detail, proposals]);

  return { issues, reload };
}
