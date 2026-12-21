/**
 * 通用右键 / ⋯ 菜单浮层（D44 §5，2026-12-10 自 features/agent 上提 shared）：
 * 骨架提炼自 IM MsgContextMenu（IM 域组件不动）——portal 到 body + fixed 定位
 * + 渲染后测量翻转（靠右→左移、靠底→上移，留 8px 安全边距）；菜单内容走 antd
 * Menu（items/divider/danger 由调用方组装）。上提原因：shared 的 markdown 渲染
 * 层（输出流路径定位）也要用，shared 不能 import features。
 * - anchor=null 不渲染；anchor 变化即按新锚点重定位（useLayoutEffect 先于绘制校正，
 *   无旧位闪烁）
 * - 关闭：Esc / 点空白（pointerdown capture，菜单内点击不误关）/ 任意滚动 /
 *   视口变化
 * - 动作执行口径：先关菜单再执行（调用方在 onClick 里自行 onClose + action，
 *   与 MsgContextMenu run() 同款次序）
 */

import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Menu, theme } from 'antd';
import type { MenuProps } from 'antd';

export interface RowMenuAnchor {
  x: number;
  y: number;
}

export function RowContextMenu({
  anchor,
  items,
  onMenuClick,
  onClose,
}: {
  anchor: RowMenuAnchor | null;
  items: MenuProps['items'];
  onMenuClick?: MenuProps['onClick'];
  onClose: () => void;
}) {
  const { token } = theme.useToken();
  const menuRef = useRef<HTMLDivElement>(null);
  /** 翻转后的实际位置（先按锚点渲染，测量后校正） */
  const [pos, setPos] = useState<RowMenuAnchor>({ x: 0, y: 0 });

  useLayoutEffect(() => {
    if (!anchor) return;
    const el = menuRef.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    let { x, y } = anchor;
    if (x + r.width > window.innerWidth - 8) x = Math.max(8, Math.min(x - r.width, window.innerWidth - r.width - 8));
    if (y + r.height > window.innerHeight - 8) y = Math.max(8, Math.min(y - r.height, window.innerHeight - r.height - 8));
    setPos({ x, y });
  }, [anchor]);

  useEffect(() => {
    if (!anchor) return;
    const onPointerDown = (e: PointerEvent) => {
      if (menuRef.current?.contains(e.target as Node)) return;
      // antd 子菜单弹层渲染在 body 的独立 portal（不在 menuRef 内）：点它不是点空白
      if (e.target instanceof Element && e.target.closest('.ant-menu-submenu-popup')) return;
      onClose();
    };
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && onClose();
    const close = () => onClose();
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKey);
    window.addEventListener('scroll', close, true); // capture：列表滚动等任意容器
    window.addEventListener('resize', close);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('scroll', close, true);
      window.removeEventListener('resize', close);
    };
  }, [anchor, onClose]);

  if (!anchor) return null;
  return createPortal(
    <div
      ref={menuRef}
      data-testid="row-context-menu"
      role="menu"
      style={{ position: 'fixed', left: pos.x, top: pos.y, zIndex: token.zIndexPopupBase + 50 }}
      onClick={(e) => e.stopPropagation()}
      onContextMenu={(e) => e.preventDefault()}
    >
      <Menu
        selectable={false}
        mode="vertical"
        style={{ minWidth: 200, borderInlineEnd: 'none', borderRadius: token.borderRadius, background: token.colorBgContainer }}
        items={items}
        onClick={onMenuClick}
      />
    </div>,
    document.body,
  );
}
