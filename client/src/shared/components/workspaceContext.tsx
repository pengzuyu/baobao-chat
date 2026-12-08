/**
 * 当前流的会话工作目录上下文（2026-12-10 输出定位）：markdown 渲染层是纯函数
 * （renderInline 无 props 通道），相对路径的解析基准经 context 注入——工作台
 * 中栏/右栏子 agent 流、IM 的 agent 卡与 bot 正文在各自挂载点提供；无 Provider
 * =无工作目录（知识库文章/插件 readme/日常对话），仅绝对路径可定位。
 */

import { createContext, useContext, type ReactNode } from 'react';

const WorkspaceContext = createContext<string | undefined>(undefined);

export function WorkspaceProvider({ workspace, children }: { workspace: string | undefined; children: ReactNode }) {
  return <WorkspaceContext.Provider value={workspace || undefined}>{children}</WorkspaceContext.Provider>;
}

export function useWorkspace(): string | undefined {
  return useContext(WorkspaceContext);
}
