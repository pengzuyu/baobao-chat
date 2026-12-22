/**
 * Agent 团队 Tab（D57）：当前轮 agents（最新未完成轮次；无则最近一轮）+ 负责人 + 实时过程（trace）。
 * trace 来自 store（仅当前项目，环形 500）；text/reasoning 段用 MarkdownText，tool 行列摘要。
 */

import { useMemo, useState } from 'react';
import { Empty, Space, Tag, Typography } from 'antd';
import { Bot, Terminal } from 'lucide-react';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { useEvolutionStore } from '../../store/evolution';
import type { EvolutionDetail, RoundAgent, RoundRecord, TraceItem } from '../../bridge/evolution';
import { EvoCard, StatusTag, clip, fmtDuration, fmtTime } from './shared';

/** 子 agent 状态：所在轮未收口=执行中；收口后按 ok（壳 spawn 时先记 true，join 回填真实结果） */
function AgentCard({ a, roundFinished, evidence }: { a: RoundAgent; roundFinished: boolean; evidence: string[] }) {
  const state = !roundFinished ? 'running' : a.ok ? 'ok' : 'failed';
  const [open, setOpen] = useState(false);
  return (
    <div
      data-testid={`evolution-agent-${a.runId}`}
      style={{ border: '1px solid rgba(127,127,127,0.2)', borderRadius: 8, padding: '8px 12px', minWidth: 0 }}
    >
      <div style={{ display: 'flex', gap: 12, alignItems: 'flex-start' }}>
        <div style={{ flex: 1, minWidth: 0 }}>
          <Space size={6} wrap>
            <Bot size={13} />
            <Typography.Text strong style={{ fontSize: 13 }}>{a.role || a.kind}</Typography.Text>
            <Tag>{a.kind}</Tag>
            {state === 'running' ? (
              <Tag color="processing">执行中</Tag>
            ) : state === 'ok' ? (
              <Tag color="green">完成</Tag>
            ) : (
              <Tag color="red">失败</Tag>
            )}
            {roundFinished && a.durationMs ? (
              <Typography.Text type="secondary" style={{ fontSize: 11 }}>{fmtDuration(a.durationMs)}</Typography.Text>
            ) : null}
            {evidence.length ? (
              <Typography.Link style={{ fontSize: 11 }} onClick={() => setOpen((v) => !v)} data-testid={`evolution-agent-${a.runId}-toggle`}>
                {open ? '收起证据' : `证据 ${evidence.length}`}
              </Typography.Link>
            ) : null}
          </Space>
          {a.summary ? (
            <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginTop: 6, marginBottom: 0 }}>
              {clip(a.summary, 300)}
            </Typography.Paragraph>
          ) : null}
        </div>
        {open && evidence.length ? (
          <div data-testid={`evolution-agent-${a.runId}-evidence`} style={{ width: 280, flexShrink: 0, borderLeft: '1px solid rgba(127,127,127,0.2)', paddingLeft: 12 }}>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11, marginBottom: 4 }}>看过的文件（{evidence.length}）</Typography.Text>
            {evidence.map((p) => (
              <Typography.Text key={p} code style={{ display: 'block', fontSize: 11, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis', marginBottom: 2 }} title={p}>
                {p}
              </Typography.Text>
            ))}
          </div>
        ) : null}
      </div>
    </div>
  );
}

/** v2.2 §5.4 证据列：子 agent 的 read_file/grep_files/glob_files tool_call 参数里的 path/pattern（去重 ≤20） */
const EVIDENCE_TOOLS = new Set(['read_file', 'grep_files', 'glob_files']);
const EVIDENCE_MAX = 20;
export function evidenceOf(trace: TraceItem[], runId: string): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const t of trace) {
    if (t.runId !== runId || t.kind !== 'tool_call' || !t.tool || !EVIDENCE_TOOLS.has(t.tool)) continue;
    // args_masked 是打码后的 JSON 字符串；解析失败/缺字段跳过
    let args: Record<string, unknown> = {};
    try {
      args = JSON.parse(t.argsMasked ?? '') as Record<string, unknown>;
    } catch {
      continue;
    }
    const raw = typeof args.path === 'string' ? args.path : typeof args.pattern === 'string' ? args.pattern : '';
    const v = raw.trim();
    if (!v || seen.has(v)) continue;
    seen.add(v);
    out.push(v);
    if (out.length >= EVIDENCE_MAX) break;
  }
  return out;
}

/** 当前轮 = 最新未完成轮次；无则最近一轮（收口后仍可看上一轮团队） */
export function currentRoundOf(d: EvolutionDetail): RoundRecord | undefined {
  return d.rounds.find((r) => !r.finished) ?? d.rounds.find((r) => r.id === d.project.activeRoundId) ?? [...d.rounds].reverse()[0];
}

function TraceRow({ t }: { t: TraceItem }) {
  if (t.kind === 'tool_call') {
    return (
      <div style={{ display: 'flex', gap: 6, alignItems: 'baseline', fontSize: 12, padding: '2px 0' }}>
        <Terminal size={11} style={{ flexShrink: 0, opacity: 0.6 }} />
        <Typography.Text code style={{ fontSize: 11 }}>{t.tool || '工具'}</Typography.Text>
        <Typography.Text type="secondary" style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: t.argsMasked }}>
          {t.argsMasked}
        </Typography.Text>
        {t.role ? <Tag style={{ marginInlineEnd: 0, fontSize: 10 }}>{t.role}</Tag> : null}
      </div>
    );
  }
  if (t.kind === 'tool_result') {
    return (
      <div style={{ display: 'flex', gap: 6, alignItems: 'baseline', fontSize: 12, padding: '2px 0 6px 18' }}>
        <Typography.Text type="secondary" style={{ flexShrink: 0 }}>
          {t.ok ? '✓' : '✗'}
          {t.exitCode != null ? ` exit ${t.exitCode}` : ''}
          {t.durationMs != null ? ` · ${fmtDuration(t.durationMs)}` : ''}
        </Typography.Text>
        <Typography.Text type="secondary" style={{ flex: 1, minWidth: 0 }} ellipsis={{ tooltip: t.text }}>
          {clip(t.text, 160)}
        </Typography.Text>
      </div>
    );
  }
  if (t.kind === 'subagent') {
    return (
      <div style={{ fontSize: 12, padding: '4px 0', display: 'flex', gap: 6, alignItems: 'baseline' }}>
        <Bot size={11} style={{ flexShrink: 0, opacity: 0.7 }} />
        <Tag color={t.sub === 'spawn' ? 'blue' : 'green'} style={{ marginInlineEnd: 0, fontSize: 10 }}>
          {t.sub === 'spawn' ? '派出' : '归队'}
        </Tag>
        <Typography.Text style={{ flex: 1, minWidth: 0 }} type={t.sub === 'join' ? 'secondary' : undefined} ellipsis={{ tooltip: t.text }}>
          {t.role ? `${t.role}：` : ''}
          {t.sub === 'join' ? `${t.ok === false ? '失败' : '完成'}${t.durationMs != null ? ` · ${fmtDuration(t.durationMs)}` : ''}` : clip(t.text, 120)}
        </Typography.Text>
      </div>
    );
  }
  if (!t.text) return null;
  // 连续文本/思考段：按 runId 分段，段内 MarkdownText；思考段灰底
  return (
    <div style={{ fontSize: 12, padding: t.kind === 'reasoning' ? '2px 8px' : '2px 0', background: t.kind === 'reasoning' ? 'rgba(127,127,127,0.08)' : undefined, borderRadius: 4 }}>
      <MarkdownText text={t.text} />
    </div>
  );
}

export function EvolutionAgents({ detail }: { detail: EvolutionDetail }) {
  const trace = useEvolutionStore((s) => s.trace);
  const round = currentRoundOf(detail);
  const agents = round?.agents ?? [];
  const running = detail.project.status === 'running' || detail.project.status === 'initializing';

  // 把 trace 的连续同 runId 文本段合并，避免每个 delta 一张卡
  const merged = useMemo(() => {
    const out: TraceItem[] = [];
    for (const t of trace) {
      const last = out[out.length - 1];
      if (
        last &&
        (t.kind === 'text' || t.kind === 'reasoning') &&
        last.kind === t.kind &&
        last.runId === t.runId
      ) {
        out[out.length - 1] = { ...last, text: `${last.text ?? ''}${t.text ?? ''}`, at: t.at };
      } else {
        out.push(t);
      }
    }
    return out;
  }, [trace]);

  return (
    <div data-testid="evolution-tab-agents" style={{ maxWidth: 860 }}>
      <EvoCard title="负责人" testId="evolution-lead-card">
        <Space size={8} wrap>
          <Typography.Text strong>{detail.project.name}</Typography.Text>
          <StatusTag status={detail.project.status} />
          {round ? (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {round.finished ? '上一轮' : '本轮'} · {fmtTime(round.startedAt)}
              {round.finishedAt ? ` → ${fmtTime(round.finishedAt)}` : running ? ` · 已运行 ${fmtDuration(Date.now() - round.startedAt)}` : ''}
            </Typography.Text>
          ) : (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>还没有运行过</Typography.Text>
          )}
        </Space>
        {detail.project.activeSessionId ? (
          <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11, marginTop: 4, fontFamily: 'monospace' }}>
            会话 {detail.project.activeSessionId}
          </Typography.Text>
        ) : null}
      </EvoCard>

      <EvoCard title={`本轮团队（${agents.length}）`} testId="evolution-team-card">
        {agents.length === 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 13 }}>
            {running ? '负责人尚未派出子 agent。' : '这一轮没有派出子 agent。'}
          </Typography.Text>
        ) : (
          <Space direction="vertical" size={8} style={{ width: '100%' }}>
            {agents.map((a) => (
              <AgentCard key={a.runId} a={a} roundFinished={round?.finished ?? true} evidence={evidenceOf(trace, a.runId)} />
            ))}
          </Space>
        )}
      </EvoCard>

      <EvoCard title="实时过程" testId="evolution-trace-card">
        {merged.length === 0 ? (
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description="运行时这里会实时显示负责人的思考、工具调用与子 agent 往来" />
        ) : (
          <div style={{ maxHeight: 520, overflow: 'auto', paddingRight: 4 }}>
            {merged.map((t, i) => (
              <TraceRow key={`${t.runId ?? 'main'}-${t.at}-${i}`} t={t} />
            ))}
          </div>
        )}
      </EvoCard>
    </div>
  );
}
