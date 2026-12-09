/**
 * 截图覆盖窗（2026-12-09 IM 截图·粘贴）：壳侧 WebviewUrl `index.html#/__shot` 开的
 * 透明置顶全屏窗，本组件是它唯一的一棵 React 树（main.tsx 按 hash 分流，不走
 * App 路由/认证/WS）。
 *
 * 交互（对齐微信/QQ 截图习惯）：
 * - 主窗侧（utils/screenshot）收到全局快捷键 → invoke shot_start：主窗先隐、抓屏落
 *   临时 PNG、开本窗；本窗挂载后 invoke shot_info 取图路径与屏参（不再调 shot_start
 *   ——那会把自己关掉），图片经 asset 协议读（大图不走 IPC base64）；
 * - 拖拽选区（十字光标 + 尺寸角标）；选完后：拖选区内部=移动整块，拖 8 个把手=缩放，
 *   拖外面=重新选区；Esc：有标注先撤最后一步，否则退回重选，再按退出截图
 * - 工具条（选区下方/上方贴边）：矩形/椭圆/箭头/画笔/文字 + 7 色 + 粗细 + 撤销/保存
 * - 双击选区内部 = 完成：canvas 合成（选区 + 标注，物理像素）→ shot_finish 写系统
 *   剪贴板并关窗；主窗监听 shot://done 把成品插进输入框
 */

import { useCallback, useEffect, useRef, useState, type PointerEvent as RPointerEvent } from 'react';
import { convertFileSrc, invoke } from '@tauri-apps/api/core';

type Tool = 'rect' | 'ellipse' | 'arrow' | 'pen' | 'text';

interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface Shape {
  kind: Tool;
  color: string;
  width: number;
  /** rect/ellipse/arrow/pen：起止点；pen：points 折线 */
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  points?: Array<[number, number]>;
  /** text：x1/y1 为左上角，text 为内容 */
  text?: string;
  fontSize?: number;
}

const COLORS = ['#E63442', '#F5842C', '#F2C037', '#2FB368', '#2F7CE6', '#FFFFFF', '#111111'];
const WIDTHS = [2, 4];
const MIN_SEL = 4;
const HANDLE = 8;
const FONT_PX = 18;
/** 文字输入框最大宽度（防超选区） */
const TEXT_MAX_W = 420;

function norm(x1: number, y1: number, x2: number, y2: number): Rect {
  return { x: Math.min(x1, x2), y: Math.min(y1, y2), w: Math.abs(x1 - x2), h: Math.abs(y1 - y2) };
}

function inside(r: Rect, px: number, py: number): boolean {
  return px >= r.x && px <= r.x + r.w && py >= r.y && py <= r.y + r.h;
}

/** 8 把手方位：nw n ne e se s sw w */
type Dir = 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';

function hitHandle(r: Rect, px: number, py: number): Dir | null {
  const cx = r.x + r.w / 2;
  const cy = r.y + r.h / 2;
  const pts: Array<[Dir, number, number]> = [
    ['nw', r.x, r.y],
    ['n', cx, r.y],
    ['ne', r.x + r.w, r.y],
    ['e', r.x + r.w, cy],
    ['se', r.x + r.w, r.y + r.h],
    ['s', cx, r.y + r.h],
    ['sw', r.x, r.y + r.h],
    ['w', r.x, cy],
  ];
  for (const [d, x, y] of pts) {
    if (Math.abs(px - x) <= HANDLE && Math.abs(py - y) <= HANDLE) return d;
  }
  return null;
}

function cursorFor(d: Dir | null): string {
  switch (d) {
    case 'nw':
    case 'se':
      return 'nwse-resize';
    case 'ne':
    case 'sw':
      return 'nesw-resize';
    case 'n':
    case 's':
      return 'ns-resize';
    case 'e':
    case 'w':
      return 'ew-resize';
    default:
      return '';
  }
}

/** 缩放：按方位改矩形，保持对边不动 */
function resize(r: Rect, d: Dir, px: number, py: number): Rect {
  let { x, y } = r;
  let x2 = r.x + r.w;
  let y2 = r.y + r.h;
  if (d.includes('w')) x = Math.min(px, x2 - MIN_SEL);
  if (d.includes('e')) x2 = Math.max(px, x + MIN_SEL);
  if (d.includes('n')) y = Math.min(py, y2 - MIN_SEL);
  if (d.includes('s')) y2 = Math.max(py, y + MIN_SEL);
  return { x, y, w: x2 - x, h: y2 - y };
}

/** 放大镜：取全屏图像素（物理坐标）画到小圆里 */
function drawMagnifier(ctx: CanvasRenderingContext2D, full: HTMLImageElement, px: number, py: number, scale: number) {
  const R = 44;
  const Z = 3;
  const mx = px + 24 + R;
  const my = py + 24 + R;
  ctx.save();
  ctx.beginPath();
  ctx.arc(mx, my, R, 0, Math.PI * 2);
  ctx.clip();
  ctx.fillStyle = '#000';
  ctx.fillRect(mx - R, my - R, R * 2, R * 2);
  // 物理像素取图：源区域 = 光标周围 R/Z 逻辑像素
  const srcW = (R / Z) * scale;
  ctx.drawImage(full, px * scale - srcW / 2, py * scale - srcW / 2, srcW, srcW, mx - R, my - R, R * 2, R * 2);
  ctx.restore();
  ctx.strokeStyle = '#fff';
  ctx.lineWidth = 1;
  ctx.beginPath();
  ctx.arc(mx, my, R, 0, Math.PI * 2);
  ctx.stroke();
}

/** 画一条标注（坐标=覆盖窗 CSS 像素） */
function drawShape(ctx: CanvasRenderingContext2D, s: Shape) {
  ctx.save();
  ctx.strokeStyle = s.color;
  ctx.fillStyle = s.color;
  ctx.lineWidth = s.width;
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';
  switch (s.kind) {
    case 'rect':
      ctx.strokeRect(s.x1, s.y1, s.x2 - s.x1, s.y2 - s.y1);
      break;
    case 'ellipse': {
      ctx.beginPath();
      ctx.ellipse((s.x1 + s.x2) / 2, (s.y1 + s.y2) / 2, Math.abs(s.x2 - s.x1) / 2, Math.abs(s.y2 - s.y1) / 2, 0, 0, Math.PI * 2);
      ctx.stroke();
      break;
    }
    case 'arrow': {
      ctx.beginPath();
      ctx.moveTo(s.x1, s.y1);
      ctx.lineTo(s.x2, s.y2);
      ctx.stroke();
      const ang = Math.atan2(s.y2 - s.y1, s.x2 - s.x1);
      const L = 12 + s.width * 2;
      ctx.beginPath();
      ctx.moveTo(s.x2, s.y2);
      ctx.lineTo(s.x2 - L * Math.cos(ang - Math.PI / 7), s.y2 - L * Math.sin(ang - Math.PI / 7));
      ctx.lineTo(s.x2 - L * Math.cos(ang + Math.PI / 7), s.y2 - L * Math.sin(ang + Math.PI / 7));
      ctx.closePath();
      ctx.fill();
      break;
    }
    case 'pen': {
      const pts = s.points ?? [];
      if (pts.length === 0) break;
      ctx.beginPath();
      ctx.moveTo(pts[0][0], pts[0][1]);
      for (let i = 1; i < pts.length; i++) ctx.lineTo(pts[i][0], pts[i][1]);
      ctx.stroke();
      break;
    }
    case 'text': {
      ctx.font = `${s.fontSize ?? FONT_PX}px -apple-system, "PingFang SC", "Microsoft YaHei", sans-serif`;
      ctx.textBaseline = 'top';
      (s.text ?? '').split('\n').forEach((line, i) => ctx.fillText(line, s.x1, s.y1 + i * (s.fontSize ?? FONT_PX) * 1.25));
      break;
    }
  }
  ctx.restore();
}

export function ScreenshotOverlay() {
  const [img, setImg] = useState<HTMLImageElement | null>(null);
  const [scale, setScale] = useState(1);
  const [sel, setSel] = useState<Rect | null>(null);
  const [shapes, setShapes] = useState<Shape[]>([]);
  const [tool, setTool] = useState<Tool | null>(null);
  const [color, setColor] = useState(COLORS[0]);
  const [width, setWidth] = useState(WIDTHS[0]);
  const [err, setErr] = useState('');
  /** 文字输入框（screen 坐标） */
  const [textEditing, setTextEditing] = useState<{ x: number; y: number; value: string } | null>(null);

  const bgRef = useRef<HTMLCanvasElement>(null);
  const topRef = useRef<HTMLCanvasElement>(null);
  const fullImgRef = useRef<HTMLImageElement | null>(null);
  /** 指针交互态：select / move / resize / draw */
  const dragRef = useRef<{ kind: 'select' | 'move' | 'resize' | 'draw'; sx: number; sy: number; origin: Rect; dir?: Dir; shapeIdx?: number; shape?: Shape; lastDx?: number; lastDy?: number } | null>(null);
  const selRef = useRef<Rect | null>(null);
  selRef.current = sel;
  const cursorRef = useRef<[number, number]>([0, 0]);
  const shapeListRef = useRef<Shape[]>([]);
  shapeListRef.current = shapes;

  const paint = useCallback(() => {
    const c = topRef.current;
    if (!c) return;
    const ctx = c.getContext('2d');
    if (!ctx) return;
    const W = c.width / (window.devicePixelRatio || 1);
    const H = c.height / (window.devicePixelRatio || 1);
    ctx.setTransform(window.devicePixelRatio || 1, 0, 0, window.devicePixelRatio || 1, 0, 0);
    ctx.clearRect(0, 0, W, H);
    if (!sel) {
      // 未选区：只画十字线与放大镜
      const [mx, my] = cursorRef.current;
      ctx.strokeStyle = 'rgba(255,255,255,0.6)';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(mx + 0.5, 0);
      ctx.lineTo(mx + 0.5, H);
      ctx.moveTo(0, my + 0.5);
      ctx.lineTo(W, my + 0.5);
      ctx.stroke();
      if (fullImgRef.current) drawMagnifier(ctx, fullImgRef.current, mx, my, scale);
      return;
    }
    // 选区外的暗罩（用 evenodd 挖洞）
    ctx.fillStyle = 'rgba(0,0,0,0.45)';
    ctx.beginPath();
    ctx.rect(0, 0, W, H);
    ctx.rect(sel.x, sel.y, sel.w, sel.h);
    ctx.fill('evenodd');
    // 标注只画在选区内（合成时也只取选区，这里裁掉便于对位）
    ctx.save();
    ctx.beginPath();
    ctx.rect(sel.x, sel.y, sel.w, sel.h);
    ctx.clip();
    for (const s of shapes) drawShape(ctx, s);
    ctx.restore();
    // 边框 + 把手 + 尺寸角标
    ctx.strokeStyle = '#2F7CE6';
    ctx.lineWidth = 1.5;
    ctx.strokeRect(sel.x + 0.5, sel.y + 0.5, sel.w, sel.h);
    ctx.fillStyle = '#fff';
    ctx.strokeStyle = '#2F7CE6';
    const cx = sel.x + sel.w / 2;
    const cy = sel.y + sel.h / 2;
    const pts: Array<[number, number]> = [
      [sel.x, sel.y], [cx, sel.y], [sel.x + sel.w, sel.y], [sel.x + sel.w, cy],
      [sel.x + sel.w, sel.y + sel.h], [cx, sel.y + sel.h], [sel.x, sel.y + sel.h], [sel.x, cy],
    ];
    for (const [x, y] of pts) {
      ctx.fillRect(x - HANDLE / 2, y - HANDLE / 2, HANDLE, HANDLE);
      ctx.strokeRect(x - HANDLE / 2, y - HANDLE / 2, HANDLE, HANDLE);
    }
    const label = `${Math.round(sel.w)} × ${Math.round(sel.h)}`;
    ctx.font = '12px -apple-system, "PingFang SC", sans-serif';
    const tw = ctx.measureText(label).width + 12;
    const lx = sel.x;
    const ly = sel.y > 24 ? sel.y - 24 : sel.y + sel.h + 6;
    ctx.fillStyle = 'rgba(0,0,0,0.7)';
    ctx.fillRect(lx, ly, tw, 18);
    ctx.fillStyle = '#fff';
    ctx.textBaseline = 'middle';
    ctx.fillText(label, lx + 6, ly + 9);
  }, [sel, shapes, scale]);

  useEffect(() => {
    paint();
  }, [paint]);

  // 进入：取本轮截图信息（主窗侧 shot_start 已抓屏并开了本窗——本窗不再调 shot_start，
  // 那会先关掉自己）；图片经 asset 协议读（大图不走 IPC base64）
  useEffect(() => {
    let disposed = false;
    (async () => {
      try {
        const r = await invoke<{ full: string; scale: number; pxWidth: number; pxHeight: number }>('shot_info');
        const url = convertFileSrc(r.full);
        // 先 fetch 再交 <img>：fetch 能拿到 HTTP 状态（asset 协议 scope 不匹配是 403、
        // 路径错是 404），<img> 的 onerror 什么都不说——真机排错全靠这一行文案
        const probe = await fetch(url);
        if (!probe.ok) {
          setErr(`全屏截图读取失败：HTTP ${probe.status}（${r.full}）`);
          return;
        }
        const el = new Image();
        el.onload = () => {
          if (disposed) return;
          fullImgRef.current = el;
          setScale(r.scale || 1);
          setImg(el);
        };
        el.onerror = () => setErr(`全屏截图解码失败（${r.full}）`);
        el.src = url;
      } catch (e) {
        setErr(e instanceof Error ? e.message : String(e));
      }
    })();
    return () => {
      disposed = true;
    };
  }, []);

  // 画布尺寸 = 窗口（CSS 像素 × dpr）
  useEffect(() => {
    const fit = () => {
      for (const c of [bgRef.current, topRef.current]) {
        if (!c) continue;
        const dpr = window.devicePixelRatio || 1;
        c.width = Math.round(window.innerWidth * dpr);
        c.height = Math.round(window.innerHeight * dpr);
      }
      paint();
    };
    fit();
    window.addEventListener('resize', fit);
    return () => window.removeEventListener('resize', fit);
  }, [paint]);

  // 底图：每次 img/scale/dpr 变化重画（全屏图按逻辑尺寸铺满）
  useEffect(() => {
    const c = bgRef.current;
    if (!c || !img) return;
    const ctx = c.getContext('2d');
    if (!ctx) return;
    const dpr = window.devicePixelRatio || 1;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, window.innerWidth, window.innerHeight);
    ctx.drawImage(img, 0, 0, window.innerWidth, window.innerHeight);
  }, [img]);

  const finish = useCallback(async () => {
    if (!sel || sel.w < 2 || sel.h < 2) return;
    // 合成：物理像素画布 = 选区尺寸 × scale；标注按 scale 放大重画
    const out = document.createElement('canvas');
    out.width = Math.max(1, Math.round(sel.w * scale));
    out.height = Math.max(1, Math.round(sel.h * scale));
    const ctx = out.getContext('2d');
    if (!ctx) return;
    if (!fullImgRef.current) {
      // 静默 return 用户只看到「点了没反应」——底图没到位时明说
      setErr('全屏截图尚未就绪，无法完成（按 Esc 退出重试）');
      return;
    }
    ctx.drawImage(fullImgRef.current, sel.x * scale, sel.y * scale, sel.w * scale, sel.h * scale, 0, 0, out.width, out.height);
    // 正在输入的文字一并带上（点「完成」时不先 blur 提交——那样会丢这条）
    const t = textEditing?.value.trim();
    const all = t
      ? [...shapes, { kind: 'text', color, width, x1: textEditing!.x, y1: textEditing!.y, x2: textEditing!.x, y2: textEditing!.y, text: t, fontSize: FONT_PX } as Shape]
      : shapes;
    ctx.save();
    ctx.scale(scale, scale);
    ctx.translate(-sel.x, -sel.y);
    for (const s of all) drawShape(ctx, s);
    ctx.restore();
    const dataUrl = out.toDataURL('image/png');
    const b64 = dataUrl.slice(dataUrl.indexOf(',') + 1);
    try {
      // 分块送：Retina 4K 成品 base64 30-60MB，一次 invoke 走 WKWebView postMessage 会被
      // 静默丢弃（「点完成没反应」）。512KB/块按序 await，壳侧累积后 shot_finish 收尾
      const CH = 512 * 1024;
      for (let i = 0; i < b64.length; i += CH) {
        await invoke('shot_chunk', { dataBase64: b64.slice(i, i + CH) });
      }
      await invoke('shot_finish');
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    }
  }, [sel, shapes, scale, color, width, textEditing]);

  const cancel = useCallback(async () => {
    try {
      await invoke('shot_cancel');
    } catch {
      /* 窗口已关 */
    }
  }, []);

  // Esc：有文字输入先关输入；有标注撤最后一条；有选区退回重选；否则退出
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        if (textEditing) {
          setTextEditing(null);
          return;
        }
        if (shapeListRef.current.length > 0) {
          setShapes((s) => s.slice(0, -1));
          return;
        }
        if (selRef.current) {
          setSel(null);
          return;
        }
        void cancel();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [textEditing, cancel]);

  const onPointerDown = (e: RPointerEvent<HTMLDivElement>) => {
    // 不以 img 为门槛：图片加载慢/失败时也要能选区与完成（finish 自己判 fullImgRef）
    const px = e.clientX;
    const py = e.clientY;
    // 指针捕获：拖出窗口也不丢 move/up（合成事件下 capture 会抛，吞掉即可）
    try {
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    } catch {
      /* 非活动指针（走查夹具合成事件）无 capture，事件仍冒泡到宿主 */
    }
    if (textEditing) {
      commitText();
      return;
    }
    if (!sel) {
      dragRef.current = { kind: 'select', sx: px, sy: py, origin: { x: px, y: py, w: 0, h: 0 } };
      return;
    }
    const h = hitHandle(sel, px, py);
    if (h) {
      dragRef.current = { kind: 'resize', sx: px, sy: py, origin: sel, dir: h };
      return;
    }
    if (inside(sel, px, py)) {
      if (tool === 'text') {
        setTextEditing({ x: px, y: py, value: '' });
        return;
      }
      // 选区内拖：有工具选中（非文字）即画标注；按住空格/右键=移动——简化：
      // 工具条「移动」态用 tool=null 表示，默认进入选区后先不画
      if (tool === null) {
        dragRef.current = { kind: 'move', sx: px, sy: py, origin: sel };
        return;
      }
      const shape: Shape = { kind: tool, color, width, x1: px, y1: py, x2: px, y2: py, points: tool === 'pen' ? [[px, py]] : undefined };
      // 以下标跟踪正在画的这条（setShapes 异步，render 前 shapeListRef 还是旧数组）
      dragRef.current = { kind: 'draw', sx: px, sy: py, origin: sel, shapeIdx: shapeListRef.current.length, shape };
      setShapes((s) => [...s, shape]);
      return;
    }
    // 选区外拖：重新选区
    dragRef.current = { kind: 'select', sx: px, sy: py, origin: { x: px, y: py, w: 0, h: 0 } };
    setShapes([]);
    setSel(null);
  };

  const onPointerMove = (e: RPointerEvent<HTMLDivElement>) => {
    const px = e.clientX;
    const py = e.clientY;
    cursorRef.current = [px, py];
    const d = dragRef.current;
    if (!d) {
      const el = e.currentTarget as HTMLElement;
      if (!sel) {
        el.style.cursor = 'crosshair';
        paint();
      } else {
        el.style.cursor = cursorFor(hitHandle(sel, px, py)) || (inside(sel, px, py) ? (tool === null ? 'move' : tool === 'text' ? 'text' : 'crosshair') : 'crosshair');
      }
      return;
    }
    switch (d.kind) {
      case 'select':
        setSel(norm(d.sx, d.sy, px, py));
        break;
      case 'move': {
        // 标注随选区整体平移：按「本次累计位移 − 上次累计位移」增量平移，避免重复累加
        const nx = Math.max(0, Math.min(window.innerWidth - d.origin.w, d.origin.x + (px - d.sx)));
        const ny = Math.max(0, Math.min(window.innerHeight - d.origin.h, d.origin.y + (py - d.sy)));
        const dx = nx - d.origin.x;
        const dy = ny - d.origin.y;
        const incX = dx - (d.lastDx ?? 0);
        const incY = dy - (d.lastDy ?? 0);
        d.lastDx = dx;
        d.lastDy = dy;
        setSel({ ...d.origin, x: nx, y: ny });
        if (incX || incY) setShapes((s) => s.map((sh) => shiftShape(sh, incX, incY)));
        break;
      }
      case 'resize':
        if (d.dir) setSel(resize(d.origin, d.dir, px, py));
        break;
      case 'draw': {
        const idx = d.shapeIdx!;
        const next: Shape = { ...d.shape!, x2: px, y2: py, points: d.shape!.kind === 'pen' ? [...(d.shape!.points ?? []), [px, py] as [number, number]] : d.shape!.points };
        setShapes((s) => s.map((x, i) => (i === idx ? next : x)));
        d.shape = next;
        break;
      }
    }
  };

  const onPointerUp = () => {
    const d = dragRef.current;
    dragRef.current = null;
    if (!d) return;
    // 太小的选区视为点击：退回未选态
    const s0 = selRef.current;
    if (d.kind === 'select' && s0 && (s0.w < MIN_SEL || s0.h < MIN_SEL)) setSel(null);
    // 单点的标注（没拖开）撤销
    if (d.kind === 'draw') {
      const sh = d.shape!;
      const empty = sh.kind === 'pen' ? (sh.points?.length ?? 0) < 2 : Math.abs(sh.x2 - sh.x1) < 2 && Math.abs(sh.y2 - sh.y1) < 2;
      if (empty) setShapes((s) => s.filter((_, i) => i !== d.shapeIdx));
    }
  };

  const commitText = () => {
    if (!textEditing) return;
    const t = textEditing.value.trim();
    if (t) {
      setShapes((s) => [...s, { kind: 'text', color, width, x1: textEditing.x, y1: textEditing.y, x2: textEditing.x, y2: textEditing.y, text: t, fontSize: FONT_PX }]);
    }
    setTextEditing(null);
  };

  const undo = () => setShapes((s) => s.slice(0, -1));

  // 走查夹具用只读快照（走查页按 window.__shot 取；生产无副作用）
  (window as unknown as { __shot?: unknown }).__shot = { sel, shapes: shapes.length, tool, textEditing: !!textEditing };

  return (
    <div
      ref={(el) => {
        // 覆盖窗拿键盘焦点（Esc 逐层退出）；macOS 上窗口刚建时 WebView 不一定是 key，
        // 挂载后主动 focus 一次（tabIndex 让 div 可聚焦）
        el?.focus({ preventScroll: true });
      }}
      tabIndex={-1}
      role="presentation"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onDoubleClick={(e) => {
        if (sel && inside(sel, e.clientX, e.clientY)) void finish();
      }}
      onContextMenu={(e) => e.preventDefault()}
      style={{ position: 'fixed', inset: 0, cursor: sel ? undefined : 'crosshair', userSelect: 'none', background: err ? '#111' : 'transparent' }}
    >
      <canvas ref={bgRef} style={{ position: 'absolute', inset: 0, width: '100%', height: '100%' }} />
      <canvas ref={topRef} style={{ position: 'absolute', inset: 0, width: '100%', height: '100%' }} />

      {textEditing && (
        <textarea
          autoFocus
          value={textEditing.value}
          onChange={(e) => setTextEditing({ ...textEditing, value: e.target.value })}
          onBlur={commitText}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault();
              commitText();
            }
          }}
          onPointerDown={(e) => e.stopPropagation()}
          onDoubleClick={(e) => e.stopPropagation()}
          style={{
            position: 'absolute',
            left: textEditing.x,
            top: textEditing.y,
            maxWidth: TEXT_MAX_W,
            minWidth: 120,
            minHeight: FONT_PX * 1.5,
            padding: 2,
            fontSize: FONT_PX,
            lineHeight: 1.25,
            color,
            background: 'transparent',
            border: `1px dashed ${color}`,
            outline: 'none',
            resize: 'none',
            fontFamily: 'inherit',
            whiteSpace: 'pre',
            overflow: 'hidden',
          }}
        />
      )}

      {err && (
        <div style={{ position: 'absolute', left: '50%', top: '40%', transform: 'translateX(-50%)', background: 'rgba(0,0,0,0.85)', color: '#fff', padding: '12px 18px', borderRadius: 8, fontSize: 13, maxWidth: 480 }}>
          {err}
          <div style={{ marginTop: 6, fontSize: 12, opacity: 0.7 }}>按 Esc 退出</div>
        </div>
      )}

      {sel && !textEditing && (
        <Toolbar
          sel={sel}
          tool={tool}
          color={color}
          width={width}
          canUndo={shapes.length > 0}
          onTool={setTool}
          onColor={setColor}
          onWidth={setWidth}
          onUndo={undo}
          onFinish={() => void finish()}
          onCancel={() => void cancel()}
        />
      )}

      {!sel && img && (
        <div style={{ position: 'absolute', left: '50%', top: 16, transform: 'translateX(-50%)', background: 'rgba(0,0,0,0.7)', color: '#fff', padding: '6px 12px', borderRadius: 6, fontSize: 12, pointerEvents: 'none' }}>
          拖拽选择截图区域 · Esc 退出
        </div>
      )}
    </div>
  );
}

function shiftShape(s: Shape, dx: number, dy: number): Shape {
  if (!dx && !dy) return s;
  return {
    ...s,
    x1: s.x1 + dx,
    y1: s.y1 + dy,
    x2: s.x2 + dx,
    y2: s.y2 + dy,
    points: s.points?.map(([x, y]) => [x + dx, y + dy] as [number, number]),
  };
}

function Toolbar({
  sel,
  tool,
  color,
  width,
  canUndo,
  onTool,
  onColor,
  onWidth,
  onUndo,
  onFinish,
  onCancel,
}: {
  sel: Rect;
  tool: Tool | null;
  color: string;
  width: number;
  canUndo: boolean;
  onTool: (t: Tool | null) => void;
  onColor: (c: string) => void;
  onWidth: (w: number) => void;
  onUndo: () => void;
  onFinish: () => void;
  onCancel: () => void;
}) {
  // 工具条自适应宽度、单行不换行（此前定宽 460 装不下 30+ 个元素，「完成/退出」被挤到
  // 可视区外点了没反应，或竖向折行）。用 transform 居中，不用预知宽度；超出屏宽时按
  // 屏宽收口（flexShrink:0 只收 gap/padding，按钮本体不压）
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const left = Math.min(vw - 8, Math.max(8, sel.x + sel.w / 2));
  const top = sel.y + sel.h + 52 < vh ? sel.y + sel.h + 8 : Math.max(8, sel.y - 48);
  const btn = (active: boolean): React.CSSProperties => ({
    flexShrink: 0,
    width: 30,
    height: 30,
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: 6,
    border: 'none',
    cursor: 'pointer',
    background: active ? 'rgba(47,124,230,0.9)' : 'transparent',
    color: active ? '#fff' : '#ddd',
    fontSize: 14,
    padding: 0,
  });
  const sep = <span style={{ flexShrink: 0, width: 1, height: 18, background: 'rgba(255,255,255,0.15)', margin: '0 5px' }} />;
  const stop = (e: React.MouseEvent) => e.stopPropagation();
  return (
    <div
      data-testid="shot-toolbar"
      onPointerDown={(e) => {
        e.stopPropagation();
      }}
      onClick={stop}
      style={{
        position: 'absolute',
        left,
        top,
        transform: 'translateX(-50%)',
        maxWidth: 'calc(100vw - 16px)',
        height: 40,
        display: 'flex',
        flexWrap: 'nowrap',
        alignItems: 'center',
        gap: 4,
        padding: '0 8px',
        boxSizing: 'border-box',
        whiteSpace: 'nowrap',
        background: 'rgba(20,22,28,0.92)',
        borderRadius: 8,
        color: '#ddd',
        fontSize: 12,
        boxShadow: '0 4px 16px rgba(0,0,0,0.35)',
      }}
    >
      <button type="button" data-tool="move" style={btn(tool === null)} title="移动选区（拖动选区内部）" onClick={() => onTool(null)}>✥</button>
      {sep}
      <button type="button" data-tool="rect" style={btn(tool === 'rect')} title="矩形" onClick={() => onTool('rect')}>▭</button>
      <button type="button" data-tool="ellipse" style={btn(tool === 'ellipse')} title="椭圆" onClick={() => onTool('ellipse')}>◯</button>
      <button type="button" data-tool="arrow" style={btn(tool === 'arrow')} title="箭头" onClick={() => onTool('arrow')}>↗</button>
      <button type="button" data-tool="pen" style={btn(tool === 'pen')} title="画笔" onClick={() => onTool('pen')}>✎</button>
      <button type="button" data-tool="text" style={btn(tool === 'text')} title="文字" onClick={() => onTool('text')}>T</button>
      {sep}
      {COLORS.map((c) => (
        <button
          key={c}
          type="button"
          title={c}
          onClick={() => onColor(c)}
          style={{
            flexShrink: 0,
            width: 18,
            height: 18,
            borderRadius: 9,
            border: color === c ? '2px solid #fff' : '2px solid transparent',
            background: c,
            cursor: 'pointer',
            padding: 0,
            margin: '0 1px',
            boxSizing: 'border-box',
          }}
        />
      ))}
      {sep}
      {WIDTHS.map((w) => (
        <button key={w} type="button" style={btn(width === w)} title={`粗细 ${w}px`} onClick={() => onWidth(w)}>
          <span style={{ display: 'block', width: 14, height: w, borderRadius: w, background: width === w ? '#fff' : '#aaa' }} />
        </button>
      ))}
      {sep}
      <button type="button" style={{ ...btn(false), fontSize: 12, width: 'auto', padding: '0 8px', flexShrink: 0 }} disabled={!canUndo} onClick={onUndo} title="撤销上一步（Esc）">
        撤销
      </button>
      <button type="button" style={{ ...btn(false), background: '#2F7CE6', color: '#fff', width: 'auto', padding: '0 12px', flexShrink: 0, marginLeft: 6 }} onClick={onFinish} title="完成（双击选区）">
        完成
      </button>
      <button type="button" style={{ ...btn(false), width: 'auto', padding: '0 8px', flexShrink: 0 }} onClick={onCancel} title="退出（Esc）">
        退出
      </button>
    </div>
  );
}
