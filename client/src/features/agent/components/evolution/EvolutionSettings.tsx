/**
 * 设置 Tab（D57）：倾向 / 档位 / 模型 / 范围（update_settings）+ 预算（只读保护参数 + v2.2 每轮新机会上限可覆盖）
 * + v2.2 成本卡（近 7 天轮次 / token / 平均耗时 / 排队占比）+ v3 巡检间隔 + v4 执行模型池（四档）
 * + 暂停/恢复/立即唤醒/关闭进化。
 */

import { useEffect, useMemo, useState } from 'react';
import { Alert, Checkbox, Input, InputNumber, Popconfirm, Select, Slider, Space, Switch, Typography } from 'antd';
import { Power } from 'lucide-react';
import { Button } from '../../../../shared/ui/Button';
import { useAgentStore } from '../../store/agent';
import { useEvolutionStore } from '../../store/evolution';
import { buildModelGroups } from '../../utils/modelPref';
import type { EvolutionDetail, EvolutionMode, ModelPool } from '../../bridge/evolution';
import { EvoCard, MODE_LABELS, TENDENCY_LABELS, StatusTag, fmtDuration, fmtTokens } from './shared';

/** v4 执行模型池四档（合约 §2.1）：空串=跟随会话 */
const POOL_ROWS: { key: keyof ModelPool; label: string; hint: string }[] = [
  { key: 'strong', label: '深推理', hint: '项目助手本人、架构与复杂缺陷分析' },
  { key: 'balanced', label: '常规调查', hint: '常规代码调查、方案汇总' },
  { key: 'fast', label: '明确编码', hint: '目标明确的编码、测试编写、文档整理、进展摘要' },
  { key: 'review', label: '独立评审', hint: '反方评审（建议选与实施不同的模型）' },
];

const EMPTY_POOL: ModelPool = { strong: '', balanced: '', fast: '', review: '' };

const MARKS = Object.fromEntries(
  Object.entries(TENDENCY_LABELS).map(([k, v]) => [Number(k), { label: v, style: { fontSize: 10 } }]),
);

/** v2.2 §5.5 成本：从近 7 天 rounds 累加（只算已收口的轮；skipped 不计耗时） */
export function costOf(rounds: EvolutionDetail['rounds'], now = Date.now()) {
  const since = now - 7 * 86_400_000;
  const recent = rounds.filter((r) => r.startedAt >= since && r.finished && r.finishedAt);
  const tokensIn = recent.reduce((s, r) => s + (r.tokensIn ?? 0), 0);
  const tokensOut = recent.reduce((s, r) => s + (r.tokensOut ?? 0), 0);
  const queuedMs = recent.reduce((s, r) => s + (r.queuedMs ?? 0), 0);
  const ran = recent.filter((r) => r.outcome !== 'skipped');
  const runMs = ran.reduce((s, r) => s + Math.max(0, (r.finishedAt ?? r.startedAt) - r.startedAt), 0);
  return {
    rounds: recent.length,
    tokensIn,
    tokensOut,
    queuedMs,
    runMs,
    avgMs: ran.length ? runMs / ran.length : 0,
    queuedRatio: runMs + queuedMs > 0 ? queuedMs / (runMs + queuedMs) : 0,
  };
}

export function EvolutionSettings({ detail, onChanged }: { detail: EvolutionDetail; onChanged: () => void }) {
  const project = detail.project;
  const updateSettings = useEvolutionStore((s) => s.updateSettings);
  const pause = useEvolutionStore((s) => s.pause);
  const resume = useEvolutionStore((s) => s.resume);
  const wakeNow = useEvolutionStore((s) => s.wakeNow);
  const disable = useEvolutionStore((s) => s.disable);

  const budget = detail.budget;
  const [customOpps, setCustomOpps] = useState<boolean>(budget?.customized ?? false);
  const [maxOpps, setMaxOpps] = useState<number>(budget?.maxNewOpportunitiesPerRound ?? 0);
  // 壳刷新（事件）回写 budget 时同步（用户未改动时才回填）
  const [oppBaseline, setOppBaseline] = useState({ customized: budget?.customized ?? false, max: budget?.maxNewOpportunitiesPerRound ?? 0 });
  useEffect(() => {
    const next = { customized: budget?.customized ?? false, max: budget?.maxNewOpportunitiesPerRound ?? 0 };
    if (customOpps === oppBaseline.customized && maxOpps === oppBaseline.max) {
      setCustomOpps(next.customized);
      setMaxOpps(next.max);
    }
    setOppBaseline(next);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [budget?.customized, budget?.maxNewOpportunitiesPerRound]);
  const oppsDirty = customOpps !== oppBaseline.customized || (customOpps && maxOpps !== oppBaseline.max);
  const cost = costOf(detail.rounds);

  const [tendency, setTendency] = useState<number>(project.tendency ?? 3);
  const [mode, setMode] = useState<EvolutionMode>(project.mode ?? 'auto-edit');
  const [model, setModel] = useState(project.model ?? '');
  // v4 执行模型池（四档；空串=跟随会话）。下拉选项=本机供应商清单，与工作台/定时任务同源
  const modelProviders = useAgentStore((s) => s.providers);
  const defaultModel = useAgentStore((s) => s.defaultModel);
  const loadProviders = useAgentStore((s) => s.loadProviders);
  useEffect(() => {
    if (!modelProviders) void loadProviders();
  }, [modelProviders, loadProviders]);
  const poolOptions = useMemo(() => {
    const groups = buildModelGroups(modelProviders ?? [], defaultModel).slice(1);
    return [
      { label: '跟随', options: [{ value: '', label: '跟随会话' }] },
      ...groups.map((g) => ({ label: g.label, options: g.options.map((o) => ({ value: o.value, label: o.sub ? `${o.label}（${o.sub}）` : o.label })) })),
    ];
  }, [modelProviders, defaultModel]);
  const [externalResearch, setExternalResearch] = useState(project.scope?.externalResearch ?? false);
  const [sessionHistory, setSessionHistory] = useState(project.scope?.sessionHistory ?? true);
  // v3 巡检间隔（分钟）：project.patrolEveryMinutes 缺省（旧壳）按契约默认 240 展示；只在改动时随保存下发
  const [patrolMinutes, setPatrolMinutes] = useState<number>(project.patrolEveryMinutes ?? 240);
  const [pool, setPool] = useState<ModelPool>({ ...EMPTY_POOL, ...(project.modelPool ?? {}) });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [savedAt, setSavedAt] = useState<number | null>(null);

  // 壳刷新（事件）回写 project 时同步表单（用户正在编辑时不覆盖：仅当与上次保存态一致才回填）
  const [baseline, setBaseline] = useState(() => ({
    tendency: project.tendency ?? 3,
    mode: project.mode ?? 'auto-edit',
    model: project.model ?? '',
    externalResearch: project.scope?.externalResearch ?? false,
    sessionHistory: project.scope?.sessionHistory ?? true,
    pool: { ...EMPTY_POOL, ...(project.modelPool ?? {}) } as ModelPool,
  }));
  useEffect(() => {
    const next = {
      tendency: project.tendency ?? 3,
      mode: project.mode ?? 'auto-edit',
      model: project.model ?? '',
      externalResearch: project.scope?.externalResearch ?? false,
      sessionHistory: project.scope?.sessionHistory ?? true,
      pool: { ...EMPTY_POOL, ...(project.modelPool ?? {}) } as ModelPool,
    };
    const untouched =
      tendency === baseline.tendency && mode === baseline.mode && model === baseline.model &&
      externalResearch === baseline.externalResearch && sessionHistory === baseline.sessionHistory &&
      POOL_ROWS.every((r) => pool[r.key] === baseline.pool[r.key]);
    if (untouched) {
      setTendency(next.tendency);
      setMode(next.mode);
      setModel(next.model);
      setExternalResearch(next.externalResearch);
      setSessionHistory(next.sessionHistory);
      setPool(next.pool);
      setPatrolMinutes(project.patrolEveryMinutes ?? 240);
    }
    setBaseline(next);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [project.tendency, project.mode, project.model, project.scope?.externalResearch, project.scope?.sessionHistory, project.patrolEveryMinutes, JSON.stringify(project.modelPool ?? {})]);

  const poolDirty = POOL_ROWS.some((r) => pool[r.key] !== baseline.pool[r.key]);
  const dirty =
    tendency !== baseline.tendency || mode !== baseline.mode || model !== baseline.model ||
    externalResearch !== baseline.externalResearch || sessionHistory !== baseline.sessionHistory || poolDirty;
  const patrolDirty = patrolMinutes !== (project.patrolEveryMinutes ?? 240);

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const save = async () => {
    await run(async () => {
      await updateSettings(project.workspaceId, {
        tendency,
        mode,
        model: model.trim() ? model.trim() : null,
        externalResearch,
        sessionHistory,
        modelPool: pool,
        ...(oppsDirty ? { maxNewOpportunitiesPerRound: customOpps ? maxOpps : null } : {}),
        ...(patrolDirty && patrolMinutes > 0 ? { patrolEveryMinutes: patrolMinutes } : {}),
      });
      setBaseline((b) => ({ ...b, pool }));
      // 保存成功即同步 baseline（不等 evolution_get 节流刷新）——否则用户保存后马上取消勾选
      // 在 get 回来前 baseline 还是旧值，不 dirty → 第二次保存不带 null
      setOppBaseline({ customized: customOpps, max: maxOpps });
      setSavedAt(Date.now());
      onChanged();
    });
  };

  const active = project.status !== 'disabled';
  const canPause = active && project.status !== 'paused' && project.status !== 'running' && project.status !== 'initializing';
  const canWake = project.status === 'sleeping' || project.status === 'waiting_event' || project.status === 'error';
  const canResume = project.status === 'paused';

  return (
    <div data-testid="evolution-tab-settings" style={{ maxWidth: 720 }}>
      {error ? <Alert type="error" showIcon message={error} closable onClose={() => setError(null)} style={{ marginBottom: 12 }} /> : null}

      <EvoCard
        title="进化设置"
        testId="evolution-settings-card"
        extra={
          <Space size={6}>
            <StatusTag status={project.status} />
            {savedAt && !dirty ? <Typography.Text type="secondary" style={{ fontSize: 12 }}>已保存</Typography.Text> : null}
            <Button variant="primary" size="small" loading={busy} disabled={!dirty && !oppsDirty && !patrolDirty} onClick={() => void save()}>
              保存
            </Button>
          </Space>
        }
      >
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <div>
            <Typography.Text strong>进化倾向</Typography.Text>
            <Slider min={1} max={5} step={1} marks={MARKS} value={tendency} onChange={setTendency} disabled={busy} />
          </div>
          <div>
            <Typography.Text strong>负责人会话档位</Typography.Text>
            <Select
              style={{ width: '100%', marginTop: 4 }}
              value={mode}
              onChange={setMode}
              disabled={busy}
              options={(Object.keys(MODE_LABELS) as EvolutionMode[]).map((m) => ({ value: m, label: MODE_LABELS[m] }))}
            />
          </div>
          <div>
            <Typography.Text strong>模型</Typography.Text>
            <Input
              style={{ marginTop: 4 }}
              placeholder="留空=默认模型；或填 p:<供应商ID>:<模型名>"
              value={model}
              onChange={(e) => setModel(e.target.value)}
            />
          </div>
          <div>
            <Typography.Text strong>执行模型池</Typography.Text>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 2 }}>
              派工/实施/评审按用途选模型；「跟随会话」=用负责人当前会话模型
            </Typography.Text>
            <Space direction="vertical" size={6} style={{ width: '100%', marginTop: 6 }} data-testid="evolution-model-pool">
              {POOL_ROWS.map((r) => (
                <div key={r.key} style={{ display: 'flex', gap: 8, alignItems: 'center' }} data-testid={`evolution-model-pool-${r.key}`}>
                  <Typography.Text style={{ fontSize: 13, width: 72, flexShrink: 0 }}>{r.label}</Typography.Text>
                  <Select
                    size="small"
                    style={{ flex: 1, minWidth: 0 }}
                    value={pool[r.key] ?? ''}
                    disabled={busy}
                    options={poolOptions}
                    onChange={(v: string) => setPool((prev) => ({ ...prev, [r.key]: v }))}
                    data-testid={`evolution-model-pool-select-${r.key}`}
                  />
                  <Typography.Text type="secondary" style={{ fontSize: 11, width: 190, flexShrink: 0 }} ellipsis={{ tooltip: r.hint }}>
                    {r.hint}
                  </Typography.Text>
                </div>
              ))}
            </Space>
          </div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <Space size={8}>
              <Switch size="small" checked={externalResearch} onChange={setExternalResearch} disabled={busy} />
              <Typography.Text style={{ fontSize: 13 }}>外部调研（联网搜索 / 读外部资料）</Typography.Text>
            </Space>
            <Space size={8}>
              <Switch size="small" checked={sessionHistory} onChange={setSessionHistory} disabled={busy} />
              <Typography.Text style={{ fontSize: 13 }}>参考历史会话</Typography.Text>
            </Space>
            <Space size={8} data-testid="evolution-patrol-interval">
              <Typography.Text style={{ fontSize: 13 }}>巡检间隔（分钟）</Typography.Text>
              <InputNumber
                min={15}
                max={14 * 24 * 60}
                step={30}
                size="small"
                value={patrolMinutes}
                disabled={busy}
                onChange={(v) => setPatrolMinutes(typeof v === 'number' && v > 0 ? v : 240)}
              />
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>负责人只读扫一遍项目、产出建议；无事沉默</Typography.Text>
            </Space>
          </div>
          <div>
            <Typography.Text strong>预算（保护参数）</Typography.Text>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 2 }}>
              单轮最长 {project.budget?.maxMinutesPerRound ?? 60} 分钟 ·
              待决策达 {project.budget?.maxPendingDecisions ?? 6} 条时负责人不再新建决策
            </Typography.Text>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12 }} data-testid="evolution-budget-view">
              每轮新机会 ≤ {budget?.maxNewOpportunitiesPerRound ?? '—'} · 每轮子 agent ≤ {budget?.maxSubagentsPerRound ?? '—'} · 好奇心配额 {budget?.curiosityQuota ?? '—'}
            </Typography.Text>
            {budget ? (
              <Space size={8} style={{ marginTop: 4 }} data-testid="evolution-budget-override">
                <Checkbox checked={customOpps} onChange={(e) => setCustomOpps(e.target.checked)} disabled={busy}>
                  <Typography.Text style={{ fontSize: 13 }}>自定义每轮新机会上限</Typography.Text>
                </Checkbox>
                <InputNumber
                  min={0}
                  max={10}
                  size="small"
                  value={maxOpps}
                  disabled={busy || !customOpps}
                  onChange={(v) => setMaxOpps(typeof v === 'number' ? v : 0)}
                />
              </Space>
            ) : null}
          </div>
        </Space>
      </EvoCard>

      <EvoCard title="成本（近 7 天）" testId="evolution-cost-card">
        <Space size={24} wrap>
          <div>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11 }}>轮次</Typography.Text>
            <Typography.Text strong data-testid="evolution-cost-rounds">{cost.rounds}</Typography.Text>
          </div>
          <div>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11 }}>Token 入 / 出</Typography.Text>
            <Typography.Text strong data-testid="evolution-cost-tokens">
              {fmtTokens(cost.tokensIn)} / {fmtTokens(cost.tokensOut)}
            </Typography.Text>
          </div>
          <div>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11 }}>平均每轮耗时</Typography.Text>
            <Typography.Text strong data-testid="evolution-cost-avg">{cost.avgMs ? fmtDuration(cost.avgMs) : '—'}</Typography.Text>
          </div>
          <div>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11 }}>排队占比</Typography.Text>
            <Typography.Text strong data-testid="evolution-cost-queued">
              {cost.queuedMs > 0 ? `${Math.round(cost.queuedRatio * 100)}%` : '—'}
            </Typography.Text>
          </div>
        </Space>
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 11, marginTop: 6 }}>
          排队=因全局并发上限（同时最多 2 个项目运行）等待的时间，占总时长比例
        </Typography.Text>
      </EvoCard>

      <EvoCard title="运行控制" testId="evolution-controls-card">
        <Space wrap>
          <Button variant="secondary" size="small" disabled={busy || !canPause} onClick={() => void run(() => pause(project.workspaceId))}>
            暂停
          </Button>
          <Button variant="secondary" size="small" disabled={busy || !canResume} onClick={() => void run(() => resume(project.workspaceId))}>
            恢复
          </Button>
          <Button variant="secondary" size="small" disabled={busy || !canWake} onClick={() => void run(() => wakeNow(project.workspaceId))}>
            立即唤醒
          </Button>
          <Popconfirm
            title="关闭这个项目的进化？"
            description="会停止进行中的一轮、清掉下次唤醒；项目知识与历史记录保留，之后可以重新开启。"
            okText="关闭进化"
            okButtonProps={{ danger: true }}
            cancelText="取消"
            onConfirm={() => void run(() => disable(project.workspaceId))}
          >
            <Button variant="text" size="small" danger icon={<Power size={13} />} disabled={busy || !active}>
              关闭进化
            </Button>
          </Popconfirm>
        </Space>
      </EvoCard>
    </div>
  );
}
