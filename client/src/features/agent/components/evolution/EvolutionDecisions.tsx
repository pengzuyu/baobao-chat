/**
 * 决策 Tab（D57）：pending 决策卡（选项单选 + 推荐标 + 自由输入 + 确认/暂缓）+ 已定夺历史折叠。
 * evolution_decide 定夺后壳会触发一轮（trigger=decision）。
 */

import { useMemo, useState } from 'react';
import { Alert, Collapse, Input, Space, Tag, Typography } from 'antd';
import { CheckCircle2, Lightbulb, Star } from 'lucide-react';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import type { Decision } from '../../bridge/evolution';
import { DECISION_STATUS_META, EvoCard, fmtTime } from './shared';

/** 授权范围的人读名（与 RT grant_label 同一份措辞） */
const GRANT_LABELS: Record<string, string> = {
  implement: '改代码',
  push: '推送',
  external: '对外发送/发布/部署',
};
const grantLabel = (g: string) => GRANT_LABELS[g] ?? g;

export function DecisionCard({ workspaceId, d }: { workspaceId: string; d: Decision }) {
  const decide = useEvolutionStore((s) => s.decide);
  const [choice, setChoice] = useState<number | null>(d.recommendation ?? null);
  const [text, setText] = useState('');
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async (action: 'resolve' | 'defer') => {
    setBusy(true);
    setError(null);
    try {
      await decide(
        workspaceId,
        d.id,
        action === 'resolve'
          ? { action, optionIndex: choice ?? undefined, text: text.trim() || undefined, note: note.trim() || undefined }
          : { action, note: note.trim() || text.trim() || undefined },
      );
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const freeText = text.trim().length > 0;

  return (
    <div data-testid={`evolution-decision-${d.id}`} style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 10, padding: '12px 16px', marginBottom: 12 }}>
      <Space align="start" wrap>
        <Tag color="orange">{d.id}</Tag>
        <Typography.Text strong>{d.title}</Typography.Text>
      </Space>
      <Typography.Paragraph type="secondary" style={{ fontSize: 13, marginTop: 6, marginBottom: 10 }}>
        <Lightbulb size={13} style={{ marginRight: 4, verticalAlign: -2 }} />
        {d.whyUser}
      </Typography.Paragraph>
      {/* 2026-12-29 授权门：让用户点选前就知道这一选会放行什么（改代码 / 推送 / 对外） */}
      {d.status === 'pending' && d.grants && d.grants.length > 0 ? (
        <div data-testid={`evolution-decision-grants-${d.id}`} style={{ marginBottom: 10 }}>
          <Tag color="geekblue">点选后放行：{d.grants.map(grantLabel).join(' · ')}</Tag>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            没列出的动作（如推送、对外发送）仍会单独问你
          </Typography.Text>
        </div>
      ) : null}
      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 8 }} /> : null}

      <Space direction="vertical" size={6} style={{ width: '100%', marginBottom: 10 }}>
        {d.options.map((o, i) => {
          const recommended = d.recommendation === i;
          const picked = choice === i;
          return (
            <div
              key={i}
              role="button"
              tabIndex={0}
              data-testid={`evolution-decision-option-${i}`}
              data-picked={picked ? '1' : undefined}
              onClick={() => setChoice(i)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' || e.key === ' ') setChoice(i);
              }}
              style={{
                border: `1px solid ${picked ? 'var(--ant-color-primary, #1677ff)' : 'rgba(127,127,127,0.25)'}`,
                borderRadius: 8,
                padding: '8px 12px',
                cursor: 'pointer',
                background: picked ? 'rgba(22,119,255,0.06)' : undefined,
              }}
            >
              <Space size={6} wrap>
                {picked ? <CheckCircle2 size={14} color="var(--ant-color-primary, #1677ff)" /> : null}
                <Typography.Text strong style={{ fontSize: 13 }}>{o.label}</Typography.Text>
                {recommended ? (
                  <Tag color="gold" style={{ marginInlineEnd: 0, fontSize: 11 }}>
                    <Star size={10} style={{ marginRight: 2, verticalAlign: -1 }} />
                    推荐
                  </Tag>
                ) : null}
              </Space>
              {o.description ? (
                <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 2 }}>{o.description}</Typography.Text>
              ) : null}
              {o.tradeoff ? (
                <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }}>
                  代价：{o.tradeoff}
                </Typography.Text>
              ) : null}
            </div>
          );
        })}
      </Space>
      {d.note ? (
        <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 8 }}>
          补充说明：{d.note}
        </Typography.Paragraph>
      ) : null}

      <Space direction="vertical" size={6} style={{ width: '100%' }}>
        <Input.TextArea
          rows={2}
          autoSize={{ minRows: 1, maxRows: 5 }}
          placeholder="自由决定（留空=按所选选项；填写则以你的文字为准）"
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        <Input
          placeholder="备注（可选）：给负责人的额外说明"
          value={note}
          onChange={(e) => setNote(e.target.value)}
        />
        <Space>
          <Button
            variant="primary"
            size="small"
            loading={busy}
            disabled={!freeText && choice === null}
            onClick={() => void submit('resolve')}
          >
            确认决定
          </Button>
          <Button variant="secondary" size="small" disabled={busy} onClick={() => void submit('defer')}>
            暂缓
          </Button>
          {choice === null && !freeText ? (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>请先选一个选项，或直接写你的决定</Typography.Text>
          ) : null}
        </Space>
      </Space>
    </div>
  );
}

export function EvolutionDecisions({ detail }: { detail: { project: { workspaceId: string }; decisions: Decision[] } }) {const pending = useMemo(() => detail.decisions.filter((d) => d.status === 'pending'), [detail.decisions]);
  const history = useMemo(
    () =>
      detail.decisions
        .filter((d) => d.status !== 'pending')
        .sort((a, b) => (b.resolvedAt ?? b.createdAt) - (a.resolvedAt ?? a.createdAt)),
    [detail.decisions],
  );

  return (
    <div data-testid="evolution-tab-decisions" style={{ maxWidth: 860 }}>
      <EvoCard title={`需要你的决策（${pending.length}）`} testId="evolution-decisions-full">
        {pending.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            现在没有等你定夺的事。负责人遇到需要你拍板的方向时会放在这里。
          </Typography.Text>
        ) : (
          pending.map((d) => <DecisionCard key={d.id} workspaceId={detail.project.workspaceId} d={d} />)
        )}
      </EvoCard>

      {history.length ? (
        <Collapse
          size="small"
          items={[
            {
              key: 'history',
              label: `已定夺历史（${history.length}）`,
              children: (
                <Space direction="vertical" size={8} style={{ width: '100%' }}>
                  {history.map((d) => {
                    const m = DECISION_STATUS_META[d.status] ?? { color: 'default', text: d.status };
                    const chosen = d.resolution?.optionIndex != null ? d.options[d.resolution.optionIndex]?.label : undefined;
                    return (
                      <div key={d.id} style={{ fontSize: 13 }}>
                        <Space size={6} wrap>
                          <Tag color={m.color}>{m.text}</Tag>
                          <Typography.Text type="secondary" style={{ fontSize: 12 }}>{fmtTime(d.resolvedAt ?? d.createdAt)}</Typography.Text>
                          <Typography.Text strong>{d.title}</Typography.Text>
                        </Space>
                        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }}>
                          {[chosen, d.resolution?.text, d.resolution?.note].filter(Boolean).join(' · ') || '—'}
                        </Typography.Text>
                      </div>
                    );
                  })}
                </Space>
              ),
            },
          ]}
        />
      ) : null}
    </div>
  );
}
