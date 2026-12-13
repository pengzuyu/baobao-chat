/**
 * 会话头（D03 §3.2，吸顶 z-100）：
 * 名称+成员数 / 在线状态点（presence.changed 接入点）/ S 档返回 / 详情侧栏开关 / ⋮ 菜单。
 * ⋮ 菜单（2026-12-18 用户反馈占位按钮点不动）：会话信息 + 群生命周期操作
 * （owner 解散 / 成员退群，确认弹框在 ChatPage）；搜索/置顶/免打扰仍占位（D03 §3.2 TODO）。
 * （通话入口随 rtc 域 2026-11 产品瘦身移除）
 * D26 antd 换装：Flex+Typography+shared Button（icon-btn/chat-header-* 自研类退役）。
 */

import { ArrowLeft, Bot, Info, LogOut, MoreHorizontal, Trash2, WifiOff } from 'lucide-react';
import { Dropdown, Flex, Tag, Typography, theme } from 'antd';
import type { MenuProps } from 'antd';
import { useSurface } from '../../../shared/ui/themeConstants';
import { Button } from '../../../shared/ui/Button';
import { PRESENCE_LABEL, PresenceDot, toPresenceStatus, usePresenceColors } from '../../../shared/ui/PresenceDot';
import { useAuthStore } from '../../auth/store/auth';
import { useConnectionStore } from '../../../shared/store/connection';
import type { Conversation, MemberRole } from '../model/types';

interface ChatHeaderProps {
  conv: Conversation;
  /** 对端在线状态（单聊在线点；D03 §5.3——四态点统一走 PresenceDot，2026-11-17） */
  peerStatus?: string;
  /** 副标题：正在输入…（INT-IM-11 TTL 5s，超时回退空） */
  typing?: string;
  /** S 档两级导航：返回列表 */
  onBack?: () => void;
  /** 打开本会话的 Agent 工作台会话（2026-11-11：无 embedded 会话则新建后跳转） */
  onOpenAgent?: () => void;
  onToggleDetail: () => void;
  /** 我的群角色（群聊 ⋮ 菜单权限：owner 显解散、其余显退群） */
  myRole?: MemberRole;
  /** ⋮ 菜单动作（群聊生命周期，确认弹框在宿主页；未传不显对应项） */
  onDissolve?: () => void;
  onQuit?: () => void;
}

export function ChatHeader({ conv, typing, peerStatus, onBack, onOpenAgent, onToggleDetail, myRole, onDissolve, onQuit }: ChatHeaderProps) {
  const { token } = theme.useToken();
  // 表面分层（2026-12-02）：聊天头部属「框架」层，比内容区浅一档
  const surface = useSurface();
  const presenceColors = usePresenceColors();
  const peerDisp = toPresenceStatus(peerStatus);
  const myUid = useAuthStore((s) => s.user?.uid);
  // 自聊会话（peerUid=自己，2026-11-26）：标题加「（我）」小标识区分备忘录
  const isSelf = conv.type === 1 && !!conv.peerUid && conv.peerUid === myUid;
  // WS 离线（2026-12-26，替代消息流上的面纱——面纱盖住缓存消息）：只挂头部小标签；
  // 「已离线，正在重连」由 MainLayout 全局横幅负责
  const offline = useConnectionStore((s) => s.status === 'offline');
  const typeName = conv.type === 1 ? '' : conv.type === 2 ? ` (${conv.memberCount})` : ' · 广播群';

  const menuItems: MenuProps['items'] = [
    { key: 'info', icon: <Info size={14} />, label: '会话信息' },
  ];
  if (conv.type !== 1 && conv.status === 1) {
    if (myRole === 1) {
      menuItems.push({ type: 'divider' }, { key: 'dissolve', icon: <Trash2 size={14} />, label: '解散群聊', danger: true });
    } else {
      menuItems.push({ type: 'divider' }, { key: 'quit', icon: <LogOut size={14} />, label: '退出群聊', danger: true });
    }
  }
  const onMenuClick: MenuProps['onClick'] = ({ key }) => {
    if (key === 'info') onToggleDetail();
    else if (key === 'dissolve') onDissolve?.();
    else if (key === 'quit') onQuit?.();
  };

  return (
    <Flex
      component="header"
      align="center"
      gap={8}
      style={{
        position: 'sticky',
        top: 0,
        zIndex: 'var(--bbc-z-sticky)',
        flexShrink: 0,
        height: 52,
        padding: '0 16px',
        borderBottom: `1px solid ${token.colorBorderSecondary}`,
        background: surface.chrome,
      }}
    >
      {onBack ? (
        <Button variant="text" size="small" icon={<ArrowLeft size={18} />} onClick={onBack} title="返回会话列表" aria-label="返回会话列表" />
      ) : null}
      {/* 在线状态点+文字（D03 §3.2；2026-11-20 用户反馈灰点旁补文字：online 绿/away 黄/dnd 红/offline 灰） */}
      {conv.type === 1 ? (
        <Flex align="center" gap={4} style={{ flexShrink: 0 }} title={peerStatus === 'dnd' ? '忙碌（请勿打扰）' : undefined}>
          <PresenceDot status={peerDisp} />
          <span style={{ fontSize: 12, color: presenceColors[peerDisp].dot }}>{PRESENCE_LABEL[peerDisp]}</span>
        </Flex>
      ) : null}
      <Flex align="baseline" gap={8} style={{ minWidth: 0 }}>
        <Typography.Text strong ellipsis style={{ fontSize: 16, minWidth: 0 }} title={conv.name}>
          {conv.name}
          {isSelf ? (
            <Typography.Text type="secondary" style={{ fontSize: 13, fontWeight: 400 }}>
              （我）
            </Typography.Text>
          ) : null}
          {typeName}
        </Typography.Text>
        {typing ? (
          <Typography.Text type="secondary" style={{ fontSize: 12, flexShrink: 0 }}>
            {typing}
          </Typography.Text>
        ) : null}
      </Flex>
      {offline ? (
        <Tag icon={<WifiOff size={11} aria-hidden />} title="离线中，消息进入待发队列" style={{ flexShrink: 0, marginInlineEnd: 0 }} data-testid="chat-offline-tag">
          离线 · 待发
        </Tag>
      ) : null}
      <Flex align="center" gap={4} style={{ marginLeft: 'auto' }}>
        {onOpenAgent ? (
          <Button variant="text" size="small" icon={<Bot size={17} />} onClick={onOpenAgent} title="打开本会话的 Agent 工作台会话" />
        ) : null}
        <Button variant="text" size="small" icon={<Info size={17} />} onClick={onToggleDetail} title="会话信息" />
        {/* 搜索（Cmd+F）/置顶/免打扰仍未做（D03 §3.2 TODO） */}
        <Dropdown
          trigger={['click']}
          placement="bottomRight"
          menu={{ items: menuItems, onClick: onMenuClick }}
          disabled={menuItems.length === 0}
        >
          <Button variant="text" size="small" icon={<MoreHorizontal size={17} />} title="更多操作" data-testid="chat-more" />
        </Dropdown>
      </Flex>
    </Flex>
  );
}
