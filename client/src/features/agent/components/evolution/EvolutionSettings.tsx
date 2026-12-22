/**
 * 设置 Tab（D57）：倾向 / 档位 / 模型 / 范围（update_settings）+ 预算只读 + 暂停/恢复/立即唤醒/关闭进化。
 */

import { useEffect, useState } from 'react';
import { Alert, Input, Popconfirm, Select, Slider, Space, Switch, Typography } from 'antd';
import { Power } from 'lucide-react';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import type { EvolutionMode, EvolutionProjectView } from '../../bridge/evolution';
import { EvoCard, MODE_LABELS, TENDENCY_LABELS, StatusTag } from './shared';

const MARKS = Object.fromEntries(
  Object.entries(TENDENCY_LABELS).map(([k, v]) => [Number(k), { label: v, style: { fontSize: 10 } }]),
);

export function EvolutionSettings({ project, onChanged }: { project: EvolutionProjectView; onChanged: () => void }) {
  const updateSettings = useEvolutionStore((s) => s.updateSettings);
  const pause = useEvolutionStore((s) => s.pause);
  const resume = useEvolutionStore((s) => s.resume);
  const wakeNow = useEvolutionStore((s) => s.wakeNow);
  const disable = useEvolutionStore((s) => s.disable);

  const [tendency, setTendency] = useState<number>(project.tendency ?? 3);
  const [mode, setMode] = useState<EvolutionMode>(project.mode ?? 'auto-edit');
  const [model, setModel] = useState(project.model ?? '');
  const [externalResearch, setExternalResearch] = useState(project.scope?.externalResearch ?? false);
  const [sessionHistory, setSessionHistory] = useState(project.scope?.sessionHistory ?? true);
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
  }));
  useEffect(() => {
    const next = {
      tendency: project.tendency ?? 3,
      mode: project.mode ?? 'auto-edit',
      model: project.model ?? '',
      externalResearch: project.scope?.externalResearch ?? false,
      sessionHistory: project.scope?.sessionHistory ?? true,
    };
    const untouched =
      tendency === baseline.tendency && mode === baseline.mode && model === baseline.model &&
      externalResearch === baseline.externalResearch && sessionHistory === baseline.sessionHistory;
    if (untouched) {
      setTendency(next.tendency);
      setMode(next.mode);
      setModel(next.model);
      setExternalResearch(next.externalResearch);
      setSessionHistory(next.sessionHistory);
    }
    setBaseline(next);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [project.tendency, project.mode, project.model, project.scope?.externalResearch, project.scope?.sessionHistory]);

  const dirty =
    tendency !== baseline.tendency || mode !== baseline.mode || model !== baseline.model ||
    externalResearch !== baseline.externalResearch || sessionHistory !== baseline.sessionHistory;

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
      });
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
            <Button variant="primary" size="small" loading={busy} disabled={!dirty} onClick={() => void save()}>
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
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <Space size={8}>
              <Switch size="small" checked={externalResearch} onChange={setExternalResearch} disabled={busy} />
              <Typography.Text style={{ fontSize: 13 }}>外部调研（联网搜索 / 读外部资料）</Typography.Text>
            </Space>
            <Space size={8}>
              <Switch size="small" checked={sessionHistory} onChange={setSessionHistory} disabled={busy} />
              <Typography.Text style={{ fontSize: 13 }}>参考历史会话</Typography.Text>
            </Space>
          </div>
          <div>
            <Typography.Text strong>预算（保护参数，只读）</Typography.Text>
            <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 2 }}>
              单轮最长 {project.budget?.maxMinutesPerRound ?? 60} 分钟 ·
              待决策达 {project.budget?.maxPendingDecisions ?? 6} 条时负责人不再新建决策
            </Typography.Text>
          </div>
        </Space>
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
