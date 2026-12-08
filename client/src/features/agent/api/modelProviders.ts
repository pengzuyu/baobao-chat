/**
 * 模型供应商清单 API（2026-12-06 模型直连，取代服务端 AI 网关与个人 BYOK REST）：
 * Tauri 壳命令封装——纯客户端本机存储（{用户数据目录}/ai-providers.json），无服务端接口。
 * - 供应商 = OpenAI 兼容接入（Base URL + API Key + 模型清单）；运行时按清单直连上游
 * - 密钥明文存本机（用户拍板），但对界面**只写不读**：列表只回掩码与「是否已保存」，
 *   编辑时留空 = 保持原值；测已保存的供应商由壳从盘上取密钥
 * - 任何变更壳都会整代下发给运行时（model.providers 帧），保存即生效
 * - 非 Tauri（Web 预览）只读空清单、编辑类操作抛错
 * 键名在壳侧是 snake_case，这里统一转 camelCase（与本域其余桥层类型同口径）
 */

import { invoke } from '@tauri-apps/api/core';

export interface ModelProviderModel {
  /** 上游真实模型名 */
  id: string;
  label?: string;
}

export interface ModelProvider {
  id: string;
  name: string;
  baseUrl: string;
  /** 接口习惯（画像标识；2026-12-07 供应商适配层）：思考参数、历史思考回传、流式
   *  思考字段名、错误码按哪一家处理。空串 = 自动（运行时按地址识别） */
  profile: string;
  models: ModelProviderModel[];
  /** 是否已保存密钥（明文不出壳） */
  hasKey: boolean;
  /** 密钥掩码：前4…后4（不足 12 字符为 ***；无密钥为空串） */
  keyHint: string;
  /** 更新时刻（unix 秒） */
  updatedAt: number;
}

export interface ModelProviderRegistry {
  providers: ModelProvider[];
  /** 本地默认模型引用 p:<供应商ID>:<模型>；null = 尚未设置（此时发消息以 8013 收口） */
  defaultModel: string | null;
}

export interface ModelProviderInput {
  /** 缺省 = 新增（壳生成 id）；给出且已存在 = 更新 */
  id?: string;
  name: string;
  baseUrl: string;
  /** 留空：该 id 已存在 = 保持原密钥；新增 = 无密钥（内网无鉴权上游） */
  apiKey?: string;
  models: ModelProviderModel[];
  /** 接口习惯（画像标识）；空串 = 自动。不传 = 编辑时保持原值（同 apiKey 的口径） */
  profile?: string;
}

/** 测试连接四态 */
export type ProbeStatus = 'ok' | 'rejected' | 'unverifiable' | 'bad_endpoint';

export interface ProbeResult {
  status: ProbeStatus;
  elapsedMs: number;
  /** 仅 status=ok：上游清单条数（截断前的真实条数） */
  modelCount?: number;
  /** 仅 status=ok：上游模型 ID 清单（去重保序、封顶 200）——界面点选候选 */
  models?: string[];
  /** 非 ok 时：类别标识（同错误事件 detail.reason）与一句话原因 */
  error?: { reason: string; message: string };
  /** status=bad_endpoint 且「加或去掉 /v1」的候选可用时的建议地址，由用户决定是否改用 */
  suggestedBaseUrl?: string;
  /** 运行时解析出的接口习惯（画像标识）：声明优先，否则按地址识别；认不出是 generic */
  profile?: string;
}

export interface ProviderPreset {
  key: string;
  label: string;
  baseUrl: string;
  name: string;
  /** 接口习惯（画像标识）；空 = 自动（没核实的厂商不猜，运行时按通用兼容处理） */
  profile: string;
}

/** 两个地址是否指向同一个根（只差尾随斜杠算相同） */
export function sameBaseUrl(a: string, b: string): boolean {
  return a.trim().replace(/\/+$/, '') === b.trim().replace(/\/+$/, '');
}

/** 厂商预设（地址均为各家 OpenAI 兼容的模型列表端点，2026-12-07 逐个核对过返回形态；
 *  OpenAI 本机网络不通未列入，走「自定义」）。Base URL 须自带版本路径，运行时不自动补。
 *  选了预设会落盘对应的接口习惯（profile）——各家对思考参数、历史思考回传、错误码的
 *  习惯不同，由运行时按它处理 */
export const PROVIDER_PRESETS: ProviderPreset[] = [
  { key: 'zhipu', label: '智谱开放平台', baseUrl: 'https://open.bigmodel.cn/api/paas/v4', name: '智谱开放平台', profile: 'zhipu' },
  { key: 'deepseek', label: 'DeepSeek', baseUrl: 'https://api.deepseek.com/v1', name: 'DeepSeek', profile: 'deepseek' },
  { key: 'qwen', label: '通义千问（阿里云百炼）', baseUrl: 'https://dashscope.aliyuncs.com/compatible-mode/v1', name: '通义千问', profile: 'qwen' },
  { key: 'kimi', label: 'Kimi（月之暗面）', baseUrl: 'https://api.moonshot.cn/v1', name: 'Kimi', profile: 'kimi' },
  { key: 'doubao', label: '豆包（火山方舟）', baseUrl: 'https://ark.cn-beijing.volces.com/api/v3', name: '豆包', profile: 'doubao' },
  // 文心千帆的思考参数口径未核实：不猜，留空 = 运行时按通用兼容处理
  { key: 'qianfan', label: '文心（百度千帆）', baseUrl: 'https://qianfan.baidubce.com/v2', name: '百度千帆', profile: '' },
  { key: 'siliconflow', label: 'SiliconFlow', baseUrl: 'https://api.siliconflow.cn/v1', name: 'SiliconFlow', profile: 'siliconflow' },
  { key: 'ollama', label: 'Ollama（本机）', baseUrl: 'http://localhost:11434/v1', name: 'Ollama', profile: 'ollama' },
  { key: 'custom', label: '自定义（OpenAI 兼容）', baseUrl: '', name: '', profile: '' },
];

/** 按 baseUrl 反推预设 key（编辑态回显用；不匹配 = custom） */
export function presetKeyOfBaseUrl(baseUrl: string): string {
  const hit = PROVIDER_PRESETS.find((p) => p.baseUrl && sameBaseUrl(baseUrl, p.baseUrl));
  return hit?.key ?? 'custom';
}

/** 「自动」在界面上的说法 */
export const AUTO_PROFILE_OPTION = { value: '', label: '自动（按地址识别）' };

/** 接口习惯的可选项（自定义地址用）。`id` 必须与运行时 bbrt-aigw `profile/` 注册表的
 *  画像标识一致——运行时对不认识的标识按「自动」处理；文案只在前端这一份 */
export interface ProfileOption {
  id: string;
  label: string;
}

export const PROFILE_OPTIONS: ProfileOption[] = [
  { id: 'zhipu', label: '智谱' },
  { id: 'deepseek', label: 'DeepSeek' },
  { id: 'qwen', label: '通义千问' },
  { id: 'kimi', label: 'Kimi' },
  { id: 'doubao', label: '豆包' },
  { id: 'siliconflow', label: '硅基流动' },
  { id: 'ollama', label: 'Ollama' },
  { id: 'vllm', label: 'vLLM（自托管）' },
  { id: 'openai', label: 'OpenAI 标准' },
];

/** 接口习惯的展示名：空 = 自动；认不出的标识原样显示 */
export function profileLabel(id: string | undefined): string {
  if (!id) return '自动';
  if (id === 'generic') return '通用兼容';
  return PROFILE_OPTIONS.find((p) => p.id === id)?.label ?? id;
}

/** Tauri WebView 注入标记（同 mcp.ts：无则本机链不可用） */
export function isModelProviderUiAvailable(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 壳侧条目的线路形态（snake_case；ai_provider_commands public_provider） */
interface WireProvider {
  id: string;
  name: string;
  base_url: string;
  models: Array<{ id: string; label?: string | null }>;
  has_key: boolean;
  key_hint: string;
  /** 旧壳不带这个字段 */
  profile?: string;
  updated_at: number;
}

/** 壳侧 snake_case 条目 → camelCase */
function fromWire(raw: WireProvider): ModelProvider {
  return {
    id: raw.id,
    name: raw.name,
    baseUrl: raw.base_url,
    profile: raw.profile ?? '',
    models: (raw.models ?? []).map((m) => ({ id: m.id, ...(m.label ? { label: m.label } : {}) })),
    hasKey: raw.has_key === true,
    keyHint: raw.key_hint ?? '',
    updatedAt: raw.updated_at ?? 0,
  };
}

/** 供应商清单与本地默认模型（密钥只回掩码）。未登录时壳回错——调用方按空清单降级 */
export async function fetchModelProviders(): Promise<ModelProviderRegistry> {
  if (!isModelProviderUiAvailable()) return { providers: [], defaultModel: null };
  const rep = await invoke<{ providers: WireProvider[]; default_model: string | null }>('ai_provider_list');
  return { providers: (rep.providers ?? []).map(fromWire), defaultModel: rep.default_model ?? null };
}

/** 新增/更新。返回保存后的条目（掩码形态）与当前默认模型 */
export async function saveModelProvider(input: ModelProviderInput): Promise<{ provider: ModelProvider; defaultModel: string | null }> {
  const rep = await invoke<{ provider: WireProvider; default_model: string | null }>('ai_provider_save', { provider: input });
  return { provider: fromWire(rep.provider), defaultModel: rep.default_model ?? null };
}

export async function deleteModelProvider(id: string): Promise<void> {
  await invoke('ai_provider_delete', { id });
}

/** 设本地默认模型（新建会话不带模型引用时用它；model = p:<供应商ID>:<模型>） */
export async function setDefaultModel(model: string): Promise<void> {
  await invoke('ai_provider_set_default', { model });
}

/** 清除已保存的密钥（保存时留空是「保持原值」，清空只能走这里） */
export async function clearModelProviderKey(id: string): Promise<void> {
  await invoke('ai_provider_clear_key', { id });
}

/** 测试连接：壳转发给运行时执行（与真实调用共用传输、证书与错误分类）。
 *  baseUrl 恒取表单现值；密钥优先用表单现填的值，没填则取 providerId 对应的已保存密钥。
 *  profile=表单里的接口习惯（空串 = 自动）；不传则壳用该供应商保存时的值 */
export async function probeModelProvider(baseUrl: string, apiKey?: string, providerId?: string, profile?: string): Promise<ProbeResult> {
  const rep = await invoke<{
    status: ProbeStatus;
    elapsed_ms: number;
    model_count?: number;
    models?: string[];
    error?: { reason: string; message: string };
    suggested_base_url?: string;
    profile?: string;
  }>('ai_provider_probe', { baseUrl, apiKey: apiKey || null, providerId: providerId ?? null, profile: profile ?? null });
  return {
    status: rep.status,
    elapsedMs: rep.elapsed_ms ?? 0,
    ...(rep.model_count !== undefined && rep.model_count !== null ? { modelCount: rep.model_count } : {}),
    ...(rep.models && rep.models.length > 0 ? { models: rep.models } : {}),
    ...(rep.error ? { error: rep.error } : {}),
    ...(rep.suggested_base_url ? { suggestedBaseUrl: rep.suggested_base_url } : {}),
    ...(rep.profile ? { profile: rep.profile } : {}),
  };
}

// ── 模型引用 ────────────────────────────────────────────────────────────────

/** 模型引用形态 p:<供应商ID>:<模型>（本地供应商 ID 为 uuid；模型段可含冒号） */
export function modelRefOf(providerId: string, modelId: string): string {
  return `p:${providerId}:${modelId}`;
}

/** 拆模型引用；不是引用形态返回 null */
export function parseModelRef(ref: string): { providerId: string; modelId: string } | null {
  const m = /^p:([A-Za-z0-9_-]{1,64}):(.+)$/.exec(ref);
  return m ? { providerId: m[1], modelId: m[2] } : null;
}

/** 壳命令失败的原因文本：Tauri invoke 对 Rust 回的 Err 以字符串 reject（校验提示、
 *  「供应商不存在」等都在里面），不能按 ApiError 兜底成一句笼统话 */
export function providerErrText(err: unknown, fallback: string): string {
  if (typeof err === 'string' && err.trim()) return err;
  if (err instanceof Error && err.message) return err.message;
  return fallback;
}
