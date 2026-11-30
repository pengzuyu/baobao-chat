/**
 * Agent · 设置（2026-11-25 自设置域迁入 agent 工作台域，与定时任务/插件同域；
 * D01 §4.2 / D08 + 0023 多供应商）：
 * - 默认模型卡已退役（2026-11-26 对话档位单档化）：常用模型改为「选择即记住」的本地
 *   偏好（工作台模型面板/思考强度滑杆即时落盘，新建会话沿用），不再落服务端
 * - 我的供应商：个人 BYOK CRUD（≤5 个；密钥服务端加密落库，仅本人可用；
 *   2026-11-29 录入/编辑改右侧抽屉表单，交互对齐 admin 侧 AiProvidersPage）
 * - 权限模式/紧急停止为 D08 既定约定（骨架；三级记忆管理卡已随记忆浏览面退役删除）
 * D26-O3：卡片壳→Card、行→List.Item、BYOK 表→Table、表单控件→Input/Select（settings-、admin-、bbc- 系自研类退役）。
 */

import { useEffect, useState, type ReactNode } from 'react';
import { Alert, Card, Drawer, Form, Input, List, Select, Space, Table, Tag, Typography, theme } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { Pencil, PlugZap, Plus, Save, Trash2, Zap } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import {
  createMyProvider,
  deleteMyProvider,
  fetchMyProviders,
  probeMyProvider,
  probeMyProviderRaw,
  updateMyProvider,
} from '../../settings/api/ai';
import { PROVIDER_PRESETS, presetKeyOfBaseUrl, type AIProvider } from '../../admin/model/types';
import { ProviderModelsEditor } from '../../admin/components/ProviderModelsEditor';
import { CloudBackupCard } from '../components/CloudBackupCard';
import { ExtAgentCard } from '../components/ExtAgentCard';
import { ModelContextCard } from '../components/ModelContextCard';
import { AgentSubNav } from '../components/AgentSubNav';

/** 设置行统一渲染：名称（可带图标）+ 描述 + 右侧控件 */
function SettingRow({ name, desc, control }: { name: ReactNode; desc: ReactNode; control: ReactNode }) {
  return (
    <List.Item actions={[control]}>
      <div>
        <div>{name}</div>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {desc}
        </Typography.Text>
      </div>
    </List.Item>
  );
}

export function AgentSettingsPage() {
  const { token } = theme.useToken();
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minWidth: 0 }}>
      <AgentSubNav />
      <div style={{ flex: 1, overflow: 'auto', padding: '16px 20px' }}>
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <Typography.Title level={5} style={{ margin: 0 }}>
            Agent
          </Typography.Title>

          <MyProvidersCard />
          <ModelContextCard />
          <ExtAgentCard />
          <CloudBackupCard />

          <Card size="small">
            <List size="small">
              <SettingRow
                name={
                  <Space size={6}>
                    <Zap size={14} style={{ color: token.colorWarning }} /> 紧急停止
                  </Space>
                }
                desc="全局快捷键立即中止所有 Agent 任务（D08 紧急停止）"
                control={<Typography.Text keyboard>⌘ ⇧ .</Typography.Text>}
              />
            </List>
          </Card>

        </Space>
      </div>
    </div>
  );
}

/* ── 我的供应商卡片（BYOK）：列表 + 新增/编辑抽屉（交互对齐 admin 侧 AiProvidersPage） ── */

interface ProviderFormState {
  id: string; // 空=新增
  vendor: string; // 厂商预设 key（zhipu/deepseek/custom）
  name: string;
  baseUrl: string;
  apiKey: string;
  models: string[]; // 选中的模型 id 集（有序按加入序）
  candidates: string[]; // 探测到的上游模型
}

const emptyProviderForm: ProviderFormState = {
  id: '',
  vendor: 'zhipu',
  name: PROVIDER_PRESETS[0].name,
  baseUrl: PROVIDER_PRESETS[0].baseUrl,
  apiKey: '',
  models: [],
  candidates: [],
};

function MyProvidersCard() {
  const [mine, setMine] = useState<AIProvider[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [form, setForm] = useState<ProviderFormState>(emptyProviderForm);
  const [open, setOpen] = useState(false); // 新增/编辑抽屉
  const [editingKey, setEditingKey] = useState(false); // 编辑态是否重填密钥
  const [connResult, setConnResult] = useState<{ ok: boolean; ms: number; models: number } | null>(null);
  const [probing, setProbing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState('');

  const reload = async () => {
    try {
      setMine(await fetchMyProviders());
    } catch {
      /* 静默：列表失败由全局 toast 兜底展示 */
    } finally {
      setLoaded(true);
    }
  };
  useEffect(() => {
    void reload();
  }, []);

  /** 选厂商：预设自动填名称与 Base URL（自定义=清空手填），用户仍可改（切换=重来，同 admin 侧） */
  const pickVendor = (key: string) => {
    const preset = PROVIDER_PRESETS.find((p) => p.key === key) ?? PROVIDER_PRESETS[2];
    setConnResult(null);
    setForm((f) => ({ ...f, vendor: key, name: preset.name || f.name, baseUrl: preset.baseUrl, candidates: [], models: [] }));
  };

  /** 新增：表单复位后开抽屉 */
  const openCreate = () => {
    setForm(emptyProviderForm);
    setEditingKey(false);
    setFormError('');
    setConnResult(null);
    setOpen(true);
  };

  /** 行内「编辑」：载入表单开抽屉（密钥占位提示已保存；探测走服务端已存密钥） */
  const edit = (p: AIProvider) => {
    setForm({
      id: p.id,
      vendor: presetKeyOfBaseUrl(p.baseUrl),
      name: p.name,
      baseUrl: p.baseUrl,
      apiKey: '',
      models: p.models.map((m) => m.id),
      candidates: p.models.map((m) => m.id),
    });
    setEditingKey(false);
    setFormError('');
    setConnResult(null);
    setOpen(true);
  };

  /** 探测：连通验证并拉取上游模型清单填候选（原两按钮同一接口，合一；候选缺项可手动输入）。
   * 编辑态未重填密钥时用服务端已存密钥（probeMyProvider(id)） */
  const probe = async () => {
    const baseUrl = form.baseUrl.trim();
    if (!baseUrl) {
      setFormError('先填 Base URL');
      return;
    }
    setProbing(true);
    setFormError('');
    const startedAt = Date.now();
    try {
      const list = form.id && !editingKey
        ? await probeMyProvider(form.id)
        : await probeMyProviderRaw(baseUrl, form.apiKey.trim());
      setConnResult({ ok: true, ms: Date.now() - startedAt, models: list.length });
      if (list.length === 0) setFormError('上游未返回模型清单（可手动输入模型 ID）');
      setForm((f) => ({ ...f, candidates: list }));
    } catch (err) {
      setConnResult(null);
      setFormError(errText(err, '连接失败'));
    } finally {
      setProbing(false);
    }
  };

  const submit = async () => {
    const name = form.name.trim();
    const baseUrl = form.baseUrl.trim().replace(/\/+$/, '');
    if (!name || !baseUrl) {
      setFormError('名称与 Base URL 必填');
      return;
    }
    if (!/^https?:\/\//.test(baseUrl)) {
      setFormError('Base URL 须以 http:// 或 https:// 开头');
      return;
    }
    if (form.models.length === 0) {
      setFormError('至少选择 1 个模型（可「测试连接并拉取模型」或手动输入）');
      return;
    }
    setSaving(true);
    setFormError('');
    try {
      const input = {
        name,
        kind: 'openai_compatible' as const,
        baseUrl,
        apiKey: form.apiKey.trim() || undefined, // 留空=编辑态保留已存密钥；允许无鉴权上游（内网 vLLM）
        models: form.models.map((id) => ({ id })),
      };
      if (form.id) await updateMyProvider(form.id, input);
      else await createMyProvider(input);
      setOpen(false);
      await reload();
    } catch (err) {
      setFormError(errText(err, form.id ? '保存失败' : '添加失败'));
    } finally {
      setSaving(false);
    }
  };

  // 行内删除失败不在此认领——ApiError 未认领由全局 toast 兜底（main.tsx），就近可见
  const remove = async (id: string) => {
    await deleteMyProvider(id);
    if (form.id === id) setOpen(false); // 删除的正是抽屉里在编辑的那条 → 收抽屉
    await reload();
  };

  const columns: ColumnsType<AIProvider> = [
    { title: '名称', dataIndex: 'name' },
    { title: 'Base URL', dataIndex: 'baseUrl', render: (v: string) => <Typography.Text code>{v}</Typography.Text> },
    {
      title: '模型',
      dataIndex: 'models',
      render: (ms: AIProvider['models']) =>
        ms.map((m) => (
          <Tag key={m.id} style={{ marginInlineEnd: 4 }}>
            {m.id}
          </Tag>
        )),
    },
    { title: '密钥', dataIndex: 'keyMask', render: (v: string) => (v ? <Typography.Text code>{v}</Typography.Text> : '—') },
    {
      title: '操作',
      key: 'ops',
      width: 150,
      render: (_, p) => (
        <Space size={4}>
          <Button variant="secondary" size="small" onClick={() => edit(p)}>
            <Pencil size={12} /> 编辑
          </Button>
          <Button variant="danger" size="small" onClick={() => void remove(p.id)}>
            <Trash2 size={12} /> 删除
          </Button>
        </Space>
      ),
    },
  ];

  return (
    <>
      <Card
        size="small"
        data-testid="agent-my-providers"
        title={
          <Space size={8}>
            我的供应商
            <Typography.Text type="secondary">自带 API Key 的个人模型接入（≤5 个；仅自己可用，密钥服务端加密）</Typography.Text>
          </Space>
        }
        extra={
          <Button onClick={openCreate} data-testid="agent-my-prov-new">
            <Plus size={13} /> 新增供应商
          </Button>
        }
      >
        {loaded ? (
          mine.length > 0 ? (
            <Table<AIProvider> rowKey="id" size="small" columns={columns} dataSource={mine} pagination={false} />
          ) : (
            <Typography.Text type="secondary">
              尚无个人供应商：点右上角「新增供应商」录入首个（如 DeepSeek/Qwen/智谱的个人 Key）
            </Typography.Text>
          )
        ) : null}
      </Card>
      {/* 新增/编辑抽屉：字段纵向排布（同 admin 侧），关闭即复位（destroyOnClose 清手填输入态） */}
      <Drawer
        title={form.id ? `编辑供应商：${form.name || form.id}` : '新增供应商'}
        open={open}
        onClose={() => setOpen(false)}
        width={520}
        destroyOnClose
        footer={
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <Button variant="secondary" onClick={() => setOpen(false)}>
              取消
            </Button>
            <Button onClick={() => void submit()} loading={saving} data-testid="agent-my-prov-save">
              <Save size={13} /> {form.id ? '保存修改' : '创建'}
            </Button>
          </div>
        }
      >
        <Form layout="vertical">
          <Form.Item label="厂商预设（自动填名称与 Base URL，可改）">
            <Select
              value={form.vendor}
              onChange={pickVendor}
              options={PROVIDER_PRESETS.map((p) => ({ value: p.key, label: p.label }))}
            />
          </Form.Item>
          <Form.Item label="名称">
            <Input value={form.name} placeholder="名称（随厂商自动填）" onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))} />
          </Form.Item>
          <Form.Item label="Base URL（OpenAI 兼容根地址）">
            <Input
              value={form.baseUrl}
              placeholder={form.vendor === 'custom' ? 'https://…/v1' : '随厂商自动填，可改'}
              onChange={(e) => setForm((f) => ({ ...f, baseUrl: e.target.value }))}
            />
          </Form.Item>
          <Form.Item label="API Key（内网无鉴权上游可留空）">
            <Input.Password
              value={form.apiKey}
              placeholder={form.id && !editingKey ? '密钥已保存（不改则留空）' : 'API Key'}
              onChange={(e) => {
                setEditingKey(true);
                setForm((f) => ({ ...f, apiKey: e.target.value }));
              }}
            />
          </Form.Item>
          <Space size={8} style={{ marginBottom: 8 }}>
            <Button variant="secondary" onClick={() => void probe()} loading={probing} data-testid="agent-my-prov-probe">
              <PlugZap size={13} /> 测试连接并拉取模型
            </Button>
            {connResult ? (
              <Typography.Text type="secondary">✅ 连接成功（{connResult.ms}ms · 上游 {connResult.models} 个模型）</Typography.Text>
            ) : null}
          </Space>
          <Form.Item label="模型清单（探测点选或手动输入——上游清单常不全，如智谱免费 Flash 系须手填）">
            <ProviderModelsEditor
              models={form.models}
              candidates={form.candidates}
              onToggle={(id) =>
                setForm((f) => ({
                  ...f,
                  models: f.models.includes(id) ? f.models.filter((x) => x !== id) : [...f.models, id],
                }))
              }
              onAdd={(id) => setForm((f) => ({ ...f, models: f.models.includes(id) ? f.models : [...f.models, id] }))}
            />
          </Form.Item>
          {formError ? <Alert type="error" showIcon message={formError} /> : null}
        </Form>
      </Drawer>
    </>
  );
}
