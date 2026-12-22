/**
 * 项目知识 Tab（D57）：OVERVIEW / CAPABILITIES（负责人拥有，只读）+ GOALS / PRINCIPLES（用户拥有，可编辑保存）。
 */

import { useEffect, useState } from 'react';
import { Spin, Typography } from 'antd';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { evolutionReadDoc, type EvolutionDetail, type EvolutionDocName } from '../../bridge/evolution';
import { EvoCard } from './shared';
import { UserDocsEditor } from './EvolutionPlan';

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

export function EvolutionKnowledge({ detail }: { detail: EvolutionDetail }) {
  const id = detail.project.workspaceId;
  return (
    <div data-testid="evolution-tab-knowledge" style={{ maxWidth: 860 }}>
      <ReadOnlyDoc workspaceId={id} name="overview" title="项目概览（负责人维护）" fallback="负责人初始化项目后会在这里写下它对项目的理解。" />
      <ReadOnlyDoc workspaceId={id} name="capabilities" title="能力清单（负责人维护）" fallback="负责人梳理出的已有能力与缺口会列在这里。" />
      <UserDocsEditor detail={detail} />
    </div>
  );
}
