/**
 * IM Query hooks：key 统一走 shared/api/keys.ts 工厂；
 * WS 推送的精准失效由 ChatPage/App 订阅事件后按 wsInvalidationPrefixes 处理。
 */

import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { qk } from '../../../shared/api/keys';
import type { NotificationKind } from '../model/types';
import { fetchConvs, fetchFavorites, fetchMessages, fetchNotifications, fetchUnreadNotificationCount } from './im';
import { fetchIntegrationInvites } from '../../settings/api/integrations';

export function useConversations(filter: string = 'all') {
  return useQuery({
    queryKey: qk.im.convs(filter),
    queryFn: () => fetchConvs(filter),
  });
}

export function useConversationMessages(convId: string | null) {
  return useQuery({
    queryKey: qk.im.messages(convId ?? 'none'),
    queryFn: () => fetchMessages(convId as string),
    enabled: !!convId,
  });
}

/** 收藏列表（PIM-08 D03 §3.8：type 过滤；失效走 ['im','favorites'] 前缀） */
export function useFavorites(type: string = 'all') {
  return useQuery({
    queryKey: qk.im.favorites(type),
    queryFn: () => fetchFavorites(type === 'all' ? {} : { type }),
  });
}

/**
 * 通知列表（PIM-09 D03 §3.9：分组 kind tab + cursor 无限翻页；
 * WS notification.new 失效 ['im','notifications'] 前缀后整链重拉）。
 */
/**
 * 通知列表按分组取：group 进 queryKey（all/mention/reply/pending/system/announcement），
 * kinds 是该分组对应的 kind 集合（空=全部）——「待处理」「系统」是多个 kind 的并集。
 */
export function useNotifications(group: string, kinds: NotificationKind[], unreadOnly: boolean = false) {
  return useInfiniteQuery({
    queryKey: qk.im.notificationList(group, unreadOnly),
    queryFn: ({ pageParam }) =>
      fetchNotifications({ kinds, unreadOnly, cursor: pageParam === '' ? undefined : pageParam, limit: 20 }),
    initialPageParam: '',
    getNextPageParam: (lastPage) => (lastPage.hasMore ? (lastPage.nextCursor ?? undefined) : undefined),
  });
}

/** 通知未读数（PIM-09：铃铛红点，99+ 封顶在组件层；key=['im','notifications','badge'] 打通既有绑定） */
export function useUnreadNotificationCount(enabled: boolean = true) {
  return useQuery({
    queryKey: qk.im.notificationBadge,
    queryFn: fetchUnreadNotificationCount,
    enabled,
  });
}

/**
 * 待处理的连接邀请（D54 §10.2：发往我部门、还没接受/拒绝的；管理员看全租户）。
 * 住在通知中心置顶区；没有 WS 事件，靠 60s 轮询保鲜（低频、单条 GET）。
 */
export function usePendingIntegrationInvites(enabled: boolean = true) {
  return useQuery({
    queryKey: ['integration-invites'],
    queryFn: fetchIntegrationInvites,
    enabled,
    refetchInterval: 60_000,
  });
}

/** 铃铛红点 = 通知未读 + 待处理邀请（邀请要人处理，处理前一直提醒；99+ 封顶在组件层） */
export function useNotificationBadgeCount(enabled: boolean = true): number {
  const unread = useUnreadNotificationCount(enabled);
  const invites = usePendingIntegrationInvites(enabled);
  return (unread.data?.count ?? 0) + (invites.data?.length ?? 0);
}
