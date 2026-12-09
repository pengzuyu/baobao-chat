/**
 * 模型供应商卡（2026-12-08 按走查重做；原「表格 + 抽屉表单」）：
 * - **已添加的供应商用卡片列表呈现**，与「新增」里的厂商卡片同一套样式：含主模型
 *   的那张标「主」，其余按清单顺序标「备用 1、2…」。点某个模型的星标把它设为主模型
 *   （换了之后那家就成了主供应商，其余重新按顺序排备用）。
 *   ⚠ 主/备顺序只进配置与界面：运行时在主模型失败时**不**自动改用备用（2026-12-08 用户
 *   拍板「先保持这样」；现网只有「引用失效 → 回退默认模型」一种自愈），这里不做任何
 *   自动切换的承诺。
 * - 右上角「新增供应商」→ 弹框分两步：① 选厂商（统一尺寸的卡片，带厂商图标）
 *   ② 该厂商的配置页（名称 / 地址 / 密钥 / 接口习惯 / 测试连接并拉取模型 / 模型
 *   清单）。编辑已添加的供应商直接进第 ② 步。
 * - 密钥对界面只写不读（明文不出壳，见 api/modelProviders.ts）。
 */

import { useEffect, useRef, useState, type CSSProperties } from 'react';
import { Alert, Card, Form, Input, Modal, Select, Space, Tag, Typography, message, theme } from 'antd';
import { ArrowLeft, Blocks, KeyRound, Pencil, PlugZap, Plus, Save, Star, Trash2 } from 'lucide-react';

import { Button } from '../../../shared/ui/Button';
import {
  AUTO_PROFILE_OPTION,
  clearModelProviderKey,
  deleteModelProvider,
  isModelProviderUiAvailable,
  modelRefOf,
  parseModelRef,
  probeModelProvider,
  profileLabel,
  PROFILE_OPTIONS,
  PROVIDER_PRESETS,
  presetKeyOfBaseUrl,
  providerErrText,
  sameBaseUrl,
  saveModelProvider,
  setDefaultModel,
  type ModelProvider,
  type ProbeResult,
} from '../api/modelProviders';
import { ProviderModelsEditor } from './ProviderModelsEditor';
import { useAgentStore } from '../store/agent';
import { modelErrorTitle } from '../utils/modelError';
import { modelLabelOfRef } from '../utils/modelPref';

import deepseekLogo from '../assets/providers/deepseek.svg';
import doubaoLogo from '../assets/providers/doubao.svg';
import kimiLogo from '../assets/providers/kimi.svg';
import ollamaLogo from '../assets/providers/ollama.svg';
import qwenLogo from '../assets/providers/qwen.svg';
import siliconcloudLogo from '../assets/providers/siliconcloud.svg';
import wenxinLogo from '../assets/providers/wenxin.svg';
import zhipuLogo from '../assets/providers/zhipu.svg';

/** 厂商图标（单色 SVG 取自开源图标集，来源与许可见 assets/providers/LICENSE.md）。
 *  `tint` = 着色；null = 跟随正文色（本身就是黑色的品牌，深色主题下才看得见） */
const VENDOR_LOGOS: Record<string, { file: string; tint: string | null }> = {
  zhipu: { file: zhipuLogo, tint: '#2454FF' },
  deepseek: { file: deepseekLogo, tint: '#4D6BFE' },
  qwen: { file: qwenLogo, tint: '#615CED' },
  kimi: { file: kimiLogo, tint: null },
  doubao: { file: doubaoLogo, tint: '#4C6BF5' },
  qianfan: { file: wenxinLogo, tint: '#4E6EF2' },
  siliconflow: { file: siliconcloudLogo, tint: '#5865F2' },
  ollama: { file: ollamaLogo, tint: null },
};

/** 厂商图标：按预设 key 取；自定义（没有图标的）用通用图标 */
function ProviderLogo({ vendor, size = 36 }: { vendor: string; size?: number }) {
  const { token } = theme.useToken();
  const logo = VENDOR_LOGOS[vendor];
  if (!logo) {
    return (
      <span
        aria-hidden
        data-testid="agent-prov-logo"
        style={{
          width: size,
          height: size,
          flex: 'none',
          display: 'inline-flex',
          alignItems: 'center',
          justifyContent: 'center',
          borderRadius: size / 3,
          background: token.colorFillSecondary,
          color: token.colorTextSecondary,
        }}
      >
        <Blocks size={Math.round(size * 0.56)} />
      </span>
    );
  }
  // url() 必须加引号：生产构建 Vite 把小 SVG 内联成未编码的 data URL（含空格与单引号），
  // 不加引号整条声明非法、浏览器丢弃蒙版——图标空白（2026-12-18 Windows 新包走查）
  const mask = `url("${logo.file}") center / contain no-repeat`;
  return (
    <span
      aria-hidden
      data-testid="agent-prov-logo"
      style={{
        width: size,
        height: size,
        flex: 'none',
        display: 'inline-block',
        // 图标是 currentColor 的单色图：用蒙版上色，换主题不用换图
        backgroundColor: logo.tint ?? token.colorText,
        WebkitMask: mask,
        mask,
      }}
    />
  );
}

interface ProviderFormState {
  id: string; // 空=新增
  vendor: string; // 厂商预设 key
  name: string;
  baseUrl: string;
  /** 接口习惯（画像标识）：自定义地址可手选；空 = 自动（运行时按地址识别） */
  profile: string;
  apiKey: string;
  models: string[]; // 选中的模型 id 集（有序按加入序）
  candidates: string[]; // 探测到的上游模型
}

const emptyProviderForm: ProviderFormState = {
  id: '',
  vendor: 'zhipu',
  name: PROVIDER_PRESETS[0].name,
  baseUrl: PROVIDER_PRESETS[0].baseUrl,
  profile: PROVIDER_PRESETS[0].profile,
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

export function ModelProvidersCard({ openProviderId }: { openProviderId: string | null }) {
  const { token } = theme.useToken();
  const providers = useAgentStore((s) => s.providers);
  const defaultModel = useAgentStore((s) => s.defaultModel);
  const loadProviders = useAgentStore((s) => s.loadProviders);
  const mine = providers ?? [];
  const loaded = providers !== undefined;
  const available = isModelProviderUiAvailable();
  const openedRef = useRef(false);
  // 弹框：pick = 选厂商；form = 某一家厂商的配置页
  const [modal, setModal] = useState<'pick' | 'form' | null>(null);
  const [form, setForm] = useState<ProviderFormState>(emptyProviderForm);
  const [probe, setProbe] = useState<ProbeResult | null>(null);
  const [probing, setProbing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState('');

  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  /** 在「选厂商」里点了一张卡片：按预设填名称、地址与接口习惯（自定义=手填），进配置页 */
  const pickVendor = (key: string) => {
    const preset = PROVIDER_PRESETS.find((p) => p.key === key) ?? PROVIDER_PRESETS[PROVIDER_PRESETS.length - 1];
    setFormError('');
    setProbe(null);
    setForm({ ...emptyProviderForm, vendor: key, name: preset.name, baseUrl: preset.baseUrl, profile: preset.profile });
    setModal('form');
  };

  /** 新增：从「选厂商」开始 */
  const openCreate = () => {
    setForm(emptyProviderForm);
    setFormError('');
    setProbe(null);
    setModal('pick');
  };

  /** 卡片上的「编辑」：直接进配置页。密钥不回填（明文不出壳）——占位提示掩码，不改则
   *  留空；测试连接走壳取盘上已存密钥 */
  const edit = (p: ModelProvider) => {
    setForm({
      id: p.id,
      vendor: presetKeyOfBaseUrl(p.baseUrl),
      name: p.name,
      baseUrl: p.baseUrl,
      profile: p.profile,
      apiKey: '',
      models: p.models.map((m) => m.id),
      candidates: p.models.map((m) => m.id),
    });
    setFormError('');
    setProbe(null);
    setModal('form');
  };

  // 带参进入（错误卡「去设置」定位到出错的供应商）：清单到位后打开它的配置页，只开一次
  useEffect(() => {
    if (!loaded || !openProviderId || openedRef.current) return;
    const hit = mine.find((p) => p.id === openProviderId);
    if (hit) {
      openedRef.current = true;
      edit(hit);
    }
  }, [loaded, mine, openProviderId]);

  /** 本次测试/保存用的接口习惯：自定义地址用表单里选的；选了厂商预设且地址没改 = 那
   *  一家；选了预设但把地址改成了别处 = 自动（按改后的地址识别，不替用户猜） */
  const formProfile = (): string => {
    if (form.vendor === 'custom') return form.profile;
    const preset = PROVIDER_PRESETS.find((p) => p.key === form.vendor);
    return preset && sameBaseUrl(form.baseUrl, preset.baseUrl) ? preset.profile : '';
  };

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
      const result = await probeModelProvider(baseUrl, form.apiKey.trim() || undefined, form.id || undefined, formProfile());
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
        profile: formProfile(),
      });
      setModal(null);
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
          if (form.id === p.id) setModal(null); // 删除的正是弹框里在编辑的那条 → 收弹框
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

  /** 设为主模型（新建会话、定时任务与选「默认」的会话用它；它所在的供应商成为主供应商） */
  const makeDefault = async (p: ModelProvider, modelId: string) => {
    try {
      await setDefaultModel(modelRefOf(p.id, modelId));
      await loadProviders();
      message.success(`主模型已设为 ${modelId}`);
    } catch (err) {
      message.error(providerErrText(err, '设置失败'));
      await loadProviders();
    }
  };

  // 主供应商 = 主模型所在的那一家；其余按清单顺序是备用
  const mainProviderId = defaultModel ? parseModelRef(defaultModel)?.providerId ?? '' : '';
  const backupNo = (id: string): number => mine.filter((x) => x.id !== mainProviderId).findIndex((x) => x.id === id) + 1;
  const defaultLabel = defaultModel ? modelLabelOfRef(defaultModel, mine) : '';
  const editing = mine.find((p) => p.id === form.id);
  const formPreset = PROVIDER_PRESETS.find((p) => p.key === form.vendor);
  // 卡片套卡片：外层「模型供应商」卡与弹框都是面板底色，内层卡同色时就只剩一圈淡边框
  // （2026-12-08 走查：每张卡不显眼）。内层取填充色 + 实边框拉开层次；取令牌不取色值，
  // 五套外观自动跟随（浅色方案连「页面底色」层也是白的，不能靠分层色区分）
  const insetCard: CSSProperties = { background: token.colorFillTertiary, borderColor: token.colorBorder };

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
        <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 12 }}>
          Agent 的模型请求由本机直连你配置的供应商，不经过公司服务器。密钥以明文存于本机用户数据目录
          （随「迁移工作空间」一起带走，本机上的程序都能读取）。
          <br />
          主模型：
          {defaultModel ? (
            <Typography.Text strong>
              {defaultLabel}
              <Typography.Text type="secondary"> · {mine.find((p) => p.id === mainProviderId)?.name ?? ''}</Typography.Text>
            </Typography.Text>
          ) : (
            <Typography.Text type="warning">尚未设置</Typography.Text>
          )}
          <Typography.Text type="secondary">
            ——新建会话、定时任务与选「默认」的会话用它；点卡片里某个模型的星标可以换成别的（换了之后那家就成为主供应商），其余供应商按卡片顺序依次是备用。
          </Typography.Text>
        </Typography.Paragraph>
        {!available ? (
          <Alert type="info" showIcon message="供应商清单只能在桌面客户端里配置（Web 预览没有本机存储）" />
        ) : loaded ? (
          mine.length > 0 ? (
            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(320px, 1fr))', gap: 12 }}>
              {mine.map((p) => {
                const isMain = p.id === mainProviderId;
                return (
                  <Card
                    key={p.id}
                    size="small"
                    data-testid={isMain ? 'agent-prov-card-main' : 'agent-prov-card'}
                    style={{ display: 'flex', flexDirection: 'column', ...insetCard }}
                    styles={{ body: { flex: 1, display: 'flex', flexDirection: 'column', gap: 6 } }}
                    title={
                      <Space size={8}>
                        <ProviderLogo vendor={presetKeyOfBaseUrl(p.baseUrl)} size={24} />
                        <span>{p.name}</span>
                      </Space>
                    }
                    extra={
                      <span data-testid="agent-prov-role">
                        <Tag color={isMain ? 'processing' : 'default'} style={{ marginInlineEnd: 0 }}>
                          {isMain ? '主' : `备用 ${backupNo(p.id)}`}
                        </Tag>
                      </span>
                    }
                  >
                    <Typography.Text code ellipsis title={p.baseUrl} style={{ display: 'block' }}>
                      {p.baseUrl}
                    </Typography.Text>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      接口习惯：{profileLabel(p.profile)}
                    </Typography.Text>
                    <Space size={[4, 4]} wrap style={{ marginTop: 2 }}>
                      {p.models.map((m) => {
                        const isDefault = modelRefOf(p.id, m.id) === defaultModel;
                        return (
                          <Tag key={m.id} color={isDefault ? 'processing' : undefined} style={{ marginInlineEnd: 4, paddingInlineEnd: 2 }}>
                            {m.label && m.label !== m.id ? `${m.label} · ${m.id}` : m.id}
                            <Button
                              variant="text"
                              size="small"
                              disabled={isDefault}
                              title={isDefault ? '当前主模型' : '设为主模型'}
                              aria-label={isDefault ? `${m.id} 是主模型` : `把 ${m.id} 设为主模型`}
                              icon={<Star size={11} aria-hidden fill={isDefault ? 'currentColor' : 'none'} />}
                              onClick={() => void makeDefault(p, m.id)}
                              style={{ padding: 0, height: 'auto', lineHeight: 1, verticalAlign: 'text-bottom', color: isDefault ? token.colorPrimary : undefined }}
                              data-testid={isDefault ? 'agent-prov-default-star-on' : 'agent-prov-default-star'}
                            />
                          </Tag>
                        );
                      })}
                    </Space>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      密钥 {p.hasKey ? '' : '未设置（无鉴权）'}
                      {p.hasKey ? <Typography.Text code>{p.keyHint}</Typography.Text> : null}
                    </Typography.Text>
                    <Space size={4} style={{ marginTop: 'auto', paddingTop: 4 }}>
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
                  </Card>
                );
              })}
            </div>
          ) : (
            <Typography.Text type="secondary">
              尚未配置模型供应商：点右上角「新增供应商」录入首个（如智谱 / DeepSeek / 通义千问的个人 Key），保存后即可使用 Agent
            </Typography.Text>
          )
        ) : null}
      </Card>

      {/* 新增/编辑弹框：选厂商 → 该厂商的配置页。关闭即复位（destroyOnClose 清手填输入态） */}
      <Modal
        open={modal !== null}
        onCancel={() => setModal(null)}
        width={760}
        destroyOnClose
        styles={{ body: { maxHeight: 'calc(100vh - 280px)', overflowY: 'auto', paddingRight: 4 } }}
        title={
          modal === 'pick'
            ? '新增供应商'
            : form.id
              ? `编辑供应商：${editing?.name || form.name || form.id}`
              : (formPreset?.label ?? '自定义')
        }
        footer={
          modal === 'form' ? (
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <Button variant="secondary" onClick={() => setModal(null)}>
                取消
              </Button>
              <Button onClick={() => void submit()} loading={saving} data-testid="agent-my-prov-save">
                <Save size={13} /> {form.id ? '保存修改' : '创建'}
              </Button>
            </div>
          ) : null
        }
      >
        {modal === 'pick' ? (
          <div data-testid="agent-my-prov-picker">
            <Typography.Text type="secondary">选择一家供应商（OpenAI 兼容接口）。列表里没有的选「自定义」。</Typography.Text>
            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(200px, 1fr))', gap: 12, marginTop: 12 }}>
              {PROVIDER_PRESETS.map((preset) => (
                <button
                  key={preset.key}
                  type="button"
                  onClick={() => pickVendor(preset.key)}
                  data-testid={`agent-my-prov-pick-${preset.key}`}
                  style={{ padding: 0, border: 'none', background: 'transparent', textAlign: 'inherit', font: 'inherit', color: 'inherit', cursor: 'pointer' }}
                >
                  <Card
                    hoverable
                    size="small"
                    style={insetCard}
                    styles={{
                      body: {
                        height: 124,
                        padding: 12,
                        display: 'flex',
                        flexDirection: 'column',
                        alignItems: 'center',
                        justifyContent: 'center',
                        gap: 10,
                        textAlign: 'center',
                      },
                    }}
                  >
                    <ProviderLogo vendor={preset.key} size={44} />
                    <span style={{ fontSize: 13, lineHeight: '18px', height: 36, display: 'flex', alignItems: 'center' }}>{preset.label}</span>
                  </Card>
                </button>
              ))}
            </div>
          </div>
        ) : (
          <div data-testid="agent-my-prov-form">
            {!form.id ? (
              <Button
                variant="text"
                size="small"
                onClick={() => {
                  setFormError('');
                  setProbe(null);
                  setModal('pick');
                }}
                icon={<ArrowLeft size={13} />}
                data-testid="agent-my-prov-back"
              >
                重选供应商
              </Button>
            ) : null}
            <Form layout="vertical" style={{ marginTop: 8 }}>
              <Form.Item label="名称" required>
                <Input
                  value={form.name}
                  placeholder={form.vendor === 'custom' ? '名称（必填，如：内网推理服务）' : '名称（随厂商自动填，可改）'}
                  onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
                />
              </Form.Item>
              <Form.Item
                label="Base URL（OpenAI 兼容根地址，须带版本路径，如 /v1）"
                required
                extra="运行时不会自动补版本路径。不确定时点下方「测试连接」，地址不对会给建议。"
              >
                <Input
                  value={form.baseUrl}
                  placeholder={form.vendor === 'custom' ? 'https://…/v1' : '随厂商自动填，可改'}
                  onChange={(e) => {
                    // 换了地址一并清掉上一次的探测结论（它带的是旧地址的识别结果）
                    setProbe(null);
                    setForm((f) => ({ ...f, baseUrl: e.target.value }));
                  }}
                />
              </Form.Item>
              {form.vendor === 'custom' ? (
                <Form.Item
                  label="接口习惯"
                  extra="按哪一家的习惯处理思考参数、历史思考回传与错误码。自动 = 按地址识别，认不出的地址按「通用兼容」处理（先按常见形态发，被拒再调整）；自托管服务建议明确选择。"
                >
                  <Select
                    value={form.profile}
                    onChange={(v) => {
                      setProbe(null);
                      setForm((f) => ({ ...f, profile: v }));
                    }}
                    options={[AUTO_PROFILE_OPTION, ...PROFILE_OPTIONS.map((p) => ({ value: p.id, label: p.label }))]}
                    data-testid="agent-my-prov-profile"
                  />
                </Form.Item>
              ) : null}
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
                pickable={form.vendor === 'custom'}
                onAdopt={(url) => {
                  setForm((f) => ({ ...f, baseUrl: url }));
                  setProbe(null);
                }}
              />
              <Form.Item label="模型清单（测试连接后点选，或手动输入——上游清单常不全，如智谱免费 Flash 系须手填）" required>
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
          </div>
        )}
      </Modal>
    </>
  );
}

/** 测试连接结果四态就地呈现（文案与错误卡同一份措辞：modelErrorTitle / probeAdvice） */
function ProbeOutcome({
  result,
  pickable = false,
  onAdopt,
}: {
  result: ProbeResult | null;
  /** 自定义地址：认不出厂商时用户可以在「接口习惯」里手选 */
  pickable?: boolean;
  onAdopt: (url: string) => void;
}) {
  if (!result) return null;
  const detail = result.error?.message ?? '';
  const advice = result.error ? probeAdvice(result.error.reason) : '';
  const style = { marginBottom: 8 };
  switch (result.status) {
    case 'ok': {
      // 运行时解析出的接口习惯（声明优先，否则按地址识别）——测试连接时一并告诉用户
      const habit = !result.profile
        ? ''
        : result.profile === 'generic'
          ? pickable
            ? '没能按地址认出厂商，按「通用兼容」处理（先按常见形态发，被拒再调整）；确认是哪一家可在「接口习惯」里明确选择。'
            : '没能按地址认出厂商，按「通用兼容」处理（先按常见形态发，被拒再调整）。'
          : `将按「${profileLabel(result.profile)}」的接口习惯处理。`;
      return (
        <Alert
          type="success"
          showIcon
          style={style}
          message={`连接成功（${result.elapsedMs}ms · 上游 ${result.modelCount ?? 0} 个模型）`}
          description={[result.modelCount ? undefined : '上游没有返回模型清单——可以手动输入模型 ID（聊天接口未必不可用）。', habit || undefined]
            .filter(Boolean)
            .join(' ') || undefined}
        />
      );
    }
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
