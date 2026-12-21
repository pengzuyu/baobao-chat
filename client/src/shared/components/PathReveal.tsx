/**
 * 输出流路径定位（2026-12-10）：markdown 行内码 / 工具卡头行里像文件路径的文本
 * → 文件芯片（文件类型图标 + 主色文字）。
 *
 * 2026-12-28 对标 ZCode 重做交互：
 * - 点芯片（整块）= 打开：文件进右坞「文件预览」页签并定位到 `path:line` 的行；目录进
 *   目录（文件管理器）；没有右坞的页面（IM）回落系统默认应用
 * - 右键菜单：打开 / 在 Finder 中显示 / 打开方式 ▸（默认应用 + 已安装编辑器，VS Code 系
 *   跳行）/ 复制路径 / 复制相对路径
 * - 图标按扩展名取 Material Icon 着色 SVG（fileIcon.ts），目录=folder
 *
 * 三态（2026-12-10 用户走查「与普通行内码没区分、示意路径也带图标」后改，保留）：
 * - 像路径且文件存在 → 芯片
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
import type { MenuProps } from 'antd';
import { Copy, FolderOpen, SquareArrowOutUpRight } from 'lucide-react';
import { RowContextMenu, type RowMenuAnchor } from './RowContextMenu';
import { parsePathToken, relativeToWorkspace, resolveForReveal, revealLabel } from './pathToken';
import { usePathInfo } from './pathExists';
import { useWorkspace } from './workspaceContext';
import { FileIcon } from './fileIcon';
import { openWithEditor, rememberEditor, revealPath, useInstalledEditors } from './fileActions';
import { openFileTarget } from './filePreview';

export interface PathMenuValue {
  workspace: string | undefined;
  openMenu: (anchor: RowMenuAnchor, raw: string) => void;
}

const PathMenuContext = createContext<PathMenuValue | null>(null);

function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function menuLabel(action: string, icon: ReactNode, text: string) {
  return (
    <span data-testid={`path-menu-${action}`} style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
      {icon}
      {text}
    </span>
  );
}

const OPEN_WITH_PREFIX = 'open-with:';

export function PathMenuProvider({ workspace, children }: { workspace?: string; children: ReactNode }) {
  const [target, setTarget] = useState<{ anchor: RowMenuAnchor; raw: string } | null>(null);
  const openMenu = useCallback((anchor: RowMenuAnchor, raw: string) => setTarget({ anchor, raw }), []);
  const value = useMemo<PathMenuValue>(() => ({ workspace, openMenu }), [workspace, openMenu]);

  const parsed = target ? parsePathToken(target.raw) : null;
  const resolved = parsed ? resolveForReveal(parsed, workspace) : null;
  const info = usePathInfo(resolved);
  const isDir = info?.dir === true;
  const line = parsed?.line?.start;
  const copyValue = parsed ? (resolved ?? parsed.path) : '';
  const copyRel = resolved ? relativeToWorkspace(resolved, workspace) : null;
  const label = revealLabel();
  const editors = useInstalledEditors(target !== null);

  const items: MenuProps['items'] = [
    { key: 'open', disabled: !resolved || !info?.exists, label: menuLabel('open', <SquareArrowOutUpRight size={14} />, isDir ? '打开目录' : '打开') },
    { key: 'reveal', disabled: !resolved, label: menuLabel('reveal', <FolderOpen size={14} />, label) },
  ];
  if (!isDir && resolved) {
    items.push({
      key: 'open-with',
      label: menuLabel('open-with', <FileIcon path={resolved} size={14} />, '打开方式'),
      children: [
        { key: `${OPEN_WITH_PREFIX}default`, label: '默认应用' },
        ...(editors?.map((e) => ({ key: `${OPEN_WITH_PREFIX}${e.id}`, label: e.name })) ?? []),
      ],
    });
  }
  items.push({ type: 'divider' }, { key: 'copy', label: menuLabel('copy', <Copy size={14} />, '复制路径') });
  if (copyRel) items.push({ key: 'copy-rel', label: menuLabel('copy-rel', <Copy size={14} />, '复制相对路径') });

  const onMenuClick: MenuProps['onClick'] = ({ key }) => {
    setTarget(null);
    if (key === 'open' && resolved) void openFileTarget({ path: resolved, line: parsed?.line, dir: isDir });
    else if (key === 'reveal' && resolved) void revealPath(resolved);
    else if (key.startsWith(OPEN_WITH_PREFIX) && resolved) {
      const id = key.slice(OPEN_WITH_PREFIX.length);
      if (id !== 'default') rememberEditor(id);
      void openWithEditor(id === 'default' ? null : id, resolved, line);
    } else if (key === 'copy') {
      void navigator.clipboard.writeText(copyValue).then(
        () => message.success('已复制路径'),
        () => message.error('复制失败'),
      );
    } else if (key === 'copy-rel' && copyRel) {
      void navigator.clipboard.writeText(copyRel).then(
        () => message.success('已复制相对路径'),
        () => message.error('复制失败'),
      );
    }
  };

  return (
    <PathMenuContext.Provider value={value}>
      {children}
      <RowContextMenu anchor={target?.anchor ?? null} onClose={() => setTarget(null)} items={items} onMenuClick={onMenuClick} />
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

/** 路径文本的定位句柄：解析结果 + 存在性 + 点击/右键动作。
 *  可定位 = 有 Provider ∧ 桌面壳 ∧ 像路径 ∧ 能解析出绝对路径 ∧ 文件存在 */
function usePathReveal(raw: string | undefined) {
  const ctx = useContext(PathMenuContext);
  const parsed = ctx && raw && isTauriHost() ? parsePathToken(raw) : null;
  const resolved = parsed && ctx ? resolveForReveal(parsed, ctx.workspace) : null;
  const info = usePathInfo(resolved);
  const isDir = info?.dir === true;
  const line = parsed?.line;
  return {
    resolved,
    isDir,
    line,
    /** 文件存在且可解析 → 渲染芯片 */
    isFile: !!(resolved && info?.exists),
    /** title：完整路径（带行号引用时附行号）——用户看得到芯片到底指向哪 */
    title: resolved ? `${resolved}${line ? `:${line.start}${line.end ? `-${line.end}` : ''}` : ''}` : raw,
    onContextMenu: ctx && raw
      ? (e: React.MouseEvent) => {
          e.preventDefault();
          e.stopPropagation();
          ctx.openMenu({ x: e.clientX, y: e.clientY }, raw);
        }
      : undefined,
    onOpen: () => {
      if (resolved) void openFileTarget({ path: resolved, line, dir: isDir });
    },
  };
}

/** 整块芯片可点 + 右键（span+role：工具卡头行整体是 <button>，HTML 不允许嵌套按钮；
 *  click/keydown 都 stopPropagation，不触发外层卡片的展开） */
function chipProps(h: ReturnType<typeof usePathReveal>) {
  return {
    role: 'button',
    tabIndex: 0,
    title: h.title,
    onContextMenu: h.onContextMenu,
    onClick: (e: React.MouseEvent) => {
      e.stopPropagation();
      h.onOpen();
    },
    onKeyDown: (e: React.KeyboardEvent) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        e.stopPropagation();
        h.onOpen();
      }
    },
  };
}

/** markdown 行内码：真文件 → 芯片（类型图标 + 主色文字）；否则普通 <code> */
export function PathCode({ raw }: { raw: string }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.isFile) return <code>{raw}</code>;
  return (
    <span className="agent-md__chip" data-testid="md-path" {...chipProps(h)}>
      <FileIcon path={h.resolved!} isDir={h.isDir} />
      <code>{raw}</code>
    </span>
  );
}

/** markdown 链接 [text](path)：目标是本机路径（无协议头的相对路径）→ 文件存在出芯片
 *  （图标 + 链接文字，title=完整路径）；不存在 → 路径原文普通行内码（不可定位就得让
 *  人看见路径——链接文字只是模型起的标签，如 `[12-20](src/a.rs:12)`） */
export function PathLink({ raw, text }: { raw: string; text: string }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.isFile) return <code>{raw}</code>;
  return (
    <span className="agent-md__chip" data-testid="md-path-link" {...chipProps(h)}>
      <FileIcon path={h.resolved!} isDir={h.isDir} />
      <code>{text}</code>
    </span>
  );
}

/** 工具卡头行参数：子节点（既有样式）原样，真文件时前置类型图标 + 可点 + 右键；
 *  不像路径/文件不存在时原样返回 children */
export function PathRevealAttach({ raw, children }: { raw: string | undefined; children: ReactNode }): ReactNode {
  const h = usePathReveal(raw);
  if (!h.isFile) return <>{children}</>;
  return (
    <span className="agent-md__chip agent-md__chip--attach" data-testid="tool-param-path" {...chipProps(h)}>
      <FileIcon path={h.resolved!} isDir={h.isDir} />
      {children}
    </span>
  );
}
