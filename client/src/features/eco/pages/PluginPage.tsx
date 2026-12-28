/**
 * 插件页（D22 §4 / 批次 L2）：市场（检索/筛选/安装/更新）+ 已安装（启禁/卸载）
 * + 详情抽屉（组件清单/权限声明/版本线——配置不进详情：卡片直出状态+专门对话框）。
 * 技能=单组件插件，本页为技能市场超集（SkillTab 已删并入；旧 /eco/skills 接口保留）。
 * 装配生效（skills 注入/MCP 工具面）随 L3——安装后提示重启会话兜底。
 * 插件视图（D45，2026-12-08）：带界面的插件——徽章「界面」、筛选「带界面」、安装确认的视图区
 * （各落在哪 + 页面出站的目的地）、详情「视图」清单、「从本地目录加载」（调试入口）。
 * D26-O3：eco- / bbc-plugin- 前缀自研结构退役——tabs→Tabs、卡片→Card、上传→Upload
 * （beforeUpload return false + 受控 fileList）、plugin-drawer→Drawer、
 * window.confirm×2→Modal.confirm（危险卸载 danger 红钮）。
 */

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import {
  Alert, Badge, Card, Checkbox, Drawer, Flex, Input, List, Modal, message, Select, Space, Spin, Switch, Tabs, Tag, Typography, Upload,
} from 'antd';
import type { UploadFile } from 'antd';
import { 
  Bot,
  CheckCircle2,
  Download,
  FolderOpen,
  LayoutGrid,
  Package,
  Puzzle,
  RefreshCw,
  Search,
  Settings2,
  ShieldAlert,
  Sparkles,
  Terminal,
  Trash2,
  Upload as UploadIcon,
  Volume2,
  Webhook,
  Wrench,
 } from 'lucide-react';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';
import { PluginConfigModal } from '../PluginConfigModal';
import { useLocation, useNavigate } from 'react-router-dom';
import { Button } from '../../../shared/ui/Button';
import { Empty } from '../../../shared/ui/Empty';
import { SkeletonList } from '../../../shared/ui/Skeleton';
import { MarkdownText } from '../../../shared/components/MarkdownText';
import {
  fetchLocalPlugins, fetchLocalState, fetchMyPlugins, fetchPluginCatalog, fetchPluginDetail,
  devMountPlugin, devUnmountPlugin, InstallCancelled, installPlugin, isTauriAvailable, localToEntry, probePluginMcp, setPluginEnabled,
  uninstallOnServer, uninstallPlugin, uploadMyPlugin,
  type CatalogQuery, type LocalPlugin, type PluginEntry, type PluginLocalState, type PluginMcpProbeServer, type PluginMcpServer, type PluginPackageSummary, type PluginVersion,
} from '../api/plugins';
import { AgentSubNav } from '../../agent/components/AgentSubNav';
import { pathsToFiles } from '../../../shared/attachments';
import { useFileDrop } from '../../../shared/attachments/hooks';
import { useAgentStore } from '../../agent/store/agent';
import { ViewIcon } from '../ui/ViewIcon';
import { pluginViewPath } from '../ui/types';
import { qk } from '../../../shared/api/keys';

/** 桌面端才有本机安装目录；web 预览不做对账（否则已装的全被误标本机未装） */
const DESKTOP = isTauriAvailable();

const CATEGORIES = ['', 'devops', 'kb', 'im', 'office', 'other'];
const COMPONENTS: { value: NonNullable<CatalogQuery['component']>; label: string }[] = [
  { value: '', label: '全部组件' },
  { value: 'tool', label: '带工具' },
  { value: 'skill', label: '带技能' },
  { value: 'command', label: '带命令' },
  { value: 'agent', label: '带专家' },
  { value: 'app', label: '带界面' },
  { value: 'voice', label: '语音包' },
];

const POLICY_META: Record<number, { label: string; color: string }> = {
  1: { label: '企业已推', color: 'green' },
  2: { label: '推荐', color: 'gold' },
  3: { label: '', color: '' },
};

/** D39：最近更新（YYYY-MM-DD，本地时区） */
function fmtDate(ms: number): string {
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

/** MCP 认证方式摘要（抽屉只读展示；选择在配置弹窗里按 server 做） */
function authModeText(sv: PluginMcpServer): string {
  const a = sv.auth ?? { mode: 'none' as const };
  if (a.mode === 'identity') return '使用 BaobaoChat 身份（自动注入平台票据）';
  if (a.mode === 'header') return `自定义请求头 ${a.headerName || 'Authorization'} ← ${a.envKey || '（未选）'}`;
  return '不需要认证';
}

function componentBadges(e: PluginEntry): { label: string; icon: typeof Wrench; title?: string }[] {
  const out: { label: string; icon: typeof Wrench; title?: string }[] = [];
  const c = e.manifest?.components;
  if (!c) return out;
  if (c.mcpServers > 0) out.push({ label: `工具×${c.mcpServers}`, icon: Wrench });
  if (c.skills > 0) out.push({ label: `技能×${c.skills}`, icon: Sparkles });
  if (c.commands > 0) out.push({ label: `命令×${c.commands}`, icon: Terminal });
  if (c.agents > 0) out.push({ label: `专家×${c.agents}`, icon: Bot });
  // 视图数（D45 §4）：views 非空即算一类组件
  if (c.ui) out.push({ label: `界面×${c.ui}`, icon: LayoutGrid, title: '带界面：安装后左栏 / 工作台右坞出现视图' });
  // 宿主没有 hooks 执行器：包内 hooks 文件只做 JSON 校验、不会运行——如实标注
  if (c.hooks) out.push({ label: 'hooks（暂不生效）', icon: Puzzle, title: '包内携带 hooks 文件，但当前宿主不支持执行 hooks' });
  // 客户端扩展块（bbc.ext，2026-12-24 透传口径）：认识的 kind 出徽标，不认识的原样计数
  const ext = e.manifest?.ext as Record<string, unknown> | undefined;
  if (ext?.voice) out.push({ label: '语音包', icon: Volume2, title: '安装后可在 设置→通知 里选用' });
  return out;
}

/** 组件徽标行：固定单行（放不下就裁掉——完整清单在详情抽屉）。
 *  卡片尺寸定死（2026-12-15 报修「排版参差不齐」），徽标数量不能再影响行高 */
function BadgeTags({ e }: { e: PluginEntry }) {
  const badges = componentBadges(e);
  return (
    <Space size={4} style={{ marginTop: 4, minHeight: 22, display: 'flex', flexWrap: 'nowrap', overflow: 'hidden' }}>
      {badges.map((b) => (
        <Tag key={b.label} icon={<b.icon size={11} aria-hidden />} title={b.title} style={{ flexShrink: 0 }}>
          {b.label}
        </Tag>
      ))}
    </Space>
  );
}

/** 组件一行（安装确认/成功提示共用） */
function componentLine(s: PluginPackageSummary): string {
  const parts: string[] = [];
  if (s.counts.skills > 0) parts.push(`技能×${s.counts.skills}`);
  if (s.counts.mcpServers > 0) parts.push(`工具×${s.counts.mcpServers}`);
  if (s.counts.commands > 0) parts.push(`命令×${s.counts.commands}`);
  if (s.counts.agents > 0) parts.push(`专家×${s.counts.agents}`);
  if (s.views.length) parts.push(`界面×${s.views.length}`);
  return parts.join(' · ') || '无组件';
}

/**
 * 落盘前审查确认（始终弹）：展示的是解压后的包内事实——stdio 命令取包内原文，
 * 身份/网络声明取服务端清单快照。此前确认弹窗只在作者自述 usesIdentity/netAllow
 * 时才弹，纯 stdio 插件点「安装」直接装；而 netAllow 由作者自填，等于确认的
 * 触发条件由插件作者控制。取消=reject(InstallCancelled)，不写任何文件
 */
function confirmInstall(e: PluginEntry, s: PluginPackageSummary): Promise<void> {
  return new Promise((resolve, reject) => {
    const audiences = e.manifest?.authAudiences ?? [];
    const net = e.manifest?.netAllow?.length ? e.manifest.netAllow.join('、') : '';
    const usesIdentity = !!e.manifest?.usesIdentity || s.httpEndpoints.some((h) => h.usesIdentity);
    Modal.confirm({
      title: `${e.installed ? '更新' : '安装'} ${e.name}？`,
      width: 560,
      content: (
        <div>
          <div>
            {s.name} v{s.version}：{componentLine(s)}
          </div>
          {s.stdioCommands.length ? (
            <div style={{ marginTop: 8 }}>
              <ShieldAlert size={13} aria-hidden /> 该插件将在本机以子进程运行以下命令（与你当前的系统用户同权限）：
              <ul style={{ margin: '4px 0 0 0', paddingInlineStart: 18 }}>
                {s.stdioCommands.map((c) => (
                  <li key={c.name}>
                    <Typography.Text code>{[c.command, ...c.args].join(' ')}</Typography.Text>
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {s.httpEndpoints.length ? (
            <div style={{ marginTop: 8 }}>
              将访问网络目的地：
              <ul style={{ margin: '4px 0 0 0', paddingInlineStart: 18 }}>
                {s.httpEndpoints.map((h) => (
                  <li key={h.name}>
                    <Typography.Text code>{h.url}</Typography.Text>
                    {h.usesIdentity ? '（以你的身份调用）' : ''}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {/* D45 §10.1：带界面 → 说清隔离边界与各视图落在哪 */}
          {s.views.length ? (
            <div style={{ marginTop: 8 }}>
              界面在隔离环境里运行，拿不到你的登录凭证。贡献的视图：
              <ul style={{ margin: '4px 0 0 0', paddingInlineStart: 18 }}>
                {s.views.map((v) => (
                  <li key={v.id}>
                    {v.placement === 'nav' ? '左栏' : '工作台右坞'}：{v.title}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {s.apiBaseUrl ? (
            <div style={{ marginTop: 8 }}>
              ⚠️ 页面将以你的身份访问：<Typography.Text code>{s.apiBaseUrl}</Typography.Text>
              <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
                请求由你的电脑直接发出，凭证由宿主自动附加，页面本身拿不到
              </Typography.Text>
            </div>
          ) : null}
          {usesIdentity ? (
            <div style={{ marginTop: 8 }}>
              ⚠️ 该插件将以你的身份调用系统（自动注入登录凭证）
              {audiences.length ? <span>；目的地：{audiences.join('、')}</span> : null}
            </div>
          ) : null}
          {net ? <div style={{ marginTop: 8 }}>{net}</div> : null}
          {/* D50 hooks 披露（§4）：安装后将在回合生命周期上执行的命令逐条列出 */}
          {s.hooksDisclosures.length ? (
            <div style={{ marginTop: 8 }}>
              <Webhook size={13} aria-hidden /> 该插件将在 Agent 回合生命周期上执行以下命令（hook）：
              <ul style={{ margin: '4px 0 0 0', paddingInlineStart: 18 }}>
                {s.hooksDisclosures.map((h, i) => (
                  <li key={`${h.event}-${i}`}>
                    {h.event}
                    {h.matcher ? <Tag style={{ marginInlineStart: 6 }}>{h.matcher}</Tag> : null}
                    {h.async ? <Tag style={{ marginInlineStart: 6 }}>异步</Tag> : null}
                    ：<Typography.Text code>{h.command}</Typography.Text>
                  </li>
                ))}
              </ul>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                安装后可在 设置 → 通用 → Agent Hooks 里逐条停用。
              </Typography.Text>
            </div>
          ) : null}
        </div>
      ),
      okText: '确认安装',
      cancelText: '取消',
      onOk: () => resolve(),
      onCancel: () => reject(new InstallCancelled()),
    });
  });
}

/** 成功提示按包内事实说生效时机（此前固定写「进行中会话下轮生效」，对技能不成立） */
function installDoneMessage(e: PluginEntry, s: PluginPackageSummary | null, wasInstalled: boolean): string {
  const parts: string[] = [];
  if (s?.counts.mcpServers) parts.push('工具已装配，下一轮对话可用（服务未连通的会单独提示）');
  if (s?.counts.skills) parts.push('技能目录已刷新，进行中的会话下一步即可见');
  if (s?.counts.commands) parts.push('斜杠命令重新进入工作台后可用');
  if (s?.views.length) parts.push('视图已可用（左栏 / 工作台右坞）');
  return `${e.name} ${wasInstalled ? '已更新' : '已安装'}（${parts.join('；') || '即时生效'}）`;
}

export function PluginPage() {
  const [tab, setTab] = useState<'market' | 'installed'>('market');
  const [q, setQ] = useState('');
  const [category, setCategory] = useState('');
  const [component, setComponent] = useState<NonNullable<CatalogQuery['component']>>('');
  const [entries, setEntries] = useState<PluginEntry[] | null>(null);
  const [error, setError] = useState('');
  const [busyId, setBusyId] = useState<string | null>(null);
  // 个人上传（方案 A）：选 zip + 备注 → POST multipart → 刷新列表
  const [uploadOpen, setUploadOpen] = useState(false);
  const [uploadFile, setUploadFile] = useState<File | null>(null);
  const [uploadNotes, setUploadNotes] = useState('');
  const [uploading, setUploading] = useState(false);
  const [notice, setNotice] = useState('');
  // 桌面端整窗拖拽（上传弹窗打开期间生效；HTML5 onDrop 在 Tauri 下不触发，
  // 原生拖拽只给路径，经 pathsToFiles 读回 File 走与点击相同的分支）
  const dragOver = useFileDrop(uploadOpen, (paths) => {
    void pathsToFiles(paths)
      .then((files) => {
        const zip = files.find((f) => /\.zip$/i.test(f.name));
        if (zip) setUploadFile(zip);
        else void message.warning('插件包须为 .zip 文件');
      })
      .catch((e) => void message.error(e instanceof Error ? e.message : String(e)));
  });
  // 详情抽屉
  const [detail, setDetail] = useState<{ plugin: PluginEntry; versions: PluginVersion[] } | null>(null);
  const [local, setLocal] = useState<PluginLocalState | null>(null);
  // 装完/启用后的 MCP 连通性告警（未连通的 server，带原因与登录入口）
  const [mcpProbe, setMcpProbe] = useState<{ pluginId: string; name: string; servers: PluginMcpProbeServer[] } | null>(null);
  // 详情抽屉内的 MCP 连通性探测态（逐 server 状态 + 重试）
  const [detailProbe, setDetailProbe] = useState<{ pluginId: string; loading: boolean; servers: PluginMcpProbeServer[]; error?: string } | null>(null);
  // 本机安装目录全量（对账用；local 是抽屉当前这一个）
  const [localPlugins, setLocalPlugins] = useState<LocalPlugin[]>([]);
  // 服务端安装记录是否加载成功（失败时无从判断某条是否「仅本机」，不贴标签）
  const [serverOk, setServerOk] = useState(true);
  // 通用配置页（弹窗）：卡片「配置」直达（状态卡片直出，配置不进详情抽屉）
  const [configModalFor, setConfigModalFor] = useState<PluginEntry | null>(null);
  const searchTimer = useRef<number | null>(null);
  const queryClient = useQueryClient();

  // 装完/启用后探测该插件 MCP 连通性：有未连通的就出页顶告警（带原因与 SSO 登录入口）；
  // 全连通/无 MCP 则清告警。只观测不阻断安装
  const probeMcp = useCallback((pluginId: string, pluginName: string) => {
    void probePluginMcp(pluginId)
      .then((servers) => {
        const failed = servers.filter((s) => !s.ok);
        setMcpProbe(failed.length ? { pluginId, name: pluginName, servers: failed } : null);
      })
      .catch(() => undefined);
  }, []);

  // 详情抽屉：逐 server 探测状态（含已连通）；loading 态给抽屉显示
  const runDetailProbe = useCallback((pluginId: string) => {
    setDetailProbe({ pluginId, loading: true, servers: [] });
    void probePluginMcp(pluginId)
      .then((servers) => {
        setDetailProbe((prev) =>
          prev && prev.pluginId === pluginId ? { pluginId, loading: false, servers } : prev,
        );
      })
      .catch((e) => {
        setDetailProbe((prev) =>
          prev && prev.pluginId === pluginId
            ? {
                pluginId,
                loading: false,
                servers: [],
                error: e instanceof Error ? e.message : String(e),
              }
            : prev,
        );
      });
  }, []);

  // keepMsg：调用方刚 setNotice 的场景（上传成功）跳过清空——reload 同步
  // setNotice('') 会在渲染前把提示吃掉（2026-11-25 真机反馈修复）
  const reload = useCallback((opts?: { keepMsg?: boolean }) => {
    setError('');
    if (!opts?.keepMsg) setNotice('');
    const query: CatalogQuery = {};
    if (q.trim()) query.q = q.trim();
    if (category) query.category = category;
    if (component) query.component = component;
    const fetcher = tab === 'installed' ? fetchMyPlugins() : fetchPluginCatalog(query);
    fetcher
      .then((list) => {
        setServerOk(true);
        setEntries(list);
      })
      .catch((e) => {
        setServerOk(false);
        setEntries([]);
        setError(`插件目录加载失败（${e instanceof Error ? e.message : '网络错误'}）`);
      });
    // 本机安装目录独立拉取（对账用）：自降级空不拒——服务端列表失败时本机
    // 已装的仍可见可管，错误语义照旧由上面的主列表决定
    void fetchLocalPlugins().then(setLocalPlugins);
    // 二级导航「插件」红点与这里的安装记录同源：写操作后随 reload 一起失效重算
    void queryClient.invalidateQueries({ queryKey: qk.eco.pluginUpdates });
  }, [q, category, component, tab, queryClient]);
  useEffect(reload, [reload]);

  // 详情打开时拉本地态（启禁开关对照 + 配置草稿回填；有 MCP 的同时探连通性）
  useEffect(() => {
    if (!detail) {
      setDetailProbe(null);
      return;
    }
    const pid = detail.plugin.plugin_id;
    fetchLocalState(pid)
      .then((s) => {
        setLocal(s);
        if (s?.activeVersion && (s.mcpServers ?? []).length) runDetailProbe(pid);
      })
      .catch(() => setLocal(null));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [detail]);

  // 本机对账：服务端安装记录与本机安装目录各是一份真相——Agent 装配只认本机
  // （壳 assemble_mcp_servers），服务端记录经数据重置/换账号可能缺失
  const localById = useMemo(
    () => new Map(localPlugins.map((p) => [p.pluginId, p] as const)),
    [localPlugins],
  );
  const serverIds = useMemo(() => new Set(entries?.map((e) => e.plugin_id)), [entries]);
  /** 服务端安装记录里查无此条：详情/卸载只走本机（无详情口；卸载接口回「插件不存在」） */
  const serverKnown = (pluginId: string) => serverIds.has(pluginId);
  /** 「仅本机」标签：已安装页、服务端记录加载成功却查无此条（对 Agent 生效，但此前页面不可见）；
      平台内置插件不算（有自己的「平台内置」标签，不走仅本机语义） */
  const isLocalOnly = (pluginId: string) => tab === 'installed' && serverOk && !serverKnown(pluginId) && !localById.get(pluginId)?.bundled;
  // 已安装页=服务端记录 ∪ 本机目录：「仅本机」补卡片（可见、可禁用、可卸载）
  // 更新判定并入本机对账：服务端 has_update 只看它记的安装版本，而记录在本地落盘
  // **之前**写（installPlugin 先 installOnServer 后 installLocal）——升级落盘失败、
  // 或换台机器跑旧版，服务端都记成新版 → has_update=false、本机仍是旧版 →「更新」
  // 按钮消失卡死在旧版。本机 activeVersion ≠ 服务端当前版即显示更新（仅对可装的
  // published 条目——下架的点了服务端也拒）
  const reconcile = useCallback(
    (e: PluginEntry): PluginEntry => {
      const lp = localById.get(e.plugin_id);
      // 「从本地目录加载」的副本版本段恒为 dev，不拿它跟服务端版本比；
      // 平台内置插件版本跟客户端走，不参与市场版本对账
    if (!lp || lp.devSource || lp.bundled || !e.current_version || e.status === 'delisted' || e.status === 'local') return e;
      return lp.activeVersion !== e.current_version && !e.has_update ? { ...e, has_update: true } : e;
    },
    [localById],
  );
  const shown = useMemo(() => {
    if (!entries) return null;
    if (tab !== 'installed') return entries.map(reconcile);
    const known = new Set(entries.map((e) => e.plugin_id));
    return [...entries, ...localPlugins.filter((p) => !known.has(p.pluginId)).map(localToEntry)].map(reconcile);
  }, [entries, localPlugins, tab, reconcile]);
  /** 已安装页签计数（2026-12-22）：常显不挑页签——服务端安装记录 ∪ 本机目录 ∪「本机未装」 */
  const installedCount = useMemo(
    () => new Set([...(entries ?? []).filter((e) => e.installed).map((e) => e.plugin_id), ...localPlugins.map((p) => p.pluginId)]).size,
    [entries, localPlugins],
  );
  // 抽屉当前插件在本机确有安装（activeVersion 空=卸载保留配置的骨架目录）
  const localInstalled = !!local?.activeVersion;

  const doInstall = (e: PluginEntry) => {
    setBusyId(e.plugin_id);
    setNotice('');
    // 审查在解压校验之后、落盘之前（confirmInstall 展示包内事实）；摘要留到成功提示用
    let summarySeen: PluginPackageSummary | null = null;
    const wasInstalled = !!e.installed;
    return installPlugin(e.plugin_id, e.installed && e.has_update ? e.current_version : undefined, {
      beforeWrite: (summary) => {
        summarySeen = summary;
        return confirmInstall(e, summary);
      },
    })
      .then((rep) => {
        setNotice(installDoneMessage(e, summarySeen, wasInstalled));
        reload();
        // D53：必填配置未填→未激活（工具不会进 agent 工具面）——
        // 直接弹配置框，省一次「装完没反应」的困惑
        if (rep?.activated === false) {
          setConfigModalFor(e);
        } else {
          // 2026-12-31：MCP 当下连不上（如 phebs 要先 SSO 登录）→ 页顶明确提示
          probeMcp(e.plugin_id, e.name);
        }
      })
      .catch((err) => {
        if (err instanceof InstallCancelled) {
          // 用户取消：不按失败提示。服务端安装记录在 installOnServer 里已先写——
          // 首次安装的取消要撤回，否则留下「已安装但本机未装」的怪条目；此前已装
          // 旧版的不动（记录本就存在）。撤回失败（如 force 拒卸载）忽略，下次 reload 对账
          if (!wasInstalled) {
            void uninstallOnServer(e.plugin_id)
              .catch(() => undefined)
              .finally(() => reload());
          }
          return;
        }
        setError(`安装失败：${err instanceof Error ? err.message : '未知错误'}`);
      })
      .finally(() => setBusyId(null));
  };

  const doUpload = () => {
    if (!uploadFile) return;
    setUploading(true);
    void uploadMyPlugin(uploadFile, uploadNotes.trim())
      .then((dto) => {
        setNotice(`已上传 ${dto.plugin_id}（个人区仅自己可见可装；进公共市场需管理员审核发布）`);
        setUploadOpen(false);
        setUploadFile(null);
        setUploadNotes('');
        reload({ keepMsg: true });
      })
      .catch((err) => setError(`上传失败：${err instanceof Error ? err.message : '未知错误'}`))
      .finally(() => setUploading(false));
  };

  /** 「从本地目录加载」（D45 §6.5）：调试入口——挂载后弹确认（写明视图与目的地），取消即撤销挂载 */
  const doDevMount = () => {
    void (async () => {
      const picked = await openDirectory({ directory: true, multiple: false, title: '选择插件目录（含 .bbc-plugin/plugin.json）' });
      if (!picked || Array.isArray(picked)) return;
      const lp = await devMountPlugin(picked);
      const ui = lp.manifest.ui;
      const views = ui?.views ?? [];
      Modal.confirm({
        title: `从本地目录加载 ${lp.manifest.displayName || lp.manifest.name}？`,
        width: 560,
        content: (
          <div>
            <div>
              来源目录：<Typography.Text code>{picked}</Typography.Text>
            </div>
            <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
              改完文件后重新进入视图即生效。同一插件 id 的已装副本被它遮蔽，结束加载后恢复
            </Typography.Text>
            {views.length ? (
              <div style={{ marginTop: 8 }}>
                视图：
                <ul style={{ margin: '4px 0 0 0', paddingInlineStart: 18 }}>
                  {views.map((v) => (
                    <li key={v.id}>
                      {v.placement === 'nav' ? '左栏' : '工作台右坞'}：{v.title}
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}
            {ui?.apiBaseUrl ? (
              <div style={{ marginTop: 8 }}>
                ⚠️ 页面将以你的身份访问：<Typography.Text code>{ui.apiBaseUrl}</Typography.Text>
                <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
                  只有这一模式放行本机地址（127.0.0.1 等）——上传的插件会拒
                </Typography.Text>
              </div>
            ) : null}
          </div>
        ),
        okText: '使用',
        cancelText: '取消',
        onOk: () => {
          setNotice(`已从本地目录加载 ${lp.pluginId}（视图即时可用）`);
          reload({ keepMsg: true });
        },
        onCancel: () => {
          void devUnmountPlugin(lp.pluginId)
            .catch(() => undefined)
            .finally(() => reload());
        },
      });
    })().catch((err) => setError(`加载失败：${err instanceof Error ? err.message : '未知错误'}`));
  };

  /** 结束本地目录加载（回到已装副本；没装就从列表消失） */
  const doDevUnmount = (pluginId: string) => {
    void devUnmountPlugin(pluginId)
      .then(() => {
        setDetail(null);
        setNotice('已结束本地目录加载');
        reload({ keepMsg: true });
      })
      .catch((err) => setError(`操作失败：${err instanceof Error ? err.message : '未知错误'}`));
  };

  // 详情直达（D45）：左栏右键「插件详情」/ 右坞工具条 / 视图占位页带 state.openPlugin 过来。
  // 等列表取到再开抽屉——openDetail 要用本机对账结果；用过即清，免得下次进页面又弹
  const location = useLocation();
  const navigate = useNavigate();
  const openPluginId = (location.state as { openPlugin?: string } | null)?.openPlugin;
  const openedFor = useRef<string | null>(null);
  useEffect(() => {
    if (!openPluginId || openedFor.current === openPluginId || shown === null) return;
    openedFor.current = openPluginId;
    navigate(location.pathname, { replace: true, state: null });
    const e = shown.find((x) => x.plugin_id === openPluginId);
    if (e) {
      openDetail(e);
      return;
    }
    const lp = localById.get(openPluginId);
    if (lp) {
      openDetail(localToEntry(lp));
      return;
    }
    // 市场页带着筛选、列表里没有它：直接取详情
    void fetchPluginDetail(openPluginId).then(setDetail).catch(() => undefined);
  }, [openPluginId, shown]);

  const doUninstall = (e: PluginEntry) => {
    // force 策略服务端拒绝卸载（plugin.go），而 uninstallPlugin 先删本地再调服务端——
    // 此前 force 插件点卸载会本地已删、服务端报错，落成「本机未装」。入口先拦
    if (e.policy === 1) {
      void message.warning('企业已推送的插件不可卸载——请联系管理员调整策略');
      return;
    }
    let purge = false;
    Modal.confirm({
      title: `卸载 ${e.name}？`,
      width: 480,
      content: (
        <div>
          <div>本地文件将移除，能力即时失效。</div>
          <Checkbox
            defaultChecked={false}
            onChange={(ev) => {
              purge = ev.target.checked;
            }}
            style={{ marginTop: 8 }}
          >
            同时清除已保存的配置与凭证（不勾选则重装时沿用）
          </Checkbox>
        </div>
      ),
      okText: '卸载',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: () =>
        uninstallPlugin(e.plugin_id, !purge, serverKnown(e.plugin_id))
          .then(() => {
            setNotice(`${e.name} 已卸载${purge ? '（配置与凭证已清除）' : ''}`);
            reload();
          })
          .catch((err) => setError(`卸载失败：${err instanceof Error ? err.message : '未知错误'}`)),
    });
  };

  const doToggle = (e: PluginEntry, enabled: boolean) => {
    setBusyId(e.plugin_id);
    void setPluginEnabled(e.plugin_id, enabled)
      .then(() => {
        setLocal((prev) => (prev ? { ...prev, enabled } : prev));
        setNotice(`${e.name} 已${enabled ? '启用' : '禁用'}（即时生效）`);
        if (enabled) probeMcp(e.plugin_id, e.name);
        else setMcpProbe((p) => (p?.pluginId === e.plugin_id ? null : p));
      })
      .catch((err) => setError(`操作失败：${err instanceof Error ? err.message : '未知错误'}`))
      .finally(() => setBusyId(null));
  };

  const openDetail = (e: PluginEntry) => {
    setDetail(null);
    // 服务端无记录也就无详情口——本机清单 + 版本目录即详情
    const lp = localById.get(e.plugin_id);
    if (lp && !serverKnown(e.plugin_id)) {
      setDetail({
        plugin: e,
        versions: lp.versions.map((version) => ({ id: version, version, created_at: 0 })),
      });
      return;
    }
    void fetchPluginDetail(e.plugin_id)
      .then(setDetail)
      .catch((err) => setError(`详情加载失败：${err instanceof Error ? err.message : '未知错误'}`));
  };

  const handleSearch = (value: string) => {
    if (searchTimer.current) window.clearTimeout(searchTimer.current);
    searchTimer.current = window.setTimeout(() => setQ(value), 300);
  };


  // 本机以子进程运行的 stdio server（原始定义；用户据此审查插件在本机跑什么）
  const stdioServers = useMemo(
    () => (local?.mcpServers ?? []).filter((sv) => sv.kind === 'stdio' && !!sv.command),
    [local],
  );

  // 详情「视图」清单：已装的取本机清单（带图标，可直接打开）；没装的取服务端快照（只展示）
  const detailLocal = detail ? localById.get(detail.plugin.plugin_id) : undefined;
  const localUi = detailLocal?.activeVersion ? detailLocal.manifest.ui : undefined;
  const detailViews = localUi?.views ?? detail?.plugin.manifest?.ui?.views ?? [];

  return (
    /* Agent 域三页签常驻（2026-11-25 真机反馈：插件页此前无 SubNav 回不去工作台）；
       页内自滚动（2026-11-23 真机）：外壳不再滚动，内容在自己的容器里滚 */
    <div
      data-testid="bbc-plugin"
      style={{ height: '100%', display: 'flex', flexDirection: 'column', minWidth: 0 }}
    >
      <AgentSubNav />
      <div style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: '16px 20px' }}>
      <Flex align="center" gap={8} style={{ marginBottom: 8 }} wrap>
        <Puzzle size={16} />
        <Typography.Title level={5} style={{ margin: 0 }}>
          插件
        </Typography.Title>
        <Typography.Text type="secondary">
          安装即得 Agent 新能力：工具 / 命令 / 专家即时生效，技能随新会话
        </Typography.Text>
      </Flex>

      <Tabs
        activeKey={tab}
        onChange={(k) => setTab(k as 'market' | 'installed')}
        items={[
          {
            key: 'market',
            label: (
              <Space size={4}>
                <Package size={14} /> 市场
              </Space>
            ),
          },
          {
            key: 'installed',
            label: (
              <Space size={4}>
                <CheckCircle2 size={14} /> 已安装
                {installedCount > 0 ? <Badge count={installedCount} size="small" style={{ boxShadow: 'none' }} /> : null}
              </Space>
            ),
          },
        ]}
      />

      {tab === 'market' ? (
        <Flex gap={8} wrap style={{ marginBottom: 12 }}>
          <Input
            allowClear
            prefix={<Search size={14} />}
            placeholder="搜索名称 / 描述（支持拼音待接入）"
            onChange={(e) => handleSearch(e.target.value)}
            aria-label="搜索插件"
            style={{ width: 220 }}
          />
          <Select
            style={{ width: 130 }}
            value={category}
            onChange={setCategory}
            aria-label="分类"
            options={CATEGORIES.map((c) => ({ value: c, label: c === '' ? '全部分类' : c }))}
          />
          <Select<NonNullable<CatalogQuery['component']>>
            style={{ width: 130 }}
            value={component}
            onChange={(v) => setComponent(v)}
            aria-label="组件类型"
            options={COMPONENTS.map((c) => ({ value: c.value, label: c.label }))}
          />
          <Button variant="secondary" onClick={() => setUploadOpen(true)} data-testid="bbc-plugin-upload">
            <UploadIcon size={12} /> 上传插件
          </Button>
          {DESKTOP ? (
            <Button
              variant="text"
              onClick={doDevMount}
              title="调试插件界面：选一个本地目录作为清单与界面的来源，免打包，改完即看"
              data-testid="bbc-plugin-dev-mount"
            >
              <FolderOpen size={12} /> 从本地目录加载
            </Button>
          ) : null}
        </Flex>
      ) : null}

      <Modal
        open={uploadOpen}
        onCancel={() => !uploading && setUploadOpen(false)}
        title="上传个人插件（zip ≤10MB，带界面 ≤32MB）"
        footer={
          <Space size={8}>
            <Button variant="secondary" disabled={uploading} onClick={() => setUploadOpen(false)}>
              取消
            </Button>
            <Button disabled={!uploadFile || uploading} loading={uploading} onClick={doUpload}>
              <UploadIcon size={12} /> 上传
            </Button>
          </Space>
        }
        width={480}
        destroyOnClose
      >
        <Space direction="vertical" size={8} style={{ width: '100%' }}>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            上传后进入个人区：仅自己可见可装；进公共市场需管理员审核发布（支持整窗拖入 .zip）
          </Typography.Text>
          {dragOver ? <Typography.Text type="warning" style={{ fontSize: 12 }}>松开鼠标，自动填入 .zip 包</Typography.Text> : null}
          <Space size={8} wrap>
            <Upload
              accept=".zip"
              maxCount={1}
              beforeUpload={(file) => {
                setUploadFile(file);
                return false;
              }}
              onRemove={() => setUploadFile(null)}
              fileList={uploadFile ? ([{ uid: '-1', name: uploadFile.name, status: 'done' }] as UploadFile[]) : []}
            >
              <Button variant="secondary">选择插件 zip 包</Button>
            </Upload>
            <Input
              style={{ width: 260 }}
              placeholder="备注（可选，如：发版流程助手）"
              value={uploadNotes}
              onChange={(e) => setUploadNotes(e.target.value)}
            />
          </Space>
        </Space>
      </Modal>

      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 8 }} /> : null}
      {notice ? <Alert type="success" showIcon message={notice} style={{ marginBottom: 8 }} /> : null}
      {mcpProbe ? (
        <Alert
          type="warning"
          showIcon
          data-testid="bbc-plugin-mcp-warning"
          style={{ marginBottom: 8 }}
          message={`「${mcpProbe.name}」的 MCP 服务未连通：${mcpProbe.servers.map((s) => s.name).join('、')}`}
          description={
            <div>
              {mcpProbe.servers.map((s) => (
                <div key={s.name} style={{ fontSize: 12 }}>
                  {s.name}：{s.hint}
                  {s.error ? `（${s.error}）` : ''}
                  {s.loginUrl ? (
                    <>
                      {' '}—— 请先在浏览器打开{' '}
                      <Typography.Text code copyable style={{ fontSize: 12 }}>
                        {s.loginUrl}
                      </Typography.Text>{' '}
                      用统一身份登录一次，之后会自动生效
                    </>
                  ) : null}
                </div>
              ))}
            </div>
          }
        />
      ) : null}

      {shown === null ? (
        <SkeletonList count={4} />
      ) : shown.length === 0 ? (
        <Empty text={tab === 'market' ? '暂无匹配插件（管理员可在管理端发布插件包）' : '尚未安装任何插件'} />
      ) : (
        <Flex wrap="wrap" gap={12}>
          {shown.map((e) => {
            const policy = POLICY_META[e.policy];
            // 本机对账（见 localById/serverIds）：服务端记为已装但本机无安装目录
            // =更换设备/文件被移除——Agent 当前用不了
            const onDevice = !DESKTOP || localById.has(e.plugin_id);
            const localOnly = isLocalOnly(e.plugin_id);
            const missingOnDevice = e.installed && !onDevice;
            // 元信息一行：id · 在售版 · 本地版 · 装机数（个人插件不展示装机数——仅本人可装无参考意义）
            const subLine =
              `${e.plugin_id} · v${e.current_version}` +
              (e.installed && onDevice ? `（本地 v${localById.get(e.plugin_id)?.activeVersion ?? e.version}）` : '') +
              (!e.owner_user_id && e.installs > 0 ? ` · ${e.installs} 人安装` : '');
            return (
              /* 卡片尺寸定死（2026-12-15 报修「排版参差不齐」）：宽高、描述/徽标/
                 配置状态各占固定行，操作钮贴底——并排卡片这些位置才对得上 */
              <Card
                key={e.plugin_id}
                size="small"
                hoverable
                style={{ width: 320, height: 264, display: 'flex', flexDirection: 'column' }}
                styles={{ body: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' } }}
                onClick={() => openDetail(e)}
                data-testid={`bbc-plugin-card-${e.plugin_id}`}
              >
                {/* 名称单行 + 状态标签单行（2026-12-15）：两行都定高，标签再多也只在自己那行裁，
                    卡片纵向节奏不随插件状态个数变 */}
                <Typography.Text
                  strong
                  ellipsis
                  title={e.name}
                  style={{ display: 'block', fontSize: 14, lineHeight: '22px', height: 22, flexShrink: 0 }}
                >
                  {e.name}
                </Typography.Text>
                <Flex align="center" gap={4} wrap={false} style={{ marginTop: 4, minHeight: 22, overflow: 'hidden', flexShrink: 0 }}>
                  {policy?.label ? <Tag color={policy.color} style={{ flexShrink: 0 }}>{policy.label}</Tag> : null}
                  {e.manifest?.usesIdentity ? (
                    <Tag color="gold" title="将以你的身份调用系统" style={{ flexShrink: 0 }}>
                      <ShieldAlert size={11} /> 身份
                    </Tag>
                  ) : null}
                  {e.owner_user_id ? (
                    <Tag title="个人插件：仅自己可见可装；管理员审核后进公共市场" style={{ flexShrink: 0 }}>个人</Tag>
                  ) : null}
                  {e.owner_user_id && e.status === 'draft' ? (
                    <Tag color="gold" title="未发布：仅自用沙盒" style={{ flexShrink: 0 }}>
                      自用
                    </Tag>
                  ) : null}
                  {e.devSource ? (
                    <Tag color="purple" title="当前用的是本地目录里的文件（调试用），不是已装的副本" style={{ flexShrink: 0 }}>
                      本地目录
                    </Tag>
                  ) : null}
                  {e.bundled ? (
                    <Tag color="blue" title="平台内置知识包：随客户端升级自动更新，不可禁用或卸载" style={{ flexShrink: 0 }}>
                      平台内置
                    </Tag>
                  ) : null}
                  {localOnly ? (
                    <Tag
                      color="orange"
                      title="本机已安装且对 Agent 生效，但服务端没有安装记录（数据重置、更换账号或记录被清除后的遗留）。可在此禁用或卸载"
                      style={{ flexShrink: 0 }}
                    >
                      仅本机
                    </Tag>
                  ) : null}
                  {missingOnDevice ? (
                    <Tag color="orange" title="服务端有安装记录，但本机没有安装文件（更换设备或文件被移除）——Agent 当前不可用" style={{ flexShrink: 0 }}>
                      本机未装
                    </Tag>
                  ) : null}
                </Flex>
                {/* 元信息单行（D39：本地版本 + 装机数，个人插件不展示装机数）——长了截断，悬停看全文 */}
                <Typography.Text
                  type="secondary"
                  title={subLine}
                  style={{
                    fontSize: 12,
                    display: 'block',
                    marginTop: 4,
                    whiteSpace: 'nowrap',
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    flexShrink: 0,
                  }}
                >
                  {subLine}
                </Typography.Text>
                {/* 描述固定三行（超出省略，悬停看全文）：行高定死，卡片高度才不随文案长短变。
                    行高必须交给 antd 的 ellipsis——它内部会把 style 里的 WebkitLineClamp 覆写成
                    undefined（cssLineClamp 为假时），手写 line-clamp 会被它抹掉 */}
                <Typography.Paragraph
                  type="secondary"
                  ellipsis={e.description ? { rows: 3, tooltip: e.description } : undefined}
                  style={{ fontSize: 12, marginTop: 4, marginBottom: 0, height: 57, flexShrink: 0 }}
                >
                  {e.description}
                </Typography.Paragraph>
                <BadgeTags e={e} />
                {/* 配置状态卡片直出（2026-12-27）：必填声明优先点名缺项（D53），
                    无必填声明时沿用契约键口径 */}
                {(() => {
                  const lp = e.installed && onDevice ? localById.get(e.plugin_id) : undefined;
                  // 固定两行高：无配置声明也占位、缺项再长也只占两行——下方操作钮纵向位置恒定
                  const slot: CSSProperties = { fontSize: 12, marginTop: 2, marginBottom: 0, height: 38, flexShrink: 0 };
                  if (!lp?.configTotal) return <div style={slot} />;
                  const labelOf = (k: string) =>
                    (lp.configDecls ?? []).find((d) => d.key === k)?.label?.trim() || k;
                  const missing = lp.configMissing ?? [];
                  const requiredTotal = lp.configRequired?.length ?? 0;
                  // 只报「必填缺几项」（环境变量/声明配置项）——MCP 认证是枚举选择不计数；
                  // 没有必填声明就只报可选进度，不再露契约键比例（那会把 mcp 定义里
                  // ${CONFIG:} 引用的键也当成「待填」，数字看着不对）
                  const text = missing.length
                    ? `缺 ${missing.length} 项必填：${missing.map(labelOf).join('、')}`
                    : requiredTotal > 0
                      ? `配置就绪${
                          lp.configOptionalTotal
                            ? `（可选 ${lp.configOptionalSet ?? 0}/${lp.configOptionalTotal}）`
                            : ''
                        }`
                      : '';
                  if (!text) return <div style={slot} />;
                  return (
                    /* 用 Paragraph 而不是 Text：多行 ellipsis（rows）只对 Paragraph 开放 */
                    <Typography.Paragraph
                      type={missing.length ? 'warning' : 'secondary'}
                      ellipsis={{ rows: 2, tooltip: text }}
                      style={slot}
                      data-testid={`bbc-plugin-config-status-${e.plugin_id}`}
                    >
                      {text}
                    </Typography.Paragraph>
                  );
                })()}
                <Space size={8} style={{ marginTop: 'auto', paddingTop: 8, flexShrink: 0 }}>
                  {!e.installed || e.has_update || missingOnDevice ? (
                    <Button
                      size="small"
                      loading={busyId === e.plugin_id}
                      onClick={(ev) => {
                        ev.stopPropagation();
                        doInstall(e);
                      }}
                      data-testid={`bbc-plugin-install-${e.plugin_id}`}
                    >
                      {e.has_update ? <RefreshCw size={12} /> : <Download size={12} />}
                      {e.has_update ? '更新' : missingOnDevice ? '装到本机' : '安装'}
                    </Button>
                  ) : null}
                  {/* 「从本地目录加载」的副本：先结束加载才谈得上卸载 */}
                  {e.devSource ? (
                    <Button
                      size="small"
                      variant="secondary"
                      disabled={busyId === e.plugin_id}
                      onClick={(ev) => {
                        ev.stopPropagation();
                        doDevUnmount(e.plugin_id);
                      }}
                    >
                      <RefreshCw size={12} /> 结束本地加载
                    </Button>
                  ) : null}
                  {e.installed && !e.devSource && !e.bundled ? (
                    <Button
                      size="small"
                      variant="secondary"
                      disabled={busyId === e.plugin_id || e.policy === 1}
                      title={e.policy === 1 ? '企业已推送的插件不可卸载' : undefined}
                      onClick={(ev) => {
                        ev.stopPropagation();
                        doUninstall(e);
                      }}
                    >
                      <Trash2 size={12} /> 卸载
                    </Button>
                  ) : null}
                  {e.installed && !e.devSource &&
                 (((e.manifest?.configKeys?.length ?? 0) + (e.manifest?.configSecrets?.length ?? 0) > 0) ||
                  (e.manifest?.components?.mcpServers ?? 0) > 0) ? (
                    <Button
                      size="small"
                      variant={
                        (localById.get(e.plugin_id)?.configMissing?.length ?? 0) > 0
                          ? undefined
                          : 'secondary'
                      }
                      onClick={(ev) => {
                        ev.stopPropagation();
                        setConfigModalFor(e);
                      }}
                      data-testid={`bbc-plugin-config-${e.plugin_id}`}
                    >
                      <Settings2 size={12} /> 配置
                    </Button>
                  ) : null}
                  <Button
                    size="small"
                    variant="secondary"
                    onClick={(ev) => {
                      ev.stopPropagation();
                      openDetail(e);
                    }}
                  >
                    详情
                  </Button>
                </Space>
              </Card>
            );
          })}
        </Flex>
      )}

      <Drawer
        open={!!detail}
        onClose={() => setDetail(null)}
        width="50%"
        destroyOnClose
        title={
          detail ? (
            <Space size={8}>
              {detail.plugin.name}
              <Typography.Text type="secondary" code>
                {detail.plugin.plugin_id}
              </Typography.Text>
            </Space>
          ) : ''
        }
        aria-label={detail ? `${detail.plugin.name} 详情` : undefined}
      >
        {detail ? (
          <Space direction="vertical" size={16} style={{ width: '100%' }}>
            <Typography.Paragraph type="secondary" style={{ marginBottom: 0 }}>
              {detail.plugin.manifest?.description || detail.plugin.description}
            </Typography.Paragraph>

            {/* 仅本机（对账）：本机已装且对 Agent 生效，服务端无安装记录 */}
            {isLocalOnly(detail.plugin.plugin_id) ? (
              <Alert
                type="warning"
                showIcon
                message="仅本机：服务端没有这条安装记录，但本机已安装且对 Agent 生效。可在此禁用或卸载"
              />
            ) : null}

            {detail.plugin.devSource || localById.get(detail.plugin.plugin_id)?.devSource ? (
              <Alert
                type="info"
                showIcon
                message="当前从本地目录加载（调试用）"
                description={
                  <span>
                    来源：{detail.plugin.devSource || localById.get(detail.plugin.plugin_id)?.devSource}
                    <Button
                      variant="text"
                      size="small"
                      style={{ marginLeft: 8 }}
                      disabled={busyId === detail.plugin.plugin_id}
                      onClick={() => doDevUnmount(detail.plugin.plugin_id)}
                    >
                      结束本地加载
                    </Button>
                  </span>
                }
              />
            ) : null}

            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {/* D39：最近更新 + 装机数（个人插件不展示装机数） */}
              {detail.plugin.updated_at ? `最近更新 ${fmtDate(detail.plugin.updated_at)}` : ''}
              {!detail.plugin.owner_user_id && detail.plugin.installs > 0
                ? `${detail.plugin.updated_at ? ' · ' : ''}${detail.plugin.installs} 人安装`
                : ''}
            </Typography.Text>

            {/* D39：README 说明区块（MarkdownText 渲染；远程图片占位防 beacon） */}
            {detail.plugin.readme ? (
              <div>
                <Typography.Text strong>说明</Typography.Text>
                <div style={{ marginTop: 8, fontSize: 13 }}>
                  <MarkdownText text={detail.plugin.readme} blockRemoteImages />
                </div>
              </div>
            ) : null}

            {local && localInstalled ? (
              <div>
                <Typography.Text strong>本地状态</Typography.Text>
                <div style={{ marginTop: 8 }}>
                  <Space size={8} align="center">
                    <Switch
                      checked={local.enabled}
                      disabled={
                        busyId === detail.plugin.plugin_id ||
                        !!local.bundled ||
                        (local.configMissing?.length ?? 0) > 0
                      }
                      title={
                        local.bundled
                          ? '平台内置插件不可禁用'
                          : (local.configMissing?.length ?? 0) > 0
                            ? `先填必填配置：${(local.configMissing ?? [])
                                .map(
                                  (k) =>
                                    (local.configDecls ?? []).find((d) => d.key === k)?.label?.trim() || k,
                                )
                                .join('、')}`
                            : undefined
                      }
                      onChange={(checked) => doToggle(detail.plugin, checked)}
                    />
                    <span>
                      {local.bundled
                        ? `平台内置 · v${local.activeVersion}（随客户端升级自动更新）`
                        : `${local.enabled ? '已启用' : local.activationState === 'config_missing' ? '未启用 · 待填配置' : '已禁用'}（v${local.activeVersion}${
                            local.versions.length > 1 ? `，共 ${local.versions.length} 版` : ''
                          }）`}
                    </span>
                  </Space>
                  {stdioServers.length ? (
                    <div style={{ marginTop: 8 }}>
                      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                        本机以子进程运行（当前系统用户权限）：
                      </Typography.Text>
                      <ul style={{ margin: '4px 0 0 0', paddingInlineStart: 18 }}>
                        {stdioServers.map((sv) => (
                          <li key={sv.name}>
                            <Typography.Text code>{[sv.command ?? '', ...(sv.args ?? [])].join(' ')}</Typography.Text>
                          </li>
                        ))}
                      </ul>
                    </div>
                  ) : null}
                </div>
              </div>
            ) : null}

            {/* MCP 连通性（2026-12-31）：装完不能直接用（如 phebs 需先 SSO 登录）
                就在这里说清楚——逐个 server 状态 + 原因 + 可重试 */}
            {local && localInstalled && (local.mcpServers ?? []).length ? (
              <div data-testid="bbc-plugin-detail-mcp-status">
                <Typography.Text strong>MCP 连通性</Typography.Text>
                <div style={{ marginTop: 8 }}>
                  {detailProbe?.pluginId === detail.plugin.plugin_id ? (
                    detailProbe.loading ? (
                      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                        <Spin size="small" style={{ marginInlineEnd: 6 }} />
                        正在检测 MCP 连通性…
                      </Typography.Text>
                    ) : detailProbe.error ? (
                      <Typography.Text type="warning" style={{ fontSize: 12 }}>
                        检测失败：{detailProbe.error}
                      </Typography.Text>
                    ) : (
                      detailProbe.servers.map((s) => (
                        <div key={s.name} style={{ fontSize: 13, padding: '2px 0' }}>
                          <Typography.Text>{s.name}</Typography.Text>
                          <Tag
                            color={s.ok ? 'success' : 'warning'}
                            style={{ marginInlineStart: 8 }}
                          >
                            {s.ok ? `已连通 · ${s.tools} 个工具` : '未连通'}
                          </Tag>
                          {!s.ok ? (
                            <span style={{ fontSize: 12 }}>{s.hint}</span>
                          ) : null}
                          {!s.ok && s.error ? (
                            <Typography.Text
                              type="secondary"
                              style={{ fontSize: 12, display: 'block' }}
                            >
                              {s.error}
                            </Typography.Text>
                          ) : null}
                          {!s.ok && s.loginUrl ? (
                            <Typography.Text style={{ fontSize: 12, display: 'block' }}>
                              需要先登录：请用浏览器打开{' '}
                              <Typography.Text code copyable style={{ fontSize: 12 }}>
                                {s.loginUrl}
                              </Typography.Text>{' '}
                              完成统一身份登录（SSO）一次，之后会自动重连生效
                            </Typography.Text>
                          ) : null}
                        </div>
                      ))
                    )
                  ) : null}
                  <Button
                    variant="text"
                    size="small"
                    style={{ marginTop: 4 }}
                    onClick={() => runDetailProbe(detail.plugin.plugin_id)}
                  >
                    <RefreshCw size={12} /> 重新检测
                  </Button>
                </div>
              </div>
            ) : null}

            {/* MCP 认证摘要（2026-12-27）：认证方式在配置弹窗里按 server 逐个选，
                这里只读展示当前生效值（作者声明只作默认，用户选择优先） */}
            {local && localInstalled && (local.mcpServers ?? []).some((sv) => sv.kind === 'http') ? (
              <div data-testid="bbc-plugin-detail-auth">
                <Typography.Text strong>MCP 认证</Typography.Text>
                <div style={{ marginTop: 8 }}>
                  {(local.mcpServers ?? [])
                    .filter((sv) => sv.kind === 'http')
                    .map((sv) => (
                      <div key={sv.name} style={{ fontSize: 13, padding: '2px 0' }}>
                        <Typography.Text>{sv.name}</Typography.Text>
                        <Typography.Text type="secondary" style={{ fontSize: 12, marginInlineStart: 8 }}>
                          {authModeText(sv)}
                        </Typography.Text>
                      </div>
                    ))}
                  <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
                    在「配置」里改——每个 HTTP server 分别选：平台身份（票据）/ 自定义请求头 / 不需要认证
                  </Typography.Text>
                </div>
              </div>
            ) : null}

            {/* 视图（D45 §5）：清单里的视图与落位；已装的可直接打开 */}
            {detailViews.length ? (
              <div data-testid="bbc-plugin-detail-views">
                <Typography.Text strong>视图</Typography.Text>
                <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 8 }}>
                  {localUi?.usesThemeVars
                    ? '跟随主题：是'
                    : `跟随主题：未检出引用${localUi?.hardcodedColors ? `（写死颜色 ${localUi.hardcodedColors} 处）` : ''}`}
                </Typography.Text>
                <div style={{ marginTop: 4 }}>
                  {detailViews.map((v) => (
                    <div key={v.id} style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '4px 0', fontSize: 13 }}>
                      <ViewIcon iconDataUrl={v.iconDataUrl} size={16} />
                      <span style={{ flex: 1, minWidth: 0 }}>{v.title}</span>
                      <Tag style={{ marginInlineEnd: 0 }}>{v.placement === 'nav' ? '左栏' : '工作台右坞'}</Tag>
                      {v.iconDataUrl && v.placement === 'nav' ? (
                        <Button
                          variant="text"
                          size="small"
                          onClick={() => navigate(pluginViewPath(detail.plugin.plugin_id, v.id))}
                        >
                          打开
                        </Button>
                      ) : null}
                      {v.iconDataUrl && v.placement === 'dock' ? (
                        <Button
                          variant="text"
                          size="small"
                          onClick={() => {
                            useAgentStore.getState().openPluginDockTab(detail.plugin.plugin_id, v.id, v.title);
                            navigate('/agent');
                          }}
                        >
                          在右坞打开
                        </Button>
                      ) : null}
                    </div>
                  ))}
                </div>
                {localUi?.apiBaseUrl ? (
                  <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
                    页面出站目的地：{localUi.apiBaseUrl}
                    {localUi.apiAllowedPaths?.length ? `（只放行 ${localUi.apiAllowedPaths.join('、')}）` : ''}——以你的身份访问
                  </Typography.Text>
                ) : null}
              </div>
            ) : null}

            <div>
              <Typography.Text strong>组件</Typography.Text>
              <div style={{ marginTop: 8 }}>
                <BadgeTags e={detail.plugin} />
                {componentBadges(detail.plugin).length === 0 ? (
                  <Typography.Text type="secondary">无（信息缺失）</Typography.Text>
                ) : null}
              </div>
            </div>

            <div>
              <Typography.Text strong>权限声明</Typography.Text>
              <List
                size="small"
                split={false}
                style={{ marginTop: 4 }}
                dataSource={[
                  <span key="risk">风险级：{detail.plugin.manifest?.risk ?? 'medium'}</span>,
                  ...(detail.plugin.manifest?.usesIdentity
                    ? [
                        <Typography.Text key="identity" type="warning">
                          <ShieldAlert size={12} /> 将以你的身份调用系统（自动注入登录凭证）
                        </Typography.Text>,
                      ]
                    : []),
                  ...(detail.plugin.manifest?.netAllow?.length
                    ? [<span key="net">网络访问：{detail.plugin.manifest.netAllow.join('、')}（v0.1 声明展示，强制执行阶段二）</span>]
                    : []),
                  ...(detail.plugin.manifest?.configKeys?.length
                    ? [<span key="cfg">需要配置：{detail.plugin.manifest.configKeys.join('、')}</span>]
                    : []),
                  <span key="gate">全部工具调用与内置工具同一审批门控（无特权）</span>,
                ]}
                renderItem={(item: ReactNode) => (
                  <List.Item style={{ padding: '2px 0', fontSize: 13 }}>{item}</List.Item>
                )}
              />
            </div>

            <div>
              <Typography.Text strong>版本</Typography.Text>
              <List
                size="small"
                style={{ marginTop: 4 }}
                dataSource={detail.versions}
                rowKey="id"
                renderItem={(v) => (
                  <List.Item style={{ padding: '4px 0', fontSize: 13 }}>
                    v{v.version}
                    {v.version === detail.plugin.current_version ? '（当前）' : ''}
                    {v.notes ? ` — ${v.notes}` : ''}
                  </List.Item>
                )}
              />
            </div>
          </Space>
        ) : null}
      </Drawer>

      <PluginConfigModal
        open={!!configModalFor}
        pluginId={configModalFor?.plugin_id ?? ''}
        pluginName={configModalFor?.name}
        manifest={configModalFor?.manifest ?? null}
        onClose={() => setConfigModalFor(null)}
        onSaved={() => {
          // 卡片配置状态（localPlugins）与抽屉身份开关态都要跟着刷新
          void fetchLocalPlugins().then(setLocalPlugins);
          if (detail) {
            const pid = detail.plugin.plugin_id;
            fetchLocalState(pid)
              .then((s) => setLocal(s))
              .catch(() => {});
            // 填完配置后（如自填请求头/切换认证）重新探连通性
            runDetailProbe(pid);
          }
          if (configModalFor) probeMcp(configModalFor.plugin_id, configModalFor.name);
        }}
      />
      </div>
    </div>
  );
}
