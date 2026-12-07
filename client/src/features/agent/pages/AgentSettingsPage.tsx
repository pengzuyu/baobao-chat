/**
 * Agent · 设置（2026-11-25 自设置域迁入 agent 工作台域，与定时任务/插件同域；
 * D01 §4.2 / D08 + 0023 多供应商）：
 * - 模型供应商卡（2026-12-06 模型直连重做，原「我的供应商」BYOK 卡）：本机供应商清单
 *   CRUD + 测试连接 + 设默认模型。服务端网关与个人 BYOK REST 退役——供应商配置只存
 *   本机（{用户数据目录}/ai-providers.json），密钥明文落盘（用户拍板），对界面只写不读
 * - 默认模型卡此前已退役（2026-11-26 对话档位单档化）：常用模型是「选择即记住」的本地
 *   偏好；「默认模型」= 本卡星标指定的那一个，选「默认」的会话与定时任务用它
 * - 权限模式/紧急停止为 D08 既定约定（骨架；三级记忆管理卡已随记忆浏览面退役删除）
 * D26-O3：卡片壳→Card、行→List.Item、表单控件→Input/Select（settings-、admin-、bbc- 系自研类退役）。
 */

import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Alert, Card, Drawer, Form, Input, List, Modal, Select, Space, Table, Tag, Typography, message, theme } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { KeyRound, Pencil, PlugZap, Plus, Save, Star, Trash2, Zap } from 'lucide-react';
import { useLocation } from 'react-router-dom';
import { Button } from '../../../shared/ui/Button';
import {
  clearModelProviderKey,
  deleteModelProvider,
  isModelProviderUiAvailable,
  modelRefOf,
  parseModelRef,
  probeModelProvider,
  providerErrText,
  PROVIDER_PRESETS,
  presetKeyOfBaseUrl,
  saveModelProvider,
  setDefaultModel,
  type ModelProvider,
  type ProbeResult,
} from '../api/modelProviders';
import { ProviderModelsEditor } from '../components/ProviderModelsEditor';
import { CloudBackupCard } from '../components/CloudBackupCard';
import { ExtAgentCard } from '../components/ExtAgentCard';
import { ModelContextCard } from '../components/ModelContextCard';
import { AgentSubNav } from '../components/AgentSubNav';
import { useAgentStore } from '../store/agent';
import { modelErrorTitle } from '../utils/modelError';
import { modelLabelOfRef } from '../utils/modelPref';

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
  const location = useLocation();
  const cardRef = useRef<HTMLDivElement>(null);
  const [flash, setFlash] = useState(false);
  // 错误卡「去设置/去配置」、模型选择器「管理模型」带参进入：?focus=providers 定位到
  // 供应商卡并高亮一下；?provider=<id> 另由卡直接打开该供应商的编辑抽屉
  const focus = new URLSearchParams(location.search).get('focus');
  const focusProvider = new URLSearchParams(location.search).get('provider');
  useEffect(() => {
    if (focus !== 'providers' && !focusProvider) return;
    const t = window.setTimeout(() => {
      cardRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      setFlash(true);
      window.setTimeout(() => setFlash(false), 1800);
    }, 80);
    return () => window.clearTimeout(t);
  }, [focus, focusProvider]);

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minWidth: 0 }}>
      <AgentSubNav />
      <div style={{ flex: 1, overflow: 'auto', padding: '16px 20px' }}>
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <Typography.Title level={5} style={{ margin: 0 }}>
            Agent
          </Typography.Title>

          <div
            ref={cardRef}
            style={
              flash
                ? { outline: `2px solid ${token.colorPrimary}`, outlineOffset: 6, borderRadius: token.borderRadius, transition: 'outline-color 0.4s' }
                : undefined
            }
          >
            <ModelProvidersCard openProviderId={focusProvider} />
          </div>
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

/* ── 模型供应商卡：列表 + 新增/编辑抽屉 ── */

interface ProviderFormState {
  id: string; // 空=新增
  vendor: string; // 厂商预设 key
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

/** 测试连接被拒时按类别给一句建议（标题与错误卡同一份措辞） */
function probeAdvice(reason: string | undefined): string {
  switch (reason) {
    case 'auth':
      return '检查 API Key 是否正确、是否过期，以及账号是否有权使用该模型。';
    case 'billing':
      return '账户额度或余额不足，到供应商处充值后再试。';
    case 'model_not_found':
      return '该地址下没有可用的模型，或账号无权访问。';
    default:
      return '';
  }
}

function ModelProvidersCard({ openProviderId }: { openProviderId: string | null }) {
  const { token } = theme.useToken();
  const providers = useAgentStore((s) => s.providers);
  const defaultModel = useAgentStore((s) => s.defaultModel);
  const loadProviders = useAgentStore((s) => s.loadProviders);
  const mine = providers ?? [];
  const loaded = providers !== undefined;
  const available = isModelProviderUiAvailable();
  const openedRef = useRef(false);
  const [form, setForm] = useState<ProviderFormState>(emptyProviderForm);
  const [open, setOpen] = useState(false); // 新增/编辑抽屉
  const [probe, setProbe] = useState<ProbeResult | null>(null);
  const [probing, setProbing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState('');

  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  /** 选厂商：预设自动填名称与 Base URL（自定义=清空手填），用户仍可改（切换=重来） */
  const pickVendor = (key: string) => {
    const preset = PROVIDER_PRESETS.find((p) => p.key === key) ?? PROVIDER_PRESETS[PROVIDER_PRESETS.length - 1];
    setProbe(null);
    setForm((f) => ({ ...f, vendor: key, name: preset.name || f.name, baseUrl: preset.baseUrl, candidates: [], models: [] }));
  };

  /** 新增：表单复位后开抽屉 */
  const openCreate = () => {
    setForm(emptyProviderForm);
    setFormError('');
    setProbe(null);
    setOpen(true);
  };

  /** 行内「编辑」：载入表单开抽屉。密钥不回填（明文不出壳）——占位提示掩码，不改则留空；
   * 测试连接走壳取盘上已存密钥 */
  const edit = (p: ModelProvider) => {
    setForm({
      id: p.id,
      vendor: presetKeyOfBaseUrl(p.baseUrl),
      name: p.name,
      baseUrl: p.baseUrl,
      apiKey: '',
      models: p.models.map((m) => m.id),
      candidates: p.models.map((m) => m.id),
    });
    setFormError('');
    setProbe(null);
    setOpen(true);
  };

  // 带参进入（错误卡「去设置」定位到出错的供应商）：清单到位后打开它的编辑抽屉，只开一次
  useEffect(() => {
    if (!loaded || !openProviderId || openedRef.current) return;
    const hit = mine.find((p) => p.id === openProviderId);
    if (hit) {
      openedRef.current = true;
      edit(hit);
    }
  }, [loaded, mine, openProviderId]);

  /** 测试连接并拉取模型（四态：ok / rejected / unverifiable / bad_endpoint）。由运行时
   *  执行——与真实调用共用传输、证书与错误分类；失败不拦保存（允许手填模型 ID） */
  const probeNow = async () => {
    const baseUrl = form.baseUrl.trim();
    if (!baseUrl) {
      setFormError('先填 Base URL');
      return;
    }
    setProbing(true);
    setFormError('');
    setProbe(null); // 探测期间不挂着上一轮的结果
    try {
      const result = await probeModelProvider(baseUrl, form.apiKey.trim() || undefined, form.id || undefined);
      setProbe(result);
      if (result.status === 'ok') {
        setForm((f) => ({ ...f, candidates: result.models ?? [] }));
        if (!result.modelCount) setFormError('上游未返回模型清单（可手动输入模型 ID）');
      }
    } catch (err) {
      // 壳转发失败（运行时未就绪/超时）：按无法验证展示，不误导成密钥错
      setProbe({ status: 'unverifiable', elapsedMs: 0, error: { reason: 'unknown', message: providerErrText(err, '连接失败') } });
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
    if (!/^https?:\/\/.+/.test(baseUrl)) {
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
      // 已有模型保留它的展示名（编辑器只管 ID）；apiKey 留空=编辑态保持原密钥，
      // 新增=无密钥（内网无鉴权上游）
      const prev = mine.find((p) => p.id === form.id)?.models ?? [];
      await saveModelProvider({
        id: form.id || undefined,
        name,
        baseUrl,
        apiKey: form.apiKey.trim() || undefined,
        models: form.models.map((id) => prev.find((m) => m.id === id) ?? { id }),
      });
      setOpen(false);
      await loadProviders();
    } catch (err) {
      setFormError(providerErrText(err, form.id ? '保存失败' : '添加失败'));
    } finally {
      setSaving(false);
    }
  };

  const remove = (p: ModelProvider) => {
    Modal.confirm({
      title: `删除供应商「${p.name}」？`,
      content: '它的密钥与模型清单会从本机移除；正在使用其模型的会话，下次发消息时回退到默认模型。',
      okText: '删除',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: async () => {
        try {
          await deleteModelProvider(p.id);
          if (form.id === p.id) setOpen(false); // 删除的正是抽屉里在编辑的那条 → 收抽屉
          await loadProviders();
        } catch (err) {
          message.error(providerErrText(err, '删除失败'));
        }
      },
    });
  };

  /** 清除密钥（供应商改成本地无密钥服务时用；保存时留空是「保持原值」，清空只能走这里） */
  const clearKey = (p: ModelProvider) => {
    Modal.confirm({
      title: `清除「${p.name}」已保存的密钥？`,
      content: '清除后该供应商按无鉴权访问（仅内网本地服务适用）。要换密钥请用「编辑」。',
      okText: '清除',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: async () => {
        try {
          await clearModelProviderKey(p.id);
          await loadProviders();
          message.success('已清除密钥');
        } catch (err) {
          message.error(providerErrText(err, '清除失败'));
        }
      },
    });
  };

  /** 设为默认模型（新建会话、定时任务与选「默认」的会话用它） */
  const makeDefault = async (p: ModelProvider, modelId: string) => {
    try {
      await setDefaultModel(modelRefOf(p.id, modelId));
      await loadProviders();
      message.success(`默认模型已设为 ${modelId}`);
    } catch (err) {
      message.error(providerErrText(err, '设置失败'));
      await loadProviders();
    }
  };

  const columns: ColumnsType<ModelProvider> = [
    { title: '名称', dataIndex: 'name' },
    { title: 'Base URL', dataIndex: 'baseUrl', render: (v: string) => <Typography.Text code>{v}</Typography.Text> },
    {
      title: '模型（点星标设为默认）',
      dataIndex: 'models',
      render: (ms: ModelProvider['models'], p) => (
        <Space size={[4, 4]} wrap>
          {ms.map((m) => {
            const isDefault = modelRefOf(p.id, m.id) === defaultModel;
            return (
              <Tag key={m.id} color={isDefault ? 'processing' : undefined} style={{ marginInlineEnd: 4, paddingInlineEnd: 2 }}>
                {m.label && m.label !== m.id ? `${m.label} · ${m.id}` : m.id}
                <Button
                  variant="text"
                  size="small"
                  disabled={isDefault}
                  title={isDefault ? '当前默认模型' : '设为默认模型'}
                  aria-label={isDefault ? `${m.id} 是默认模型` : `把 ${m.id} 设为默认模型`}
                  icon={<Star size={11} aria-hidden fill={isDefault ? 'currentColor' : 'none'} />}
                  onClick={() => void makeDefault(p, m.id)}
                  style={{ padding: 0, height: 'auto', lineHeight: 1, verticalAlign: 'text-bottom', color: isDefault ? token.colorPrimary : undefined }}
                  data-testid={isDefault ? 'agent-prov-default-star-on' : 'agent-prov-default-star'}
                />
              </Tag>
            );
          })}
        </Space>
      ),
    },
    {
      title: '密钥',
      key: 'key',
      render: (_, p) =>
        p.hasKey ? (
          <Typography.Text code>{p.keyHint}</Typography.Text>
        ) : (
          <Typography.Text type="secondary">未设置（无鉴权）</Typography.Text>
        ),
    },
    {
      title: '操作',
      key: 'ops',
      width: 210,
      render: (_, p) => (
        <Space size={4}>
          <Button variant="secondary" size="small" onClick={() => edit(p)}>
            <Pencil size={12} /> 编辑
          </Button>
          {p.hasKey ? (
            <Button variant="text" size="small" onClick={() => clearKey(p)} title="清除已保存的密钥">
              <KeyRound size={12} /> 清除密钥
            </Button>
          ) : null}
          <Button variant="danger" size="small" onClick={() => remove(p)}>
            <Trash2 size={12} /> 删除
          </Button>
        </Space>
      ),
    },
  ];

  const editing = mine.find((p) => p.id === form.id);
  const defaultLabel = defaultModel ? modelLabelOfRef(defaultModel, mine) : '';

  return (
    <>
      <Card
        size="small"
        data-testid="agent-my-providers"
        title={
          <Space size={8}>
            模型供应商
            <Typography.Text type="secondary">自带 API Key 的 OpenAI 兼容接入；密钥明文保存在本机</Typography.Text>
          </Space>
        }
        extra={
          <Button onClick={openCreate} data-testid="agent-my-prov-new" disabled={!available}>
            <Plus size={13} /> 新增供应商
          </Button>
        }
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 8 }}>
          Agent 的模型请求由本机直连你配置的供应商，不经过公司服务器。密钥以明文存于本机用户数据目录
          （随「迁移工作空间」一起带走，本机上的程序都能读取）。
          <br />
          默认模型：
          {defaultModel ? (
            <Typography.Text strong>
              {defaultLabel}
              <Typography.Text type="secondary"> · {mine.find((p) => p.id === parseModelRef(defaultModel)?.providerId)?.name ?? ''}</Typography.Text>
            </Typography.Text>
          ) : (
            <Typography.Text type="warning">尚未设置</Typography.Text>
          )}
          <Typography.Text type="secondary">——新建会话、定时任务与选「默认」的会话用它；在下方模型上点星标更改。</Typography.Text>
        </Typography.Paragraph>
        {!available ? (
          <Alert type="info" showIcon message="供应商清单只能在桌面客户端里配置（Web 预览没有本机存储）" />
        ) : loaded ? (
          mine.length > 0 ? (
            <Table<ModelProvider> rowKey="id" size="small" columns={columns} dataSource={mine} pagination={false} />
          ) : (
            <Typography.Text type="secondary">
              尚未配置模型供应商：点右上角「新增供应商」录入首个（如智谱 / DeepSeek / 通义千问的个人 Key），保存后即可使用 Agent
            </Typography.Text>
          )
        ) : null}
      </Card>
      {/* 新增/编辑抽屉：字段纵向排布，关闭即复位（destroyOnClose 清手填输入态） */}
      <Drawer
        title={form.id ? `编辑供应商：${editing?.name || form.name || form.id}` : '新增供应商'}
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
          <Form.Item label="名称" required>
            <Input value={form.name} placeholder="名称（随厂商自动填，可改）" onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))} />
          </Form.Item>
          <Form.Item
            label="Base URL（OpenAI 兼容根地址，须带版本路径，如 /v1）"
            required
            extra="运行时不会自动补版本路径。不确定时点下方「测试连接」，地址不对会给建议。"
          >
            <Input
              value={form.baseUrl}
              placeholder={form.vendor === 'custom' ? 'https://…/v1' : '随厂商自动填，可改'}
              onChange={(e) => setForm((f) => ({ ...f, baseUrl: e.target.value }))}
            />
          </Form.Item>
          <Form.Item
            label="API Key（内网无鉴权上游可留空）"
            extra={form.id && editing?.hasKey ? `已保存 ${editing.keyHint}，不改则留空` : '密钥明文保存在本机用户数据目录'}
          >
            <Input.Password
              value={form.apiKey}
              placeholder={form.id && editing?.hasKey ? `已保存 ${editing.keyHint}（不改则留空）` : 'API Key'}
              onChange={(e) => setForm((f) => ({ ...f, apiKey: e.target.value }))}
            />
          </Form.Item>
          <Space size={8} style={{ marginBottom: 8 }}>
            <Button variant="secondary" onClick={() => void probeNow()} loading={probing} data-testid="agent-my-prov-probe">
              <PlugZap size={13} /> 测试连接并拉取模型
            </Button>
          </Space>
          <ProbeOutcome
            result={probe}
            onAdopt={(url) => {
              setForm((f) => ({ ...f, baseUrl: url }));
              setProbe(null);
            }}
          />
          <Form.Item label="模型清单（探测点选或手动输入——上游清单常不全，如智谱免费 Flash 系须手填）" required>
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

/** 测试连接结果四态就地呈现（文案与错误卡同一份措辞：modelErrorTitle / probeAdvice） */
function ProbeOutcome({ result, onAdopt }: { result: ProbeResult | null; onAdopt: (url: string) => void }) {
  if (!result) return null;
  const detail = result.error?.message ?? '';
  const advice = result.error ? probeAdvice(result.error.reason) : '';
  const style = { marginBottom: 8 };
  switch (result.status) {
    case 'ok':
      return (
        <Alert
          type="success"
          showIcon
          style={style}
          message={`连接成功（${result.elapsedMs}ms · 上游 ${result.modelCount ?? 0} 个模型）`}
          description={result.modelCount ? undefined : '上游没有返回模型清单——可以手动输入模型 ID（聊天接口未必不可用）。'}
        />
      );
    case 'rejected':
      return (
        <Alert
          type="error"
          showIcon
          style={style}
          message={`连接被拒：${modelErrorTitle(result.error?.reason)}`}
          description={[detail, advice].filter(Boolean).join(' ')}
        />
      );
    case 'unverifiable':
      return (
        <Alert
          type="warning"
          showIcon
          style={style}
          message="无法验证连接"
          description={`${detail}${detail ? ' ' : ''}这不等于密钥错误——检查网络、地址与证书后重试。`}
        />
      );
    case 'bad_endpoint': {
      const suggested = result.suggestedBaseUrl;
      return (
        <Alert
          type="error"
          showIcon
          style={style}
          message="接口地址不对"
          description={`${detail}${suggested ? ` 建议改用 ${suggested}。` : ''}`}
          action={
            suggested ? (
              <Button size="small" onClick={() => onAdopt(suggested)} data-testid="agent-my-prov-adopt-url">
                改用建议地址
              </Button>
            ) : null
          }
        />
      );
    }
    default:
      return null;
  }
}
