/**
 * 管理域 Query/Mutation hooks（key 走 shared/api/keys.ts qk.admin 工厂）。
 * 仪表盘 60s 轮询（页面可见时）；写操作（禁用/启用/词库增删）成功后按前缀失效
 * 用户列表 + 审计时间线（后端自动记审计）。
 */

import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { qk } from '../../../shared/api/keys';
import {
  addWord,
  deleteWord,
  deleteUser,
  fetchAgentPolicy,
  fetchAudit,
  fetchDashboard,
  fetchUsers,
  fetchWords,
  patchUserStatus,
  postUserStatus,
  restoreUser,
} from './admin';
import type { AdminUserStatus } from '../model/types';

/** 仪表盘（PAD-02：60s 轮询） */
export function useDashboard() {
  return useQuery({
    queryKey: qk.admin.dashboard,
    queryFn: fetchDashboard,
    refetchInterval: 60_000,
  });
}

/** 用户列表（keyword/status 过滤 + cursor 无限翻页——"加载更多"拼页） */
export function useUsers(keyword: string, status: number) {
  return useInfiniteQuery({
    queryKey: qk.admin.users(keyword, status),
    queryFn: ({ pageParam }) =>
      fetchUsers({ keyword: keyword || undefined, status: status || undefined, cursor: pageParam || undefined }),
    initialPageParam: '',
    getNextPageParam: (last) => (last.has_more && last.next_cursor ? last.next_cursor : undefined),
  });
}

/** 禁用/启用（语义端点；成功后失效用户列表+审计+仪表盘在线数） */
export function useUserStatus() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ userId, action }: { userId: string; action: 'disable' | 'enable' }) => postUserStatus(userId, action),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin', 'users'] });
      void qc.invalidateQueries({ queryKey: ['admin', 'audit'] });
      void qc.invalidateQueries({ queryKey: qk.admin.dashboard });
    },
  });
}

/** 用户状态 PATCH 形态（与语义端点等价；列表行内切换用） */
export function useUserPatch() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ userId, status }: { userId: string; status: AdminUserStatus }) => patchUserStatus(userId, status),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin', 'users'] });
      void qc.invalidateQueries({ queryKey: ['admin', 'audit'] });
    },
  });
}

/** 删除用户终态（2026-12-19；失效口径同 useUserStatus——users/audit/dashboard） */
export function useUserDelete() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ userId, reason }: { userId: string; reason?: string }) => deleteUser(userId, reason),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin', 'users'] });
      void qc.invalidateQueries({ queryKey: ['admin', 'audit'] });
      void qc.invalidateQueries({ queryKey: qk.admin.dashboard });
    },
  });
}

/** 恢复已删除用户（2026-12-19；失效口径同 useUserPatch） */
export function useUserRestore() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (userId: string) => restoreUser(userId),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin', 'users'] });
      void qc.invalidateQueries({ queryKey: ['admin', 'audit'] });
    },
  });
}

/** Agent 工具策略只读快照 */
export function useAgentPolicy() {
  return useQuery({
    queryKey: qk.admin.agentPolicy,
    queryFn: fetchAgentPolicy,
  });
}

/** 敏感词分页列表（cursor 无限翻页） */
export function useWords() {
  return useInfiniteQuery({
    queryKey: qk.admin.words(),
    queryFn: ({ pageParam }) => fetchWords({ cursor: pageParam || undefined }),
    initialPageParam: '',
    getNextPageParam: (last) => (last.has_more && last.next_cursor ? last.next_cursor : undefined),
  });
}

/** 新增敏感词（9001 重复词内联提示由调用方捕获） */
export function useAddWord() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ word, category }: { word: string; category?: string }) => addWord(word, category),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin', 'words'] });
      void qc.invalidateQueries({ queryKey: ['admin', 'audit'] });
    },
  });
}

/** 删除敏感词 */
export function useDeleteWord() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => deleteWord(id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['admin', 'words'] });
      void qc.invalidateQueries({ queryKey: ['admin', 'audit'] });
    },
  });
}

/** 审计时间线（cursor 无限翻页——"加载更多"拼页） */
export function useAudit() {
  return useInfiniteQuery({
    queryKey: qk.admin.audit(),
    queryFn: ({ pageParam }) => fetchAudit({ cursor: pageParam || undefined }),
    initialPageParam: '',
    getNextPageParam: (last) => (last.has_more && last.next_cursor ? last.next_cursor : undefined),
  });
}
