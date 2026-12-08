/**
 * 插件视图容器（D45 §6.1 / §5.4）：一条 `<iframe sandbox="allow-scripts" srcdoc=…>` + 一个桥实例。
 *
 * - **沙箱属性写死在这里**，不接受调用方传入，永不含 `allow-same-origin`（三平台实测：带了它
 *   沙箱就能调到 Tauri IPC，Rust 侧有执行；不带则零执行，D45 §10.2）
 * - 入口由主窗口 `fetch` 取文本，在 `<head>` 最前面注入 `<meta charset>`、`<base href>`、
 *   CSP 与首帧主题变量，再以 `srcdoc` 交给 iframe——入口不直接作 `src`（纵深防御）
 * - 宿主→视图只 `postMessage(msg, '*')`（内容源不透明）；入站只认本 iframe 的 source
 *   且 `origin === 'null'`；监听器先于 iframe 挂载
 * - 容器底色取当前方案的页面底（`useSurface`，随主题响应式更新）；页面不设背景时
 *   透出来的就是 bbc 的底色
 * - 主题 / 语言变了：已握手的视图收 host-context-changed；没握手的纯静态页面重挂一次
 * - `retiring=true`：先给视图 ≤2s 存状态（ui/resource-teardown），完成后 `onRetired`，
 *   调用方到这时才卸载本组件
 */

import { useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { Spin, Typography, theme } from 'antd';
import { useConnectionStore } from '../../../shared/store/connection';
import { useThemeStore } from '../../../shared/store/theme';
import { useI18nStore } from '../../../shared/i18n';
import { isDarkScheme, useSurface } from '../../../shared/ui/themeConstants';
import { Button } from '../../../shared/ui/Button';
import { PluginViewBridge } from './bridge';
import { buildHostContext, type ContainerSize, type HostContextInput } from './hostContext';
import { pluginUiOrigin } from './pluginUiUrl';
import type { RegisteredView } from './types';

/** 入口取回后多久没握手就提示（页面照常显示，只是一条提示） */
const HANDSHAKE_HINT_MS = 5000;

function escapeAttr(s: string): string {
  return s.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;');
}

/** CSP 里的包内源：自定义方案写 scheme-source，Windows 是 http 形态的原点 */
export function cspSource(): string {
  const origin = pluginUiOrigin();
  return origin.startsWith('http') ? origin : origin.slice(0, origin.indexOf('//'));
}

/** D45 §6.1 的 CSP：只放行包内源，外联、嵌套 frame、表单提交全禁 */
export function buildCsp(source: string): string {
  return [
    `default-src ${source}`,
    `script-src ${source} 'unsafe-inline'`,
    `style-src ${source} 'unsafe-inline'`,
    `img-src ${source} data: blob:`,
    `media-src ${source} data: blob:`,
    `font-src ${source} data:`,
    'worker-src blob:',
    // 只放行包内源：视图可以 fetch 自带的数据文件，外联仍禁止
    `connect-src ${source}`,
    "frame-src 'none'",
    "object-src 'none'",
    "form-action 'none'",
    `base-uri ${source}`,
  ].join('; ');
}

/**
 * 拼入口文档：在 `<head>` 最前面注入编码声明、`<base>`、CSP 与首帧变量。
 * `<meta charset>` 放最前是必要的——注入块有几 KB，排在页面自己的 charset 声明之前
 * 会把它挤出前 1024 字节，中文就乱码了。
 */
export function buildSrcDoc(html: string, baseHref: string, vars: Record<string, string>, dark: boolean): string {
  const decl = Object.entries(vars)
    .map(([k, v]) => `${k}:${v}`)
    .join(';');
  const injected =
    `<meta charset="utf-8">` +
    `<base href="${escapeAttr(baseHref)}">` +
    `<meta http-equiv="Content-Security-Policy" content="${escapeAttr(buildCsp(cspSource()))}">` +
    `<style>:root{color-scheme:${dark ? 'dark' : 'light'};${decl}}</style>`;
  const open = /<head(?:\s[^>]*)?>/i.exec(html) ?? /<html(?:\s[^>]*)?>/i.exec(html);
  if (!open || open.index === undefined) return injected + html;
  const at = open.index + open[0].length;
  return html.slice(0, at) + injected + html.slice(at);
}

export interface PluginViewProps {
  view: RegisteredView;
  placement: 'nav' | 'dock';
  /** 视图内部路由的当前段（进入时经 initialPath 交给视图；之后的变化经 bbc/route-changed） */
  path: string;
  onNavigate?: (path: string, replace: boolean) => void;
  onTitle?: (title: string) => void;
  /** 视图主动请求关闭自己 */
  onRequestTeardown?: () => void;
  /** 父级「重新加载」：变了就重挂 */
  reloadKey?: number;
  /** true=即将销毁：先让视图存状态，完成后调 onRetired（之前不要卸载本组件） */
  retiring?: boolean;
  onRetired?: () => void;
  style?: CSSProperties;
  /** 测试与样式钩子 */
  testId?: string;
}

export function PluginView({
  view,
  placement,
  path,
  onNavigate,
  onTitle,
  onRequestTeardown,
  reloadKey = 0,
  retiring = false,
  onRetired,
  style,
  testId,
}: PluginViewProps) {
  const { token } = theme.useToken();
  const surface = useSurface();
  const scheme = useThemeStore((s) => s.resolved);
  const accent = useThemeStore((s) => s.accent);
  const locale = useI18nStore((s) => s.locale);
  const connStatus = useConnectionStore((s) => s.status);

  const [doc, setDoc] = useState<string | null>(null);
  const [phase, setPhase] = useState<'loading' | 'ready' | 'error'>('loading');
  const [error, setError] = useState('');
  const [generation, setGeneration] = useState(0);
  const [handshaken, setHandshaken] = useState(false);
  const [hint, setHint] = useState(false);

  const rootRef = useRef<HTMLDivElement>(null);
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const bridgeRef = useRef<PluginViewBridge | null>(null);
  const sizeRef = useRef<ContainerSize | null>(null);
  const pathRef = useRef(path);
  pathRef.current = path;
  /** 上一次交给视图的 hostContext（变化通知按它做差） */
  const lastContextRef = useRef<Record<string, unknown> | null>(null);
  const hintTimer = useRef<number | null>(null);
  const retiringRef = useRef(false);
  const schemeRef = useRef(scheme);
  schemeRef.current = scheme;

  // 回调经 ref 取最新值（桥实例不随渲染重建）
  const callbacksRef = useRef({ onNavigate, onTitle, onRequestTeardown, onRetired });
  callbacksRef.current = { onNavigate, onTitle, onRequestTeardown, onRetired };

  const hostInput: HostContextInput = useMemo(
    () => ({
      scheme,
      accent,
      placement,
      plugin: { id: view.pluginId, name: view.pluginName, version: view.version },
      viewId: view.view.id,
    }),
    [scheme, accent, placement, view.pluginId, view.pluginName, view.version, view.view.id],
  );
  // 主题相关的那一份只随方案 / 主题色 / 语言变；尺寸与路径每次调用现补
  const baseBundle = useMemo(
    () => buildHostContext(hostInput, path),
    // path 只影响 bbc.initialPath，调用时现补，不进依赖
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [hostInput, locale],
  );
  const baseBundleRef = useRef(baseBundle);
  baseBundleRef.current = baseBundle;
  const currentContext = (): Record<string, unknown> => {
    const ctx: Record<string, unknown> = { ...baseBundleRef.current.context };
    const size = sizeRef.current;
    if (size && size.width > 0 && size.height > 0) ctx.containerDimensions = { width: size.width, height: size.height };
    ctx.bbc = { ...(baseBundleRef.current.context.bbc as Record<string, unknown>), initialPath: pathRef.current };
    return ctx;
  };
  const currentContextRef = useRef(currentContext);
  currentContextRef.current = currentContext;

  // ---- 取入口 + 起桥（入口地址 / 版本 / 手动重载变了就重来）----
  // 桥在 effect 里建：监听器先于 iframe 挂载（iframe 要等 doc 到了才渲染）
  useEffect(() => {
    let cancelled = false;
    const bridge = new PluginViewBridge({
      iframe: () => iframeRef.current,
      view,
      hostContext: () => ({ ...baseBundleRef.current, context: currentContextRef.current() }),
      onInitialized: () => {
        setHandshaken(true);
        setHint(false);
        lastContextRef.current = currentContextRef.current();
      },
      onNavigate: (p, replace) => callbacksRef.current.onNavigate?.(p, replace),
      onTitle: (t) => callbacksRef.current.onTitle?.(t),
      onRequestTeardown: () => callbacksRef.current.onRequestTeardown?.(),
    });
    bridgeRef.current = bridge;
    bridge.start();
    setPhase('loading');
    setError('');
    setHandshaken(false);
    setHint(false);
    setDoc(null);
    fetch(view.entryUrl, { cache: 'no-store' })
      .then(async (res) => {
        if (!res.ok) throw new Error(`入口加载失败（HTTP ${res.status}）`);
        return res.text();
      })
      .then((html) => {
        if (cancelled) return;
        const b = baseBundleRef.current;
        setDoc(buildSrcDoc(html, view.baseHref, { ...b.styleVars, ...b.bbcVars }, isDarkScheme(schemeRef.current)));
        setPhase('ready');
      })
      .catch((e: unknown) => {
        if (cancelled) return;
        setError(e instanceof Error ? e.message : '入口加载失败');
        setPhase('error');
      });
    return () => {
      cancelled = true;
      bridge.dispose();
      if (bridgeRef.current === bridge) bridgeRef.current = null;
    };
    // 主题经 ref 取最新值，不进依赖
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view.entryUrl, view.baseHref, view.key, view.version, generation]);

  // 「重新加载」：外部给的代际号变了 → 重来一遍
  useEffect(() => {
    if (reloadKey > 0) setGeneration((g) => g + 1);
  }, [reloadKey]);

  // ---- 主题 / 语言变了 ----
  const themeKey = `${scheme}|${accent}|${locale}`;
  const lastThemeKey = useRef(themeKey);
  useEffect(() => {
    if (lastThemeKey.current === themeKey) return;
    lastThemeKey.current = themeKey;
    const b = bridgeRef.current;
    if (!b) return;
    if (b.handshaken) {
      // 已接入桥：只通知变化的部分（页面用 bbc SDK 时自动把新变量写回 :root）
      const next = currentContextRef.current();
      b.hostContextChanged(lastContextRef.current ?? {}, next);
      lastContextRef.current = next;
    } else if (doc) {
      // 纯静态页面（没接入桥）：重挂一次，重新注入一遍变量
      setGeneration((g) => g + 1);
    }
  }, [themeKey, doc]);

  // ---- 容器尺寸变了（拖宽右坞、缩放窗口）----
  useEffect(() => {
    const el = rootRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => {
      const rect = el.getBoundingClientRect();
      const next: ContainerSize = { width: Math.round(rect.width), height: Math.round(rect.height) };
      const prev = sizeRef.current;
      sizeRef.current = next;
      const b = bridgeRef.current;
      if (!b || !b.handshaken || !prev) return;
      if (prev.width !== next.width || prev.height !== next.height) {
        const ctx = currentContextRef.current();
        b.hostContextChanged(lastContextRef.current ?? {}, ctx);
        lastContextRef.current = ctx;
      }
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // ---- 路径因宿主侧原因变了（前进后退、点到子路径）----
  const lastPathRef = useRef(path);
  useEffect(() => {
    if (lastPathRef.current === path) return;
    lastPathRef.current = path;
    const b = bridgeRef.current;
    if (b?.handshaken) b.routeChanged(path);
  }, [path]);

  // ---- 连接状态 → bbc/connection-changed ----
  const lastConnRef = useRef(connStatus);
  useEffect(() => {
    if (lastConnRef.current === connStatus) return;
    lastConnRef.current = connStatus;
    bridgeRef.current?.connectionChanged(connStatus);
  }, [connStatus]);

  // ---- 即将销毁：给视图 ≤2s 存状态 ----
  useEffect(() => {
    if (!retiring) {
      // 销毁途中又被激活（整页视图快速切回来）：下一次进入销毁流程要重新发请求。
      // 已经在途的那次会照常回调 onRetired，由调用方按「是否仍隐藏」决定要不要理
      retiringRef.current = false;
      return;
    }
    if (retiringRef.current) return;
    retiringRef.current = true;
    const b = bridgeRef.current;
    (b ? b.requestTeardown() : Promise.resolve()).then(() => callbacksRef.current.onRetired?.());
  }, [retiring]);

  const onFrameLoad = () => {
    if (hintTimer.current) window.clearTimeout(hintTimer.current);
    hintTimer.current = window.setTimeout(() => {
      if (!bridgeRef.current?.handshaken) setHint(true);
    }, HANDSHAKE_HINT_MS);
  };

  useEffect(
    () => () => {
      if (hintTimer.current) window.clearTimeout(hintTimer.current);
    },
    [],
  );

  const frameKey = `${view.version}:${generation}`;

  return (
    <div
      ref={rootRef}
      data-testid={testId}
      style={{ position: 'relative', width: '100%', height: '100%', minHeight: 0, background: surface.canvas, ...style }}
    >
      {phase === 'loading' ? (
        <div style={{ position: 'absolute', inset: 0, display: 'flex', alignItems: 'center', justifyContent: 'center', gap: 8 }}>
          <Spin size="small" />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            正在加载…
          </Typography.Text>
        </div>
      ) : null}
      {phase === 'error' ? (
        <div style={{ position: 'absolute', inset: 0, display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', gap: 10 }}>
          <Typography.Text type="danger" style={{ fontSize: 13 }}>
            加载失败：{error}
          </Typography.Text>
          <Button variant="secondary" onClick={() => setGeneration((g) => g + 1)}>
            重试
          </Button>
        </div>
      ) : null}
      {doc ? (
        <iframe
          key={frameKey}
          ref={iframeRef}
          data-testid={testId ? `${testId}-frame` : undefined}
          // 沙箱属性写死：只有脚本能跑。没有 same-origin / 表单 / 弹窗 / 顶层导航
          sandbox="allow-scripts"
          srcDoc={doc}
          title={view.view.title}
          onLoad={onFrameLoad}
          style={{
            position: 'absolute',
            inset: 0,
            width: '100%',
            height: '100%',
            border: 0,
            background: 'transparent',
            colorScheme: isDarkScheme(scheme) ? 'dark' : 'light',
          }}
        />
      ) : null}
      {hint && !handshaken ? (
        <div
          role="status"
          style={{
            position: 'absolute',
            right: 10,
            bottom: 10,
            padding: '4px 10px',
            borderRadius: token.borderRadius,
            background: surface.overlay,
            border: `1px solid ${token.colorBorderSecondary}`,
            boxShadow: token.boxShadowSecondary,
            fontSize: 12,
            color: token.colorTextSecondary,
            pointerEvents: 'none',
          }}
        >
          该视图未接入 bbc 桥（请求、存储、主题跟随不可用）
        </div>
      ) : null}
    </div>
  );
}
