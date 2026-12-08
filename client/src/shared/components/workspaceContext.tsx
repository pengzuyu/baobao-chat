/**
 * 当前流的会话工作目录上下文（2026-12-10 输出定位）：markdown 渲染层是纯函数
 * （renderInline 无 props 通道），相对路径的解析基准经 context 注入——工作台
 * 中栏/右栏子 agent 流、IM 的 agent 卡与 bot 正文在各自挂载点提供；无 Provider
 * =无工作目录（知识库文章/插件 readme/日常对话），仅绝对路径可定位。
 *
 * 空 workspace 会话（日常对话/任务）的基准=用户工作空间（RT exec_ws 同口径：
 * 文件工具的相对路径就落在这里，「store all outputs here」）——路径经壳
 * workspace_root_get.agentWorkspace 取一次按 uid 缓存（切用户随数据目录分区变）。
 */

import { createContext, useContext, useEffect, useState, type ReactNode } from 'react';
import { invoke } from '@tauri-apps/api/core';

const WorkspaceContext = createContext<string | undefined>(undefined);

export function WorkspaceProvider({ workspace, children }: { workspace: string | undefined; children: ReactNode }) {
  return <WorkspaceContext.Provider value={workspace || undefined}>{children}</WorkspaceContext.Provider>;
}

export function useWorkspace(): string | undefined {
  return useContext(WorkspaceContext);
}

/** 用户工作空间缓存（uid → 取数 Promise；同一 uid 多处挂载只 invoke 一次） */
let userWsUid = '';
let userWsPromise: Promise<string | undefined> | null = null;

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function fetchUserWorkspace(): Promise<string | undefined> {
  if (!isTauriHost()) return Promise.resolve(undefined);
  return invoke<{ agentWorkspace: string | null }>('workspace_root_get')
    .then((rep) => rep.agentWorkspace || undefined)
    .catch(() => undefined);
}

function userWorkspaceFor(uid: string): Promise<string | undefined> {
  if (uid !== userWsUid || !userWsPromise) {
    userWsUid = uid;
    userWsPromise = fetchUserWorkspace();
  }
  return userWsPromise;
}

/**
 * 会话工作目录 → 相对路径解析基准：项目会话=其 workspace；空 workspace 会话=
 * 用户工作空间（异步取，未到/取不到=undefined→相对路径暂不可定位）。
 * uid 变化（切账号）即重新取；uid 未知（登出过渡）返回 undefined。
 */
export function useResolveWorkspace(sessionWorkspace: string | undefined, uid: string | undefined): string | undefined {
  const [userWs, setUserWs] = useState<string | undefined>(undefined);
  useEffect(() => {
    if (sessionWorkspace || !uid) return;
    let alive = true;
    void userWorkspaceFor(uid).then((p) => {
      if (alive) setUserWs(p);
    });
    return () => {
      alive = false;
    };
  }, [sessionWorkspace, uid]);
  return sessionWorkspace || userWs;
}
