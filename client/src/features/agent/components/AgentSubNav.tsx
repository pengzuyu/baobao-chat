/**
 * Agent 域二级导航（工作台 / 定时任务 / 插件 / 设置 / MCP 服务）：共用顶栏。
 * 一级导航（侧边栏 Agent）已有；本栏承载域内路由。
 * D26-O4：换 antd Menu horizontal（原 agent-subnav 自研样式退役；写法对齐 SettingsLayout/AdminLayout）。
 * 记忆/日报页已退役（平台后台组织，不做用户浏览面）。
 * 2026-11-25：Agent 设置/MCP 服务两页自设置域迁入（/agent/settings、/agent/mcp）。
 * 2026-12-22：「插件」项带可更新数红点（usePluginUpdateCount，与插件页卡片同一判定）。
 */

import { useLocation, useNavigate } from 'react-router-dom';
import { Badge, Menu, theme } from 'antd';
import type { MenuProps } from 'antd';
import { Bell, Bot, CalendarClock, Plug, Puzzle, SlidersHorizontal } from 'lucide-react';
import { usePluginUpdateCount } from '../../eco/ui/viewRegistry';

const TABS = [
  { to: '/agent', icon: Bot, label: '工作台' },
  { to: '/agent/schedules', icon: CalendarClock, label: '定时任务' },
  { to: '/agent/plugins', icon: Puzzle, label: '插件' },
  { to: '/agent/events', icon: Bell, label: '事件' },
  { to: '/agent/settings', icon: SlidersHorizontal, label: 'Agent 设置' },
  { to: '/agent/mcp', icon: Plug, label: 'MCP 服务' },
] as const;

export function AgentSubNav() {
  const location = useLocation();
  const navigate = useNavigate();
  const { token } = theme.useToken();
  // 「插件」可更新数红点（2026-12-22）：与插件页卡片同一判定，0 / 取不到不渲染
  const pluginUpdates = usePluginUpdateCount();

  const items: MenuProps['items'] = TABS.map((tab) => ({
    key: tab.to,
    icon: <tab.icon size={14} strokeWidth={1.8} aria-hidden />,
    label:
      tab.to === '/agent/plugins' && pluginUpdates > 0 ? (
        // 与左栏未读 Badge 同款：offset 把数字收进 item 内容盒（.ant-menu-title-content 自带 overflow:hidden，
        // Badge 默认向外突出一半会被裁），size small 不撑高行
        <Badge count={pluginUpdates} overflowCount={99} size="small" offset={[6, -8]} style={{ boxShadow: 'none', background: token.colorError }}>
          {tab.label}
        </Badge>
      ) : (
        tab.label
      ),
  }));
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
