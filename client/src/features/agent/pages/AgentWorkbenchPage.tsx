/**
 * PAG-01/02/03 Agent 工作台（/agent[/s/:sessionId]，D08 §3.1/§3.3）：
 * - 左：会话列表（窄栏 + 新建 + 二级导航入口；2026-11-19 起 run 记录不再进左栏）
 * - 中：会话视图（头部 + 会话流 + 输入区；停止入口=发送旁，等待审批/提问期间
 *   Composer 不渲染、停止在门控对话框标题栏——GateDock 2026-12-03）；头部右上角=会话
 *   动态入口（D43 2026-12-02）：计划（当前目标）/子任务的摘要 chip，有内容才出现，
 *   不随流滚动、不占内容区高度；原头部「历史子任务」下拉并入其子任务分区；
 *   /agent/new=新建会话页（2026-11-23 懒创建裁决：点 + 只进页不建会话，首条
 *   消息发送时才 createSession——zcode 同款居中输入；空会话同居中口径）
 * - 右：**内容坞**（D33 2026-11-19 修订）：无固定 tab，按需打开子 agent 过程
 *   （多子 agent=多 tab，按主会话归属/隔离）；可拖宽、右上角完全收起/展开；
 *   未来 browser/文件等内容同坞扩展
 * - 会话流渲染（2026-11-17 D33 平铺流）：无气泡全宽消息流——用户消息平铺块 +
 *   类型化过程块（思考/工具族/技能/审批/子任务/中间正文），收口折叠一行统计，
 *   最终回答常开（AgentStreamView/TurnBlock；回合气泡/AgentProcessCard 归 IM 专用）
 * - 六态：列表与中栏各自 StateView（forbidden 不适用于本域：页面准入权限点由设置域登记）
 * - offline：Agent 不依赖 WSS（D08 §1.3），mock 桥本地照常，仅提示
 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useLocation, useNavigate, useParams, useSearchParams } from 'react-router-dom';
import { Badge, Dropdown, Flex, FloatButton, Modal, Tag, Typography, message, theme, type MenuProps } from 'antd';
import { useSurface } from '../../../shared/ui/themeConstants';
import { ArrowDown, MessageCircle, PanelLeftOpen, PanelRightOpen, Pencil, Plus, ShieldAlert, ShieldCheck, WifiOff, X } from 'lucide-react';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';
import { Button } from '../../../shared/ui/Button';
import { StateView, type ViewState } from '../../../shared/ui/StateView';
import { SkeletonList, SkeletonStream } from '../../../shared/ui/Skeleton';
import { SplitHandle, useSplitWidth } from '../../../shared/ui/Splitter';
import { useBreakpoint } from '../../../shared/utils/useBreakpoint';
import { useConnectionStore } from '../../../shared/store/connection';
import { useAgentStore, selectActiveSession, composerDisabledFor, draftKeyForSession, type StreamItem } from '../store/agent';
import { AGENT_MODE_OPTIONS, SESSION_STATUS_LABELS, isBlockedStatus } from '../bridge/types';
import type { AttachmentPayload, PermissionMode, RunInfo } from '../bridge/types';
import { DEFAULT_MODEL_KEY } from '../utils/modelPref';
import { AgentSubNav } from '../components/AgentSubNav';
import { AgentSessionList } from '../components/AgentSessionList';
import { AgentComposeView } from '../components/AgentComposeView';
import { AgentRightDock, DockPickerPanel } from '../components/AgentRightDock';
import { AddProjectModal } from '../components/AddProjectModal';
import { useFilePreview } from '../../../shared/components/filePreview';
import { SessionLiveChips, type LiveSection } from '../components/SessionLiveChips';
import { planSection } from '../components/LivePlanSection';
import { runsSection } from '../components/LiveRunsSection';
import { AgentStreamView } from '../components/stream/AgentStreamView';
import { GateDock, type GateItem } from '../components/GateDock';
import type { PermissionDecision } from '../components/PermissionCard';
import type { ClarifySubmit } from '../components/ClarifyCard';
import { ModelThinkPicker } from '../components/ModelThinkPicker';
import { ContextUsageMeter } from '../components/ContextUsageMeter';
import { clearEmbeddedSessionId, convIdOfSession } from '../../im/agent/embedded';
import { splitQuoteBlock } from '../../im/agent/quoteContext';
import { sendBotText } from '../../im/api/im';
import { useImStore } from '../../im/store/im';
import { Composer } from '../components/Composer';
import { displayPath } from '../utils/displayPath';
import { fetchPluginCommands, type PluginCommand } from '../../eco/api/plugins';
import { dockTabInSession } from '../store/agent';
import { isDevEnabled, pushLog } from '../../../shared/log/devlog';

/** 回合进行中的会话状态集（回合气泡 active 判定） */
const TURN_ACTIVE_STATUSES = new Set<string>(['running', 'waiting_permission', 'waiting_clarify', 'subagent_fanout']);

/** 空流常量（selector 稳定返回：无会话/无条目时不随渲染新建引用） */
const EMPTY_ITEMS: StreamItem[] = [];
/** 空 run 常量（同上：稳定引用让 useMemo/子组件免无谓重算） */
const EMPTY_RUNS: RunInfo[] = [];

/** 贴底判定阈值（2026-12-01 用户口径放宽 40→160：瞬间大块输出把视口一下推离底
 *  一大截，阈值太窄极易退出跟随态；配合滚动事件竞态守卫用，见 onStreamScroll） */
const NEAR_BOTTOM_PX = 160;

/** 会话状态徽标色（原 agent-status-badge--* 口径：运行=绿/等待=橙/错误=红/其余灰） */
function statusTagColor(status: string): string | undefined {
  if (status === 'running' || status === 'subagent_fanout') return 'success';
  if (status === 'waiting_permission' || status === 'waiting_clarify' || status === 'starting') return 'warning';
  if (status === 'error') return 'error';
  return undefined;
}

export function AgentWorkbenchPage() {
  const { sessionId: routeSessionId } = useParams<{ sessionId: string }>();
  const navigate = useNavigate();
  const location = useLocation();
  const [searchParams] = useSearchParams();
  const { token } = theme.useToken();
  // 表面分层（2026-12-02）：左栏/中栏头部/右坞属「框架」层，比内容区浅一档
  const surface = useSurface();
  // 新建会话页（2026-11-23 懒创建裁决）：/agent/new 只渲染居中输入框（项目上下文
  // 经 ?workspace= 携带），不建会话；首条消息发送时才 createSession
  const isCompose = location.pathname === '/agent/new';
  const composeWorkspace = isCompose ? searchParams.get('workspace') ?? '' : null;
  // 插件斜杠命令表（D22/L5：/ 渲染；失败降级空=功能关闭）
  const [pluginCommands, setPluginCommands] = useState<PluginCommand[]>([]);
  useEffect(() => {
    void fetchPluginCommands().then(setPluginCommands);
  }, []);
  /** 左栏会话列表整体折叠（2026-11-11：会话多时可让宽给中栏；项目内会话另有自身折叠） */
  const [sessionsCollapsed, setSessionsCollapsed] = useState(false);
  // 左栏拖拽调宽（未折叠且 L/XL 生效——M 档媒体查询收窄 56px 图标条，内联宽度会击穿须让位）
  const sessionsSplit = useSplitWidth('agent-sessions', 232, 180, 360);
  // 右栏内容坞拖拽调宽（2026-11-19：side='right' 向右拖=变窄；收起态由 store 持久化）
  const dockSplit = useSplitWidth('agent-dock', 400, 280, 760, 'right');
  const bp = useBreakpoint();
  const sessionsResizable = !sessionsCollapsed && (bp === 'L' || bp === 'XL');
  /** embedded 会话来源聊天（2026-11-11「回到聊天」：IndexedDB 映射反查 convId） */
  const [embeddedConvIdFromMap, setEmbeddedConvIdFromMap] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    if (!routeSessionId) {
      setEmbeddedConvIdFromMap(null);
      return;
    }
    void convIdOfSession(routeSessionId).then((cid) => {
      if (!cancelled) setEmbeddedConvIdFromMap(cid);
    });
    return () => {
      cancelled = true;
    };
  }, [routeSessionId]);

  // ---- store 接线 ----
  const init = useAgentStore((s) => s.init);
  const bridgeKind = useAgentStore((s) => s.bridgeKind);
  const sessions = useAgentStore((s) => s.sessions);
  // 来源聊天有效值（2026-12-01 兜底）：映射登出即清（localClearAll 连 IndexedDB meta），
  // 缺失时回会话行 convId（session.list 已贯通 agent_session.conv_id，登出无损）
  const embeddedConvId = embeddedConvIdFromMap ?? sessions.find((x) => x.id === routeSessionId)?.convId ?? null;
  const sessionsLoading = useAgentStore((s) => s.sessionsLoading);
  const sessionsError = useAgentStore((s) => s.sessionsError);
  const createError = useAgentStore((s) => s.createError);
  const activeSessionId = useAgentStore((s) => s.activeSessionId);
  const selectSession = useAgentStore((s) => s.selectSession);
  const modelBySession = useAgentStore((s) => s.modelBySession);
  const usageBySession = useAgentStore((s) => s.usageBySession);
  const usageTotalsBySession = useAgentStore((s) => s.usageTotalsBySession);
  const runsBySession = useAgentStore((s) => s.runsBySession);
  const loadRuns = useAgentStore((s) => s.loadRuns);
  const dockTabsAll = useAgentStore((s) => s.dockTabs);
  const dockCollapsed = useAgentStore((s) => s.dockCollapsed);
  const setDockCollapsed = useAgentStore((s) => s.setDockCollapsed);
  // 文件预览（2026-12-28 对话文件展示）：右坞能承载预览 → 点文件芯片进面板；无右坞的页面回落系统打开
  const previewTarget = useFilePreview((s) => s.target);
  const attachPreview = useFilePreview((s) => s.attach);
  const detachPreview = useFilePreview((s) => s.detach);
  const setDockActive = useAgentStore((s) => s.setDockActive);
  // 「添加视图」空态（D45 §5.3）：没有 tab 但有可开的插件视图时，从头部按钮展开
  const dockPickerOpen = useAgentStore((s) => s.dockPickerOpen);
  const setDockPickerOpen = useAgentStore((s) => s.setDockPickerOpen);
  const workspaces = useAgentStore((s) => s.workspaces);
  const registerProject = useAgentStore((s) => s.registerProject);
  const sendText = useAgentStore((s) => s.sendText);
  // 消息编辑重发（2026-12-03）：编辑目标 + 三动作（回填/取消/编辑发送）
  const editTarget = useAgentStore((s) => s.editTarget);
  const startEditMessage = useAgentStore((s) => s.startEditMessage);
  const cancelEditMessage = useAgentStore((s) => s.cancelEditMessage);
  const submitEdit = useAgentStore((s) => s.submitEdit);
  const respondPermission = useAgentStore((s) => s.respondPermission);
  const stopActive = useAgentStore((s) => s.stopActive);
  const setMode = useAgentStore((s) => s.setMode);
  const switchModel = useAgentStore((s) => s.switchModel);

  // ---- 模型供应商清单（2026-12-06 模型直连：本机清单，单源在 store）。
  //      进工作台拉一次；常用模型的失效自愈在 loadProviders 里做（记住的直达引用
  //      已不在清单 → 回退默认）。供应商页增删改后自己调 loadProviders 刷新 ----
  const loadProviders = useAgentStore((s) => s.loadProviders);
  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  useEffect(() => {
    void init();
  }, [init]);

  // 诊断探针（2026-12-25 用户报修「聊天记录像定时刷新跳回顶部」）：开发者模式
  // 开启时把页面路由变化/离开落 devlog——沙箱无 GUI，真机取证靠这条。独立 effect，
  // 不改下方路由同步 effect 的依赖（多挂依赖会多调一次 selectSession）
  useEffect(() => {
    if (!isDevEnabled()) return;
    pushLog({ level: 'info', source: 'dev', message: `[workbench] route=${location.pathname} sid=${routeSessionId ?? '-'}` });
    return () => {
      pushLog({ level: 'info', source: 'dev', message: `[workbench] route-cleanup pathname=${location.pathname}` });
    };
  }, [location.pathname, routeSessionId]);
  // 路由 → store（/agent/s/:id 与列表点击双向同步；/agent/new 无选中——清残留高亮）
  useEffect(() => {
    if (routeSessionId) selectSession(routeSessionId);
    else if (isCompose) useAgentStore.setState({ activeSessionId: null });
    return () => undefined;
  }, [routeSessionId, isCompose, selectSession]);

  // 未读判定输入（2026-12-02）：页面挂载期间登记「正在看的会话」——回合在此收口不标未读；
  // 卸载置 null（activeSessionId 离开工作台后仍保留上次值，切到 IM 页后后台回合收口
  // 若按它判会漏标）。activeSessionId 变化时旧 cleanup 先置 null 再登记新值，同一 commit 内完成
  const setViewingSession = useAgentStore((s) => s.setViewingSession);
  useEffect(() => {
    setViewingSession(activeSessionId);
    return () => setViewingSession(null);
  }, [activeSessionId, setViewingSession]);

  const activeSession = useAgentStore(selectActiveSession);
  // 只订当前会话的流数组（2026-11-11 卡顿修复）：此前订阅整个 streams record，
  // 任何会话（含后台 embedded）每个 delta 都整页重渲；selector 现仅取本会话数组
  // 引用（O(1)），其它会话的更新不再波及本页
  const items = useAgentStore((s) => (s.activeSessionId ? s.streams[s.activeSessionId] : undefined)) ?? EMPTY_ITEMS;
  // 历史是否已回填完（2026-11-23 懒创建）：无条目时据此区分「真空会话」（居中输入）
  // 与「历史还没加载完」（仍沉底，避免先居中再跳底的抖动）
  const historyLoaded = useAgentStore((s) => (activeSessionId ? s.historyLoadedBySession[activeSessionId] === true : true));
  // D33：右栏内容坞——只取当前会话的 tab（按主会话归属/隔离；切会话整条换）；
  // 插件视图 tab 是工作台级的，不属于任何会话，每个会话都带上（D45 §5.3）
  const dockTabs = useMemo(
    () => (activeSessionId ? dockTabsAll.filter((t) => dockTabInSession(t, activeSessionId)) : []),
    [dockTabsAll, activeSessionId],
  );
  useEffect(() => {
    attachPreview();
    return detachPreview;
  }, [attachPreview, detachPreview]);
  // 点文件芯片（focusId 变化）= 显式意图：展开右坞并激活预览 tab
  useEffect(() => {
    if (!previewTarget || !activeSessionId) return;
    if (dockCollapsed) setDockCollapsed(false);
    setDockActive(activeSessionId, 'preview');
  }, [previewTarget, activeSessionId, dockCollapsed, setDockCollapsed, setDockActive]);
  const runs = activeSessionId ? (runsBySession[activeSessionId] ?? EMPTY_RUNS) : EMPTY_RUNS;

  // run 记录（D16 §3.1）：会话切换时拉取；生命周期事件触发的刷新在 store 内
  // （右栏 tab 的 kind/状态 + 历史子任务下拉数据源）
  useEffect(() => {
    if (activeSessionId) loadRuns(activeSessionId);
  }, [activeSessionId, loadRuns]);
  const composerState = composerDisabledFor(activeSession?.status);

  // ---- 六态推导（列表栏）----
  // 零会话不算 empty（2026-11-23 用户报修）：三分栏每区自带空态提示行，列表
  // 空也照常渲染分区——此前 sessions.length===0 判 empty 走 StateView 空态，
  // 其 empty 分支不渲染 children，左栏被「新建任务会话」居中空态整个顶掉
  const connStatus = useConnectionStore((s) => s.status);
  const degradedText = useConnectionStore((s) => s.degradedText);
  // offline 不进六态（2026-12-26 用户报修「写着 Agent 不受影响、面纱却盖住输出」）：
  // 会话列表与流都是本地数据，WS 离线只由 MainLayout 全局横幅 + 页头小标签提示，页内不叠面纱
  const listState: ViewState | 'ok' = sessionsLoading ? 'loading' : sessionsError ? 'error' : degradedText ? 'degraded' : 'ok';

  // 中栏态：路由带 id 但会话不存在（未加载完 or 非法）→ loading；未选会话 → 空态引导；
  // 无条目：历史已回填完=真空会话 → empty（居中输入）；未回填完 → loading（沉底）。
  // offline 同上不进态（Agent 会话是本地能力，离线照常渲染流）
  const streamState: ViewState | 'ok' | 'none' = !activeSessionId
    ? 'none'
    : routeSessionId && !activeSession
      ? 'loading'
      : items.length === 0
        ? historyLoaded
          ? 'empty'
          : 'loading'
        : degradedText
          ? 'degraded'
          : 'ok';

  // ---- 模式切换（PAG-07：升档 full-auto 二次确认；降档即时生效）----
  const doSetMode = useCallback(
    (mode: PermissionMode) => {
      const current = useAgentStore.getState().sessions.find((x) => x.id === activeSessionId)?.mode;
      if (mode === current) return;
      const option = AGENT_MODE_OPTIONS.find((m) => m.value === mode);
      if (mode === 'full-auto') {
        Modal.confirm({
          title: '切换到完全控制模式？',
          content: `${option?.desc ?? ''}。本会话即时生效，不影响其它会话；"永不全自动清单"与高危命令仍保留审批。`,
          okText: '切换',
          cancelText: '取消',
          onOk: () => setMode(mode),
        });
        return;
      }
      setMode(mode);
    },
    [activeSessionId, setMode],
  );

  const modeMenu: MenuProps = {
    items: AGENT_MODE_OPTIONS.map((m) => ({
      key: m.value,
      label: (
        <div>
          <div>{m.label}</div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {m.desc}
          </Typography.Text>
        </div>
      ),
    })),
    onClick: ({ key }) => doSetMode(key as PermissionMode),
  };

  // ---- 滚动：智能跟随 + 回到底部浮标（对齐聊天页 INT-IM-13 口径）----
  // 贴底跟随新内容；用户上滚浏览历史时不抢滚动条；离底浮标常显（新输出计数/
  // 运行中红点/回到底部三态），点击回底恢复跟随。
  // 2026-11-18 二修：弃 streamTick 签名（条数+尾项文本长度——运行提示 TypingState/
  // 思考 ticker 的挂载不改变 items，签名不变即不吸底，回合启动窗口期的「思考中…」
  // 提示留在折叠线以下被裁掉）→ ResizeObserver 观察内容层实际高度：任何增高
  // （流式 delta/运行提示挂载/卡片展开）stick 时吸底
  const streamRef = useRef<HTMLDivElement>(null);
  const streamContentRef = useRef<HTMLDivElement>(null);
  const stickBottomRef = useRef(true);
  const [atBottom, setAtBottom] = useState(true); // ref 供 RO/计数读，state 供浮标渲染
  const [awayCount, setAwayCount] = useState(0); // 离底期间新增流条目数（浮标 Badge）
  // 滚动事件竞态守卫指纹（2026-12-01 报修「瞬间大块输出膨胀打穿吸底」）：
  // lastPin=最近一次程序化写底 {时刻, 落笔时 scrollHeight}；userGestureAt=最近一次
  // wheel/touch 手势时刻——用户真实滚动判据，优先级高于一切启发式
  const lastPinRef = useRef<{ at: number; height: number }>({ at: 0, height: 0 });
  const userGestureAtRef = useRef(0);
  /** 程序化写底统一入口：记落笔指纹（onStreamScroll 竞态守卫的判据源） */
  const pinBottom = useCallback(() => {
    const el = streamRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    lastPinRef.current = { at: performance.now(), height: el.scrollHeight };
  }, []);
  /** 用户手势戳（wheel/touch 原生事件——程序化 scrollTo 不触发，据此区分
   *  「用户上滚」与「内容膨胀派生的滚动事件」） */
  const noteUserGesture = useCallback(() => {
    userGestureAtRef.current = performance.now();
  }, []);
  /** 回合「发送到聊天」（2026-11-20 修订：固定发到本会话对应的来源私聊/群聊，
   *  不弹目标选择、不支持发到其他会话）——最终回答以 **bot 名义**消息发出（AI 头像+
   *  「{发起人}的BOT」+markdown 渲染，非本人样式）；非 embedded 会话无来源
   *  （embeddedConvId=null）→ 回调 undefined=按钮不渲染；返回是否成功（按钮翻已发态） */
  const shareTurnToConv = useCallback(
    async (user: Extract<StreamItem, { kind: 'user' }>, items: StreamItem[]): Promise<boolean> => {
      if (!embeddedConvId) return false;
      let text = '';
      for (let i = items.length - 1; i >= 0; i -= 1) {
        const it = items[i];
        if (it.kind === 'agentText') {
          text = it.text;
          break;
        }
      }
      if (!text.trim()) return false;
      const name = useImStore.getState().convs.find((c) => c.id === embeddedConvId)?.name;
      try {
        // 引用链（2026-12-01 拍板，与聊天页卡分享同口径）：问题文本不再随发——
        // 本轮提问引用过消息时挂原消息引用条（quoteContext 标记解析 seq），对方
        // 看得到讨论的是哪条；无引用轮=纯结论一条
        const replySeq = splitQuoteBlock(user.text).quote?.seq;
        await sendBotText(embeddedConvId, text, replySeq);
        message.success(`已发送到${name ? ` ${name}` : '对应聊天'}`);
        return true;
      } catch {
        message.error('发送失败，请重试');
        return false;
      }
    },
    [embeddedConvId],
  );
  const prevLenRef = useRef(items.length);
  // RO 挂载/重挂（2026-11-24 修「输出不跟底」）：依赖 streamState 本值而非派生布尔——
  // ok↔degraded/offline/empty/loading 任一分支翻转都可能整段重建 DOM（StateView 包裹
  // 层/居中输入分支换树），旧依赖 streamMounted 在「true 期间换树」路径不重跑，留下
  // 观察已卸载元素的死 RO（rAF 仍在滚 detached 节点），吸底自此永久失效；按值重挂零成本
  useEffect(() => {
    const el = streamRef.current;
    const content = streamContentRef.current;
    if (!el || !content) return;
    let raf = 0;
    const ro = new ResizeObserver((entries) => {
      if (!stickBottomRef.current) return;
      // 跨会话 RO 事件守卫（2026-12-12）：RO 在容器节点上观察，切会话瞬间旧会话
      // 卸载/新会话挂载都会派发容器尺寸回调——此刻按会话记忆表里「新会话」的跟随
      // 态判定，不能被上一会话留下的 stick 单例连坐（A 上滚浏览 → 切 B 的挂载事件
      // 把 A 冲回底部）。会话恢复 effect 先于本回调落表（同一次 commit 内 effect
      // 先跑、RO 回调异步），读表即新会话的态
      const sid = useAgentStore.getState().activeSessionId;
      if (isDevEnabled()) {
        const c = entries.map((e) => `${e.target === el ? 'container' : 'content'} ${Math.round(e.contentRect.height)}`).join(',');
        pushLog({ level: 'info', source: 'dev', message: `[workbench] RO sid=${sid?.slice(0, 8)} stick=${stickBySessionRef.current[sid ?? ''] === false ? 0 : 1} [${c}]` });
      }
      if (sid && stickBySessionRef.current[sid] === false) return;
      // 容器自身尺寸变化（2026-12-03 门控对话框占位化）：门控对话框出现/折叠/展开、
      // 输入区出没、窗口缩放都会改滚动区高度——变矮时 scrollTop 不会自己跟到底
      // （变高浏览器自动夹到最大值），同步贴底不等 rAF，免得露一帧「没贴住」；
      // 观察容器而非对话框=一处覆盖全部来源。低频事件，无主线程顾虑
      if (entries.some((e) => e.target === el)) {
        pinBottom();
        return;
      }
      // 内容增高 → 吸底写滚动经 rAF（2026-11-11 卡顿修复）：读 scrollHeight/写
      // scrollTop 同帧内直执=强制同步 layout，每 delta 一次在长 DOM 上主线程敏感；
      // rAF 让读写落到帧边界，同帧多次触发合并为末次值
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        if (stickBottomRef.current) pinBottom();
      });
    });
    ro.observe(content);
    ro.observe(el);
    return () => {
      ro.disconnect();
      cancelAnimationFrame(raf);
    };
  }, [streamState, pinBottom]);
  // 回合进行中 300ms 周期跟随兜底（对齐聊天页 agentRunning 口径）：流式 delta 原地
  // 长高/收口前最后一次增高不依赖 RO 也能跟住——RO 失联（分支重建 DOM 等边角）期间
  // 输出不丢跟随；内部判贴底才滚，用户上滚即自然停跟（不抢滚动条），滚回底部恢复；
  // 手势窗口内（wheel/touch 进行中）跳写，防放大后的贴底阈值把用户拖回底部；
  // cleanup 补滚一次兜住收口最后一次增高
  const followDuringTurn = !!activeSession && TURN_ACTIVE_STATUSES.has(activeSession.status);
  useEffect(() => {
    if (!followDuringTurn) return;
    const follow = () => {
      if (!stickBottomRef.current) return;
      if (performance.now() - userGestureAtRef.current < 300) return;
      pinBottom();
    };
    const timer = window.setInterval(follow, 300);
    return () => {
      window.clearInterval(timer);
      follow();
    };
  }, [followDuringTurn, pinBottom]);
  // 切会话跟随态与滚动位置按会话记忆（2026-12-12 用户报修「切走再切回来不保持」）：
  // 流容器是两会话共享的同一个 DOM 节点（React 原地复用，只换子内容），scrollTop 不随
  // 会话切换复位——切走时 B 的吸底/浏览位置会原样带给 A（B 底部≠A 底部，内容不等高时
  // 错位肉眼可见）。两个记忆表：
  // - stickBySession：会话离开时的跟随态。回来=贴底的继续贴底（RO 兜高度差）；上滚
  //   浏览的恢复位置，不再被「进入即底部」冲走
  // - scrollPosBySession：上滚会话离开时的 scrollTop（onStreamScroll 随事件落表）。
  //   回来时同步写回（effect 在 paint 前，无闪烁），不写则残留上一会话的位置
  // 没记过的会话（首次打开/路由直达）维持「进入即底部」。回底浮标/发送/onStreamScroll
  // 照常随时改写当前会话的跟随态并落表
  const stickBySessionRef = useRef<Record<string, boolean>>({});
  const scrollPosBySessionRef = useRef<Record<string, number>>({});
  useEffect(() => {
    const sid = activeSessionId;
    if (!sid) return;
    const remembered = stickBySessionRef.current[sid];
    prevLenRef.current = useAgentStore.getState().streams[sid]?.length ?? 0; // 计数基线换会话重置
    if (remembered === undefined) {
      stickBySessionRef.current[sid] = true;
      stickBottomRef.current = true;
      setAtBottom(true);
      setAwayCount(0);
      // 立即 + 两帧补钉：立即写兜「进入首帧前历史已可量高」（同步布局读 scrollHeight
      // 此时可靠），两帧补钉兜字体/图片引发的最终布局（两帧全等高时 RO 不会再触发）
      pinBottom();
      const raf2 = requestAnimationFrame(() => requestAnimationFrame(() => {
        if (stickBottomRef.current) pinBottom();
      }));
      return () => cancelAnimationFrame(raf2);
    }
    stickBottomRef.current = remembered;
    setAtBottom(remembered);
    if (remembered) {
      // 离开期间内容增高/容器变化由 RO 写底；rAF 直跳兜「等高无 RO 触发」的极端情况
      const raf = requestAnimationFrame(() => {
        if (stickBottomRef.current) pinBottom();
      });
      return () => cancelAnimationFrame(raf);
    }
    // 上滚浏览过的会话：恢复离开时的位置（共享容器此刻停在上一会话的位置上）。
    // 位置在流容器重挂（六态 loading→ok 换树、StateView 骨架屏期容器卸载）后会丢——
    // 容器在新会话历史回填完成才出现的路径由下方 items effect 二次恢复兜住
    const el = streamRef.current;
    if (el) el.scrollTop = scrollPosBySessionRef.current[sid] ?? 0;
    return undefined;
  }, [activeSessionId, pinBottom]);
  // 历史回填晚于恢复 effect 的兜底（真机主路径）：切到流未装载的会话先走六态 loading
  // （StateView 骨架屏，流容器卸载），loadHistoryIfEmpty 回填完 items 才首次渲染——
  // 上面的恢复 effect 已跑过、写了不存在的节点。items 首次非空（本会话本次进入）时
  // 重演恢复 effect 的三条路径：fresh=立即+两帧写底（骨架屏期上方 effect 的 pin 写在
  // 卸载节点上，白写）；已看过=恢复吸底或恢复落表位置。restoredForSessionRef 只在
  // 离开会话时重置，同一进入期内 items 增量不重入
  const restoredForSessionRef = useRef<string | null>(null);
  useEffect(() => {
    const sid = activeSessionId;
    if (!sid) {
      restoredForSessionRef.current = null;
      return;
    }
    if (restoredForSessionRef.current === sid) return; // 本会话本次进入已恢复过
    if (items.length === 0) return; // 还在 loading/真空会话
    if (stickBySessionRef.current[sid] === undefined) return; // 首次进入由上方 effect 管（其 rAF 链仍活着）
    restoredForSessionRef.current = sid;
    const remembered = stickBySessionRef.current[sid];
    stickBottomRef.current = remembered;
    setAtBottom(remembered);
    if (remembered) {
      pinBottom();
      const raf2 = requestAnimationFrame(() => requestAnimationFrame(() => {
        if (stickBottomRef.current) pinBottom();
      }));
      return () => cancelAnimationFrame(raf2);
    }
    const el = streamRef.current;
    if (el) el.scrollTop = scrollPosBySessionRef.current[sid] ?? 0;
    return undefined;
  }, [items, activeSessionId, pinBottom]);
  // 离底计数（声明序在重置之后：切会话时基线已重置、差值为零不误计）：仅计
  // items 净增（新块挂载计 1；流式 delta 原地长高不增条目——由 RO 吸底与
  // 运行中红点表达）
  useEffect(() => {
    const prev = prevLenRef.current;
    prevLenRef.current = items.length;
    if (items.length > prev && !stickBottomRef.current) setAwayCount((n) => n + (items.length - prev));
  }, [items]);
  const onStreamScroll = useCallback(() => {
    const el = streamRef.current;
    if (!el) return;
    // 滚动事件竞态守卫（2026-12-01 用户报修「瞬间大块输出膨胀打穿吸底」）：
    // 吸底写经 rAF 落地，其派生的 scroll 事件可能在更晚一帧才派发——期间 React
    // 又 commit 了大块输出（长结论/表格一次渲染数百 px），事件按新 scrollHeight
    // 计距远离底部，我们自己的程序化写底被误判成用户上滚 → 取消吸底，且 RO 重钉
    // 的前置检查同样读到 false，跟随自此失效（阈值 40px 时代尤甚）。
    // 守卫=非用户手势（wheel/touch 判据）+ 400ms 内刚写过底 + 高度较落笔时仍在
    // 增长 → 判为内容膨胀而非用户滚动，保持吸底交 RO/轮询重钉；真实上滚带手势
    // 戳（或高度未变）一律即时取消
    const pin = lastPinRef.current;
    const gestureFresh = performance.now() - userGestureAtRef.current < 300;
    const spurious =
      stickBottomRef.current && !gestureFresh && pin.at > 0 && performance.now() - pin.at < 400 && el.scrollHeight > pin.height + 1;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight < NEAR_BOTTOM_PX;
    const stick = near || spurious;
    // 诊断探针（2026-12-25 用户报修「聊天记录像定时刷新跳回顶部」）：开发者模式
    // 开启时把每次滚动的贴底判定落 devlog（含判据），复现后 ⌘⇧D 面板可见跳变
    // 时刻的触发因素——沙箱无 GUI，真机取证靠这条
    if (isDevEnabled()) {
      pushLog({
        level: 'info',
        source: 'dev',
        message: `[workbench] scroll top=${Math.round(el.scrollTop)} h=${el.scrollHeight} stick=${stick ? 1 : 0} near=${near ? 1 : 0} spurious=${spurious ? 1 : 0} gesture=${gestureFresh ? 1 : 0}`,
      });
    }
    stickBottomRef.current = stick;
    if (activeSessionId) {
      stickBySessionRef.current[activeSessionId] = stick; // 跟随态按会话落表
      scrollPosBySessionRef.current[activeSessionId] = el.scrollTop; // 位置随事件落表（切回恢复用）
    }
    setAtBottom((v) => (v === stick ? v : stick)); // 同值不重渲染
    if (stick) setAwayCount(0);
  }, [activeSessionId]);

  // ---- 动作 ----
  // 回调 useCallback 化（2026-11-11 卡顿修复）：流式期间本页每 delta 重渲，
  // 稳定回调引用让左栏/消息卡 memo 生效
  const handleSelect = useCallback(
    (id: string) => {
      selectSession(id);
      navigate(`/agent/s/${id}`);
    },
    [selectSession, navigate],
  );
  /** 阻塞会话总数（左栏折叠细条指示用；口径=isBlockedStatus，行级展示在 AgentSessionList） */
  const blockedTotal = sessions.filter((s) => isBlockedStatus(s.status)).length;
  /** 新建任务会话入口 → 新建会话页（2026-11-23 懒创建裁决：点击不建会话，首条
   *  消息发送时才 createSession；重复点击=同一路由幂等，不再堆积占位空会话） */
  const handleNewTask = useCallback(() => {
    navigate('/agent/new');
  }, [navigate]);

  /** 项目区「+」：弹添加项目弹窗（本地目录走系统目录选择器；Git 仓库壳侧克隆） */
  const [addProjectOpen, setAddProjectOpen] = useState(false);
  const handleOpenProject = useCallback(() => setAddProjectOpen(true), []);

  /** 「本地目录」卡片：系统目录选择框；取消选择时弹窗保持打开，选完关弹窗再登记 */
  const handlePickLocalProject = useCallback(() => {
    void (async () => {
      let dir: string | null = null;
      try {
        dir = (await openDirectory({ directory: true, multiple: false, title: '选择项目目录（将作为该会话的工作目录与沙箱根）' })) as string | null;
      } catch {
        dir = null; // 浏览器演示（mock 桥）无系统对话框
      }
      if (!dir) {
        if (bridgeKind === 'mock') {
          useAgentStore.setState({ createError: '目录选择需要桌面端（当前为演示桥）：请在 Tauri 宿主中打开项目' });
        }
        return;
      }
      setAddProjectOpen(false);
      await openProjectSessionRef.current(dir);
    })();
  }, [bridgeKind]);

  /** 「Git 仓库」克隆成功：关弹窗，按本地目录同一条链路登记 + 进项目新会话 */
  const handleClonedProject = useCallback((path: string) => {
    setAddProjectOpen(false);
    void openProjectSessionRef.current(path);
  }, []);

  /** 登记项目 + 进项目新建会话页（打开项目/项目行 + 共用；经 ref 解循环依赖）。
   *  2026-11-23 懒创建：登记即时进左栏项目区，会话待首条消息发送时才建 */
  const openProjectSessionRef = useRef<(path: string) => Promise<void>>(async () => undefined);
  openProjectSessionRef.current = async (path: string) => {
    try {
      // workspace 必须用登记行回传的 realpath（与 workspace.list 同串）：
      // 传对话框原始路径会让会话与登记表在左栏按路径分组时字符串不等，
      // 同项目裂成「目录名+绝对路径」两组（2026-11-23 用户报修）
      const item = await registerProject(path);
      navigate(`/agent/new?workspace=${encodeURIComponent(item.path)}`);
    } catch (err: unknown) {
      useAgentStore.setState({ createError: err instanceof Error ? err.message : String(err) });
    }
  };
  /** 稳定引用版（供左栏 memo props；内部经 ref 委派，随渲染刷新实现） */
  const openProjectSession = useCallback((path: string) => openProjectSessionRef.current(path), []);
  /** 移除项目登记（稳定引用，同上） */
  const forgetProjectById = useCallback((id: string) => void useAgentStore.getState().forgetProject(id), []);
  const handleRespond = useCallback(
    (d: PermissionDecision) => {
      respondPermission(d.requestId, d.decision, d.scope, d.editedArgs);
    },
    [respondPermission],
  );

  // ---- 门控对话框（2026-12-03 占位化，取代 2026-11-25「浮于输入框上方的悬浮卡」：
  //      未决审批/提问在消息流下方占位渲染、可折叠，消息滚动区恒在对话框上方；
  //      门控期间 Composer 整条不渲染——高度让给 agent 输出，停止入口平移到对话框
  //      标题栏；流内只留落定结果）----
  /** 当前会话全部未决门控条目（顺序保持流内出现序；常态至多 1 项） */
  const pendingGates = useMemo<GateItem[]>(
    () =>
      items.filter((it): it is GateItem => (it.kind === 'permission' && it.outcome === null) || (it.kind === 'clarify' && it.answer === null)),
    [items],
  );
  /** 门控期间=当前会话有未决审批/提问。Composer 隐藏与对话框显示同以此为准（不用
   *  会话状态判：点「停止」后对话框即刻作废消失，而状态要等运行时回传 idle 才变——
   *  按状态判会出现「对话框已关、输入框没回来、停止入口随对话框一起没了」的空窗；
   *  同源判据下停止一点击输入框即回来（禁用态带停止），随 idle 恢复可输入） */
  const gatesPending = pendingGates.length > 0;
  /** 澄清作答（与 TurnBlock defaultRespondClarify 同款：直调 store，引用稳定） */
  const handleGateClarify = useCallback((questionId: string, s: ClarifySubmit) => {
    void useAgentStore.getState().respondClarify(questionId, s.answers, s.freeText || undefined);
  }, []);
  /** 回合续跑（2026-12-02 收尾卡「重试」）：直调 store，引用稳定（TurnBlock memo
   *  逐条引用比较——流式期间本页每 delta 重渲，inline 闭包会让末回合失去 memo） */
  const handleRetryTurn = useCallback(() => {
    const sid = useAgentStore.getState().activeSessionId;
    if (sid) useAgentStore.getState().resumeTurn(sid);
  }, []);

  /** 会话重命名（2026-11-24 行内编辑提交；store 落库+列表同步，失败 toast） */
  const handleRenameSession = useCallback((id: string, title: string) => {
    void useAgentStore.getState().renameSessionTitle(id, title).catch((err: unknown) => {
      message.error(err instanceof Error ? err.message : '重命名失败');
    });
  }, []);

  /** 会话删除（2026-11-24）：危险确认 → RT 整体清除（回合运行中会被拒）→ 本地
   *  全清；embedded 来源同步解除 IM 映射（下次 @Agent 重建新会话）；删的是当前
   *  打开的会话则回工作台空态 */
  const handleDeleteSession = useCallback(
    (id: string) => {
      Modal.confirm({
        title: '删除会话？',
        content: '会话及其聊天记录、运行历史将整体删除，不可恢复。',
        okText: '删除',
        okButtonProps: { danger: true },
        cancelText: '取消',
        onOk: async () => {
          try {
            await useAgentStore.getState().deleteSession(id);
          } catch (err: unknown) {
            message.error(err instanceof Error ? err.message : '删除失败');
            return;
          }
          void convIdOfSession(id)
            .then((cid) => (cid ? clearEmbeddedSessionId(cid) : undefined))
            .catch(() => undefined);
          if (routeSessionId === id) navigate('/agent');
        },
      });
    },
    [routeSessionId, navigate],
  );

  const status = activeSession?.status;
  // 停止=中断当前轮（2026-11-11）：有在跑的流/工具才显示（入口=发送旁
  // Composer，2026-11-18 头部重复按钮退役；门控期间 Composer 不渲染，入口在
  // GateDock 标题栏）；paused=内部自动暂停
  // （步数超限 2026-12-01 软化后主循环已无生产者，仅 mock/旧镜像残留），
  // 无流可断，只能「结束」；全局杀进程兜底=⌘⇧.
  const canStop = status === 'running' || status === 'waiting_permission' || status === 'waiting_clarify' || status === 'subagent_fanout';
  const modeOption = AGENT_MODE_OPTIONS.find((m) => m.value === activeSession?.mode);
  // 当前会话模型：modelSwitched 维护的值优先，否则取会话行的直达引用；都没有=默认模型
  const modelChoice = (activeSessionId && modelBySession[activeSessionId]) || activeSession?.modelOverride || DEFAULT_MODEL_KEY;

  // ---- 右栏内容坞（D33 2026-11-19）：只按当前会话归属/隔离；无 tab 不渲染 ----
  // 没有 tab 时「添加视图」空态可以展开（D45 §5.3）。入口常驻（2026-12-21 用户报修
  // 「右边的菜单栏没办法展开」）：此前没装带视图的插件时整个入口（头部展开钮 / 页签条
  // 「+」）都不渲染，用户找不到右坞；现在清单的空态自己解释「装带界面的插件后出现」
  const pickerMode = !!activeSession && dockTabs.length === 0 && !previewTarget && dockPickerOpen;
  const dockVisible = !!activeSession && (dockTabs.length > 0 || pickerMode || !!previewTarget);
  const showDock = dockVisible && !dockCollapsed;
  const dockRunning = dockTabs.some((t) => t.type === 'subagent' && runs.some((r) => r.id === t.runId && r.status === 'running'));
  // ---- 会话动态入口（D43 2026-12-02）：当前会话的「现在状态」分区——计划（当前目标）
  //      在前、子任务在后；两者都无=头部不出现。计划取全会话流最后一次被接受的 todo
  //      （会话级现状，不随回合滚动）；子任务数据源=runs（原头部「历史子任务」下拉
  //      同源，随之并入：面板里运行中在前、其余按时间倒序，点行开右坞过程 tab）。
  //      位置=头部右上角（首版 header 下独立行占内容区 30px，用户走查否决）----
  const liveSections = useMemo(
    () =>
      [planSection({ items }), runsSection({ sessionId: activeSessionId ?? '', runs })].filter(
        (s): s is LiveSection => s !== null,
      ),
    [items, activeSessionId, runs],
  );

  // ---- 模型选择（0023；2026-11-26 单档化；2026-12-06 模型直连）：默认 + 本机供应商的
  //      各模型（ModelThinkPicker 面板承载，与思考强度合体；清单读 store）；
  //      回执 modelSwitched 事件驱动 UI ----
  const onSelectModel = useCallback(
    (key: string) => {
      // 'default'=回默认模型 / p:<id>:<model>=直达引用
      switchModel(key === DEFAULT_MODEL_KEY ? undefined : key);
    },
    [switchModel],
  );

  const sessionListNode = (
    <AgentSessionList
      sessions={sessions}
      workspaces={workspaces}
      activeId={activeSessionId}
      createError={createError}
      onSelect={handleSelect}
      onNewTask={handleNewTask}
      onRenameSession={handleRenameSession}
      onDeleteSession={handleDeleteSession}
      onOpenProject={handleOpenProject}
      onNewProjectSession={openProjectSession}
      onForgetProject={forgetProjectById}
      onCollapse={() => setSessionsCollapsed(true)}
    />
  );

  // ---- 会话流渲染（D33 平铺流：AgentStreamView 分组分发；active=末回合运行中）----
  const turnActive = status !== undefined && TURN_ACTIVE_STATUSES.has(status);
  // 消息编辑（2026-12-03）：回填输入框（store 整份替换草稿+登记编辑目标）；
  // 回合运行中不可编辑（编辑发送会回退历史，须先停止）
  const editingHere = !!activeSessionId && editTarget?.sessionId === activeSessionId;
  const handleEditMessage = useCallback(
    (user: Extract<StreamItem, { kind: 'user' }>) => {
      if (!activeSessionId) return;
      startEditMessage(activeSessionId, user);
    },
    [activeSessionId, startEditMessage],
  );
  // 回到底部浮标：离底即常显；三态=离底新增计数 Badge/回合运行中红点/回底。
  // 样式=水平居中吸输入框上缘 + 扁平方形（用户口径 2026-11-18，非聊天页右下圆钮）。
  // 定位祖先=消息滚动区：门控对话框在位时贴对话框上沿（对话框占位不浮盖，无需再随
  // 弹层高度上移）
  const scrollFab = !atBottom ? (
    <FloatButton
      shape="square"
      icon={<ArrowDown size={14} aria-hidden />}
      tooltip={
        awayCount > 0
          ? `${awayCount > 99 ? '99+' : awayCount} 条新输出`
          : turnActive
            ? 'Agent 运行中 · 回到底部'
            : '回到底部'
      }
      badge={
        awayCount > 0
          ? { count: awayCount > 99 ? '99+' : awayCount, size: 'small' }
          : turnActive
            ? { count: 0, dot: true, size: 'small' }
            : undefined
      }
      onClick={() => {
        stickBottomRef.current = true;
        if (activeSessionId) stickBySessionRef.current[activeSessionId] = true;
        setAtBottom(true);
        setAwayCount(0);
        pinBottom();
      }}
      style={{ position: 'absolute', left: '50%', transform: 'translateX(-50%)', bottom: 12, zIndex: 10 }}
    />
  ) : null;
  const streamNode = (
    // 两层包裹（2026-12-03 门控占位化）：
    // - 外层=消息区总高（container-type:size 给 GateDock 的 cqh 限高当参照——本层
    //   尺寸由父 flex 决定不依赖内容，size containment 无副作用）
    // - 内层=消息滚动区（相对定位，浮标以此为定位祖先贴流区底部=对话框上沿；
    //   无对话框时即输入框上沿）；门控对话框是其兄弟节点，占位不浮盖
    // ok 与 degraded/offline 两分支共用（内联于 streamNode）
    <div style={{ position: 'relative', flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', containerType: 'size' }}>
      <div style={{ position: 'relative', flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
        <div
          data-testid="agent-stream"
          style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}
          ref={streamRef}
          onScroll={onStreamScroll}
          onWheel={noteUserGesture}
          onTouchMove={noteUserGesture}
        >
          {/* 内容层：padding/gap 自滚动容器移入（RO 观察本层高度，运行提示挂载等
              非 items 驱动的高度变化也能触发吸底）；底部 padding 28=2026-12-01 用户
              口径「输入框与消息间隔弄大一点」（原 16） */}
          <div ref={streamContentRef} style={{ padding: '16px 16px 28px', display: 'flex', flexDirection: 'column', gap: 14 }}>
            <AgentStreamView
              items={items}
              onRespond={handleRespond}
              active={turnActive}
              onShareTurn={embeddedConvId ? shareTurnToConv : undefined}
              onRetry={turnActive ? undefined : handleRetryTurn}
              onEditMessage={handleEditMessage}
              canEditMessages={!turnActive}
              editingUserKey={editingHere ? editTarget?.userKey : undefined}
              sessionId={activeSessionId ?? undefined}
            />
          </div>
        </div>
        {scrollFab}
      </div>
      {/* 门控对话框：未决审批/提问占位在消息流下方（可折叠，标题栏带停止）；
          门控期间 Composer 不渲染——二者同一判据 gatesPending，输入区被对话框替换。
          对话框出没/折叠引起的流区高度变化由上面的内容层 RO 同例观察滚动容器贴底 */}
      <GateDock items={pendingGates} onRespond={handleRespond} onClarify={handleGateClarify} onStop={stopActive} />
      {/* 连接态提示层（2026-12-25）：叠在流上方、以本层为定位祖先（position:relative），
          与 StateView degraded 同视觉但不套 children——流容器永不换父。offline 不叠
          面纱（2026-12-26 用户报修「写着 Agent 不受影响、面纱却盖住输出」）：提示改挂页头小标签 */}
      {streamState === 'degraded' ? (
        <div
          style={{
            position: 'absolute',
            top: 0,
            left: 0,
            right: 0,
            background: token.colorWarningBg,
            color: token.colorWarning,
            fontSize: token.fontSizeSM,
            textAlign: 'center',
            padding: '4px 0',
            zIndex: 2,
            pointerEvents: 'none',
          }}
        >
          {degradedText}
        </div>
      ) : null}
    </div>
  );

  // 会话输入区共用 props（底部横条 / 空会话居中浮卡同套：会话已存在，发送走
  // sendText；空会话居中=2026-11-23 用户口径「无聊天历史不沉底」，zcode 同款）
  const composerProps = {
    // 草稿按会话键存 store（2026-12-02）：居中/底部两种形态同键——空会话发出首条后
    // 从居中切到底部不丢；切会话各存各的，不再把 A 的半句带进 B。无选中会话时
    // composerProps 不被渲染，'' 仅满足类型
    draftKey: draftKeyForSession(activeSessionId ?? ''),
    disabled: composerState.disabled,
    disabledHint: composerState.hint,
    canStop,
    // 运行中/子任务执行中=补充指令形态（D49 steer）：输入可用、发送钮「补充」
    steer: composerState.steer,
    // 发送即强制吸底（2026-12-01 用户口径：用户新发消息一定拉到最底——覆盖上滚
    // 浏览历史中发送的场景；先行翻 stick 标志，提问行落流后 RO/轮询跟随自然接管）。
    // 编辑态（2026-12-03）发送=回退目标消息及其后全部回答再按新文本重发；
    // 返回 false 时 Composer 快照还原草稿
    onSend: (text: string, attachments: AttachmentPayload[]) => {
      stickBottomRef.current = true;
      if (activeSessionId) stickBySessionRef.current[activeSessionId] = true;
      setAtBottom(true);
      setAwayCount(0);
      pinBottom();
      if (editingHere) return submitEdit(activeSessionId ?? '', text, attachments);
      // 返回 Promise 给 Composer：拒绝时 Composer 还原草稿（catch 吞掉——撤回+系统行
      // 已在 store withdrawRejectedMessage 做，这里只防 unhandled rejection）。
      // 发出即 true（受理形态 turn/steer 由 store 回写乐观行，Composer 不关心）
      return sendText(text, attachments).then(() => true).catch(() => false);
    },
    onStop: stopActive,
    notice: editingHere ? (
      <Flex
        align="center"
        gap={6}
        style={{
          marginBottom: 6,
          padding: '5px 10px',
          borderRadius: 8,
          border: `1px solid ${token.colorPrimaryBorder}`,
          background: `color-mix(in srgb, ${token.colorPrimary} 8%, transparent)`,
          fontSize: 12,
          color: token.colorPrimary,
        }}
      >
        <Pencil size={12} aria-hidden />
        <span style={{ flex: 1, minWidth: 0 }}>
          正在编辑历史消息：发送后将替换该消息，并移除其后的全部回答（已改动的文件不回退）
        </span>
        <Button
          variant="text"
          size="small"
          icon={<X size={12} aria-hidden />}
          onClick={cancelEditMessage}
          title="取消编辑（保留原消息与其回答）"
        >
          取消
        </Button>
      </Flex>
    ) : undefined,
    commands: pluginCommands,
    statusInfo: (
      <ContextUsageMeter
        usage={activeSessionId ? usageBySession[activeSessionId] : undefined}
        totals={activeSessionId ? usageTotalsBySession[activeSessionId] : undefined}
        modelHint={modelChoice === DEFAULT_MODEL_KEY ? undefined : modelChoice}
      />
    ),
    modePicker: (
      <Dropdown menu={modeMenu} trigger={['click']}>
        <Button
          variant="secondary"
          size="small"
          icon={<ShieldCheck size={13} aria-hidden />}
          title="切换权限模式（本会话即时生效）"
        >
          {modeOption?.label ?? activeSession?.mode}
        </Button>
      </Dropdown>
    ),
    modelPicker: (
      <ModelThinkPicker value={modelChoice} onSelect={onSelectModel} />
    ),
  };
  // 空会话居中输入（头部保留：标题/状态/回到聊天等照常可用）
  const emptyComposeNode = (
    <div
      style={{
        flex: 1,
        minHeight: 0,
        display: 'flex',
        flexDirection: 'column',
        alignItems: 'center',
        justifyContent: 'center',
        gap: 14,
        padding: 24,
        overflowY: 'auto',
      }}
    >
      <Typography.Text type="secondary" style={{ fontSize: 13 }}>
        向 Agent 描述一个任务试试（支持文件定位、命令执行与审批）
      </Typography.Text>
      <div style={{ width: '100%', maxWidth: 760 }}>
        <Composer {...composerProps} centered autoFocus />
      </div>
    </div>
  );

  return (
    // minHeight:0（2026-11-26 工作台高度溢出修复）：MainLayout Content 改纵向 flex
    // 后本根成为主轴 flex 项，缺省 min-height:auto 按内容最小高度撑页——会话列表/长流
    // 把整页顶出容器，底部 Composer 被裁出窗口（文档层 overflow:hidden 不滚动）；
    // 归零后页高恒等 Content，长内容由内层各滚动容器（minHeight:0 链）消化
    <div style={{ flex: 1, minWidth: 0, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
      <AgentSubNav />
      <div style={{ flex: 1, minHeight: 0, display: 'flex' }}>
        {/* 左：会话列表（六态）；整体可折叠成细条（会话多时让宽给中栏） */}
        <section
          style={{
            width: sessionsCollapsed ? 44 : sessionsResizable ? sessionsSplit.width : bp === 'S' ? 180 : 232,
            flexShrink: 0,
            display: 'flex',
            flexDirection: 'column',
            alignItems: sessionsCollapsed ? 'center' : undefined,
            gap: sessionsCollapsed ? 6 : undefined,
            padding: sessionsCollapsed ? '8px 0' : undefined,
            borderRight: `1px solid ${token.colorBorderSecondary}`,
            minHeight: 0,
            background: surface.chrome,
          }}
        >
          {sessionsCollapsed ? (
            <>
              <Button variant="text" icon={<PanelLeftOpen size={16} aria-hidden />} onClick={() => setSessionsCollapsed(false)} title="展开会话列表" />
              {/* 折叠细条上的阻塞指示（2026-12-10）：有会话等你审批/选择时出警示点，
                  点开直达该会话——细条态下它是唯一能提示「有会话卡住」的信号 */}
              <Badge count={blockedTotal} size="small" title={`${blockedTotal} 个会话等你处理（审批/选择）`}>
                <Button
                  variant="text"
                  icon={<ShieldAlert size={16} aria-hidden />}
                  onClick={() => {
                    if (blockedTotal === 0) return;
                    setSessionsCollapsed(false);
                    const hit = sessions.find((s) => isBlockedStatus(s.status));
                    if (hit) handleSelect(hit.id);
                  }}
                  disabled={blockedTotal === 0}
                  title={blockedTotal > 0 ? `${blockedTotal} 个会话等你处理（点击直达）` : '没有等你处理的会话'}
                  style={{ color: blockedTotal > 0 ? token.colorWarning : undefined }}
                />
              </Badge>
              <Button variant="text" icon={<Plus size={16} aria-hidden />} onClick={handleNewTask} title="新建任务会话" />
            </>
          ) : listState === 'ok' ? ( // 空库也属 ok——三分区各自空提示（listState 无 'empty' 值，死比较清偿）
            /* 0 会话也直接给三分区列表（2026-11-23 用户口径「不应该是分项目/日常对话/任务
               三个栏吗」）：三分区各自带空提示（还没有项目→打开项目 / 日常对话来源说明 /
               任务区点 + 新建），此前空库走 StateView 空态卡，只留一个「新建任务会话」
               按钮，把分区结构整个藏掉了；加载中/错误/离线仍走下面的六态壳 */
            sessionListNode
          ) : (
            <StateView
              state={listState}
              skeleton={<SkeletonList count={6} />}
              error={new Error(sessionsError ?? '会话列表加载失败')}
              onRetry={() => void init()}
              degradedText={degradedText ?? undefined}
            >
              {sessionListNode}
            </StateView>
          )}
        </section>
        {sessionsResizable ? <SplitHandle bind={sessionsSplit.bind} /> : null}

        {/* 中：会话视图 / 新建会话页（/agent/new 懒创建——居中输入，无会话头/右坞） */}
        <section style={{ flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          {/* key=workspace：任务⇄项目/换项目即重挂，重置本页瞬态（发送中/错误提示）。
              草稿（文字/附件/模式）按 workspace 键存 store——不跨上下文带入，切走回来
              各自恢复；同上下文重复点 + URL 不变，实例不重挂 */}
          {isCompose && composeWorkspace !== null ? (
            <AgentComposeView key={composeWorkspace} workspace={composeWorkspace} pluginCommands={pluginCommands} />
          ) : activeSession ? (
            <>
              <header
                style={{
                  flexShrink: 0,
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  padding: '8px 16px',
                  borderBottom: `1px solid ${token.colorBorderSecondary}`,
                  minHeight: 52,
                  background: surface.chrome,
                }}
              >
                <div
                  style={{ minWidth: 0, marginRight: 8 }}
                  title={activeSession.workspace ? displayPath(activeSession.workspace) : embeddedConvId ? '聊天会话（IM 来源）· 无工作目录' : '任务会话 · 无工作目录'}
                >
                  <Typography.Text strong ellipsis style={{ display: 'block', maxWidth: 220, fontSize: 14 }}>
                    {activeSession.title}
                  </Typography.Text>
                  <Typography.Text type="secondary" ellipsis style={{ display: 'block', maxWidth: 220, fontSize: 12 }}>
                    {activeSession.workspace
                      ? `${workspaces.find((w) => w.path === activeSession.workspace)?.name ?? activeSession.workspace.split(/[\\/]/).filter(Boolean).pop()} · ${displayPath(activeSession.workspace)}`
                      : embeddedConvId
                        ? '聊天会话 · 无工作目录'
                        : '任务会话 · 无工作目录'}
                  </Typography.Text>
                </div>
                {/* 模式/模型选择 2026-11-11 挪入输入框（Composer）；头部只留状态 */}
                {/* 状态徽标（D11 §3 枚举中文） */}
                <Tag color={statusTagColor(activeSession.status)} style={{ flexShrink: 0 }}>
                  {SESSION_STATUS_LABELS[activeSession.status]}
                </Tag>
                {/* WS 离线：Agent 会话是本地能力、照常可用——只挂小标签不盖流
                    （全局横幅 MainLayout 负责「已离线，正在重连」） */}
                {connStatus === 'offline' ? (
                  <Tag icon={<WifiOff size={11} aria-hidden />} title="离线中：Agent 会话为本地能力，不受影响" style={{ flexShrink: 0, marginInlineEnd: 0 }} data-testid="agent-offline-tag">
                    离线
                  </Tag>
                ) : null}
                {/* 右侧：会话动态入口（计划/子任务 chip，D43）+ 回到聊天 + 展开右坞。
                    minWidth:0 让这一组可缩——头部空间紧张时 chip 先省略号（标题块随之
                    让位），动作钮不缩 */}
                <Flex align="center" gap={8} style={{ marginLeft: 'auto', minWidth: 0 }}>
                  {/* key=会话 id——切会话重挂，面板展开态不跨会话沿用 */}
                  <SessionLiveChips key={activeSession.id} sections={liveSections} />
                  {embeddedConvId ? (
                    <Button variant="text" style={{ flexShrink: 0 }} onClick={() => navigate(`/im/c/${embeddedConvId}`)} title="回到来源聊天会话">
                      <MessageCircle size={12} aria-hidden />
                      回到聊天
                    </Button>
                  ) : null}
                  {/* 历史子任务入口已并入会话动态入口的子任务分区（D43 2026-12-02：
                      重启后子任务卡不在流里时，从那里点行开右坞过程 tab） */}
                  {/* 右栏内容坞收起态 → 展开入口（右上角）；运行中圆点提示。
                      展开态时收起按钮在内容坞 tab 条最右（AgentRightDock） */}
                  {/* 右栏收起态 → 展开入口（2026-12-27 用户报修「最右边点不开」）：此前
                      只在 dockVisible（已有 tab）时出按钮，而收起是持久化的——装了带视图
                      的插件、没开过 tab 时，收起后头部没有任何入口能把右坞叫回来。
                      2026-12-21 起有会话就出：有 tab 回 tab 条，没 tab 直接进「添加视图」
                      清单（没装带视图的插件时清单是空态说明） */}
                  {activeSession && dockCollapsed ? (
                    <Badge dot={dockRunning} offset={[-2, 2]}>
                      <Button
                        variant="text"
                        size="small"
                        style={{ flexShrink: 0 }}
                        onClick={() => {
                          setDockCollapsed(false);
                          if (dockTabs.length === 0 && !previewTarget) setDockPickerOpen(true);
                        }}
                        title={dockRunning ? '展开右栏（有子任务运行中）' : dockTabs.length > 0 || previewTarget ? '展开右栏' : '添加视图（插件界面）'}
                        icon={<PanelRightOpen size={16} aria-hidden />}
                        data-testid="bbc-dock-expand"
                      />
                    </Badge>
                  ) : null}
                  {/* 展开态、没有 tab、清单被返回钮关掉（pickerOpen=false 右坞随之不渲染）：
                      「添加视图」常驻，能再次打开清单 */}
                  {activeSession && !dockCollapsed && dockTabs.length === 0 && !previewTarget && !dockPickerOpen ? (
                    <Button
                      variant="text"
                      size="small"
                      style={{ flexShrink: 0 }}
                      onClick={() => setDockPickerOpen(true)}
                      title="添加视图（插件界面）"
                      icon={<PanelRightOpen size={16} aria-hidden />}
                      data-testid="bbc-dock-picker-open"
                    />
                  ) : null}
                  {/* 「结束」已移除（2026-11-11 会话不死裁决）；「停止」入口在
                      发送旁（2026-11-18 走查：头部与 Composer 重复展示退役） */}
                </Flex>
              </header>

              {streamState === 'empty' ? (
                emptyComposeNode
              ) : streamState === 'loading' ? (
                // 历史未回填完：骨架屏（流容器不挂——回填完首次渲染走下方 items effect
                // 二次恢复，2026-12-12 口径）
                <StateView state="loading" skeleton={<SkeletonStream count={5} />} />
              ) : (
                <>
                  {/* ok/degraded/offline 三态共用 streamNode 原位渲染（2026-12-25 用户报修
                      「聊天记录像定时刷新、跳回最早那轮到顶」）：此前 ok 直渲染、其余
                      套 StateView——两分支父节点结构不同，WS 心跳 60s 无下行判半开 →
                      offline → 重连 online 的每次翻转都把流子树卸载重建，scrollTop 归零
                      （=跳到最早一轮的顶部）；贴底态由 RO 重挂拉回只闪一下，上滚浏览
                      历史时位置直接丢。连接态提示层叠在 streamNode 内部（见其尾部），
                      流容器永不换父、不再重挂 */}
                  {streamNode}

                  {/* 门控期间（有未决审批/提问）Composer 整条不渲染（2026-12-03 用户
                      口径：输入区全部去掉，高度让给 agent 输出；停止入口在对话框
                      标题栏）。卸载不丢草稿——草稿按会话键存 store */}
                  {gatesPending ? null : <Composer {...composerProps} />}
                </>
              )}
            </>
          ) : streamState === 'loading' ? (
            <StateView state="loading" skeleton={<SkeletonStream count={5} />} />
          ) : (
            <StateView state="empty" emptyText="从左侧选择或新建一个会话" emptyAction={<Button onClick={handleNewTask}>新建任务会话</Button>} />
          )}
        </section>

        {/* 右：内容坞（D33 2026-11-19：无固定 tab、按当前会话归属/隔离；
            可拖宽 + 右上角收起；无 tab 时整坞不渲染） */}
        {showDock && activeSession ? <SplitHandle bind={dockSplit.bind} /> : null}
        {showDock && activeSession ? (
          <aside
            ref={dockSplit.paneRef}
            style={{
              width: dockSplit.width,
              flexShrink: 0,
              display: 'flex',
              flexDirection: 'column',
              borderLeft: `1px solid ${token.colorBorderSecondary}`,
              background: surface.chrome,
              overflow: 'hidden',
              minHeight: 0,
            }}
          >
            {pickerMode ? <DockPickerPanel /> : <AgentRightDock session={activeSession} runs={runs} />}
          </aside>
        ) : null}
      </div>
      <AddProjectModal
        open={addProjectOpen}
        onClose={() => setAddProjectOpen(false)}
        onPickLocal={handlePickLocalProject}
        onCloned={handleClonedProject}
        onOpenExisting={handleClonedProject}
      />
    </div>
  );
}
