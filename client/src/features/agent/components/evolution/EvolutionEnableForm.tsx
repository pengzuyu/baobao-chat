/**
 * 开启引导卡（D57）：未开启项目选中后的右侧内容。愿景 + 进化倾向 + 档位 + 范围 →
 * evolution_enable（壳立即起首轮 trigger=init）→ 回调刷新。
 */

import { useState } from 'react';
import { Alert, Input, Select, Slider, Switch, Typography } from 'antd';
import { Rocket } from 'lucide-react';
import { Button } from '../../../../shared/ui/Button';
import { useEvolutionStore } from '../../store/evolution';
import type { EvolutionMode, EvolutionProjectView } from '../../bridge/evolution';
import { MODE_LABELS, TENDENCY_LABELS } from './shared';

const MARKS = Object.fromEntries(
  Object.entries(TENDENCY_LABELS).map(([k, v]) => [Number(k), { label: v, style: { fontSize: 10 } }]),
);

export function EvolutionEnableForm({ project, onEnabled }: { project: EvolutionProjectView; onEnabled: () => void }) {
  const [vision, setVision] = useState(project.vision ?? '');
  const [tendency, setTendency] = useState<number>(project.tendency ?? 3);
  const [mode, setMode] = useState<EvolutionMode>(project.mode ?? 'auto-edit');
  const [externalResearch, setExternalResearch] = useState(project.scope?.externalResearch ?? false);
  const [sessionHistory, setSessionHistory] = useState(project.scope?.sessionHistory ?? true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      await useEvolutionStore.getState().enable(project.workspaceId, {
        vision: vision.trim() || undefined,
        tendency,
        mode,
        externalResearch,
        sessionHistory,
      });
      onEnabled();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div data-testid="evolution-enable-form" style={{ maxWidth: 640, margin: '24px auto', padding: 24, border: '1px solid rgba(127,127,127,0.2)', borderRadius: 12 }}>
      <Typography.Title level={4} style={{ marginTop: 0 }}>
        <Rocket size={20} style={{ marginRight: 8, verticalAlign: -3 }} />
        开启「{project.name}」的赛博包工头
      </Typography.Title>
      <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
        负责人 Agent 会先认识项目（读代码、建 OVERVIEW / CAPABILITIES / ROADMAP），然后按你设定的倾向自主探索机会、形成提案、把需要你拍板的事交给你。
      </Typography.Paragraph>
      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 12 }} /> : null}
      <div style={{ marginBottom: 16 }}>
        <Typography.Text strong>一句话愿景（可选）</Typography.Text>
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 4 }}>
          希望这个项目成为什么；负责人用它判断「什么算更好的方向」
        </Typography.Text>
        <Input.TextArea
          rows={3}
          maxLength={500}
          placeholder="例如：成为团队内最好用的数据管理工具，接口稳定、文档齐全"
          value={vision}
          onChange={(e) => setVision(e.target.value)}
        />
      </div>
      <div style={{ marginBottom: 20 }}>
        <Typography.Text strong>进化倾向</Typography.Text>
        <Slider min={1} max={5} step={1} marks={MARKS} value={tendency} onChange={setTendency} />
      </div>
      <div style={{ marginBottom: 16 }}>
        <Typography.Text strong>负责人会话档位</Typography.Text>
        <Select
          style={{ width: '100%', marginTop: 4 }}
          value={mode}
          onChange={setMode}
          options={(Object.keys(MODE_LABELS) as EvolutionMode[]).map((m) => ({ value: m, label: MODE_LABELS[m] }))}
        />
      </div>
      <div style={{ marginBottom: 20, display: 'flex', flexDirection: 'column', gap: 8 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Switch size="small" checked={externalResearch} onChange={setExternalResearch} />
          <Typography.Text style={{ fontSize: 13 }}>外部调研（联网搜索 / 读外部资料）</Typography.Text>
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Switch size="small" checked={sessionHistory} onChange={setSessionHistory} />
          <Typography.Text style={{ fontSize: 13 }}>参考历史会话（把这个项目过去的对话当作线索）</Typography.Text>
        </div>
      </div>
      <Button variant="primary" loading={busy} onClick={() => void submit()} data-testid="evolution-enable-submit">
        开始认识项目
      </Button>
    </div>
  );
}
