/**
 * 全局通知中心（一级导航 /notifications，D03 §3.9；OQ-B07 从 IM 子页上移后返回箭头随之退役）。
 * 2026-12-27 重排（D54 §10.2）：分组按「要你干什么」而不是按来源——
 * - 全部 / @我 / 回复我 / 公告：原口径不变（kind 一对一）
 * - 待处理：审批（apply，点进会话处理）+ 置顶的「连接邀请」（原地接受/拒绝，处理完即消失）
 * - 系统：系统通知（integration）+ Agent 完成（agent_done）
 * - 外部系统管理：直接展示连接面板
 * - 分组带数：未读数按 kind 分组下发（by_kind），待处理/系统是各 kind 之和（待处理再加邀请）
 * - 右侧「通知设置」直达会话消息/免打扰/语音等设备级偏好
 * - 一级分组记在 URL（?kind=），深链/刷新不丢
 * - 列表项：kind 图标 + 标题 + digest + ×N 合并计数（同会话 10s 窗口聚合）+ 时间 + 未读点
 * - 点击路由（D03 §3.9 点击路由表）：mention/reply → 会话定位 seq 闪烁；apply → 会话；
 *   announcement → 全文弹层；agent_done → 工作台；integration → 单链接直开、多链接详情弹层
 * - 系统通知卡（D55）：底部「让 Agent 分析 / 查看会话」+ 分析状态块，右上 ··· 改此类事件动作
 *   （联动区见 components/IntegrationNotifActions；行内带交互控件，主区不是整行 button）
 * - 「全部已读」+ 分页加载更多（cursor）
 * - 六态：loading 骨架 / empty 按分组文案 / error 重试 / offline 显示本地已缓存项 /
 *   forbidden、degraded 不适用（通知列表无 7xxx/降级语义，登记）。
 */

import { useEffect, useMemo, useState, type CSSProperties } from 'react';
import { useNavigate, useSearchParams } from 'react-router-dom';
import { useQueryClient } from '@tanstack/react-query';
import { Flex, Modal, Space, Typography, message, theme } from 'antd';
import { useSurface } from '../../../shared/ui/themeConstants';
import { errText } from '../../../shared/api/http';
import {
  AtSign,
  BadgeCheck,
  Bell,
  BellRing,
  Bot,
  Check,
  CheckCheck,
  Megaphone,
  Reply,
  Settings,
  Webhook,
  X,
} from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { formatListTime } from '../../../shared/utils/time';
import { Button } from '../../../shared/ui/Button';
import { SkeletonList } from '../../../shared/ui/Skeleton';
import { StateView, type ViewState } from '../../../shared/ui/StateView';
import { useConnectionStore } from '../../../shared/store/connection';
import type { NotificationItem, NotificationKind } from '../model/types';
import { fetchConvDetail, markNotificationsRead } from '../api/im';
import { useNotifications, usePendingIntegrationInvites, useUnreadNotificationCount } from '../api/hooks';
import { useImStore } from '../store/im';
import { respondIntegrationInvite, type IntegrationInvite } from '../../settings/api/integrations';
import { IntegrationConnectionsPanel } from '../../settings/components/IntegrationConnectionsPanel';
import { IntegrationNotifActions, IntegrationNotifMore } from '../components/IntegrationNotifActions';

/** 分组（按「要你干什么」）；kinds 空=全部。「待处理」「系统」是多个 kind 的并集 */
type Group = 'all' | 'mention' | 'reply' | 'pending' | 'system' | 'announcement';

const GROUPS: Array<{ value: Group; label: string; kinds: NotificationKind[] }> = [
  { value: 'all', label: '全部', kinds: [] },
  { value: 'mention', label: '@我', kinds: ['mention'] },
  { value: 'reply', label: '回复我', kinds: ['reply'] },
  { value: 'pending', label: '待处理', kinds: ['apply'] },
  { value: 'system', label: '系统', kinds: ['integration', 'agent_done'] },
  { value: 'announcement', label: '公告', kinds: ['announcement'] },
];

const GROUP_EMPTY: Record<Group, string> = {
  all: '暂无通知',
  mention: '没有人 @ 你',
  reply: '没有回复你的消息',
  pending: '没有需要你处理的',
  system: '暂无系统通知',
  announcement: '暂无公告',
};

const KIND_ICON: Record<NotificationKind, typeof AtSign> = {
  mention: AtSign,
  reply: Reply,
  apply: BadgeCheck,
  agent_done: Bot,
  announcement: Megaphone,
  integration: Webhook,
};

const KIND_LABEL: Record<NotificationKind, string> = {
  mention: '@我',
  reply: '回复我',
  apply: '审批',
  agent_done: 'Agent 完成',
  announcement: '公告',
  integration: '系统通知',
};

/** 打开外部链接：桌面壳走 sys_open_url（wry 丢弃 window.open），浏览器回退新窗口 */
async function openExternal(url: string): Promise<void> {
  try {
    await invoke('sys_open_url', { url });
  } catch {
    window.open(url, '_blank', 'noopener');
  }
}

export function NotificationCenterPage() {
  const { token } = theme.useToken();
  // 表面分层（2026-12-02）：页头属「框架」层，比内容区浅一档
  const surface = useSurface();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  // 旧「系统」二级页签深链统一进入外部系统管理。
  const [params, setParams] = useSearchParams();
  const tab = params.get('tab');
  const kind = tab === 'connections' || tab === 'prefs' ? 'integrations' : params.get('kind');
  const showPanel = kind === 'integrations';
  const { value: group, kinds } = GROUPS.find((g) => g.value === (showPanel ? 'system' : kind)) ?? GROUPS[0];
  const setGroup = (g: Group | 'integrations') => setParams(g === 'all' ? {} : { kind: g }, { replace: true });
  // 旧二级页签深链归一化成规范 URL（面板照常渲染；刷新/分享链接不再带死参数）
  useEffect(() => {
    if (showPanel && tab) setParams({ kind: 'integrations' }, { replace: true });
  }, [showPanel, tab, setParams, params]);

  const [markingAll, setMarkingAll] = useState(false);
  /** 公告全文弹层（简版 Modal：标题 + 全文 + 关闭） */
  const [annModal, setAnnModal] = useState<{ title: string; text: string } | null>(null);
  /** 公告全文拉取中（弹层内 loading 态） */
  const [annLoading, setAnnLoading] = useState(false);
  /** 系统通知多链接（D54 §8.2：单链接直开外链，多链接出详情逐条可点） */
  const [linkModal, setLinkModal] = useState<{ title: string; digest?: string; links: Array<{ label?: string; url: string }> } | null>(null);

  const connStatus = useConnectionStore((s) => s.status);
  const degradedText = useConnectionStore((s) => s.degradedText);
  const setPendingLocate = useImStore((s) => s.setPendingLocate);

  const listQuery = useNotifications(group, kinds, false);
  const unreadQuery = useUnreadNotificationCount();
  // 待处理邀请只在「全部」「待处理」两组置顶（@我/系统等分组里不掺）
  const invitesQuery = usePendingIntegrationInvites(group === 'all' || group === 'pending');
  const invites = invitesQuery.data ?? [];

  const items = useMemo(() => listQuery.data?.pages.flatMap((p) => p.items) ?? [], [listQuery.data]);
  const byKind = unreadQuery.data?.byKind ?? {};
  const unreadTotal = unreadQuery.data?.count ?? 0;
  /** 分组角标数：未读（待处理再加邀请；系统=系统通知+Agent 完成；全部=未读总数+邀请） */
  const groupCount = (g: Group): number => {
    switch (g) {
      case 'all':
        return unreadTotal + (invitesQuery.data?.length ?? 0);
      case 'pending':
        return (byKind.apply ?? 0) + (invitesQuery.data?.length ?? 0);
      case 'system':
        return (byKind.integration ?? 0) + (byKind.agent_done ?? 0);
      default:
        return byKind[g] ?? 0;
    }
  };

  const state: ViewState | 'ok' | null = showPanel
    ? null
    : listQuery.isPending
      ? 'loading'
      : listQuery.isError
        ? 'error'
        : items.length === 0
          ? invites.length > 0
            ? 'ok' // 有待处理邀请就没到空态：置顶区先显示，列表部分留空
            : 'empty'
          : connStatus === 'offline'
            ? 'offline'
            : 'ok';

  /** 前缀失效通知域全部缓存（列表各分组 + 红点） */
  const invalidateNotifications = () => {
    void queryClient.invalidateQueries({ queryKey: ['im', 'notifications'] });
  };

  /** 全部已读：POST all → 失效重拉（红点清零）；邀请不在此列（处理才消失） */
  const doMarkAll = () => {
    setMarkingAll(true);
    void markNotificationsRead({ all: true })
      .then(invalidateNotifications)
      .finally(() => setMarkingAll(false));
  };

  /** 点击路由（D03 §3.9 点击路由表）：mention/reply→定位闪烁；apply→会话；announcement→全文弹层 */
  const onItemClick = (item: NotificationItem) => {
    if (!item.readAt) {
      // 未读项点击即读（单条；失败不阻断路由）
      void markNotificationsRead({ ids: [item.id] }).then(invalidateNotifications);
    }
    if (item.kind === 'integration') {
      // 跨系统通知（D54 §8.2）：单链接直开外链，多链接出详情弹层逐条可点
      const links = (item.meta?.links ?? []).filter((l) => !!l.url);
      if (links.length > 1) {
        setLinkModal({ title: item.title, digest: item.digest, links });
      } else if (links.length === 1) {
        void openExternal(links[0].url);
      }
      return;
    }
    if (item.kind === 'agent_done') {
      // Agent 任务终态（14 篇 §3.3 OQ-C32）：跳工作台 run 面板（conv 关联为 0，非会话派生）
      navigate('/agent');
      return;
    }
    if (!item.convId) return;
    switch (item.kind) {
      case 'mention':
      case 'reply':
        if (item.seq && item.seq > 0) setPendingLocate({ convId: item.convId, seq: item.seq });
        navigate(`/im/c/${item.convId}`);
        break;
      case 'apply':
        // 审批卡渲染在会话流内（PIM-06）：跳会话不强制定位
        navigate(`/im/c/${item.convId}`);
        break;
      case 'announcement': {
        // 全文弹层（简版）：优先实时取 group_setting.announcement，失败回落 digest
        setAnnLoading(true);
        setAnnModal({ title: item.title, text: item.digest ?? '' });
        void fetchConvDetail(item.convId)
          .then((d) => {
            const full = d.groupSetting?.announcement;
            if (full) setAnnModal({ title: d.name ? `「${d.name}」公告` : item.title, text: full });
          })
          .catch(() => undefined)
          .finally(() => setAnnLoading(false));
        break;
      }
      default:
        break;
    }
  };

  return (
    <div
      data-testid="notif-page"
      // minHeight:0（2026-11-26 高度溢出修复，与工作台根同批同因）：Content 纵向 flex 后
      // 本根是主轴 flex 项，缺省 min-height:auto 按通知列表内容撑页——列表一多整页顶出
      // 容器，文档层 overflow:hidden 不滚动，内层滚动条永不触发、底部条目够不着
      // 2026-12-18 布局重排：分类导航移到左栏，内容区铺满右侧，不再限宽居中
      style={{ flex: 1, minWidth: 0, minHeight: 0, display: 'flex', flexDirection: 'column', background: token.colorBgLayout }}
    >
      <Flex
        component="header"
        align="center"
        gap={12}
        style={{ padding: '10px 16px', flexShrink: 0, borderBottom: `1px solid ${token.colorBorderSecondary}`, background: surface.chrome }}
      >
        <Typography.Title level={5} style={{ margin: 0, flexShrink: 0 }}>
          <Space size={6}>
            <Bell size={16} aria-hidden />
            通知
          </Space>
        </Typography.Title>
        <span style={{ flex: 1 }} />
        {showPanel ? null : (
          <Button
            variant="text"
            data-testid="notif-read-all-btn"
            disabled={markingAll || unreadTotal === 0}
            onClick={doMarkAll}
          >
            <CheckCheck size={15} />
            {markingAll ? '处理中…' : '全部已读'}
          </Button>
        )}
        <Button variant="text" data-testid="notif-settings-btn" onClick={() => navigate('/settings/notification')}>
          <Settings size={15} />
          通知设置
        </Button>
      </Flex>

      <div style={{ flex: 1, minHeight: 0, display: 'flex' }}>
        {/* 左栏：分类导航（按「要你干什么」分组，带未读数；待处理含邀请） */}
        <nav
          aria-label="通知分类"
          style={{
            width: 172,
            flexShrink: 0,
            overflowY: 'auto',
            padding: '12px 8px',
            borderRight: `1px solid ${token.colorBorderSecondary}`,
            background: surface.chrome,
          }}
        >
          {[
            ...GROUPS.map((g) => ({ value: g.value as Group | 'integrations', label: g.label, count: groupCount(g.value) })),
            { value: 'integrations' as const, label: '外部系统管理', count: 0 },
          ].map((item) => {
            const active = showPanel ? item.value === 'integrations' : item.value === group;
            return (
              <button
                type="button"
                key={item.value}
                data-testid={`notif-tab-${item.value}`}
                aria-current={active ? 'page' : undefined}
                onClick={() => setGroup(item.value)}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  width: '100%',
                  height: 36,
                  padding: '0 10px',
                  marginBottom: 2,
                  border: 'none',
                  borderRadius: token.borderRadius,
                  cursor: 'pointer',
                  textAlign: 'left',
                  fontSize: 13,
                  color: active ? token.colorPrimary : undefined,
                  background: active ? token.colorPrimaryBg : 'transparent',
                  fontWeight: active ? 600 : 400,
                }}
              >
                <span style={{ flex: 1 }}>{item.label}</span>
                {item.count > 0 ? (
                  <span
                    style={{
                      minWidth: 18,
                      height: 18,
                      padding: '0 5px',
                      borderRadius: 9,
                      fontSize: 11,
                      lineHeight: '18px',
                      textAlign: 'center',
                      color: '#fff',
                      background: token.colorError,
                    }}
                  >
                    {item.count}
                  </span>
                ) : null}
              </button>
            );
          })}
        </nav>

        {/* 内容区：铺满剩余宽度，卡片式承载列表/面板 */}
        <div style={{ flex: 1, minWidth: 0, overflowY: 'auto', padding: 16 }}>
          {showPanel ? (
            <IntegrationConnectionsPanel />
          ) : (
            <>
              {invites.length > 0 ? (
                <div style={{ marginBottom: 12 }} data-testid="notif-invites">
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    待处理 · {invites.length} 条邀请（接受后连接才对你部门生效）
                  </Typography.Text>
                  <div style={{ marginTop: 6 }}>
                    {invites.map((inv) => (
                      <InviteRow key={inv.id} inv={inv} />
                    ))}
                  </div>
                </div>
              ) : null}
              {state === 'ok' ? (
                <>
                  <div
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      background: token.colorBgContainer,
                      border: `1px solid ${token.colorBorderSecondary}`,
                      borderRadius: token.borderRadiusLG,
                      overflow: 'hidden',
                    }}
                    data-testid="notif-list"
                  >
                    {items.map((item) => {
                      const Icon = KIND_ICON[item.kind] ?? Bell;
                      const unread = !item.readAt;
                      const rowBg = unread ? token.colorPrimaryBg : 'transparent';
                      const rowBorderTop = `1px solid ${token.colorSplit}`;
                      const content = (
                        <span style={{ display: 'flex', flexDirection: 'column', gap: 2, flex: 1, minWidth: 0 }}>
                            <span style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                                {KIND_LABEL[item.kind] ?? item.kind}
                              </Typography.Text>
                              {item.meta?.system ? (
                                <Typography.Text
                                  type="secondary"
                                  data-testid="notif-system"
                                  style={{ fontSize: 12, padding: '0 4px', border: `1px solid ${token.colorSplit}`, borderRadius: 4 }}
                                >
                                  {item.meta.system}
                                </Typography.Text>
                              ) : null}
                              {item.count > 1 ? (
                                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                                  ×{item.count}
                                </Typography.Text>
                              ) : null}
                              <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 'auto' }}>
                                {formatListTime(item.createdAt)}
                              </Typography.Text>
                            </span>
                            <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                              {item.meta?.severity === 'high' || item.meta?.severity === 'critical' ? (
                                <span
                                  data-testid="notif-severity"
                                  title={item.meta.severity === 'critical' ? '紧急' : '重要'}
                                  style={{ width: 6, height: 6, borderRadius: '50%', background: token.colorError, flexShrink: 0 }}
                                />
                              ) : null}
                              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>{item.title}</span>
                            </span>
                            {item.digest ? (
                              <Typography.Text type="secondary" style={{ fontSize: 12 }} ellipsis>
                                {item.digest}
                              </Typography.Text>
                            ) : null}
                        </span>
                      );
                      const unreadDot = unread ? (
                        <span
                          aria-label="未读"
                          style={{ width: 8, height: 8, borderRadius: '50%', background: token.colorError, flexShrink: 0 }}
                        />
                      ) : null;
                      const mainButtonStyle: CSSProperties = {
                        display: 'flex',
                        alignItems: 'center',
                        gap: 10,
                        width: '100%',
                        padding: '10px 14px',
                        cursor: 'pointer',
                        textAlign: 'left',
                        background: 'transparent',
                        border: 'none',
                        color: 'inherit',
                      };
                      if (item.kind === 'integration') {
                        // 系统通知（D54/D55）：行内还有「让 Agent 分析」与 ··· 等交互控件，主区不能是整行 button
                        return (
                          <div
                            key={item.id}
                            data-testid="notif-item"
                            data-kind={item.kind}
                            style={{ display: 'flex', alignItems: 'flex-start', background: rowBg, borderTop: rowBorderTop }}
                          >
                            <div style={{ flex: 1, minWidth: 0 }}>
                              <button type="button" onClick={() => onItemClick(item)} title="点击查看" style={mainButtonStyle}>
                                <Icon size={16} aria-hidden color={token.colorPrimary} style={{ flexShrink: 0 }} />
                                {content}
                              </button>
                              {/* 联动区缩进对齐正文（14 内边距 + 16 图标 + 10 间距） */}
                              <div style={{ padding: '0 14px 8px 40px' }}>
                                <IntegrationNotifActions item={item} />
                              </div>
                            </div>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 2, padding: '6px 10px 6px 0', flexShrink: 0 }}>
                              {unreadDot}
                              <IntegrationNotifMore item={item} />
                            </div>
                          </div>
                        );
                      }
                      return (
                        <button
                          type="button"
                          key={item.id}
                          data-testid="notif-item"
                          data-kind={item.kind}
                          onClick={() => onItemClick(item)}
                          title="点击查看"
                          style={{ ...mainButtonStyle, background: rowBg, borderTop: rowBorderTop }}
                        >
                          <Icon size={16} aria-hidden color={token.colorPrimary} style={{ flexShrink: 0 }} />
                          {content}
                          {unreadDot}
                        </button>
                      );
                    })}
                  </div>
                  {listQuery.hasNextPage ? (
                    <Flex justify="center" style={{ padding: '12px 0' }}>
                      <Button
                        variant="secondary"
                        data-testid="notif-load-more"
                        disabled={listQuery.isFetchingNextPage}
                        onClick={() => void listQuery.fetchNextPage()}
                      >
                        {listQuery.isFetchingNextPage ? '加载中…' : '加载更多'}
                      </Button>
                    </Flex>
                  ) : null}
                </>
              ) : state !== null ? (
                <StateView
                  state={state}
                  skeleton={<SkeletonList count={6} />}
                  error={listQuery.error}
                  onRetry={() => void listQuery.refetch()}
                  emptyText={GROUP_EMPTY[group]}
                  offlineText="离线中，展示本地已缓存的通知（新事件暂停聚合）"
                  degradedText={degradedText ?? undefined}
                >
                  <div />
                </StateView>
              ) : null}
            </>
          )}
        </div>
      </div>

      {/* 系统通知多链接详情（D54）：逐条可点开外链 */}
      <Modal
        open={!!linkModal}
        title={linkModal?.title ?? '事件链接'}
        onCancel={() => setLinkModal(null)}
        footer={<Button onClick={() => setLinkModal(null)}>关闭</Button>}
        data-testid="notif-links-modal"
      >
        {linkModal?.digest ? (
          <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 12 }}>
            {linkModal.digest}
          </Typography.Paragraph>
        ) : null}
        <Space direction="vertical" size={6} style={{ width: '100%' }}>
          {linkModal?.links.map((l) => (
            <Button
              key={l.url}
              variant="text"
              onClick={() => {
                void openExternal(l.url);
                setLinkModal(null);
              }}
              data-testid="notif-link-item"
            >
              {l.label || l.url}
            </Button>
          ))}
        </Space>
      </Modal>

      {/* 公告全文弹层（antd Modal，D03 §3.9 系统公告点击路由） */}
      {annModal ? (
        <Modal
          open
          width={520}
          onCancel={() => setAnnModal(null)}
          destroyOnClose
          footer={null}
          data-testid="ann-modal"
          title={
            <span>
              <Megaphone size={15} aria-hidden /> {annModal.title}
            </span>
          }
          closeIcon={<X size={15} data-testid="ann-modal-close" />}
        >
          <div data-testid="ann-modal-text">{annLoading ? '加载全文…' : annModal.text || '（空公告）'}</div>
        </Modal>
      ) : null}
    </div>
  );
}

/**
 * 待处理的邀请行（D54 §10.2）：有人把连接分享给我部门，接受后连接才对我部门生效。
 * 行样式对齐通知项（kind 标签 + 系统徽标 + 标题 + 摘要 + 时间），右侧是处理按钮。
 */
function InviteRow({ inv }: { inv: IntegrationInvite }) {
  const { token } = theme.useToken();
  const queryClient = useQueryClient();
  const [busy, setBusy] = useState<'accept' | 'reject' | null>(null);

  const respond = (accept: boolean) => {
    setBusy(accept ? 'accept' : 'reject');
    void respondIntegrationInvite(inv.id, accept)
      .then(() => {
        message.success(
          accept ? `已接受：「${inv.label}」的通知会投给 ${inv.dept_name ?? '本部门'} 成员` : `已拒绝：「${inv.label}」对你不生效`,
        );
        void queryClient.invalidateQueries({ queryKey: ['integration-invites'] });
        void queryClient.invalidateQueries({ queryKey: ['integration-sources'] });
      })
      .catch((e) => message.error(errText(e, '处理失败')))
      .finally(() => setBusy(null));
  };

  return (
    <div
      data-testid="notif-invite-item"
      style={{
        display: 'flex',
        alignItems: 'center',
        gap: 10,
        padding: '10px 12px',
        marginBottom: 8,
        background: token.colorFillTertiary,
        border: `1px solid ${token.colorBorderSecondary}`,
        borderRadius: token.borderRadiusLG,
      }}
    >
      <BellRing size={16} aria-hidden color={token.colorWarning} style={{ flexShrink: 0 }} />
      <span style={{ display: 'flex', flexDirection: 'column', gap: 2, flex: 1, minWidth: 0 }}>
        <span style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            邀请
          </Typography.Text>
          <Typography.Text
            type="secondary"
            style={{ fontSize: 12, padding: '0 4px', border: `1px solid ${token.colorSplit}`, borderRadius: 4 }}
          >
            {inv.system}
          </Typography.Text>
          <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 'auto' }}>
            {inv.created_at ? formatListTime(new Date(inv.created_at).getTime()) : ''}
          </Typography.Text>
        </span>
        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>
          「{inv.label}」邀请 {inv.dept_name ?? '你的部门'} 加入
        </span>
        <Typography.Text type="secondary" style={{ fontSize: 12 }} ellipsis>
          {inv.invited_by_name ? `${inv.invited_by_name} 发起` : '同事发起'} · 接受后这条连接的通知才会投给部门成员
        </Typography.Text>
      </span>
      <Space size={4} style={{ flexShrink: 0 }}>
        <Button size="small" loading={busy === 'accept'} onClick={() => respond(true)} data-testid="notif-invite-accept">
          <Check size={14} />
          接受
        </Button>
        <Button size="small" variant="text" loading={busy === 'reject'} onClick={() => respond(false)} data-testid="notif-invite-reject">
          拒绝
        </Button>
      </Space>
    </div>
  );
}
