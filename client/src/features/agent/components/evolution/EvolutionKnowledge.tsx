/**
 * 项目知识 Tab（D57）：OVERVIEW / CAPABILITIES / ROADMAP（负责人拥有，只读）+ GOALS / PRINCIPLES（用户拥有，可编辑保存）。
 * v3：原「计划」页签（ROADMAP + GOALS/PRINCIPLES 编辑器）并入这里；「计划」= 全览左栏的提案卡。
 */

import { useEffect, useState } from 'react';
import { Alert, Input, Space, Spin, Typography } from 'antd';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import { evolutionReadDoc, type EvolutionDetail, type EvolutionDocName } from '../../bridge/evolution';
import { EvoCard } from './shared';

function ReadOnlyDoc({ workspaceId, name, title, fallback }: {
  workspaceId: string;
  name: EvolutionDocName;
  title: string;
  fallback: string;
}) {
  const [content, setContent] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    let disposed = false;
    setLoading(true);
    void evolutionReadDoc(workspaceId, name)
      .then((c) => {
        if (!disposed) setContent(c);
      })
      .catch(() => {
        if (!disposed) setContent('');
      })
      .finally(() => {
        if (!disposed) setLoading(false);
      });
    return () => {
      disposed = true;
    };
  }, [workspaceId, name]);

  return (
    <EvoCard title={title} testId={`evolution-doc-${name}`}>
      {loading ? (
        <Spin size="small" />
      ) : content?.trim() ? (
        <div style={{ fontSize: 13 }}>
          <MarkdownText text={content} />
        </div>
      ) : (
        <Typography.Text type="secondary" style={{ fontSize: 13 }}>{fallback}</Typography.Text>
      )}
    </EvoCard>
  );
}

/** GOALS / PRINCIPLES 编辑器：保存走 evolution_save_docs（壳只允许这两份）；保存后 store 把 docs 就地合并 */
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

export function EvolutionKnowledge({ detail }: { detail: EvolutionDetail }) {
  const id = detail.project.workspaceId;
  return (
    <div data-testid="evolution-tab-knowledge" style={{ maxWidth: 860 }}>
      <ReadOnlyDoc workspaceId={id} name="overview" title="项目概览（负责人维护）" fallback="负责人初始化项目后会在这里写下它对项目的理解。" />
      <ReadOnlyDoc workspaceId={id} name="capabilities" title="能力清单（负责人维护）" fallback="负责人梳理出的已有能力与缺口会列在这里。" />
      <ReadOnlyDoc workspaceId={id} name="roadmap" title="路线图（负责人维护）" fallback="还没有路线图——负责人初始化后会在这里写下它的推进计划。" />
      <UserDocsEditor detail={detail} />
    </div>
  );
}
