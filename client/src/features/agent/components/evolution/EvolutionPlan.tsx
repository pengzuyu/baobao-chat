/**
 * 计划 Tab（D57）：ROADMAP.md 只读（MarkdownText）+ GOALS / PRINCIPLES 用户拥有可编辑保存。
 * 保存走 evolution_save_docs（壳只允许这两份）；保存后 store 把 docs 就地合并。
 */

import { useEffect, useState } from 'react';
import { Alert, Input, Space, Spin, Typography } from 'antd';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import { evolutionReadDoc, type EvolutionDetail } from '../../bridge/evolution';
import { EvoCard } from './shared';

/** GOALS / PRINCIPLES 编辑器（计划 Tab 与项目知识 Tab 共用） */
export function UserDocsEditor({ detail }: { detail: EvolutionDetail }) {
  const saveDocs = useEvolutionStore((s) => s.saveDocs);
  const [goals, setGoals] = useState(detail.docs.goals ?? '');
  const [principles, setPrinciples] = useState(detail.docs.principles ?? '');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedAt, setSavedAt] = useState<number | null>(null);

  // 切项目/外部刷新时回填（仅在用户没有未保存改动时覆盖）
  useEffect(() => {
    setGoals(detail.docs.goals ?? '');
    setPrinciples(detail.docs.principles ?? '');
  }, [detail.project.workspaceId, detail.docs.goals, detail.docs.principles]);

  const dirty = goals !== (detail.docs.goals ?? '') || principles !== (detail.docs.principles ?? '');

  const save = async () => {
    setBusy(true);
    setError(null);
    try {
      await saveDocs(detail.project.workspaceId, { goals, principles });
      setSavedAt(Date.now());
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <EvoCard
      title="目标与原则（你拥有）"
      testId="evolution-docs-editor"
      extra={
        <Space size={6}>
          {savedAt && !dirty ? <Typography.Text type="secondary" style={{ fontSize: 12 }}>已保存</Typography.Text> : null}
          <Button variant="primary" size="small" loading={busy} disabled={!dirty} onClick={() => void save()}>
            保存
          </Button>
        </Space>
      }
    >
      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 8 }} closable onClose={() => setError(null)} /> : null}
      <Space direction="vertical" size={12} style={{ width: '100%' }}>
        <div>
          <Typography.Text strong>GOALS.md</Typography.Text>
          <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 4 }}>
            想让项目达成的目标（每行一条）；修改后若项目已开启，负责人会以「目标变更」触发一轮重新对齐
          </Typography.Text>
          <Input.TextArea
            value={goals}
            autoSize={{ minRows: 4, maxRows: 14 }}
            style={{ fontFamily: 'monospace', fontSize: 12 }}
            onChange={(e) => setGoals(e.target.value)}
            data-testid="evolution-goals-editor"
          />
        </div>
        <div>
          <Typography.Text strong>PRINCIPLES.md</Typography.Text>
          <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 4 }}>
            不可违背的约束（接口兼容、依赖限制、代码风格等）；负责人提方案时必须遵守
          </Typography.Text>
          <Input.TextArea
            value={principles}
            autoSize={{ minRows: 4, maxRows: 14 }}
            style={{ fontFamily: 'monospace', fontSize: 12 }}
            onChange={(e) => setPrinciples(e.target.value)}
            data-testid="evolution-principles-editor"
          />
        </div>
      </Space>
    </EvoCard>
  );
}

export function EvolutionPlan({ detail }: { detail: EvolutionDetail }) {
  const [roadmap, setRoadmap] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    // ROADMAP 由负责人维护，正文经 evolution_read_doc 读取（docs 快照里可能为空）
    let disposed = false;
    if (detail.docs.roadmap?.trim()) {
      setRoadmap(detail.docs.roadmap);
      return;
    }
    setLoading(true);
    void evolutionReadDoc(detail.project.workspaceId, 'roadmap')
      .then((c) => {
        if (!disposed) setRoadmap(c);
      })
      .catch(() => {
        if (!disposed) setRoadmap('');
      })
      .finally(() => {
        if (!disposed) setLoading(false);
      });
    return () => {
      disposed = true;
    };
  }, [detail.project.workspaceId, detail.docs.roadmap]);

  return (
    <div data-testid="evolution-tab-plan" style={{ maxWidth: 860 }}>
      <EvoCard title="路线图（负责人维护）" testId="evolution-roadmap-card">
        {loading ? (
          <Spin size="small" />
        ) : roadmap?.trim() ? (
          <div style={{ fontSize: 13 }}>
            <MarkdownText text={roadmap} />
          </div>
        ) : (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            还没有路线图——负责人初始化后会在这里写下它的推进计划。
          </Typography.Text>
        )}
      </EvoCard>
      <UserDocsEditor detail={detail} />
    </div>
  );
}
