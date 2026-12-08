/**
 * 本地常用模型 + 思考强度（2026-11-26 对话档位单档化；2026-12-06 随模型直连改口径）：
 * - 选择即记住——任何入口选模型/调思考强度都即时落盘 localStorage（偏好类，同 D36 模型
 *   上下文本机覆盖、右栏收起态的口径：本机持久、不落服务端）；新建会话默认沿用
 * - 模型取值两态：DEFAULT_MODEL_KEY='default'=本地默认模型（供应商页「设为默认模型」
 *   指定的那一个；默认变了它自动跟随）/ 'p:<供应商ID>:<模型>'=直达引用（指向本机
 *   供应商清单里的某个模型）。公司默认档（网关别名 bbc-default）随服务端网关退役
 * - 失效自愈：记住的直达引用不在本机供应商清单里时（供应商被删/模型移除）回退默认
 *   并改写偏好，不让新建会话带着死引用去撞 8013
 * - 清单单源在 agent store（providers）；本文件只做纯函数，不发请求
 * - 按用户分区（D40）：键名带 uid——各账号各记各的
 */

import { userScopedKey } from '../../../shared/utils/userStorage';
import { parseModelRef } from '../api/modelProviders';
import type { ModelProvider } from '../api/modelProviders';

export type ThinkLevel = 'low' | 'medium' | 'high';

/** 「默认」的选择值（不发直达引用，运行时按本地默认模型解析） */
export const DEFAULT_MODEL_KEY = 'default';

const STORE_KEY = 'bbc:agent:model-pref';
const THINK_LEVELS: readonly ThinkLevel[] = ['low', 'medium', 'high'];

export interface ModelPref {
  model: string;
  think: ThinkLevel;
}

const DEFAULT_PREF: ModelPref = { model: DEFAULT_MODEL_KEY, think: 'medium' };

/** 本机供应商清单（agent store 单源；各消费方从这里取） */
export type ModelProviders = ModelProvider[];

/** 直达引用形态判定 p:<供应商ID>:<模型>（本地供应商 ID 为 uuid） */
export function isModelRef(value: string): boolean {
  return parseModelRef(value) !== null;
}

export function readModelPref(): ModelPref {
  try {
    const raw = localStorage.getItem(userScopedKey(STORE_KEY));
    if (!raw) return DEFAULT_PREF;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object') return DEFAULT_PREF;
    const { model, think } = parsed as { model?: unknown; think?: unknown };
    return {
      model: typeof model === 'string' && (model === DEFAULT_MODEL_KEY || isModelRef(model)) ? model : DEFAULT_MODEL_KEY,
      think: THINK_LEVELS.includes(think as ThinkLevel) ? (think as ThinkLevel) : 'medium',
    };
  } catch {
    return DEFAULT_PREF; // localStorage 不可用/内容损坏：缺省值
  }
}

export function writeModelPref(pref: ModelPref): void {
  try {
    localStorage.setItem(userScopedKey(STORE_KEY), JSON.stringify(pref));
  } catch {
    /* 持久化失败静默——仅本次会话生效 */
  }
}

export interface ModelOption {
  value: string;
  label: string;
  /** 供应商名 */
  sub?: string;
}

export interface ModelOptionGroup {
  label: string;
  options: ModelOption[];
}

/** 清单里的某个引用对应的条目（不是引用/不在清单 → null） */
export function findModelProvider(providers: ModelProviders, ref: string): { provider: ModelProvider; modelId: string } | null {
  const parsed = parseModelRef(ref);
  if (!parsed) return null;
  const provider = providers.find((p) => p.id === parsed.providerId);
  return provider ? { provider, modelId: parsed.modelId } : null;
}

/** 模型的展示名：清单里有 label 用 label，否则用模型 ID；不在清单退回引用里的模型段 */
export function modelLabelOfRef(ref: string, providers?: ModelProviders): string {
  const hit = providers ? findModelProvider(providers, ref) : null;
  if (hit) return hit.provider.models.find((m) => m.id === hit.modelId)?.label || hit.modelId;
  return parseModelRef(ref)?.modelId ?? ref;
}

/** 选择值的展示名：「默认」→ 默认（带默认模型名，让用户知道它会用哪个）；直达引用 → 模型展示名 */
export function modelLabelOf(value: string, providers?: ModelProviders, defaultModel?: string | null): string {
  if (value === DEFAULT_MODEL_KEY) {
    return defaultModel && (!providers || modelRefListed(defaultModel, providers))
      ? `默认（${modelLabelOfRef(defaultModel, providers)}）`
      : '默认';
  }
  return modelLabelOfRef(value, providers);
}

/** 模型选项分组（ModelThinkPicker 面板与定时任务下拉共用同一份数据源）。
 *  「默认」是运行时按本地默认模型解析的那一档，与直接选默认模型本身是两个值：
 *  选「默认」的会话在用户之后改默认模型时自动跟随 */
export function buildModelGroups(providers: ModelProviders, defaultModel?: string | null): ModelOptionGroup[] {
  return [
    {
      label: '模型',
      options: [
        {
          value: DEFAULT_MODEL_KEY,
          label: '默认',
          sub:
            defaultModel && modelRefListed(defaultModel, providers)
              ? `${modelLabelOfRef(defaultModel, providers)} · ${findModelProvider(providers, defaultModel)?.provider.name ?? ''}`.trimEnd()
              : '尚未设置默认模型',
        },
      ],
    },
    {
      label: '我的供应商',
      options: providers.flatMap((p) =>
        p.models.map((m) => ({ value: `p:${p.id}:${m.id}`, label: m.label || m.id, sub: p.name })),
      ),
    },
  ];
}

/** 选择值是否仍可选（「默认」恒为 true；直达引用须在供应商清单内） */
export function modelRefListed(value: string, providers: ModelProviders): boolean {
  if (value === DEFAULT_MODEL_KEY) return true;
  return findModelProvider(providers, value) !== null;
}

/**
 * 常用模型是否已失效：记住的直达引用不在本机供应商清单里（换账号/供应商被删/
 * 模型移除）。清单未加载（undefined）时不做判断。调用方判真后经 store.setModelPref
 * 回退默认（顺带落盘）
 */
export function isModelPrefStale(current: string, providers: ModelProviders | undefined): boolean {
  if (current === DEFAULT_MODEL_KEY || !providers) return false;
  return !modelRefListed(current, providers);
}

/** 「默认」选择值在当前清单下能不能真的发出请求：须有默认模型且它仍在清单里 */
export function defaultModelResolvable(providers: ModelProviders | undefined, defaultModel: string | null | undefined): boolean {
  if (!providers || !defaultModel) return false;
  return modelRefListed(defaultModel, providers);
}

/**
 * 解析「跟随本地常用」时的实际模型：「默认」→ undefined（不发直达引用，运行时按
 * 本地默认模型解析）；直达引用 → 不在清单里视为失效，回退默认并落盘。
 * 返回 undefined = 默认档，字符串 = 直达引用。清单未加载时原样透传，不武断改写偏好
 */
export function resolveRememberedModel(current: string, providers: ModelProviders | undefined): string | undefined {
  if (current === DEFAULT_MODEL_KEY) return undefined;
  if (!providers) return current;
  if (modelRefListed(current, providers)) return current;
  // 失效：落盘回退（store 侧由调用方同步 modelPref）
  writeModelPref({ ...readModelPref(), model: DEFAULT_MODEL_KEY });
  return undefined;
}
