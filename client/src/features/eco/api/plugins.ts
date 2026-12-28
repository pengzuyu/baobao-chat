/**
 * 插件市场 API（D22 §3.2 / 批次 L2）：
 * 服务端（catalog 检索/详情/安装/下载/卸载/我的）+ 本地落盘链
 * （downloadBlob → fflate 解压 → 客户端复跑轻校验 → invoke plugin_write_files）。
 * 客户端轻校验=清单三目录名识别 + JSON 可解析 + name/version 与服务端对账
 * （防中间篡改的基本面）；完整组件校验在服务端发布时（Go 校验器）。
 * 装配（skills/MCP 生效）随 L3——本层只管安装态与文件。
 */

import { invoke } from '@tauri-apps/api/core';
import { unzipSync, strFromU8 } from 'fflate';
import { downloadBlob, http, postMultipart } from '../../../shared/api/http';

const USE_MOCK: boolean = import.meta.env.VITE_USE_MOCK === '1';

/** Tauri WebView 注入标记（无则落盘链不可用——web 预览仅市场浏览） */
export function isTauriAvailable(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// ---- 服务端 DTO（plugin.go 镜像）----

export interface PluginComponents {
  skills: number;
  mcpServers: number;
  commands: number;
  agents: number;
  hooks: boolean;
  /** 视图数（D45 §4：views 非空即算一类组件；旧服务端的快照不带） */
  ui?: number;
}

/** 视图落位（D45 §5）：nav=左栏主导航 → 内容区整页；dock=工作台右坞 tab */
export type PluginViewPlacement = 'nav' | 'dock';

/** 视图声明（D45 §4）。服务端清单快照与本机清单同形状；entry / iconDataUrl 只有本机清单带 */
export interface PluginUiView {
  id: string;
  title: string;
  placement: PluginViewPlacement;
  order: number;
  /** 只对 dock 视图有意义：安装后是否自动打开 tab */
  defaultVisible: boolean;
  /** 只对 nav 视图有意义：hidden=不主动上栏（仍可从「应用」面板与插件页打开） */
  nav: 'auto' | 'hidden';
  /** 包内入口相对路径（仅 plugin_list_local） */
  entry?: string;
  /** 视图图标（仅 plugin_list_local；读不到就省略） */
  iconDataUrl?: string;
}

/** 界面块（清单 `bbc.ui`）：视图清单 + 后端地址声明 + 上传体检 */
export interface PluginUi {
  views: PluginUiView[];
  hasApi?: boolean;
  apiBaseUrl?: string;
  apiAllowedPaths?: string[];
  apiScopes?: string[];
  /** 允许视图经宿主访问的 bbc 接口路径前缀 */
  bbcApiAllow?: string[];
  /** 上传体检：是否检出引用主题变量（只提示不拒绝） */
  usesThemeVars?: boolean;
  /** 上传体检：写死颜色的处数 */
  hardcodedColors?: number;
}

export interface PluginManifest {
  name: string;
  version: string;
  description: string;
  components: PluginComponents;
  risk?: string;
  category?: string;
  /** 人类可读显示名（bbc.displayName，中文允许；标题展示优先，缺省回落 name） */
  displayName?: string;
  netAllow?: string[];
  usesIdentity: boolean;
  /** D38：统一身份受众清单（x-bbc-auth 声明的 server url——安装确认页目的地语料） */
  authAudiences?: string[];
  configKeys?: string[];
  /** secret 型配置键（L4：客户端据此分流钥匙串） */
  configSecrets?: string[];
  /** D53 配置项声明完整形态：label/description/placeholder 是填报指引，
   *  required 决定「未填不许激活」；configKeys/configSecrets 是它的两列投影 */
  configDecls?: PluginConfigDecl[];
  /** 界面声明（D45 §4）：带视图的插件才有 */
  ui?: PluginUi;
  /** 客户端扩展块（bbc.ext，2026-12-24 透传口径）：kind → 任意 JSON 对象，语义由消费方解释 */
  ext?: Record<string, unknown>;
  /** D50 hooks 披露明细（壳 local_manifest 下发；仅本机已装/目录加载的清单带）：
   *  事件 × matcher × 命令原文——安装确认页/详情页逐条披露 */
  hooksList?: HookDisclosure[];
}

/** D53 配置项声明（清单 bbc.config[] 原样快照）：说明由插件作者在包里声明 */
export interface PluginConfigDecl {
  key: string;
  /** 字段标题（≤30 字）；缺省回落 key */
  label?: string;
  /** secret=密码框掩码，string=明文 */
  type?: 'secret' | 'string';
  /** 必填：未填不许激活（默认 false） */
  required?: boolean;
  /** 填报指引（≤200 字）：这一行是什么、去哪拿、什么格式 */
  description?: string;
  /** 输入框占位（≤60 字） */
  placeholder?: string;
}

/** D50 hooks 披露单条 */
export interface HookDisclosure {
  event: string;
  matcher: string;
  command: string;
  timeout: number;
  async: boolean;
}

export interface PluginEntry {
  id: string;
  plugin_id: string;
  name: string;
  description: string;
  category: string;
  policy: number; // 1 force 2 recommend 3 optional
  status: string;
  current_version: string;
  manifest?: PluginManifest;
  /** 说明全文（D39：仅 detail 口返回——列表不背长文；有才渲染「说明」区块） */
  readme?: string;
  /** 导航策略（D45 §5.2，按插件）：0 随清单 / 1 强制显示 / 2 禁止进导航；旧服务端不带 */
  nav_policy?: number;
  /** 当前是「从本地目录加载」的副本（仅本机清单合成的条目带） */
  devSource?: string;
  /** 当前装机人数（D39：每用户一行去重、卸载即减；个人插件不展示） */
  installs: number;
  /** 最近更新（D39） */
  updated_at: number;
  /** >0=个人插件归属（方案 A：仅本人与管理员可见；0=公共） */
  owner_user_id?: number;
  created_at: number;
  installed: boolean;
  version?: string;
  has_update: boolean;
  /** 平台内置插件（2026-12-27：随客户端升级自动更新，不可禁用/卸载；仅本机清单合成的条目带） */
  bundled?: boolean;
}

export interface PluginVersion {
  id: string;
  version: string;
  notes?: string;
  created_at: number;
}

export interface PluginInstallResp {
  plugin_id: string;
  version: string;
  download_url: string;
  /** 服务端对库内包体现算的 sha256（客户端下载后落盘前比对；旧服务端不带=跳过） */
  package_sha256?: string;
}

/** 安装前包审查摘要（解压后、落盘前交用户确认——展示的是实际包内容，不是作者自述） */
export interface PluginPackageSummary {
  name: string;
  version: string;
  /** 将在本机以子进程运行的 stdio MCP server（command/args 原文，占位未替换、不含用户配置真值） */
  stdioCommands: { name: string; command: string; args: string[] }[];
  /** HTTP MCP 目的地 */
  httpEndpoints: { name: string; url: string; usesIdentity: boolean }[];
  counts: { skills: number; commands: number; agents: number; mcpServers: number };
  /** 携带 hooks 文件（宿主暂不执行） */
  hasHooks: boolean;
  /** D50 hooks 披露明细（前端解包解析；与服务端快照 hooksList 同源语义） */
  hooksDisclosures: HookDisclosure[];
  /** 贡献的视图（D45 §5）：安装确认页列出「左栏：报销 / 右栏：我的待办」 */
  views: { id: string; title: string; placement: PluginViewPlacement }[];
  /** 页面出站的目的地（清单 ui.api.baseUrl）：页面将以你的身份访问 */
  apiBaseUrl: string;
}

export interface InstallLocalOptions {
  /** 服务端随 install 响应下发的包摘要；下载后比对 */
  expectedSha256?: string;
  /** 落盘前回调（用户审查确认）；抛出即中止安装、不写任何文件 */
  beforeWrite?: (summary: PluginPackageSummary) => Promise<void>;
}

/** 用户在落盘前确认时取消（调用方据此静默，不按安装失败提示） */
export class InstallCancelled extends Error {
  constructor() {
    super('已取消安装');
    this.name = 'InstallCancelled';
  }
}

/** 与服务端校验器同口径的包体上限（压缩前字节数 / 解压累计 / 条目数） */
const PLUGIN_MAX_PACKAGE_BYTES = 10 << 20;
const PLUGIN_MAX_TOTAL_BYTES = 64 << 20;
const PLUGIN_MAX_ENTRIES = 4000;
/** 带视图的包放宽一档（D45 §4：界面产物体积大）——按上限收，读完清单后不带视图的按旧上限补判 */
const PLUGIN_UI_MAX_PACKAGE_BYTES = 32 << 20;
const PLUGIN_UI_MAX_TOTAL_BYTES = 128 << 20;
const PLUGIN_UI_MAX_ENTRIES = 2000;

/** 包里是否带界面（清单 `bbc.ui`；字段形态看不清时按不带算——走严格的那一档上限） */
function manifestHasViews(manifest: Record<string, unknown>): boolean {
  const views = (manifest.bbc as { ui?: { views?: unknown } } | undefined)?.ui?.views;
  return Array.isArray(views) && views.length > 0;
}

async function sha256Hex(data: Uint8Array): Promise<string> {
  if (!globalThis.crypto?.subtle) {
    throw new Error('当前环境不支持 SHA-256 校验，无法验证插件包完整性');
  }
  // TS 侧 Uint8Array<ArrayBufferLike> 与 BufferSource 的 SAB 型别差异，运行时就是 ArrayBuffer 视图
  const digest = await globalThis.crypto.subtle.digest('SHA-256', data as BufferSource);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
}

/** 清单声明的组件目录（缺省约定目录；逃逸路径回默认——与壳/RT 同口径） */
function componentDir(manifest: Record<string, unknown>, key: string, fallback: string): string {
  const v = manifest[key];
  const p = typeof v === 'string' ? v.trim() : '';
  return p && !p.includes('..') && !p.includes('\\') && !p.startsWith('/') ? p : fallback;
}

const joinRel = (base: string, rel: string) => `${base}${base ? '/' : ''}${rel.replace(/^\.\//, '')}`;

/** 包内 MCP 定义：.mcp.json 优先，缺省回落清单 mcpServers（string 路径/内联对象双形态） */
function readMcpDoc(
  files: Record<string, Uint8Array>,
  base: string,
  manifest: Record<string, unknown>,
): { mcpServers?: Record<string, Record<string, unknown>> } | null {
  const mcpFile = files[joinRel(base, '.mcp.json')];
  if (mcpFile) {
    try {
      return JSON.parse(strFromU8(mcpFile)) as { mcpServers?: Record<string, Record<string, unknown>> };
    } catch {
      return null;
    }
  }
  const inline = manifest.mcpServers;
  if (typeof inline === 'string') {
    const f = files[joinRel(base, inline)];
    if (!f) return null;
    try {
      return JSON.parse(strFromU8(f)) as { mcpServers?: Record<string, Record<string, unknown>> };
    } catch {
      return null;
    }
  }
  if (inline && typeof inline === 'object') {
    return { mcpServers: inline as Record<string, Record<string, unknown>> };
  }
  return null;
}

/** 解压产物 → 审查摘要（只读包内事实，不做放行判定） */
/** D50 hooks 披露解析（包内 hooks.json → 事件×matcher×命令；结构非法 → []。
 *  与 Runtime parse_for_disclosure / 壳 disclose_hooks_local 语义同源） */
function parseHookDisclosures(text: string): HookDisclosure[] {
  if (!text.trim()) return [];
  try {
    const root = JSON.parse(text) as {
      hooks?: Record<string, { matcher?: string; hooks?: { type?: string; command?: string; timeout?: number; async?: boolean }[] }[]>;
    };
    const events = ['SessionStart', 'UserPromptSubmit', 'PreToolUse', 'PostToolUse', 'Notification', 'Stop', 'SessionEnd', 'SubagentStop', 'PreCompact', 'PostCompact', 'Interrupt'];
    const out: HookDisclosure[] = [];
    for (const [event, groups] of Object.entries(root.hooks ?? {})) {
      if (!events.includes(event)) return [];
      for (const group of groups ?? []) {
        const matcher = group.matcher ?? '';
        for (const entry of group.hooks ?? []) {
          if (entry.type !== 'command' || !entry.command?.trim()) return [];
          out.push({
            event,
            matcher,
            command: entry.command,
            timeout: entry.timeout ?? 60,
            async: entry.async ?? false,
          });
        }
      }
    }
    return out;
  } catch {
    return [];
  }
}

function summarizePackage(
  manifest: Record<string, unknown>,
  files: Record<string, Uint8Array>,
  base: string,
): PluginPackageSummary {
  const names = Object.keys(files);
  const under = (dir: string, suffix: string, maxDepth: number) =>
    names.filter((n) => {
      const prefix = joinRel(base, dir) + '/';
      if (!n.startsWith(prefix) || !n.endsWith(suffix)) return false;
      const depth = n.slice(prefix.length).split('/').length - 1;
      return depth <= maxDepth;
    }).length;
  const counts = {
    skills: under(componentDir(manifest, 'skills', 'skills'), 'SKILL.md', 1),
    commands: under(componentDir(manifest, 'commands', 'commands'), '.md', 0),
    agents: under(componentDir(manifest, 'agents', 'agents'), '.md', 0),
    mcpServers: 0,
  };
  const stdioCommands: PluginPackageSummary['stdioCommands'] = [];
  const httpEndpoints: PluginPackageSummary['httpEndpoints'] = [];
  const servers = readMcpDoc(files, base, manifest)?.mcpServers ?? {};
  counts.mcpServers = Object.keys(servers).length;
  for (const [name, def] of Object.entries(servers)) {
    const headersText = JSON.stringify(def.headers ?? {});
    const usesIdentity = def['x-bbc-auth'] != null || headersText.includes('${BBC_USER_TOKEN}');
    if (typeof def.command === 'string') {
      stdioCommands.push({
        name,
        command: def.command,
        args: Array.isArray(def.args) ? def.args.filter((a): a is string => typeof a === 'string') : [],
      });
    } else if (typeof def.url === 'string') {
      httpEndpoints.push({ name, url: def.url, usesIdentity });
    }
  }
  const hooksRel = typeof manifest.hooks === 'string' ? manifest.hooks : 'hooks/hooks.json';
  const hooksDisclosures = parseHookDisclosures(
    new TextDecoder().decode(files[joinRel(base, hooksRel)] ?? new Uint8Array()),
  );
  const ui = (manifest.bbc as { ui?: { views?: unknown; api?: { baseUrl?: unknown } } } | undefined)?.ui;
  const viewList = Array.isArray(ui?.views) ? (ui?.views as Record<string, unknown>[]) : [];
  return {
    name: String(manifest.name ?? ''),
    version: String(manifest.version ?? ''),
    stdioCommands,
    httpEndpoints,
    counts,
    hasHooks: !!files[joinRel(base, hooksRel)],
    hooksDisclosures,
    views: viewList.map((v) => ({
      id: String(v?.id ?? ''),
      title: String(v?.title ?? ''),
      placement: v?.placement === 'dock' ? 'dock' : 'nav',
    })),
    apiBaseUrl: typeof ui?.api?.baseUrl === 'string' ? ui.api.baseUrl : '',
  };
}

// ---- 插件斜杠命令（D22 §2/L5：commands/*.md，工作台输入框 / 渲染）----

export interface PluginCommand {
  pluginId: string;
  name: string;
  description: string;
  /** 提示词模板（$ARGUMENTS=全部参数拼接、$1..$9=位置参数） */
  template: string;
}

/** 命令表（空表=无插件命令，功能零成本；失败降级空） */
export async function fetchPluginCommands(): Promise<PluginCommand[]> {
  if (!isTauriAvailable()) return [];
  try {
    const list = await invoke<PluginCommand[]>('plugin_commands_list');
    return list ?? [];
  } catch {
    return [];
  }
}

/** `/name a b` → 模板渲染（$ARGUMENTS="a b"、$1=a、$2=b；未引用的占位符保留） */
export function renderCommand(cmd: PluginCommand, args: string[]): string {
  let out = cmd.template;
  const all = args.join(' ');
  out = out.replaceAll('$ARGUMENTS', all);
  args.slice(0, 9).forEach((a, i) => {
    out = out.replaceAll(`$${i + 1}`, a);
  });
  return out.trim();
}

/** MCP 认证方式（2026-12-27）：HTTP MCP 的认证只有「用什么值传 token」这一件事 */
export type McpAuthMode = 'identity' | 'header' | 'none';

/** 某个 HTTP MCP 的有效认证态（壳 plugin_local_state 下发）：用户选择优先，
 *  未选择则按作者声明/旧开关推导；custom=true 表示用户显式选过 */
export interface PluginMcpAuth {
  mode: McpAuthMode;
  /** 自定义请求头名字（mode=header，默认 Authorization） */
  headerName?: string;
  /** 值来源键：secrets.env 里的键名（mode=header） */
  envKey?: string;
  /** config=用已有配置项，literal=直接填（存 secrets.env 自动键） */
  valueFrom?: 'config' | 'literal';
  custom?: boolean;
}

/** 插件 MCP server 概览 */
export interface PluginMcpServer {
  name: string;
  kind: 'stdio' | 'http';
  url: string | null;
  /** 作者已声明统一身份（x-bbc-auth/headers 占位）——仅作默认值参考 */
  authDeclared?: boolean;
  /** 有效认证态（HTTP；stdio 恒 none） */
  auth?: PluginMcpAuth;
  command?: string | null;
  args?: string[];
  /** ${CONFIG:key} 按目的地分组（stdio env→环境变量、其余→其他配置项） */
  configEnv?: string[];
  configHeaders?: string[];
  configOther?: string[];
}

// ---- 本地态（壳 plugin_local_state 镜像）----

export interface PluginLocalState {
  enabled: boolean;
  activeVersion: string;
  versions: string[];
  config: Record<string, string>;
  /** 平台内置插件（2026-12-27）：抽屉据此禁用启用开关、文案改「随客户端升级」 */
  bundled?: boolean;
  /** 配置项自动发现（2026-11-25）：mcp 定义实际引用的 ${CONFIG:key}（headers 引用=secret） */
  discoveredConfigKeys?: { key: string; secret: boolean }[];
  /** MCP server 概览（配置页逐 server 配置认证 + stdio 命令审查）；auth=有效认证态 */
  mcpServers?: PluginMcpServer[];
  /** D53 配置声明与必填状态（配置弹窗渲染 + 启用门禁提示） */
  configDecls?: PluginConfigDecl[];
  configRequired?: string[];
  /** 必填但还没填的键（非空=不许激活；前端用 configDecls 查 label 显示） */
  configMissing?: string[];
  /** ready=已启用 / config_missing=装完在等必填配置 / disabled=用户手动关的 */
  activationState?: 'ready' | 'config_missing' | 'disabled';
}

// ---- 本机已装清单（已安装页对账：服务端安装记录 ∪ 本机安装目录）----

/** 本机安装目录概览条目（壳 plugin_list_local 镜像；manifest/readme 与服务端 DTO 同形状） */
export interface LocalPlugin {
  pluginId: string;
  enabled: boolean;
  activeVersion: string;
  versions: string[];
  manifest: PluginManifest;
  readme?: string;
  /** 「从本地目录加载」的来源目录（D45 §6.5）：有值=当前用的是这个目录而不是已装副本 */
  devSource?: string;
  /** 平台内置插件（bundled_plugins.rs 对账安装；不可禁用/卸载，随客户端升级自动更新） */
  bundled?: boolean;
  /** 配置状态（2026-12-27 卡片直出）：契约键总数与 secrets.env 已填数 */
  configTotal?: number;
  configSet?: number;
  /** D53：必填声明与缺失项（configMissing 点名缺哪几项，非空=未激活） */
  configDecls?: PluginConfigDecl[];
  configRequired?: string[];
  configMissing?: string[];
  configOptionalTotal?: number;
  configOptionalSet?: number;
  activationState?: 'ready' | 'config_missing' | 'disabled';
}

// ---- 服务端调用 ----

export interface CatalogQuery {
  q?: string;
  category?: string;
  component?: '' | 'tool' | 'skill' | 'command' | 'agent' | 'app' | (string & {});
}

export async function fetchPluginCatalog(query: CatalogQuery = {}): Promise<PluginEntry[]> {
  if (USE_MOCK) {
    await delay(200);
    return [
      {
        id: '1', plugin_id: 'deploy-helper', name: 'deploy-helper', description: '发布助手（mock）：技能+工具+专家一包',
        category: 'devops', policy: 2, status: 'published', current_version: '1.2.0', created_at: Date.now(),
        manifest: { name: 'deploy-helper', version: '1.2.0', description: '', components: { skills: 1, mcpServers: 2, commands: 1, agents: 1, hooks: false }, category: 'devops', usesIdentity: true, configKeys: ['gitlab_token'] },
        installs: 12, updated_at: Date.now(),
        installed: false, has_update: false,
      },
      {
        id: '2', plugin_id: 'kb-boost', name: 'kb-boost', description: '知识库增强技能（mock）',
        category: 'kb', policy: 3, status: 'published', current_version: '0.3.0', created_at: Date.now(),
        manifest: { name: 'kb-boost', version: '0.3.0', description: '', components: { skills: 2, mcpServers: 0, commands: 0, agents: 0, hooks: false }, usesIdentity: false },
        installs: 3, updated_at: Date.now() - 86400_000 * 6,
        installed: true, version: '0.2.0', has_update: true,
      },
    ];
  }
  const params = new URLSearchParams();
  if (query.q) params.set('q', query.q);
  if (query.category) params.set('category', query.category);
  if (query.component) params.set('component', query.component);
  const qs = params.toString();
  const data = await http.get<{ items: PluginEntry[] }>(`/eco/plugins/catalog${qs ? `?${qs}` : ''}`);
  return data.items ?? [];
}

export async function fetchPluginDetail(pluginId: string): Promise<{ plugin: PluginEntry; versions: PluginVersion[] }> {
  if (USE_MOCK) {
    await delay(150);
    const base = (await fetchPluginCatalog()).find((p) => p.plugin_id === pluginId)
      ?? (await fetchPluginCatalog())[0];
    // D39 mock：detail 口补 readme（远程图片演示占位效果）
    return {
      plugin: {
        ...base,
        readme: [
          `# ${base.name}`,
          '',
          `${base.description}。`,
          '',
          '## 功能',
          '',
          '- 发版清单自动生成（技能）',
          '- GitLab 流水线状态查询（工具）',
          '- ![示意图](https://example.com/preview.png)（远程图片已屏蔽）',
          '',
          '## 配置',
          '',
          '安装后在详情页填 `gitlab_token`（secret，存系统钥匙串）。',
        ].join('\n'),
      },
      versions: [{ id: '1', version: '1.2.0', notes: '首版', created_at: Date.now() }],
    };
  }
  return http.get<{ plugin: PluginEntry; versions: PluginVersion[] }>(`/eco/plugins/${encodeURIComponent(pluginId)}`);
}

export async function installOnServer(pluginId: string, version?: string): Promise<PluginInstallResp> {
  if (USE_MOCK) {
    await delay(150);
    return { plugin_id: pluginId, version: version ?? '1.2.0', download_url: '' };
  }
  return http.post<PluginInstallResp>(`/eco/plugins/${encodeURIComponent(pluginId)}/install`, { version });
}

/** 个人上传（方案 A：draft 即仅本人可见可装；管理员审核 publish 后进公共市场） */
export async function uploadMyPlugin(file: File, notes: string): Promise<PluginEntry> {
  if (USE_MOCK) {
    await delay(300);
    return {
      id: '99', plugin_id: file.name.replace(/\.zip$/, ''), name: file.name.replace(/\.zip$/, ''),
      description: notes || '（个人上传 mock）', category: '', policy: 3, status: 'draft',
      current_version: '0.1.0', created_at: Date.now(), installs: 0, updated_at: Date.now(),
      installed: false, has_update: false, owner_user_id: 1,
    };
  }
  const fd = new FormData();
  fd.append('package', file);
  if (notes) fd.append('notes', notes);
  return postMultipart<PluginEntry>('/eco/plugins', fd);
}

export async function uninstallOnServer(pluginId: string): Promise<void> {
  if (USE_MOCK) {
    await delay(120);
    return;
  }
  await http.delete(`/eco/plugins/${encodeURIComponent(pluginId)}/install`);
}

export async function fetchMyPlugins(): Promise<PluginEntry[]> {
  if (USE_MOCK) {
    await delay(150);
    const all = await fetchPluginCatalog();
    return all.filter((p) => p.installed);
  }
  const data = await http.get<{ items: PluginEntry[] }>('/eco/plugins/mine');
  return data.items ?? [];
}

/**
 * 可更新插件数（Agent 二级导航「插件」红点，2026-12-22）：与插件页卡片同一判定——
 * 服务端 has_update（已装版本 ≠ 在售最新版，仅 published 条目为真）∪ 本机对账
 * （本机 activeVersion ≠ 服务端当前版：升级落盘失败/换台机器跑旧版，服务端已记成新版）。
 * 只数 published：下架的点了服务端也拒，不算可更新
 */
export async function countPluginUpdates(): Promise<number> {
  const mine = await fetchMyPlugins();
  if (!isTauriAvailable()) return mine.filter((p) => p.has_update).length;
  const local = await fetchLocalPlugins();
  const activeById = new Map(local.map((p) => [p.pluginId, p.activeVersion]));
  // 平台内置插件不参与市场更新对账（版本跟客户端走，市场上架同 id 也不出红点）
  const bundledIds = new Set(local.filter((p) => p.bundled).map((p) => p.pluginId));
  return mine.filter((p) => {
    if (bundledIds.has(p.plugin_id)) return false;
    if (p.status !== 'published') return false;
    // 与插件页卡片同一口径：服务端 has_update 即算（本机没目录的卡片给的是「更新」钮）；
    // 本机对账只对装在本机的条目做——没目录的没有 activeVersion 可比，那是「装到本机」不是「更新」
    const active = activeById.get(p.plugin_id);
    if (p.has_update) return true;
    return active !== undefined && active !== p.current_version;
  }).length;
}

// ---- 安装全链（服务端 install → 下载 → 解压 → 复跑校验 → 壳落盘）----

/** 清单识别（三目录名，兼容顶层单目录；服务端 Go 校验器同口径的轻量子集） */
function findManifest(files: Record<string, Uint8Array>): { base: string; manifest: Record<string, unknown> } | null {
  for (const dir of ['.bbc-plugin', '.claude-plugin', '.zcode-plugin']) {
    const direct = `${dir}/plugin.json`;
    if (files[direct]) {
      try {
        return { base: '', manifest: JSON.parse(strFromU8(files[direct])) as Record<string, unknown> };
      } catch {
        return null;
      }
    }
    for (const path of Object.keys(files)) {
      const parts = path.split('/');
      if (parts.length === 3 && parts[1] === dir && parts[2] === 'plugin.json') {
        try {
          return { base: parts[0], manifest: JSON.parse(strFromU8(files[path])) as Record<string, unknown> };
        } catch {
          return null;
        }
      }
    }
  }
  return null;
}

function toB64(bytes: Uint8Array): string {
  let bin = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(bin);
}

/**
 * 安装/更新到本地（D22 §5.2）：
 * 下载 → 解压 → 清单复跑校验（存在+可解析+name/version 对账）→ 壳分批写入。
 * 落盘成功即激活该版（plugin_write_files 全量成功才切 activeVersion）。
 */
export async function installLocal(
  pluginId: string,
  version: string,
  downloadUrl: string,
  opts: InstallLocalOptions = {},
): Promise<{ activated?: boolean; configMissing?: string[] }> {
  if (!isTauriAvailable()) {
    throw new Error('插件安装需要桌面端（当前为 Web 预览环境）');
  }
  if (!downloadUrl && !USE_MOCK) {
    throw new Error('下载地址缺失');
  }
  // download_url 服务端自带 /api/v1 前缀，而 downloadBlob 内部会拼 API_BASE
  // （已含 /api/v1）——双拼 404，剥掉前缀走相对路径
  const rel = downloadUrl.startsWith('/api/v1/') ? downloadUrl.slice(7) : downloadUrl;
  const blob = await downloadBlob(rel);
  const buf = new Uint8Array(await blob.arrayBuffer());
  // 先按放宽后的上限收（带界面的包可到 32MB），解压读完清单后再按是否带视图补判旧上限
  if (buf.length > PLUGIN_UI_MAX_PACKAGE_BYTES) {
    throw new Error(`插件包超限（>${PLUGIN_UI_MAX_PACKAGE_BYTES >> 20}MB）`);
  }
  // 完整性：与服务端 install 响应摘要比对（内网 http 部署下传输层无保护，而插件
  // 携带可执行 command）；旧服务端不带摘要=跳过
  if (opts.expectedSha256) {
    const actual = await sha256Hex(buf);
    if (actual !== opts.expectedSha256.toLowerCase()) {
      throw new Error('插件包完整性校验失败（SHA-256 不匹配）——请重试；持续失败请联系管理员');
    }
  }
  const files = unzipSync(buf);
  const found = findManifest(files);
  if (!found) {
    throw new Error('插件包无效：未找到 plugin.json 或解析失败');
  }
  // 包体上限分档（D45 §4，与服务端校验器同口径）：取值看包内清单而非服务端快照
  const hasViews = manifestHasViews(found.manifest);
  const maxPackage = hasViews ? PLUGIN_UI_MAX_PACKAGE_BYTES : PLUGIN_MAX_PACKAGE_BYTES;
  const maxTotal = hasViews ? PLUGIN_UI_MAX_TOTAL_BYTES : PLUGIN_MAX_TOTAL_BYTES;
  if (buf.length > maxPackage) {
    throw new Error(`插件包超限（>${maxPackage >> 20}MB）`);
  }
  // 解压上限与服务端校验器同口径（纵深防御；unzipSync 全解压后才检查——挡的是
  // 超量内容继续进 IPC/落盘，瞬时内存由包体上限与服务端两道上限兜）
  let unpacked = 0;
  let uiCount = 0;
  for (const [rawPath, bytes] of Object.entries(files)) {
    unpacked += bytes.length;
    if (unpacked > maxTotal) {
      throw new Error(`插件包解压总量超限（>${maxTotal >> 20}MB）`);
    }
    const p = found.base && rawPath.startsWith(`${found.base}/`) ? rawPath.slice(found.base.length + 1) : rawPath;
    if (p.startsWith('ui/')) uiCount += 1;
  }
  if (Object.keys(files).length > PLUGIN_MAX_ENTRIES) {
    throw new Error(`插件包文件数超限（>${PLUGIN_MAX_ENTRIES}）`);
  }
  if (uiCount > PLUGIN_UI_MAX_ENTRIES) {
    throw new Error(`插件包界面文件数超限（>${PLUGIN_UI_MAX_ENTRIES}）`);
  }
  const name = String(found.manifest.name ?? '');
  const ver = String(found.manifest.version ?? '');
  if (name !== pluginId || ver !== version) {
    throw new Error(`插件包对账失败：包内 ${name}@${ver} ≠ 请求 ${pluginId}@${version}`);
  }
  // D38 复跑安全校验（与 Go 发布校验器同口径——防中间篡改/旧服务端漏网）：
  // url 只许打包写死（禁任何变量）；stdio 不可声明 x-bbc-auth
  for (const [p, bytes] of Object.entries(files)) {
    if (!p.endsWith('.mcp.json')) continue;
    try {
      const doc = JSON.parse(strFromU8(bytes)) as { mcpServers?: Record<string, { command?: string; url?: string; 'x-bbc-auth'?: unknown }> };
      for (const [sn, srv] of Object.entries(doc.mcpServers ?? {})) {
        if (srv.url?.includes('${')) {
          throw new Error(`插件包被拒（D38）：MCP server ${sn} url 禁止引用变量（只许打包写死）`);
        }
        if (srv.command && srv['x-bbc-auth']) {
          throw new Error(`插件包被拒（D38）：MCP server ${sn} 为 stdio 形态不可声明 x-bbc-auth`);
        }
      }
    } catch (e) {
      if (e instanceof Error && e.message.startsWith('插件包被拒')) throw e;
      // .mcp.json 非法 JSON 由服务端发布校验负责——复跑跳过（轻校验不重复报错形态）
    }
  }
  // 组装传输清单（剥离顶层目录前缀；目录条目 unzipSync 已不含——只出文件）
  const payload = Object.entries(files)
    .filter(([p]) => !p.endsWith('/'))
    .map(([p, bytes]) => ({
      path: found.base && p.startsWith(`${found.base}/`) ? p.slice(found.base.length + 1) : p,
      contentB64: toB64(bytes),
    }));
  // 落盘前审查（解压校验都过、文件还没写）：把包内事实交给调用方弹确认
  if (opts.beforeWrite) {
    await opts.beforeWrite(summarizePackage(found.manifest, files, found.base));
  }
  // 分批传输（单批 ≤256 条且 base64 后 ≤8MB，防 IPC 载荷过大；中间批 finalize=false
  // 只写文件，末批 finalize=true 才切 activeVersion——中途失败旧版不受影响）。
  // 带界面的包单文件可到 16MB，一条就是一批，所以同时看条数与字节数
  const BATCH_ENTRIES = 256;
  const BATCH_BYTES = 8 << 20;
  const write = (list: { path: string; contentB64: string }[], finalize: boolean) =>
    invoke<{ activated?: boolean; configMissing?: string[] }>('plugin_write_files', {
      pluginId, version, files: list, finalize, withUi: hasViews,
    });
  let batch: { path: string; contentB64: string }[] = [];
  let batchBytes = 0;
  for (let i = 0; i < payload.length; i++) {
    const item = payload[i];
    const isLast = i + 1 === payload.length;
    if (batch.length > 0 && (batch.length >= BATCH_ENTRIES || batchBytes + item.contentB64.length > BATCH_BYTES)) {
      await write(batch, false);
      batch = [];
      batchBytes = 0;
    }
    batch.push(item);
    batchBytes += item.contentB64.length;
    if (isLast) return await write(batch, true);
  }
  return { activated: true };
}

/** 一键安装（服务端记态 + 本地落盘）；opts 透传 installLocal（摘要校验 + 落盘前审查） */
export async function installPlugin(
  pluginId: string,
  version?: string,
  opts: Pick<InstallLocalOptions, 'beforeWrite'> = {},
): Promise<{ activated?: boolean; configMissing?: string[] }> {
  const resp = await installOnServer(pluginId, version);
  return await installLocal(resp.plugin_id, resp.version, resp.download_url, {
    expectedSha256: resp.package_sha256,
    beforeWrite: opts.beforeWrite,
  });
}

/**
 * 卸载（服务端记态 + 删本地目录；keepConfig 默认保留用户配置 D22 §5.2）。
 * serverRecorded=false=「仅本机」条目：服务端本就无安装记录（卸载接口对不存在的
 * 插件回「插件不存在」），只删本机
 */
export async function uninstallPlugin(
  pluginId: string,
  keepConfig = true,
  serverRecorded = true,
): Promise<void> {
  if (isTauriAvailable()) {
    await invoke('plugin_remove_local', { pluginId, keepConfig });
  }
  if (serverRecorded) await uninstallOnServer(pluginId);
}

// ---- 插件 MCP 连通性探测（2026-12-31）----

/** 单个 server 的探测结果（壳 plugin_mcp_probe） */
export interface PluginMcpProbeServer {
  name: string;
  ok: boolean;
  /** 成功时发现的工具数 */
  tools: number;
  error: string | null;
  /** 401/403 类：需先在该服务完成统一身份登录（SSO） */
  authRequired: boolean;
  hint: string;
  /** authRequired 时从服务地址推出的登录入口（scheme://host:port/） */
  loginUrl: string | null;
}

/**
 * 探测该插件当前装配的 MCP server 连通性（只观测，不改连接/装配）。
 * 安装/启用后与详情抽屉用：失败带真实原因与可行动指引（如需先 SSO 登录）。
 */
export async function probePluginMcp(pluginId: string): Promise<PluginMcpProbeServer[]> {
  if (!isTauriAvailable()) return [];
  const r = await invoke<{ servers?: PluginMcpProbeServer[] }>('plugin_mcp_probe', { pluginId });
  return r?.servers ?? [];
}

// ---- 本地态（壳 command 包装）----

/** D50 hooks 设置面：单条 hook 的枚举项（id 与 Runtime 推导同源） */
export interface HookListItem {
  id: string;
  /** user / plugin:<id>@<version> */
  source: string;
  event: string;
  matcher: string;
  command: string;
  timeout: number;
  async: boolean;
  statusMessage?: string;
}

/** hooks_list 回执：条目 + 启停真值（disabled 名单 + 总开关） */
export interface HooksListResult {
  disableAllHooks: boolean;
  disabled: string[];
  items: HookListItem[];
  /** 用户级配置文件绝对路径（「打开配置文件」入口） */
  hooksPath: string;
}

/** D50：枚举全部 hooks（用户级 + 启用中的插件），带启停状态 */
export async function hooksList(): Promise<HooksListResult> {
  if (!isTauriAvailable()) {
    return { disableAllHooks: false, disabled: [], items: [], hooksPath: '' };
  }
  return invoke<HooksListResult>('hooks_list');
}

/** D50：改写用户级 disabled 名单（全量替换；Runtime 侧 id 为准） */
export async function hooksSetDisabled(disabled: string[]): Promise<void> {
  if (!isTauriAvailable()) return;
  await invoke('hooks_set_disabled', { disabled });
}

export async function fetchLocalState(pluginId: string): Promise<PluginLocalState | null> {
  if (!isTauriAvailable()) return null;
  const state = await invoke<PluginLocalState | null>('plugin_local_state', { pluginId });
  return state;
}

export async function setPluginEnabled(pluginId: string, enabled: boolean): Promise<void> {
  if (!isTauriAvailable()) throw new Error('需要桌面端');
  await invoke('plugin_set_enabled', { pluginId, enabled });
}

/**
 * 本机已装插件（严格版）：调用失败就抛。视图注册表用——它要分得清「一个都没装」与
 * 「清单没取到」，后者不能当成前者去清右坞的打开记录
 */
export async function fetchLocalPluginsStrict(): Promise<LocalPlugin[]> {
  if (!isTauriAvailable()) return [];
  const list = await invoke<LocalPlugin[]>('plugin_list_local');
  return list ?? [];
}

/**
 * 本机已装插件：Agent 实际装配到的工具面只认本机安装目录，服务端安装记录经
 * 数据重置/换账号可能缺失——已安装页据本清单补出「仅本机」条目。
 * web 预览/调用失败降级空
 */
export async function fetchLocalPlugins(): Promise<LocalPlugin[]> {
  try {
    return await fetchLocalPluginsStrict();
  } catch {
    return [];
  }
}

/** 「仅本机」条目 → PluginEntry（字段取本机清单；服务端无记录故无装机数/更新时间） */
export function localToEntry(lp: LocalPlugin): PluginEntry {
  return {
    id: '',
    plugin_id: lp.pluginId,
    name: lp.manifest.displayName || lp.manifest.name || lp.pluginId,
    description: lp.manifest.description,
    category: lp.manifest.category ?? '',
    policy: 3,
    status: 'local',
    current_version: lp.activeVersion,
    manifest: lp.manifest,
    readme: lp.readme,
    installs: 0,
    updated_at: 0,
    created_at: 0,
    installed: true,
    version: lp.activeVersion,
    has_update: false,
    devSource: lp.devSource,
    bundled: lp.bundled,
  };
}

/** 写配置 + MCP 认证选择（认证是显式选择：每个 HTTP server 必须给出 mode） */
export async function writePluginConfig(
  pluginId: string,
  values: Record<string, string>,
  mcpAuth?: Record<string, PluginMcpAuth>,
): Promise<{ autoEnabled?: string[] }> {
  if (!isTauriAvailable()) throw new Error('需要桌面端');
  // 声明键值统一合并写用户级 secrets.env（2026-12-27 收敛：CONFIG/SECRET 同池）；
  // 返回 autoEnabled=因必填填齐而被自动启用的插件（D53）
  return invoke('plugin_write_config', { pluginId, values, mcpAuth });
}

// ---- 插件视图（D45）----

/** 导航策略（按插件）：0 随清单 / 1 强制显示 / 2 禁止进导航 */
export const NAV_AS_DECLARED = 0;
export const NAV_FORCED = 1;
export const NAV_BANNED = 2;

/** 当前用户已装插件的导航策略（服务端只回非默认值的；离线或失败由调用方按「随清单」降级） */
export async function fetchNavPolicies(): Promise<Record<string, number>> {
  if (USE_MOCK) return {};
  const data = await http.get<{ policies: Record<string, number> }>('/eco/plugins/nav-policy');
  return data?.policies ?? {};
}

/** 管理面：设置某插件的导航策略（需要 admin 权限；服务端守卫） */
export async function updatePluginNavPolicy(pluginId: string, policy: number): Promise<void> {
  await http.patch(`/admin/eco/plugins/${encodeURIComponent(pluginId)}/nav`, { policy });
}

/**
 * 页面出站请求（D45 §6.7，target=plugin）：由壳转发到清单 `ui.api.baseUrl`，页面拿不到票。
 * 错误形如 `ECODE: 说明`（EREQUEST / ENOAUTH / EUNREACH / ETIMEOUT / ETOOLARGE / EBUSY / EUNINSTALLED / EDISABLED）。
 */
export interface PluginHttpRequest {
  pluginId: string;
  method: string;
  /** 相对清单 baseUrl 的路径（含 query） */
  path: string;
  headers?: Record<string, string>;
  /** 文本体原样；二进制用 bodyB64（两者都给时以 body 为准） */
  body?: string;
  bodyB64?: string;
}

export interface PluginHttpResponse {
  status: number;
  headers: Record<string, string>;
  body: string;
  /** true=body 是 base64（二进制响应体） */
  bodyBase64: boolean;
}

export async function pluginHttpRequest(req: PluginHttpRequest): Promise<PluginHttpResponse> {
  const out = await invoke<PluginHttpResponse>('plugin_http_request', { req });
  return out;
}

/**
 * 「从本地目录加载」（D45 §6.5）：把一个本地目录当作清单与 ui/ 的来源，免打包调试。
 * 同一插件 id 的已装副本被它遮蔽（版本号记 dev）；只在这一模式放行环回后端地址。
 */
export async function devMountPlugin(dir: string): Promise<LocalPlugin> {
  if (!isTauriAvailable()) throw new Error('需要桌面端');
  return invoke<LocalPlugin>('plugin_dev_mount', { dir });
}

/** 结束「从本地目录加载」：回到已装副本（若有） */
export async function devUnmountPlugin(pluginId: string): Promise<void> {
  if (!isTauriAvailable()) throw new Error('需要桌面端');
  await invoke('plugin_dev_unmount', { pluginId });
}

/**
 * 监听本机插件变化（壳在装 / 卸 / 启禁 / 开发挂载成功后发 `plugin://changed`）。
 * 返回取消监听函数；纯浏览器形态恒不触发
 */
export async function listenPluginChanged(
  onEvent: (payload: { pluginId?: string; kind?: string }) => void,
): Promise<() => void> {
  if (!isTauriAvailable()) return () => undefined;
  const { listen } = await import('@tauri-apps/api/event');
  return listen<{ pluginId?: string; kind?: string }>('plugin://changed', (e) => onEvent(e.payload ?? {}));
}
