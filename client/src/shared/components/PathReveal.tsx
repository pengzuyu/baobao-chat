/**
 * 输出流路径定位（2026-12-10）：markdown 行内码 / 工具卡头行里像文件路径的文本，
 * 悬停浮出「定位」小图标 + 右键菜单（在 Finder/资源管理器中显示 / 复制路径）。
 * 用户口径：方案 3 折中——保留行内码样式不改成链接（点击易误触、流式每 token
 * 重解析），hover 图标做主入口、右键兜底。
 *
 * - PathMenuProvider：每个 markdown 块 / 工具卡一个实例，持有菜单状态与 workspace
 *   （相对路径的解析基准；无工作目录的日常对话=相对路径不可解析，菜单项禁用）
 * - PathCode：markdown 行内码专用；不像路径时返回普通 <code>（mdInline 零成本回落）
 * - PathRevealAttach：给任意既有文本节点挂右键 + hover 图标（工具卡头行参数；
 *   子节点样式原样，外层只加定位容器）
 * - 非桌面壳（纯浏览器 dev/preview）：invoke 不可用，整段降级为普通文本
 */

import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react';
import { message, theme } from 'antd';
import { Copy, FolderOpen } from 'lucide-react';
import { RowContextMenu, type RowMenuAnchor } from './RowContextMenu';
import { parsePathToken, resolveForReveal, revealLabel } from './pathToken';
import { useWorkspace } from './workspaceContext';

export interface PathMenuValue {
  workspace: string | undefined;
  openMenu: (anchor: RowMenuAnchor, raw: string) => void;
}

const PathMenuContext = createContext<PathMenuValue | null>(null);

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 把解析后的路径交给壳定位；失败（文件已删/移走、非本机路径）就地提示不静默 */
async function revealResolved(resolved: string | null): Promise<void> {
  if (!resolved) return;
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('sys_reveal_path', { path: resolved });
  } catch (e) {
    // 壳命令 Err(String) 经 invoke 以字符串抛出（非 Error 实例），String(e) 取原文
    const detail = typeof e === 'string' ? e : e instanceof Error ? e.message : String(e);
    message.error(detail || '文件不存在或已被移动');
  }
}

function menuLabel(action: string, icon: ReactNode, text: string) {
  return (
    <span data-testid={`path-menu-${action}`} style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
      {icon}
      {text}
    </span>
  );
}

export function PathMenuProvider({ workspace, children }: { workspace?: string; children: ReactNode }) {
  const [target, setTarget] = useState<{ anchor: RowMenuAnchor; raw: string } | null>(null);
  const openMenu = useCallback((anchor: RowMenuAnchor, raw: string) => setTarget({ anchor, raw }), []);
  const value = useMemo<PathMenuValue>(() => ({ workspace, openMenu }), [workspace, openMenu]);

  const parsed = target ? parsePathToken(target.raw) : null;
  const resolved = parsed ? resolveForReveal(parsed, workspace) : null;
  const copyValue = parsed ? (resolved ?? parsed.path) : '';
  const label = revealLabel();

  return (
    <PathMenuContext.Provider value={value}>
      {children}
      <RowContextMenu
        anchor={target?.anchor ?? null}
        onClose={() => setTarget(null)}
        items={[
          { key: 'reveal', disabled: !resolved, label: menuLabel('reveal', <FolderOpen size={14} />, label) },
          { key: 'copy', label: menuLabel('copy', <Copy size={14} />, '复制路径') },
        ]}
        onMenuClick={({ key }) => {
          setTarget(null);
          if (key === 'reveal') void revealResolved(resolved);
          else if (key === 'copy') {
            void navigator.clipboard.writeText(copyValue).then(
              () => message.success('已复制路径'),
              () => message.error('复制失败'),
            );
          }
        }}
      />
    </PathMenuContext.Provider>
  );
}

/** 路径文本的定位句柄：解析结果 + 右键/图标按钮。无 Provider/非桌面壳=不可定位 */
function usePathReveal(raw: string | undefined) {
  const ctx = useContext(PathMenuContext);
  const parsed = ctx && raw && isTauriHost() ? parsePathToken(raw) : null;
  const resolved = parsed && ctx ? resolveForReveal(parsed, ctx.workspace) : null;
  return {
    active: !!(parsed && ctx),
    resolved,
    label: revealLabel(),
    onContextMenu: ctx && raw
      ? (e: React.MouseEvent) => {
          e.preventDefault();
          e.stopPropagation();
          ctx.openMenu({ x: e.clientX, y: e.clientY }, raw);
        }
      : undefined,
    onReveal: () => void revealResolved(resolved),
  };
}

function RevealButton({ h }: { h: ReturnType<typeof usePathReveal> }) {
  const { token } = theme.useToken();
  // span+role 而非 <button>：工具卡头行整体是 <button>，HTML 不允许嵌套按钮
  return (
    <span
      role="button"
      tabIndex={h.resolved ? 0 : -1}
      aria-label={h.label}
      aria-disabled={!h.resolved}
      className={`agent-md__path-btn${h.resolved ? '' : ' agent-md__path-btn--off'}`}
      title={h.resolved ? h.label : '无工作目录，无法定位相对路径'}
      onClick={(e) => {
        e.stopPropagation();
        h.onReveal();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          e.stopPropagation();
          h.onReveal();
        }
      }}
      style={{ color: token.colorPrimary }}
    >
      <FolderOpen size={12} aria-hidden />
    </span>
  );
}

/** markdown 行内码：像文件路径 → 可定位（hover 图标 + 右键）；否则普通 <code> */
export function PathCode({ raw }: { raw: string }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.active) return <code>{raw}</code>;
  return (
    <span className="agent-md__path" data-testid="md-path" onContextMenu={h.onContextMenu}>
      <code>{raw}</code>
      <RevealButton h={h} />
    </span>
  );
}

/** 按当前流的工作目录 context 提供定位菜单（工具卡头行等非 markdown 落点用；
 *  markdown 落点由 MarkdownText 自带 Provider） */
export function PathRevealRegion({ children }: { children: ReactNode }) {
  return (
    <PathMenuProvider workspace={useWorkspace()}>
      {children}
    </PathMenuProvider>
  );
}

/** 工具卡头行参数：子节点（既有样式）原样，外层加定位容器（hover 图标 + 右键）；
 *  不像路径时原样返回 children */
export function PathRevealAttach({ raw, children }: { raw: string | undefined; children: ReactNode }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.active) return <>{children}</>;
  return (
    <span className="agent-md__path agent-md__path--attach" data-testid="tool-param-path" onContextMenu={h.onContextMenu}>
      {children}
      <RevealButton h={h} />
    </span>
  );
}
