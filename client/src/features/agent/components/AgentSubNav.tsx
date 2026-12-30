/**
 * Agent 域二级导航（工作台 / 项目进化 / 定时任务 / 插件 / 设置 / MCP 服务）：共用顶栏。
 * 一级导航（侧边栏 Agent）已有；本栏承载域内路由。
 * D26-O4：换 antd Menu horizontal（原 agent-subnav 自研样式退役；写法对齐 SettingsLayout/AdminLayout）。
 * 记忆/日报页已退役（平台后台组织，不做用户浏览面）。
 * 2026-11-25：Agent 设置/MCP 服务两页自设置域迁入（/agent/settings、/agent/mcp）。
 * 2026-12-22：「插件」项带可更新数红点（usePluginUpdateCount，与插件页卡片同一判定）。
 * D57（2026-12-21）：「项目进化」项插在工作台与定时任务之间，label 带「实验」Tag，
 * 待决策数 >0 时包 Badge 角标（usePendingDecisionTotal）。
 * v2.2（2026-12-28）：角标改为 Σ 待决策 + Σ 待定夺提案（usePendingAttention），且
 * evolution://event 订阅提到 store 模块级（ensureEvolutionEventSubscription，本栏挂载时调）——
 * 不再依赖用户进过进化页。
 * D62（2026-12-30）：「工作台」项带阻塞会话角标（selectBlockedCount，等审批/等回答；
 * 进化数归赛博包工头 tab，一级导航 /agent 项才是两者合计）。
 */

import { useEffect } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import type { ReactNode } from 'react';
import { Badge, Menu, Tag, theme } from 'antd';
import type { MenuProps } from 'antd';
import { Bot, CalendarClock, Orbit, Plug, Puzzle, SlidersHorizontal } from 'lucide-react';
import { usePluginUpdateCount } from '../../eco/ui/viewRegistry';
import { useAgentStore, selectBlockedCount } from '../store/agent';
import { ensureEvolutionEventSubscription, useEvolutionStore, usePendingAttention } from '../store/evolution';

const TABS = [
  { to: '/agent', icon: Bot, label: '工作台' },
  { to: '/agent/evolution', icon: Orbit, label: '赛博包工头' },
  { to: '/agent/schedules', icon: CalendarClock, label: '定时任务' },
  { to: '/agent/plugins', icon: Puzzle, label: '插件' },
  { to: '/agent/settings', icon: SlidersHorizontal, label: 'Agent 设置' },
  { to: '/agent/mcp', icon: Plug, label: 'MCP 服务' },
] as const;

export function AgentSubNav() {
  const location = useLocation();
  const navigate = useNavigate();
  const { token } = theme.useToken();
  // 「插件」可更新数红点（2026-12-22）：与插件页卡片同一判定，0 / 取不到不渲染
  const pluginUpdates = usePluginUpdateCount();
  // D57「项目进化」：Σ 待决策 + Σ 待定夺提案（0 不包 Badge）
  const pendingTotal = usePendingAttention();
  // D62：工作台 tab 阻塞角标——等审批/等回答的会话数（进化数归赛博包工头 tab 自己的
  // 角标，不重复计；一级导航 /agent 项才是两者合计）
  const blockedSessions = useAgentStore(selectBlockedCount);
  // 角标数据源：进任何 Agent 页都拉一次列表，并把事件订阅装到 store 模块级（幂等）——
  // 此后增量靠 evolution://event 实时刷新，与是否进过进化页无关
  const loadEvolutionList = useEvolutionStore((s) => s.loadList);
  useEffect(() => {
    ensureEvolutionEventSubscription();
    void loadEvolutionList();
  }, [loadEvolutionList]);

  const items: MenuProps['items'] = TABS.map((tab) => {
    let label: ReactNode = tab.label;
    if (tab.to === '/agent' && blockedSessions > 0) {
      // D62：工作台待处理角标（塞博包工头/插件同款形态：offset 收进内容盒防裁）
      label = (
        <Badge count={blockedSessions} overflowCount={99} size="small" offset={[6, -8]} style={{ boxShadow: 'none', background: token.colorError }}>
          {tab.label}
        </Badge>
      );
    } else if (tab.to === '/agent/plugins' && pluginUpdates > 0) {
      // 与左栏未读 Badge 同款：offset 把数字收进 item 内容盒（.ant-menu-title-content 自带 overflow:hidden，
      // Badge 默认向外突出一半会被裁），size small 不撑高行
      label = (
        <Badge count={pluginUpdates} overflowCount={99} size="small" offset={[6, -8]} style={{ boxShadow: 'none', background: token.colorError }}>
          {tab.label}
        </Badge>
      );
    } else if (tab.to === '/agent/evolution') {
      const withTag = (
        <>
          {tab.label}
          <Tag style={{ marginLeft: 4, lineHeight: '16px', fontSize: 10, marginInlineEnd: 0 }}>实验</Tag>
        </>
      );
      label =
        pendingTotal > 0 ? (
          <Badge count={pendingTotal} overflowCount={99} size="small" offset={[6, -8]} style={{ boxShadow: 'none', background: token.colorError }}>
            {withTag}
          </Badge>
        ) : (
          withTag
        );
    }
    return {
      key: tab.to,
      icon: <tab.icon size={14} strokeWidth={1.8} aria-hidden />,
      label,
    };
  });
  // /agent 精确匹配（end 语义）；其余前缀匹配（最长优先——工作台会话路由 /agent/s/* 仍属工作台）
  const selectedKey =
    [...TABS]
      .filter((t) => location.pathname === t.to || (location.pathname + '/').startsWith(t.to + '/'))
      .sort((a, b) => b.to.length - a.to.length)[0]?.to ?? '/agent';

  return (
    <Menu
      mode="horizontal"
      style={{ flexShrink: 0, paddingLeft: 12 }}
      items={items}
      selectedKeys={[selectedKey]}
      onClick={(e) => navigate(e.key)}
      aria-label="Agent 二级导航"
    />
  );
}
