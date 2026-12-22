/**
 * 应用壳（D01 §4/§5）：
 * - 路由总表：/auth 认证 + 受保护主布局（/im 默认落点，其余一级导航占位）
 * - WS 生命周期：登录后连接、登出断开；重连成功触发增量同步（14 篇 §4.2）
 */

import { useEffect, useState, type ReactNode } from 'react';
import { BrowserRouter, Navigate, Route, Routes, useLocation, useNavigate } from 'react-router-dom';
import { useQueryClient } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import { useAuthStore, isTauriHost } from '../features/auth/store/auth';
import { WorkspaceSetupGate } from '../features/auth/pages/WorkspaceSetupGate';
import { ensureDeviceId } from '../shared/deviceId';
import { OidcConfirmCard } from '../features/auth/components/OidcConfirmCard';
import { useVoicePacksSync, playVoice } from '../shared/voice/playVoice';
import { LoginPage } from '../features/auth/pages/LoginPage';
import { SetupPage } from '../features/auth/pages/SetupPage';
import { ChatPage } from '../features/im/pages/ChatPage';
import { FavoritesPage } from '../features/im/pages/FavoritesPage';
import { NotificationCenterPage } from '../features/im/pages/NotificationCenterPage';
import { ContactsPage } from '../features/contacts/pages/ContactsPage';
import { KbShellPage } from '../features/kb/pages/KbShellPage';
import { MyArticlesPage } from '../features/kb/pages/MyArticlesPage';
import { APP_NAME } from '../shared/brand';
import { SearchPage } from '../features/kb/pages/SearchPage';
import { SpaceBrowsePage } from '../features/kb/pages/SpaceBrowsePage';
import { MailPage } from '../features/mail/pages/MailPage';
import { ExpertLibraryPage } from '../features/expert/pages/ExpertLibraryPage';
import { digestOf, useImStore } from '../features/im/store/im';
import { mapMsgNew } from '../features/im/api/im';
import { bindScreenshotEvents } from '../features/im/utils/screenshot';
import { AgentWorkbenchPage } from '../features/agent/pages/AgentWorkbenchPage';
import { SchedulesPage } from '../features/agent/pages/SchedulesPage';
import { EvolutionPage } from '../features/agent/pages/EvolutionPage';
import { AgentSettingsPage } from '../features/agent/pages/AgentSettingsPage';
import { McpSettingsPage } from '../features/agent/pages/McpSettingsPage';
import { PluginPage } from '../features/eco/pages/PluginPage';
import { PluginAppsPage } from '../features/eco/ui/PluginAppsPage';
import { PluginNavRoute } from '../features/eco/ui/PluginNavLayer';
import { ensureAgentEventSubscribed, useAgentStore } from '../features/agent/store/agent';
import { isLocallyReported, notifyAgentDone, notifyScheduleApproval } from '../features/agent/bridge/notify';
import { setNotificationActionHandler } from '../features/agent/bridge/notify';
import { scheduleSyncCalendar } from '../features/agent/bridge/schedule';
import { isTauriAvailable } from '../features/agent/bridge/tauri';
import { AdminLayout } from '../features/admin/pages/AdminLayout';
import { DashboardPage } from '../features/admin/pages/DashboardPage';
import { OidcClientsPage } from '../features/admin/pages/OidcClientsPage';
import { ClientReleasePage } from '../features/admin/pages/ClientReleasePage';
import { SkillsPage } from '../features/admin/pages/SkillsPage';
import { OrgDirectoryPage } from '../features/admin/pages/OrgDirectoryPage';
import { RolesPage } from '../features/admin/pages/RolesPage';
import { NoticesPage } from '../features/admin/pages/NoticesPage';
import { CalendarPage } from '../features/admin/pages/CalendarPage';
import { AgentGovernancePage } from '../features/admin/pages/AgentGovernancePage';
import { PluginGovernancePage } from '../features/admin/pages/PluginGovernancePage';
import { KbGovernancePage } from '../features/admin/pages/KbGovernancePage';
import { PoliciesPage } from '../features/admin/pages/PoliciesPage';
import { StickersPage } from '../features/admin/pages/StickersPage';
import { AuditPage } from '../features/admin/pages/AuditPage';
import { resolveWsBase, wsClient } from '../shared/api/ws';
import { bindWsToConnectionStore, useConnectionStore } from '../shared/store/connection';
import { logoutWithNotice } from '../features/auth/store/auth';
import { onPush as onNotifAutomationPush, resync as resyncNotifAutomation } from '../features/agent/bridge/notificationAutomation';
import type { MsgNewPayload, NotificationPushPayload } from '../features/im/model/types';
import { MainLayout } from './MainLayout';
import { ComingSoon } from '../shared/ui/ComingSoon';
import { SettingsLayout } from '../features/settings/pages/SettingsLayout';
import { ProfileSettingsPage } from '../features/settings/pages/ProfileSettingsPage';
import { ShortcutSettingsPage } from '../features/settings/pages/ShortcutSettingsPage';
import { GeneralSettingsPage } from '../features/settings/pages/GeneralSettingsPage';
import { NotificationSettingsPage } from '../features/settings/pages/NotificationSettingsPage';
import { TransferSettingsPage } from '../features/settings/pages/TransferSettingsPage';
import { AuthorizedAppsPage } from '../features/settings/pages/AuthorizedAppsPage';
import { AboutPage } from '../features/settings/pages/AboutPage';
import { sendEventNotification, sendSystemNotification } from '../features/agent/bridge/notify';
import { startUpdaterAutoCheck } from '../features/settings/updater';
import { Flex, Spin, Typography, message as antdMessage, theme } from 'antd';
import { DevPanel } from '../shared/ui/DevPanel';
import { toggleDevPanel } from '../shared/log/devlog';

/** WS 基址：显式 VITE_WS_BASE > 同源推导自 VITE_API_BASE（统一入口路径分流，见 ws.ts） */
const WS_BASE: string = resolveWsBase();
/** mock 模式（无后端纯演示）：显式 VITE_USE_MOCK=1 才启用桩数据，默认连真实后端（D18 翻转） */
const USE_MOCK: boolean = import.meta.env.VITE_USE_MOCK === '1';

/**
 * 「登出中」全屏遮罩（D40）：logout 置 loggingOut 后立即上屏，壳在遮罩下按序清理
 * （服务端吊销 → 停 RT/切空用户 → 弃钥匙串凭据 → 清本地缓存），完成后整页重载。
 * 配色取 antd token（随 D27 主题联动）
 */
function LogoutOverlay() {
  const { token } = theme.useToken();
  return (
    <Flex vertical align="center" justify="center" gap={12} style={{ height: '100vh', background: token.colorBgLayout }}>
      <Spin size="large" />
      <Typography.Text type="secondary">正在退出登录…</Typography.Text>
    </Flex>
  );
}

/** 认证门卫：无凭据强制跳 /auth（D01 §4.2） */
function RequireAuth({ children }: { children: ReactNode }) {
  const token = useAuthStore((s) => s.token);
  const mustChangePwd = useAuthStore((s) => !!s.user?.must_change_pwd);
  const location = useLocation();
  if (!token) return <Navigate to="/auth" replace state={{ from: location.pathname }} />;
  // 首登强制改密（D11）：token 已发但未改密——全部业务路由拦回 /auth 二步表单
  if (mustChangePwd) return <Navigate to="/auth" replace />;
  return <>{children}</>;
}

/** WS 连接生命周期与全局绑定（装配副作用集中于此） */
/**
 * 紧急停止全局键（E7/OQ-C30：⌘⇧. 主窗任意路由可触发；主窗 toast+系统通知
 * 双通道多屏提示——系统通知覆盖主窗不在前台/最小化场景）。
 */
function useEmergencyStopHotkey(): void {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // ⌘⇧. / Ctrl+Shift+.（09 篇 INT-AG-12；period 在 mac 中文输入法下 key 值兼容 '。'）
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && (e.key === '.' || e.key === '。')) {
        e.preventDefault();
        const { emergencyStop } = useAgentStore.getState();
        emergencyStop();
        // 多屏提示（OQ-C30）：主窗 toast + 系统通知（免打扰不拦——紧急语义优先于偏好闸门）
        window.dispatchEvent(new CustomEvent('bbc:toast', { detail: '已触发紧急停止：Agent 进程终止、未决审批作废' }));
        void sendSystemNotification(`${APP_NAME} · 紧急停止`, 'Agent 进程已终止，未决审批已作废');
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
}

/** dev 刷新键（2026-11-11 真机排查补）：Tauri webview 无原生 ⌘R——卡流/旧模块
 *  时手动整页重载（生产构建不挂）。⌘R / ⌘⇧R / Ctrl 系同构 */
function useDevReloadHotkey(): void {
  useEffect(() => {
    if (!import.meta.env.DEV) return;
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === 'r') {
        e.preventDefault();
        window.location.reload();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
}

/** 开发者面板键（2026-11-23 开发者模式）：⌘⇧D / Ctrl+Shift+D 全局开关——生产包无
 * devtools 时现场排查第一入口（错误/网络/WS 事件环形日志，见 shared/log/devlog.ts） */
function useDevPanelHotkey(): void {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === 'd') {
        e.preventDefault();
        toggleDevPanel();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
}

/** 全局轻提示（bbc:toast CustomEvent → antd message；E7 紧急停止等主窗提示） */
function useGlobalToast(): void {
  const [api, contextHolder] = antdMessage.useMessage();
  useEffect(() => {
    const onToast = (e: Event) => {
      api.warning((e as CustomEvent<string>).detail);
    };
    window.addEventListener('bbc:toast', onToast);
    return () => window.removeEventListener('bbc:toast', onToast);
  }, [api]);
  // 挂到路由树外层（render 里消费 contextHolder）
  (window as unknown as { __bbcToastHolder?: unknown }).__bbcToastHolder = contextHolder;
}

/**
 * 通知中心推送 → 桌面系统通知（2026-12-28，D03 §3.9 补齐）：kind 语义见 im/model/types。
 * 只在窗口不在前台时弹（sendEventNotification 内部判定）；mention/reply 另受「@我特别提醒」开关。
 * 节流键：会话类共用 `conv:<id>`（与 msg.new 通知共键——同一条消息不会弹两次），
 * 系统事件按来源、公告/Agent 完成按 kind。
 */
function pushToDesktopNotification(payload: NotificationPushPayload): void {
  const bump = payload.count > 1 ? `（×${payload.count}）` : '';
  const title = `${payload.title}${bump}`;
  const convKey = payload.conv_id ? `conv:${payload.conv_id}` : `notif:${payload.kind}`;
  const convPath = payload.conv_id ? `/im/c/${payload.conv_id}` : '/notifications';
  switch (payload.kind) {
    case 'mention':
    case 'reply':
      void sendEventNotification({
        title,
        body: payload.digest,
        key: convKey,
        mentionOnly: true,
        target: { path: convPath },
      });
      return;
    case 'apply':
      void sendEventNotification({ title, body: payload.digest, key: convKey, target: { path: convPath } });
      return;
    case 'integration':
      void sendEventNotification({
        title,
        body: payload.digest,
        key: `notif:${payload.meta?.system ?? 'system'}`,
        target: { path: '/notifications?kind=system' },
      });
      return;
    case 'announcement':
      void sendEventNotification({
        title,
        body: payload.digest,
        key: 'notif:announcement',
        target: { path: '/notifications?kind=announcement' },
      });
      return;
    case 'agent_done':
      void sendEventNotification({ title, body: payload.digest, key: 'notif:agent_done', target: { path: '/agent' } });
      return;
  }
}

function useWsLifecycle(): void {
  const token = useAuthStore((s) => s.token);
  const user = useAuthStore((s) => s.user);
  const refreshPerms = useAuthStore((s) => s.refreshPerms);
  const setMyUid = useImStore((s) => s.setMyUid);
  const queryClient = useQueryClient();

  // 组合层注入：IM 判定"己方消息"用（features 间禁止横向 import，D01 §12.2）
  useEffect(() => {
    setMyUid(user?.uid ?? '');
  }, [user, setMyUid]);

  useEffect(() => {
    bindWsToConnectionStore();
    // 重连成功 → 精准失效 IM 缓存并触发重拉（正式版走 GET /sync 增量落库）
    wsClient.onResync = () => {
      void queryClient.invalidateQueries({ queryKey: ['im'] });
      // D55：离线期间到达的系统通知按时效补做自动分析（登录首连同样经这里）
      void resyncNotifAutomation();
    };
    // 被踢下线（D55 单设备在线）：WS 4001 / 重连握手被 401 拒 → 既有登出链 + 提示。
    // logout 整页重载会冲掉当场 toast，故提示另经 logoutWithNotice 带到登录页再弹一次
    const kicked = () => {
      window.dispatchEvent(new CustomEvent('bbc:toast', { detail: '账号已在其它设备登录' }));
      void logoutWithNotice('账号已在其它设备登录');
    };
    wsClient.onAuthError = kicked;
    // 通知中心（D03 §3.9 PIM-09）：notification.new → 通知域失效（列表各分组 + 铃铛红点）。
    // 绑定在应用壳层：任何页面（含 /im/notifications 自身）收到推送都即时刷新。
    // 先交 D55 执行器：带 action=analyze 的系统通知按实时路径起分析会话（推送本身=在线）
    const offNotification = wsClient.on<NotificationPushPayload>('notification.new', (payload) => {
      onNotifAutomationPush(payload);
      void queryClient.invalidateQueries({ queryKey: ['im', 'notifications'] });
      // 桌面系统通知（2026-12-28）：角标看不见的场景（窗口在后台/最小化）靠它触达
      pushToDesktopNotification(payload);
    });
    // IM 新消息桌面通知（2026-12-28）：非当前会话、非自己发 → 系统通知（窗口在前台时由
    // sendEventNotification 静默）；同会话共用 `conv:<id>` 节流键，与 @我/回复我 通知不双响
    const offMsgNew = wsClient.on<MsgNewPayload>('msg.new', (payload) => {
      const st = useImStore.getState();
      if (payload.sender_id === st.myUid) return;
      if (payload.conv_id === st.activeConvId) return;
      // 被 @ 的消息留给 notification.new 的 mention 通知（带「@你」语义，受 @我 开关单独控制）
      if (payload.mentions?.some((m) => m.all || m.uid === st.myUid)) return;
      const msg = mapMsgNew(payload);
      const conv = st.convs.find((c) => c.id === payload.conv_id);
      const digest = digestOf(msg);
      void sendEventNotification({
        key: `conv:${payload.conv_id}`,
        title: conv?.name || msg.senderName || '新消息',
        body: conv?.type === 1 ? digest : `${msg.senderName}: ${digest}`,
        target: { path: `/im/c/${payload.conv_id}` },
      });
    });
    // 服务端踢线推送（账号在其它设备登录）：先断 WS 止住重连，再走登出链
    const offForceLogout = wsClient.on('force.logout', () => {
      wsClient.disconnect();
      kicked();
    });
    // Agent 任务终态跨端通知（14 篇 §3.3 OQ-C32）：其它端上报的 run 完成 →
    // 系统通知触达；本端刚上报过的 run 自滤（本地通知已负责，防双响）。
    // 工作台在 /agent 时顺带刷新 run 面板（后台完成的 run 跨端也实时可见）
    const offAgentTask = wsClient.on('agent.task.completed', (raw) => {
      const t = raw as {
        run_id: string; kind: string; status: string; session_id: string;
        title?: string; summary?: string;
      };
      if (isLocallyReported(t.run_id)) return;
      const outcome = t.status === 'failed' ? '失败' : '完成';
      void notifyAgentDone(
        `任务${outcome}${t.title ? `：${t.title}` : ''}`,
        (t.summary ?? t.run_id).slice(0, 80),
      );
      playVoice('done');
      if (window.location.pathname.startsWith('/agent')) {
        useAgentStore.getState().loadRuns(t.session_id);
      }
    });
    // 权限实时生效（03 篇 §4）：授权/收回/角色变更 → perm.changed → 重拉 /me/permissions
    // 更新 auth store（管理入口与模块树显隐即时收窄；进行中操作由服务端守卫 2001 拒绝）
    const offPermChanged = wsClient.on('perm.changed', () => {
      void refreshPerms();
    });
    return () => {
      wsClient.onResync = null;
      wsClient.onAuthError = null;
      offNotification();
      offMsgNew();
      offForceLogout();
      offAgentTask();
      offPermChanged();
    };
  }, [queryClient, refreshPerms]);

  // 截图（2026-12-09）：全局快捷键 shot://hotkey → 抓屏开覆盖窗；覆盖窗完成 shot://done
  // → 广播给当前会话输入框插卡（无人消费=只在剪贴板，toast 提示）。绑定在壳层：
  // 任意路由都能被快捷键唤醒
  useEffect(() => {
    if (!isTauriHost()) return;
    return bindScreenshotEvents();
  }, []);

  // D35 定时任务（纯本地）：壳事件 → 本地系统通知（完成/等待审批）
  useEffect(() => {
    if (!isTauriAvailable()) return;
    let un: (() => void) | null = null;
    let disposed = false;
    void import('@tauri-apps/api/event').then(({ listen }) =>
      listen<{
        kind: string;
        run?: { status: string; error?: string | null; summary?: string | null };
      }>('schedule://event', (e) => {
        const p = e.payload;
        if (p.kind === 'run_finished' && p.run) {
          const ok = p.run.status === 'success';
          void notifyAgentDone(
            ok ? '定时任务完成' : '定时任务失败',
            (p.run.error || p.run.summary || '').slice(0, 100) || '打开 Agent → 定时任务查看详情',
          );
        } else if (p.kind === 'run_changed' && p.run?.status === 'waiting_approval') {
          void notifyScheduleApproval(
            '定时任务等待审批',
            '打开 Agent → 定时任务 → 历史 → 去审批',
          );
        }
      }),
    ).then((off) => {
      if (disposed) off();
      else un = off;
    });
    return () => {
      disposed = true;
      un?.();
    };
  }, []);

  // D35：登录后同步工作日日历（今年+明年，失败静默；用户可在任务页手动同步）
  useEffect(() => {
    if (!token || USE_MOCK || !isTauriAvailable()) return;
    const y = new Date().getFullYear();
    void scheduleSyncCalendar(y).catch(() => {});
    void scheduleSyncCalendar(y + 1).catch(() => {});
  }, [token]);

  useEffect(() => {
    if (token && !USE_MOCK) {
      // 稳定设备号（D28 批0）：Rust 持久化 uuid 单源——替换 dev-device 硬编码
      void ensureDeviceId().then((did) => wsClient.connect(WS_BASE, token, did));
    } else {
      wsClient.disconnect();
    }
    return () => wsClient.disconnect();
  }, [token]);

  // mock 模式下连接状态机视为在线（便于纯前端走查六态）
  const setStatus = useConnectionStore((s) => s.setStatus);
  useEffect(() => {
    if (USE_MOCK) setStatus('online');
  }, [USE_MOCK, setStatus]);
}

/**
 * 系统通知点击 → 应用内直达（2026-12-28）：notify 侧只维护 id→目标映射，
 * 路由与工作台会话切换在这里做（必须在 BrowserRouter 内注册）。
 * 主窗可能隐在托盘（2026-12-29 关闭到托盘）：先把窗口拉到前台再直达，否则导航发生在看不见的窗口里。
 */
function NotificationActionBridge() {
  const navigate = useNavigate();
  useEffect(() => {
    setNotificationActionHandler((t) => {
      if (isTauriAvailable()) void invoke('win_show_main').catch(() => {});
      if (t.sessionId) useAgentStore.getState().selectSession(t.sessionId);
      navigate(t.path);
    });
    return () => setNotificationActionHandler(null);
  }, [navigate]);
  return null;
}

export function App() {
  useWsLifecycle();
  useVoicePacksSync(); // 语音提醒：已装语音包快照（playVoice 读；plugin://changed 失效）
  // OIDC 深链确认请求（D28 批2/Q2b）：bbc://auth?req= 唤起 → Rust emit → 确认卡
  const [oidcConfirmReq, setOidcConfirmReq] = useState<string | null>(null);
  useEffect(() => {
    if (USE_MOCK || typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
    let unlisten: (() => void) | undefined;
    void import('@tauri-apps/api/event').then(({ listen }) => {
      void listen<{ req?: string }>('oidc://confirm-req', (e) => {
        if (e.payload?.req) setOidcConfirmReq(e.payload.req);
      }).then((fn) => {
        unlisten = fn;
      });
    });
    // 冷启动兜底（2026-12-01 Windows SSO）：深链拉起 App 时壳 setup 期的 emit 早于
    // 本监听注册（WebView 未加载完即丢），壳侧 PENDING_AUTH_REQ 暂存了一份——
    // 挂载即主动拉取（壳只回 10 分钟内的请求）；关卡时调 clear 清壳侧暂存
    void invoke<string | null>('deeplink_auth_req_pending')
      .then((req) => {
        if (req) setOidcConfirmReq(req);
      })
      .catch(() => {
        /* 壳旧版本无此命令：仅事件通道，静默 */
      });
    return () => unlisten?.();
  }, []);
  useEmergencyStopHotkey();
  useDevReloadHotkey();
  useDevPanelHotkey();
  useGlobalToast();
  // agent 事件监听宿主化（2026-11-11 根因修复）：App 挂载即注册——不再依赖
  // 懒 init，任何整页重载/HMR 后恒有监听（否则壳泵照发、webview 无人听）
  useEffect(() => {
    ensureAgentEventSubscribed();
  }, []);

  // 应用更新静默检查（D21，16 篇 §4.2：启动延迟 3s + 每 6h 复查；登录后补查在
  // MainLayout 挂载时 recheckOnLogin——2026-11-29 拍板「登录后+启动双时机」）。
  // 发现新版 → 应用内中央弹窗（MainLayout 挂 UpdateAvailableModal 读 promptOpen，
  // 展示变更说明+一键更新）+ 系统通知带变更摘要（触达壳不在前台场景；通知回调在
  // App 层注入避免 settings→agent 横向 import）
  useEffect(() => {
    startUpdaterAutoCheck((info) => {
      const brief = info.notes.replace(/\s+/g, ' ').trim().slice(0, 80);
      void sendSystemNotification(
        `${APP_NAME} · 发现新版本`,
        `v${info.version} 已发布${brief ? `：${brief}` : ''}（详情可到「设置 · 关于」查看）`,
      );
    });
  }, []);

  // 根工作空间初始化向导（D40 增量四次收正）：App 启动最开始检测规范目录地址
  // 索引缺失（一次性，不分用户）→ 全屏选数据存储位置（一键默认/自选其它盘），
  // 完成前不渲染任何业务路由。hook 先于一切提前返回（Hooks 规则）
  const [workspaceNeedsSetup, setWorkspaceNeedsSetup] = useState(false);
  useEffect(() => {
    if (!isTauriHost()) return; // 浏览器 dev / mock 无壳命令，不门禁
    void (async () => {
      try {
        const loc = await invoke<{ initialized?: boolean }>('workspace_root_get');
        if (loc.initialized === false) setWorkspaceNeedsSetup(true);
      } catch {
        /* 壳旧版本无此命令：放行 */
      }
    })();
  }, []);

  // 退出登录进行中（D40）：整树卸载只留遮罩——内存态交给随后的整页重载清零。
  // 两个门禁的 hook 都先于提前返回调用（Hooks 规则）
  const loggingOut = useAuthStore((s) => s.loggingOut);
  // 启动静默恢复门（D28 批0）：钥匙串 refresh 换新 access 期间显示占位——
  // 防 RequireAuth 先跳登录页再跳主界的闪跳；非 Tauri/mock 恒 false 不触发
  const restoring = useAuthStore((s) => s.restoring);
  if (loggingOut) {
    return (
      <>
        <LogoutOverlay />
        <DevPanel />
      </>
    );
  }
  if (workspaceNeedsSetup) {
    return (
      <>
        <WorkspaceSetupGate onDone={() => setWorkspaceNeedsSetup(false)} />
        <DevPanel />
      </>
    );
  }
  if (restoring) {
    return (
      <>
        <div style={{ display: 'flex', height: '100vh', alignItems: 'center', justifyContent: 'center' }}>
          正在恢复登录…
        </div>
        <DevPanel />
      </>
    );
  }

  return (
    <BrowserRouter>
      {(window as unknown as { __bbcToastHolder?: React.ReactNode }).__bbcToastHolder}
      <NotificationActionBridge />
      <Routes>
        <Route path="/auth" element={<LoginPage />} />
        {/* 初始化向导（16 篇 §2.2 Web 化）：空系统引导首个管理员；已初始化自动回 /auth */}
        <Route path="/setup" element={<SetupPage />} />
      <Route
        element={
          <RequireAuth>
            <MainLayout />
          </RequireAuth>
        }
      >
        <Route path="/" element={<Navigate to="/im" replace />} />
        {/* IM：默认落点；子路由切换不销毁 WSS 连接与未读状态（D01 §4.2） */}
        <Route path="/im" element={<ChatPage />} />
        <Route path="/im/c/:convId" element={<ChatPage />} />
        {/* 通讯录（M2，2026-11-12 全员可见）：组织树+成员浏览/找人发消息；管理动作在 /admin/org */}
        <Route path="/contacts" element={<ContactsPage />} />
        {/* 我的收藏（PIM-08，D03 §3.8） */}
        <Route path="/im/favorites" element={<FavoritesPage />} />
        {/* 全局通知中心（OQ-B07 上移：/notifications——IM/kb/agent 审批复用同一中心， */}
        {/* kind 分组随域接入扩展；旧 /im/notifications 兼容跳转） */}
        <Route path="/notifications" element={<NotificationCenterPage />} />
        <Route path="/im/notifications" element={<Navigate to="/notifications" replace />} />
        {/* 知识库（D07 阶段一务实版）：空间/摄入/检索三合一最小可用页 */}
        {/* kb/* 单条 splat：/kb 与 /kb/d/:id 同组件零重挂（tab 切换不销毁壳/树/首页，
            双路由版本切 tab 整壳重挂——真机「打开文章整页卡死」根因）；search/my/s 静态段优先匹配 */}
        {/* 知识库（2026-11-26 全员试用收口）：一级导航入口 2026-12-27 起隐藏，路由整域
            落 ComingSoon 占位页（兜底深链/收藏/通知等历史链接）；原页面组件原样包在
            children 内（不渲染零副作用、import 保持活跃），恢复=去掉 ComingSoon 包裹 */}
        <Route path="/kb/*" element={<ComingSoon feature="知识库"><KbShellPage /></ComingSoon>} />
        <Route path="/kb/search" element={<ComingSoon feature="知识库"><SearchPage /></ComingSoon>} />
        <Route path="/kb/s/:spaceId" element={<ComingSoon feature="知识库"><SpaceBrowsePage /></ComingSoon>} />
        <Route path="/kb/my" element={<ComingSoon feature="知识库"><MyArticlesPage /></ComingSoon>} />
        {/* 邮箱（22 篇 MAI-01~04：三栏/写信/设置/搜索） */}
        <Route path="/mail" element={<MailPage />} />
        {/* 专家库（D14 PAG-13~15：公司/个人库/编辑器） */}
        <Route path="/experts" element={<ExpertLibraryPage />} />
        {/* 插件整页视图（D45 §5.2）：视图可用时由主布局里常驻的 PluginNavLayer 渲染，
            路由元素只负责「不可用」的占位页。/apps 是「应用」面板（左栏放不下时的入口） */}
        <Route path="/apps" element={<PluginAppsPage />} />
        <Route path="/apps/*" element={<PluginNavRoute />} />
        {/* Agent 工作台域（D08）：PAG-01/02/03 工作台（记忆/日报页已退役——平台后台组织，不做用户浏览面） */}
        <Route path="/agent" element={<AgentWorkbenchPage />} />
        {/* 新建会话页（2026-11-23 懒创建）：?workspace=项目路径=项目新建，缺省=任务新建 */}
        <Route path="/agent/new" element={<AgentWorkbenchPage />} />
        <Route path="/agent/s/:sessionId" element={<AgentWorkbenchPage />} />
        {/* 项目进化（D57）：独立实验菜单，/agent/evolution/:workspaceId=选中项目（仍同一页面） */}
        <Route path="/agent/evolution" element={<EvolutionPage />} />
        <Route path="/agent/evolution/:workspaceId" element={<EvolutionPage />} />
        <Route path="/agent/schedules" element={<SchedulesPage />} />
        <Route path="/agent/plugins" element={<PluginPage />} />
        {/* Agent 设置/MCP 服务（2026-11-25 自设置域迁入：与定时任务/插件同属 agent 域二级导航） */}
        <Route path="/agent/settings" element={<AgentSettingsPage />} />
        <Route path="/agent/mcp" element={<McpSettingsPage />} />
        {/* 旧设置域路由兼容跳转 */}
        <Route path="/settings/agent" element={<Navigate to="/agent/settings" replace />} />
        <Route path="/settings/mcp" element={<Navigate to="/agent/mcp" replace />} />
        {/* 管理后台（D10 阶段一务实版）：仪表盘/用户/策略/用量/审计五页；
            一级"管理"入口按 me.perms admin:* 显隐（MainLayout），服务端守卫 2003 兜底。
            知识库治理子页 2026-11-26 随知识库域试用收口落「敬请期待」占位（其余管理页不受影响） */}
        <Route path="/admin" element={<AdminLayout />}>
          <Route index element={<DashboardPage />} />
          {/* 2026-11-12 用户裁决：用户+组织合并为通讯录页；旧 /admin/users 重定向 */}
          <Route path="users" element={<Navigate to="/admin/org" replace />} />
          {/* 2026-11-18 批量导入收编组织用户页（弹窗）；旧独立页重定向 */}
          <Route path="users/import" element={<Navigate to="/admin/org" replace />} />
          <Route path="roles" element={<RolesPage />} />
          <Route path="notices" element={<NoticesPage />} />
          <Route path="calendar" element={<CalendarPage />} />
          <Route path="agent" element={<AgentGovernancePage />} />
          <Route path="plugins" element={<PluginGovernancePage />} />
          <Route path="org" element={<OrgDirectoryPage />} />
          {/* 知识库治理（2026-11-26 随知识库域试用收口）：整页「敬请期待」占位；
              KbGovernancePage 原样包在 children 内不渲染，恢复=去掉 ComingSoon 包裹 */}
          <Route path="kb" element={<ComingSoon feature="知识库治理"><KbGovernancePage /></ComingSoon>} />
          <Route path="policies" element={<PoliciesPage />} />
          <Route path="stickers" element={<StickersPage />} />
          <Route path="oidc-clients" element={<OidcClientsPage />} />
          <Route path="client-releases" element={<ClientReleasePage />} />
          <Route path="skills" element={<SkillsPage />} />
          <Route path="audit" element={<AuditPage />} />
        </Route>
        {/* 设置页族（D01 §4.2）：通用/通知/传输/关于；通用页主题切换真实生效。
            Agent/MCP 服务两 tab 已迁 agent 工作台域（/agent/settings、/agent/mcp） */}
        <Route path="/settings" element={<SettingsLayout />}>
          <Route index element={<Navigate to="/settings/profile" replace />} />
          <Route path="profile" element={<ProfileSettingsPage />} />
          <Route path="general" element={<GeneralSettingsPage />} />
          <Route path="notification" element={<NotificationSettingsPage />} />
          {/* 外部系统的连接/订阅/偏好都在通知中心「外部系统管理」（/notifications?kind=integrations）；
              旧地址重定向，深链不失效 */}
          <Route path="integrations" element={<Navigate to="/notifications?kind=integrations" replace />} />
          <Route path="transfer" element={<TransferSettingsPage />} />
          <Route path="shortcuts" element={<ShortcutSettingsPage />} />
          <Route path="authorized" element={<AuthorizedAppsPage />} />
          <Route path="about" element={<AboutPage />} />
        </Route>
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
      {oidcConfirmReq && (
        <OidcConfirmCard
          reqId={oidcConfirmReq}
          onClose={() => {
            setOidcConfirmReq(null);
            void invoke('deeplink_auth_req_clear').catch(() => {
              /* 壳旧版本无此命令：静默 */
            });
          }}
        />
      )}
      <DevPanel />
    </BrowserRouter>
  );
}
