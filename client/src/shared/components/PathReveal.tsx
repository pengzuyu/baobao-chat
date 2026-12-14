/**
 * 输出流路径定位（2026-12-10）：markdown 行内码 / 工具卡头行里像文件路径的文本
 * → 文件芯片（常显文件夹图标 + 主色文字），点图标在 Finder/资源管理器中定位，
 * 右键菜单（定位 / 复制路径）兜底。
 *
 * 三态（2026-12-10 用户走查「与普通行内码没区分、示意路径也带图标」后改）：
 * - 像路径且文件存在 → 芯片（图标常显，不用 hover 才知道哪里能点）
 * - 像路径但不存在（示意/写错/已删）→ 普通行内码，不出图标——不误导
 * - 不像路径 → 普通行内码（mdInline 零成本回落）
 * 存在性经壳 sys_paths_exist 按解析后绝对路径缓存（pathExists.ts）；定位失败
 * 即作废缓存，芯片下次渲染退回普通行内码。
 *
 * - PathMenuProvider：每个 markdown 块 / 工具卡一个实例，持有菜单状态与 workspace
 *   （相对路径的解析基准；无工作目录=相对路径不可解析）
 * - PathCode：markdown 行内码专用；PathLink：markdown 链接目标是本机路径；PathRevealAttach：
 *   工具卡头行参数（子节点样式原样）
 * - 非桌面壳（纯浏览器 dev/preview）：invoke 不可用，整段降级为普通行内码
 */

import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react';
import { message } from 'antd';
import { Copy, FolderOpen } from 'lucide-react';
import { RowContextMenu, type RowMenuAnchor } from './RowContextMenu';
import { parsePathToken, resolveForReveal, revealLabel } from './pathToken';
import { invalidatePath, usePathExists } from './pathExists';
import { useWorkspace } from './workspaceContext';

export interface PathMenuValue {
  workspace: string | undefined;
  openMenu: (anchor: RowMenuAnchor, raw: string) => void;
}

const PathMenuContext = createContext<PathMenuValue | null>(null);

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 把解析后的路径交给壳定位；失败（文件已删/移走）就地提示 + 作废存在性缓存 */
async function revealResolved(resolved: string | null): Promise<void> {
  if (!resolved) return;
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke('sys_reveal_path', { path: resolved });
  } catch (e) {
    // 壳命令 Err(String) 经 invoke 以字符串抛出（非 Error 实例），String(e) 取原文
    const detail = typeof e === 'string' ? e : e instanceof Error ? e.message : String(e);
    invalidatePath(resolved);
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

/** 按当前流的工作目录 context 提供定位菜单（工具卡头行等非 markdown 落点用；
 *  markdown 落点由 MarkdownText 自带 Provider） */
export function PathRevealRegion({ children }: { children: ReactNode }) {
  return (
    <PathMenuProvider workspace={useWorkspace()}>
      {children}
    </PathMenuProvider>
  );
}

/** 路径文本的定位句柄：解析结果 + 存在性 + 右键/图标动作。
 *  可定位 = 有 Provider ∧ 桌面壳 ∧ 像路径 ∧ 能解析出绝对路径 ∧ 文件存在 */
function usePathReveal(raw: string | undefined) {
  const ctx = useContext(PathMenuContext);
  const parsed = ctx && raw && isTauriHost() ? parsePathToken(raw) : null;
  const resolved = parsed && ctx ? resolveForReveal(parsed, ctx.workspace) : null;
  const exists = usePathExists(resolved);
  const label = revealLabel();
  return {
    resolved,
    /** 文件存在且可解析 → 渲染芯片 */
    isFile: !!(resolved && exists === 'yes'),
    label,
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

/** 芯片上的定位图标（常显；span+role：工具卡头行整体是 <button>，HTML 不允许嵌套按钮）。
 *  颜色/hover 由 .agent-md__chip-icon 管（不写内联 color，否则 hover 反白被盖） */
function RevealIcon({ h }: { h: ReturnType<typeof usePathReveal> }) {
  return (
    <span
      role="button"
      tabIndex={0}
      aria-label={h.label}
      title={h.label}
      className="agent-md__chip-icon"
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
    >
      <FolderOpen size={12} aria-hidden />
    </span>
  );
}

/** markdown 行内码：真文件 → 芯片（图标常显 + 主色文字）；否则普通 <code> */
export function PathCode({ raw }: { raw: string }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.isFile) return <code>{raw}</code>;
  return (
    <span className="agent-md__chip" data-testid="md-path" onContextMenu={h.onContextMenu}>
      <RevealIcon h={h} />
      <code>{raw}</code>
    </span>
  );
}

/** markdown 链接 [text](path)：目标是本机路径（无协议头的相对路径）→ 文件存在出芯片
 *  （图标常显 + 链接文字，title=完整路径）；不存在 → 路径原文普通行内码（不可定位就得让
 *  人看见路径——链接文字只是模型起的标签，如 `[12-20](src/a.rs:12)`） */
export function PathLink({ raw, text }: { raw: string; text: string }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.isFile) return <code>{raw}</code>;
  return (
    <span className="agent-md__chip" data-testid="md-path-link" title={h.resolved ?? raw} onContextMenu={h.onContextMenu}>
      <RevealIcon h={h} />
      <code>{text}</code>
    </span>
  );
}

/** 工具卡头行参数：子节点（既有样式）原样，真文件时前置常显图标 + 右键；
 *  不像路径/文件不存在时原样返回 children */
export function PathRevealAttach({ raw, children }: { raw: string | undefined; children: ReactNode }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.isFile) return <>{children}</>;
  return (
    <span className="agent-md__chip agent-md__chip--attach" data-testid="tool-param-path" onContextMenu={h.onContextMenu}>
      <RevealIcon h={h} />
      {children}
    </span>
  );
}
