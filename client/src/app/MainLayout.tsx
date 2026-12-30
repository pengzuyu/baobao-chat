/**
 * 主窗布局（D01 §4/§5.1）：
 * - 左侧一级导航（antd Layout.Sider + Menu）：**图标在上、文字在下**竖排形态
 *   （2026-11-14 用户拍板保留原 56px 图标栏观感——Menu items 不用 icon 槽，
 *   label 内自定义 Flex vertical；itemHeight 放宽、itemPaddingInline 归零经
 *   ConfigProvider components.Menu 覆写；未读 Badge 叠图标右上；选中态由 antdThemeFrom
 *   的 components.Menu 显式覆写（D27 修订2））
 * - 品牌 Logo + 消息/通知/邮件/Agent/管理 + 头像菜单；管理项按权限动态显隐；
 *   专家/应用入口 2026-11-12 起、知识库入口 2026-12-27 起暂时隐藏
 * - 插件视图入口（D45 §5.2，2026-12-08）：带界面的插件在固定项之后、分隔线下并进左栏；
 *   可见性三层合成（管理员 > 用户偏好 > 清单），栏内插件入口合计 ≤3 个，超出时栏内放
 *   优先级最高的 2 项 + 「应用」入口。没装带视图的插件时，左栏与改动前一致
 * - 整页视图层 PluginNavLayer 常驻在 <Outlet/> 之后（路由离开时视图要先存状态再卸载）
 * - 顶部连接状态横幅（antd Alert banner；六态 offline/degraded 全局落点，D01 §7）
 * - 内容区 <Outlet/>：路由切换不销毁 IM 的 WSS 连接与未读状态
 * D26-O6：app-shell/nav-rail 壳类退役——antd Layout + Menu + Badge + Alert（选中态随路由）。
 */

import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { Outlet, useLocation, useNavigate } from 'react-router-dom';
import { useQueryClient } from '@tanstack/react-query';
import { invoke } from '@tauri-apps/api/core';
import { Alert, Badge, ConfigProvider, Dropdown, Flex, Layout, Menu, message, theme, type MenuProps } from 'antd';
import { Bell, Bot, BookUser, Check, Gauge, LayoutGrid, Mail, MessageCircle, Pin, PinOff } from 'lucide-react';
import type { LucideIcon } from 'lucide-react';
import { isTauriHost, useAuthStore } from '../features/auth/store/auth';
import { useImStore } from '../features/im/store/im';
import { wsClient } from '../shared/api/ws';
import { qk } from '../shared/api/keys';
import { PRESENCE_LABEL, PresenceBadge, PresenceDot, toPresenceStatus, usePresenceColors, type PresenceStatus } from '../shared/ui/PresenceDot';
import { APP_NAME } from '../shared/brand';
import { useImWsEvents } from '../features/im/store/wsEvents';
import { useNotificationBadgeCount } from '../features/im/api/hooks';
import { useConnectionStore } from '../shared/store/connection';
import { useThemeStore, type ThemeMode } from '../shared/store/theme';
import { SCHEMES, SCHEME_ORDER, useSurface } from '../shared/ui/themeConstants';
import { SchemePreview } from '../shared/ui/SchemePreview';
import { t, useI18nStore } from '../shared/i18n';
import { Logo } from '../shared/ui/Logo';
import { Avatar } from '../shared/ui/Avatar';
import { AccentSwatches } from '../shared/ui/AccentSwatches';
import { ErrorBoundary } from '../shared/ui/ErrorBoundary';
import { recheckOnLogin } from '../features/settings/updater';
import { UpdateAvailableModal } from '../features/settings/components/UpdateAvailableModal';
import { useAgentStore, useAgentNavRunning } from '../features/agent/store/agent';
import { ensureEvolutionEventSubscription, useAgentNavAttention, useEvolutionStore } from '../features/agent/store/evolution';
import { bindOpenSession } from '../features/agent/bridge/notificationAutomation';
import { PluginNavLayer } from '../features/eco/ui/PluginNavLayer';
import { ViewIcon } from '../features/eco/ui/ViewIcon';
import {
  hideNavView, navDecision, pinNavView, railNavViews, readNavPrefs, unpinNavView, type NavPrefs,
} from '../features/eco/ui/navPrefs';
import { pluginViewPath, type RegisteredView } from '../features/eco/ui/types';
import { usePluginViews } from '../features/eco/ui/viewRegistry';

interface NavItem {
  to: string;
  icon: LucideIcon;
  label: string;
}

/** 一级导航（D01 §4.1；管理项按权限动态显隐） */
function useNavItems(): NavItem[] {
  useI18nStore((s) => s.locale); // E12
  return [
  { to: '/im', icon: MessageCircle, label: t('nav.im') },
  // 通讯录（M2，2026-11-12 用户裁决：全员可见——组织树+成员浏览/找人发消息）
  { to: '/contacts', icon: BookUser, label: t('nav.contacts') },
  { to: '/notifications', icon: Bell, label: t('nav.notification') },
  // 知识库入口 2026-12-27 用户指示隐藏（此前 2026-11-26 起为「敬请期待」占位）；路由整域
  // 仍落 ComingSoon 占位页兜底深链（App.tsx）。恢复=取消注释即可
  // { to: '/kb', icon: BrainCircuit, label: t('nav.kb') },
  { to: '/mail', icon: Mail, label: t('nav.mail') },
  { to: '/agent', icon: Bot, label: t('nav.agent') },
  // 2026-11-12 用户指示先隐藏，恢复时取消注释即可（路由保留可直接深链访问）
  // { to: '/experts', icon: Sparkles, label: t('nav.experts') },
  // 应用入口已随 D09 应用域整体退役删除（2026-11-25）
  ];
}

/** 主题菜单文案（外观方案名取 SCHEMES 注册表；跟随系统固定文案） */
const themeLabel = (mode: ThemeMode): string => (mode === 'system' ? '跟随系统' : SCHEMES[mode].label);

/** 连接横幅：connecting 信息 / offline 红 / degraded 黄（antd Alert banner） */
function ConnectionBanner() {
  const status = useConnectionStore((s) => s.status);
  const attempt = useConnectionStore((s) => s.reconnectAttempt);
  const degradedText = useConnectionStore((s) => s.degradedText);

  if (degradedText) {
    return <Alert type="warning" banner message={degradedText} />;
  }
  if (status === 'connecting') {
    return <Alert type="info" banner message="连接中…" />;
  }
  if (status === 'offline') {
    return <Alert type="error" banner message={`已离线，正在重连…（第 ${attempt + 1} 次）`} />;
  }
  return null;
}

/** D62：一级导航 Agent 项的图标（Bot + 在跑呼吸点）。抽成导出组件让走查夹具能直挂
 *  断言（不整挂 MainLayout）；railLabel 的 agent 分支与其它固定项共用同一形态。 */
export function AgentNavIcon({ running }: { running: boolean }) {
  const { token } = theme.useToken();
  if (!running) return <Bot size={18} strokeWidth={1.8} aria-hidden />;
  return (
    <span style={{ position: 'relative', display: 'inline-flex' }} title="有 agent 会话正在运行">
      <Bot size={18} strokeWidth={1.8} aria-hidden />
      <span
        data-testid="agent-nav-running-dot"
        style={{
          position: 'absolute',
          right: -3,
          bottom: -1,
          width: 6,
          height: 6,
          borderRadius: '50%',
          background: token.colorPrimary,
          boxShadow: `0 0 0 1.5px ${token.colorBgContainer}`,
          animation: 'agc-pulse 1.2s ease-in-out infinite',
        }}
      />
    </span>
  );
}

export function MainLayout() {
  const { token } = theme.useToken();
  // 表面分层（2026-12-02）：主导航栏属「框架」层，比内容区浅一档
  const surface = useSurface();
  const navItems = useNavItems();
  const navigate = useNavigate();
  const location = useLocation();
  // IM WS 事件常驻绑定：任意页面实时入流 + 未读徽标（订阅随主布局，D01 §4.2）
  useImWsEvents();
  const user = useAuthStore((s) => s.user);
  const logout = useAuthStore((s) => s.logout);
  const themeMode = useThemeStore((s) => s.mode);
  const setThemeMode = useThemeStore((s) => s.setMode);
  // 总未读徽标：来自 IM store（99+ 封顶，D01 §8 红点规则）
  const totalUnread = useImStore((s) => s.convs.reduce((sum, c) => sum + (c.my?.unreadBadge ?? 0), 0));
  // 通知中心红点 = 未读通知 + 待处理的连接邀请（全局中心自身的数据源；IM 内铃铛同源）
  const notifBadge = useNotificationBadgeCount();
  // D62（2026-12-30）一级导航 Agent 项角标：红色计数 = 阻塞会话（等审批/等回答，含任务/
  // 项目/嵌入 IM 的全部会话）+ 进化「需要决定」合计（用户拍板「合计」）——人在 IM/邮件页
  // 也能感知 agent 在等自己；图标右下主色呼吸点 = 有会话在跑（含事项会话，不计数——
  // 用户拍板；project-lead 后台轮刻意静默不点亮）
  const agentAttention = useAgentNavAttention();
  const agentRunning = useAgentNavRunning();
  // 应用图标角标（2026-12-03）：任务栏/dock 图标叠未读数（壳 win_set_badge；壳内幂等，
  // 重复值零副作用）。口径 2026-12-28 用户拍板「消息与通知都算」——角标 = IM 消息未读 +
  // 通知未读（含待处理连接邀请），与左栏两个徽标之和同源；数字增大则壳侧闪任务栏按钮。
  // 纯浏览器形态无壳跳过。MainLayout 仅登录态渲染，登录后挂载首次调用即校准上次登出的残留角标
  const isTauri = isTauriHost();
  const appBadge = totalUnread + notifBadge;
  useEffect(() => {
    if (!isTauri) return;
    void invoke('win_set_badge', { count: appBadge }).catch(() => undefined);
  }, [isTauri, appBadge]);
  const isAdmin = useMemo(() => (user?.perms ?? []).some((p) => p.startsWith('admin')), [user]);

  // ⌘,/Ctrl+, 打开设置（D01 §9 键位；输入框聚焦时忽略）
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key === ',') {
        e.preventDefault();
        navigate('/settings/general');
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [navigate]);

  // D55 通知自动分析执行器（纯模块拿不到 useNavigate）：注入「打开分析会话」=工作台会话路由
  useEffect(() => {
    bindOpenSession((sid) => navigate(`/agent/s/${sid}`));
  }, [navigate]);

  // 登录后更新补查（2026-11-29 拍板「登录后+启动双时机」）：兜住启动 3s 首查网络
  // 未就绪的漏检；发现新版由 store.promptOpen 驱动中央弹窗（同版本只弹一次）
  useEffect(() => {
    void recheckOnLogin();
  }, []);

  // D62（2026-12-30）：进化角标数据不依赖进过 Agent 域——主布局挂载即装 evolution://event
  // 订阅 + 拉一次项目列表（幂等，照 App 层 agent 事件的既有模式）；agent 会话列表此前只有
  // IM/工作台挂载时拉，这里兜一次，阻塞计数在通知/设置等页也有初值（此后事件驱动实时）
  useEffect(() => {
    ensureEvolutionEventSubscription();
    void useEvolutionStore.getState().loadList();
    void useAgentStore.getState().init();
  }, []);

  // ── 在线状态（pres.set 四档；用户拍板 2026-11-17：在线/离开/忙碌/离线=隐身）──
  const queryClient = useQueryClient();
  const myUid = useImStore((s) => s.myUid);
  const myPresence = toPresenceStatus(useImStore((s) => s.presence[s.myUid ?? '']) ?? 'online');
  const presenceColors = usePresenceColors();
  const setMyStatus = (status: 'online' | 'away' | 'dnd' | 'invisible') => {
    // 乐观投影（隐身对己也按离线显示，对齐服务端广播口径）；失败重拉快照回滚
    useImStore.getState().applyPresence(myUid ?? '', status === 'invisible' ? 'offline' : status);
    wsClient.request('pres.set', { status }).catch(() => {
      message.error('状态设置失败（连接不可用），已回退');
      void queryClient.invalidateQueries({ queryKey: qk.im.presence });
    });
  };
  const presItem = (key: PresenceStatus | 'invisible', label: string, dot: PresenceStatus) => ({
    key: `pres-${key}`,
    label: (
      <Flex align="center" gap={8} style={{ minWidth: 96 }}>
        <PresenceDot status={dot} />
        <span>{label}</span>
        {myPresence === dot ? <Check size={12} style={{ marginLeft: 'auto', opacity: 0.65 }} /> : null}
      </Flex>
    ),
  });

  const avatarMenu: MenuProps = {
    items: [
      {
        key: 'presence',
        label: `在线状态 · ${PRESENCE_LABEL[myPresence]}`,
        children: [
          presItem('online', '在线', 'online'),
          presItem('away', '离开', 'away'),
          presItem('dnd', '忙碌', 'dnd'),
          presItem('invisible', '离线（隐身）', 'offline'),
        ],
      },
      { type: 'divider' },
      {
        key: 'theme',
        label: `主题 · ${themeLabel(themeMode)}`,
        // 外观方案：浅色 + 四套深色 + 跟随系统（2026-12-02 多套深色）；每项带层次预览缩略图，
        // 选中项打勾（与在线状态菜单同款）
        children: [
          ...SCHEME_ORDER.map((key) => ({
            key: `theme-${key}`,
            label: (
              <Flex align="center" gap={8} style={{ minWidth: 132 }}>
                <SchemePreview scheme={key} width={40} height={26} />
                <span>{SCHEMES[key].label}</span>
                {themeMode === key ? <Check size={12} style={{ marginLeft: 'auto', opacity: 0.65 }} /> : null}
              </Flex>
            ),
          })),
          {
            key: 'theme-system',
            label: (
              <Flex align="center" gap={8} style={{ minWidth: 132, paddingLeft: 48 }}>
                <span>跟随系统</span>
                {themeMode === 'system' ? <Check size={12} style={{ marginLeft: 'auto', opacity: 0.65 }} /> : null}
              </Flex>
            ),
          },
        ],
      },
      // D27 修订2：主题色快切（色块行内嵌 label；点击色块即生效并收起下拉，key 'accent' 本体无动作）
      {
        key: 'accent',
        label: (
          <Flex align="center" gap={8}>
            <span>主题色</span>
            <AccentSwatches size={16} />
          </Flex>
        ),
      },
      { key: 'settings', label: '设置' },
      { key: 'about', label: '关于' },
      { type: 'divider' },
      { key: 'logout', label: '退出登录', danger: true },
    ],
    onClick: ({ key }) => {
      if (key.startsWith('pres-')) {
        setMyStatus(key.slice(5) as 'online' | 'away' | 'dnd' | 'invisible');
        return;
      }
      if (key.startsWith('theme-')) {
        setThemeMode(key.slice(6) as ThemeMode);
        return;
      }
      if (key === 'settings') {
        navigate('/settings/general');
        return;
      }
      if (key === 'about') {
        navigate('/settings/about');
        return;
      }
      if (key === 'logout') {
        // 登出中遮罩立即上屏（App 壳渲染），清理完成后整页重载到登录页（D40）——无需就地跳转
        void logout();
      }
    },
  };

  // ---- 插件视图入口（D45 §5.2）：三层合成 + 栏内容量 ----
  const pluginViews = usePluginViews();
  // 用户偏好：改动后重读（localStorage 是事实源，这里不留第二份状态）
  const [navPrefs, setNavPrefs] = useState<NavPrefs>(readNavPrefs);
  const { rail: railPlugins, overflow: navOverflow } = railNavViews(pluginViews.nav, navPrefs);
  // 右坞里插件视图的打开状态与注册表对齐（只在清单确实取到时；D45 §5.3）
  const syncPluginDockTabs = useAgentStore((s) => s.syncPluginDockTabs);
  const dockViews = pluginViews.dock;
  const registryStatus = pluginViews.status;
  useEffect(() => {
    if (registryStatus !== 'success') return;
    syncPluginDockTabs(
      dockViews.map((v) => ({
        key: v.key,
        pluginId: v.pluginId,
        viewId: v.view.id,
        title: v.view.title,
        defaultVisible: v.view.defaultVisible !== false,
      })),
    );
  }, [registryStatus, dockViews, syncPluginDockTabs]);

  // 选中态随路由（/im/c/123 → /im 前缀命中）。插件视图的地址排在「应用」入口之前——
  // 具体视图在栏内时选中它自己，不在栏内（经「应用」面板进入）时选中「应用」
  const pluginPathOf = (v: RegisteredView) => pluginViewPath(v.pluginId, v.view.id);
  const menuKeys = useMemo(
    () => [
      ...navItems.map((i) => i.to),
      ...railPlugins.map(pluginPathOf),
      ...(navOverflow ? ['/apps'] : []),
      ...(isAdmin ? ['/admin'] : []),
    ],
    [navItems, railPlugins, navOverflow, isAdmin],
  );
  const selectedKey = useMemo(() => {
    const p = location.pathname;
    return menuKeys.find((k) => p === k || p.startsWith(`${k}/`)) ?? '';
  }, [location.pathname, menuKeys]);

  
  /** 项 → 竖排 label（图标在上文字在下；未读 Badge 叠图标右上，count=0 不渲染）。
   *  图标槽收 ReactNode：固定项给 Lucide 图标，插件视图给 ViewIcon（svg 着色 / png / 通用图标）
   *  D62：/agent 项红色计数 = 阻塞会话 + 进化需要决定合计（agentAttention）；有会话在跑时
   *  图标右下叠一枚主色呼吸点（不计数，与红点分档：红=等你，主色=在跑） */
  const railLabel = (item: { icon: ReactNode; label: string; to: string; iconSize?: number }): React.ReactNode => {
    const unread =
      item.to === '/im' ? totalUnread
        : item.to === '/notifications' ? notifBadge
          : item.to === '/agent' ? agentAttention
            : 0;
    const icon = item.to === '/agent' ? <AgentNavIcon running={agentRunning} /> : item.icon;
    return (
      <Flex vertical align="center" gap={2} style={{ width: '100%', lineHeight: 1 }}>
        {/* offset 把数字收进 item 内容盒：antd inline 菜单的 .ant-menu-item/.ant-menu-title-content
            自带 overflow:hidden（文字省略号用），Badge 默认挂在图标右上且 translate(50%,-50%) 向右上
            各突出一半，两位数/99+ 右缘超出 47px 内容盒即被裁（2026-11-20 通知项数字显示不全根因）；
            x=-4 左收横向余量，y=7 抵消上突使数字顶与图标顶平齐，任何位数完整可见 */}
        <Badge count={unread} overflowCount={99} size="small" offset={[-4, 7]} style={{ boxShadow: 'none', background: token.colorError }}>
          {icon}
        </Badge>
        <span style={{ fontSize: 12 }}>{item.label}</span>
      </Flex>
    );
  };

  // 固定项的图标照旧渲染（图标在上、文字在下）
  const fixedLabel = (item: NavItem) =>
    railLabel({ icon: <item.icon size={18} strokeWidth={1.8} />, label: item.label, to: item.to });

  /** 插件视图项：右键菜单按三层合成的结论给——强制显示的不给隐藏、禁止进导航的不在这里出现 */
  const pluginItem = (v: RegisteredView): Required<MenuProps>['items'][number] => {
    const d = navDecision(v, navPrefs);
    const pinned = navPrefs.pinned.includes(v.key);
    return {
      key: pluginPathOf(v),
      label: (
        <Dropdown
          trigger={['contextMenu']}
          menu={{
            items: [
              ...(!pinned && d.candidate && v.navPolicy !== 1
                ? [{ key: 'pin', icon: <Pin size={12} aria-hidden />, label: '固定到导航栏' }]
                : []),
              ...(pinned && v.navPolicy !== 1
                ? [{ key: 'unpin', icon: <PinOff size={12} aria-hidden />, label: '取消固定' }]
                : []),
              ...(d.canHide ? [{ key: 'hide', label: '从导航栏隐藏' }] : []),
              { key: 'detail', label: '插件详情' },
            ],
            onClick: ({ key }) => {
              if (key === 'pin') pinNavView(v.key);
              else if (key === 'unpin') unpinNavView(v.key);
              else if (key === 'hide') hideNavView(v.key);
              else if (key === 'detail') {
                navigate('/agent/plugins', { state: { openPlugin: v.pluginId } });
                return;
              } else return;
              setNavPrefs(readNavPrefs());
            },
          }}
        >
          <span style={{ display: 'block' }}>
            {railLabel({ icon: <ViewIcon iconDataUrl={v.view.iconDataUrl} />, label: v.view.title, to: pluginPathOf(v) })}
          </span>
        </Dropdown>
      ),
    };
  };

  const hasPluginEntries = railPlugins.length > 0 || navOverflow;
  const menuItems: MenuProps['items'] = [
    ...navItems.map((item) => ({ key: item.to, label: fixedLabel(item) })),
    // 插件入口：固定项之后一条分隔线（没有带视图的插件时不出现——左栏与改动前一致）
    ...(hasPluginEntries ? [{ type: 'divider' as const }] : []),
    ...railPlugins.map(pluginItem),
    // 候选超过 3 个：栏内放 2 项 + 「应用」入口（九宫格，列出全部 nav 视图）
    ...(navOverflow
      ? [{ key: '/apps', label: railLabel({ icon: <LayoutGrid size={18} strokeWidth={1.8} />, label: t('nav.apps'), to: '/apps' }) }]
      : []),
    // 管理入口：仅 admin:* 权限可见（perm.changed 动态显隐，D01 §4.1）
    ...(isAdmin ? [{ key: '/admin', label: railLabel({ icon: <Gauge size={18} strokeWidth={1.8} />, label: '管理', to: '/admin' }) }] : []),
  ];

  return (
    <Layout style={{ height: '100%', background: 'transparent' }}>
      <Layout.Sider
        width={56} /* = --bbc-nav-width（D01 §5.1 一级导航栏基线；竖排化时曾放宽到 76 致两侧留白，2026-11-16 用户拍板收窄回归） */
        style={{ background: surface.chrome, borderRight: `1px solid ${token.colorBorderSecondary}` }}
      >
        <div style={{ display: 'flex', flexDirection: 'column', height: '100%', padding: '8px 0' }}>
          <div style={{ height: 40, display: 'flex', alignItems: 'center', justifyContent: 'center', marginBottom: 4 }} title={APP_NAME}>
            <Logo size={26} />
          </div>
          {/* 竖排图标栏：Menu 行高/内边距覆写（itemPaddingInline=0 让竖排内容居中） */}
          <ConfigProvider
            theme={{
              components: {
                Menu: {
                  itemHeight: 60,
                  itemPaddingInline: 0,
                  itemMarginInline: 4,
                  itemBorderRadius: token.borderRadius,
                  itemMarginBlock: 2,
                },
              },
            }}
          >
            <Menu
              mode="inline"
              inlineIndent={0} /* 根因修复：rc-menu 对 inline 根级项注入内联 paddingLeft=level×24px（盖过 itemPaddingInline 令牌），致内容右顶+左侧留白、56px 下挤压重叠 */
              selectedKeys={selectedKey ? [selectedKey] : []}
              onClick={({ key }) => navigate(key)}
              items={menuItems}
              style={{
                flex: 1,
                minWidth: 0,
                // 一级导航自滚动（2026-11-23 真机）：窗口矮时导航项在栏内滚，
                // 别把底部头像顶到窗口外（minHeight:0 才允许列项被压到窗口高度内）
                minHeight: 0,
                overflowY: 'auto',
                borderInlineEnd: 'none',
                background: 'transparent',
              }}
            />
          </ConfigProvider>
          {/* 菜单朝窗口内侧展开（2026-11-23 Windows 真机）：头像贴窗口最左缘，
              topRight 会把菜单右缘对齐到触发器右缘、整体向窗口外（负 x）伸出去，
              依赖 rc-trigger 的 adjustX 兜底才有得看；topLeft 直接向内展开，不赌兜底。
              触发器用原生 button（与聊天页「+」新建会话同款，已验证可弹）：rc-trigger
              的 click 动作经 cloneElement 注入到子元素上，原生元素能保证拿到事件与 ref */}
          <Dropdown menu={avatarMenu} placement="topLeft" trigger={['click']}>
            <button
              type="button"
              style={{ background: 'none', border: 'none', padding: 0, width: '100%', cursor: 'pointer', display: 'block' }}
            >
              {/* 头像+常驻状态文字（2026-11-20 用户反馈：纯灰点在圆角方形头像角上错位、
                  离线态不显眼；文字随状态着色，比单点更清晰饱满） */}
              <Flex vertical align="center" gap={3} title={user?.name ?? '未登录'} style={{ padding: '8px 8px 6px' }}>
                <PresenceBadge status={myPresence}>
                  <Avatar name={user?.name ?? '?'} size={32} />
                </PresenceBadge>
                <span style={{ fontSize: 11, lineHeight: 1, userSelect: 'none', color: presenceColors[myPresence].dot }}>
                  {PRESENCE_LABEL[myPresence]}
                </span>
              </Flex>
            </button>
          </Dropdown>
        </div>
      </Layout.Sider>

      <Layout style={{ flex: 1, minWidth: 0, background: 'transparent' }}>
        <ConnectionBanner />
        {/* 纵向 flex（2026-11-26 页面塌宽修复）：Content 原为行向 flex，页面根元素
            不写 flex:1/width 时按内容 max-content 收缩——AdminLayout/SettingsLayout/
            SchedulesPage/PluginPage 等整批页面占不满右侧容器（聊天等老页面恰因 .im-page
            自带 flex:1 才幸免）。改列向后子页面沿交叉轴默认拉伸占满宽度；纵向语义不变
            （flex:1 页照常垂直撑满、height:'100%' 页照常解析），新页面无需再记宽度约定 */}
        <Layout.Content style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>
          <ErrorBoundary resetKey={location.pathname}>
            <Outlet />
          </ErrorBoundary>
          {/* 整页视图层（D45 §5.2）：常驻——路由离开时视图要先存状态再卸载，不能跟着路由元素走 */}
          <PluginNavLayer />
        </Layout.Content>
      </Layout>
      {/* 新版本自动提醒弹窗（2026-11-29 拍板：中央 Modal 必须点掉才消失；同版本只弹
          一次。portal 渲染挂 Layout 内不依赖 DOM 位置；登录页不弹——仅主布局挂载） */}
      <UpdateAvailableModal />
    </Layout>
  );
}
