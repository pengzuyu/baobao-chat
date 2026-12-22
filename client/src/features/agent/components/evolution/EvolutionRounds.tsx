/**
 * 进化记录 Tab（D57）：rounds 时间线（全部；倒序）；no_action 灰色文案。
 */

import { Tag, Timeline, Typography } from 'antd';
import { useNavigate } from 'react-router-dom';
import { Button } from '../../../../shared/ui/Button';
import type { EvolutionDetail, RoundRecord } from '../../bridge/evolution';
import { EvoCard, OutcomeTag, TRIGGER_TEXT, fmtDuration, fmtTime } from './shared';

function roundLine(r: RoundRecord) {
  const noAction = r.outcome === 'no_action';
  return (
    <div data-testid={`evolution-round-${r.id}`} style={{ fontSize: 13 }}>
      <Tag style={{ marginInlineEnd: 6 }}>{TRIGGER_TEXT[r.trigger] ?? r.trigger}</Tag>
      <Typography.Text type="secondary" style={{ fontSize: 12, marginRight: 8 }}>
        {fmtTime(r.startedAt)}
        {r.finishedAt ? ` · ${fmtDuration(r.finishedAt - r.startedAt)}` : ' · 进行中'}
      </Typography.Text>
      {r.finished ? <OutcomeTag outcome={r.outcome} /> : <Tag color="processing">进行中</Tag>}
      <Typography.Paragraph
        type={noAction ? 'secondary' : undefined}
        style={{ marginTop: 4, marginBottom: r.agents?.length ? 6 : 0, whiteSpace: 'pre-wrap' }}
      >
        {noAction && !r.summary?.trim()
          ? '没有发现值得推进的事项'
          : r.summary || (r.finished ? '（无摘要）' : '负责人正在工作…')}
      </Typography.Paragraph>
      {r.reason ? (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }}>原因：{r.reason}</Typography.Text>
      ) : null}
      {r.agents?.length ? (
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }}>
          团队：{r.agents.map((a) => `${a.role || a.kind}${a.ok === false ? '（失败）' : ''}`).join('、')}
        </Typography.Text>
      ) : null}
    </div>
  );
}

export function EvolutionRounds({ detail }: { detail: EvolutionDetail }) {
  const navigate = useNavigate();
  const rounds = [...detail.rounds].sort((a, b) => b.startedAt - a.startedAt);

  return (
    <div data-testid="evolution-tab-rounds" style={{ maxWidth: 860 }}>
      <EvoCard
        title={`进化记录（${rounds.length} 轮）`}
        testId="evolution-rounds-card"
        extra={
          detail.project.activeSessionId ? (
            <Button variant="text" size="small" onClick={() => navigate(`/agent/s/${detail.project.activeSessionId}`)}>
              打开负责人会话
            </Button>
          ) : null
        }
      >
        {rounds.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            还没有运行记录。
          </Typography.Text>
        ) : (
          <Timeline
            items={rounds.map((r) => ({
              key: r.id,
              color: !r.finished ? 'blue' : r.outcome === 'failed' || r.outcome === 'blocked' ? 'red' : r.outcome === 'no_action' ? 'gray' : 'green',
              children: roundLine(r),
            }))}
          />
        )}
      </EvoCard>
    </div>
  );
}
