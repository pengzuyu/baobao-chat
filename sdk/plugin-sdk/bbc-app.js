/**
 * @baobaochat/plugin-sdk —— BaobaoChat 插件界面 SDK（零依赖 ES module，作者打包进产物；
 * CSP 只放行包内源，宿主不做运行时注入）。与官方 MCP Apps SDK（@modelcontextprotocol/ext-apps）
 * 同线格式：已有官方作品可直接用官方 SDK + `app.request({ method: 'bbc/…' })`，本包只是把
 * 常用路径包得更短。
 *
 * 用法：
 *   import { connect } from '@baobaochat/plugin-sdk';
 *   const bbc = await connect();
 *   bbc.hostContext.theme;                       // 'light' | 'dark'
 *   await bbc.request('GET', '/v1/list');        // target=plugin（清单 ui.api）
 *   await bbc.bbc('GET', '/directory/me');       // target=bbc（清单 ui.bbcApi.allow）
 *   await bbc.storage.set('k', 'v');
 *   bbc.onThemeChange(() => render());           // 主题/语言/尺寸变化
 *   bbc.onRoute((path) => render(path));         // 宿主侧前进后退
 *
 * 沙箱约束（都已在宿主实测）：history.pushState 抛 SecurityError——路由用本包的 hash
 * 适配器；localStorage/IndexedDB 不可用——数据走 bbc.storage；window.open 返回 null——
 * 外链走 bbc.openLink；外联 fetch 被 CSP 拦——出站只有 bbc.request。
 */

const PROTOCOL_VERSION = '2026-01-26';
const HOST = window.parent;

/** JSON-RPC 单飞请求；超时不自动重试（调用方决定） */
function makeRpc() {
  let seq = 0;
  const pending = new Map();
  const listeners = { notification: [], teardown: [] };
  window.addEventListener('message', (ev) => {
    if (ev.source !== HOST) return; // 只认宿主
    const m = ev.data;
    if (!m || m.jsonrpc !== '2.0') return;
    if (m.id !== undefined && pending.has(m.id)) {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (m.error) p.reject(Object.assign(new Error(m.error.message), { code: m.error.code, data: m.error.data }));
      else p.resolve(m.result);
      return;
    }
    if (m.method === 'ui/resource-teardown') {
      // 默认应答空结果；onTeardown 注册的回调先跑（可 await）
      Promise.all(listeners.teardown.map((fn) => Promise.resolve(fn())))
        .catch(() => undefined)
        .finally(() => HOST.postMessage({ jsonrpc: '2.0', id: m.id, result: {} }, '*'));
      return;
    }
    if (m.params !== undefined) for (const fn of listeners.notification) fn(m.method, m.params);
  });
  return {
    call(method, params, timeoutMs = 30000) {
      return new Promise((resolve, reject) => {
        const id = ++seq;
        pending.set(id, { resolve, reject });
        HOST.postMessage({ jsonrpc: '2.0', id, method, params }, '*');
        setTimeout(() => {
          if (pending.delete(id)) reject(Object.assign(new Error(`${method} 超时`), { code: -32003 }));
        }, timeoutMs);
      });
    },
    notify(method, params) {
      HOST.postMessage(params === undefined ? { jsonrpc: '2.0', method } : { jsonrpc: '2.0', method, params }, '*');
    },
    onNotification(fn) {
      listeners.notification.push(fn);
    },
    onTeardown(fn) {
      listeners.teardown.push(fn);
    },
  };
}

/**
 * 连接宿主。resolve 后视图才算握手完成——在此之前宿主会拒掉一切业务请求。
 * 宿主 5 秒未握手只显示提示，页面照常渲染；不打算接桥的纯静态页面可以不调用
 */
export async function connect(options = {}) {
  const rpc = makeRpc();
  const result = await rpc.call('ui/initialize', {
    appInfo: { name: options.name ?? document.title ?? 'app', version: options.version ?? '0.0.0' },
    appCapabilities: {},
    protocolVersion: PROTOCOL_VERSION,
  });
  rpc.notify('ui/notifications/initialized');

  const hostContext = result.hostContext ?? {};

  /** 主题/语言/尺寸变化：官方的 host-context-changed 是部分更新，这里合并后再回调 */
  const themeHooks = [];
  rpc.onNotification((method, params) => {
    if (method === 'ui/notifications/host-context-changed') {
      Object.assign(hostContext, params);
      for (const fn of themeHooks) fn(hostContext);
    } else if (method === 'bbc/route-changed') {
      for (const fn of routeHooks) fn(params?.path ?? '/');
    } else if (method === 'bbc/connection-changed') {
      for (const fn of connHooks) fn(params?.status ?? '');
    }
  });
  const routeHooks = [];
  const connHooks = [];

  /** 官方变量 + bbc 变量写回 :root（首帧宿主已注入，变化后重写一遍） */
  function applyStyles(ctx = hostContext) {
    const vars = { ...(ctx.styles?.variables ?? {}), ...(ctx.bbc?.vars ?? {}) };
    for (const [k, v] of Object.entries(vars)) document.documentElement.style.setProperty(k, v);
  }
  applyStyles();

  const api = {
    /** 握手返回的宿主上下文（随通知就地更新；theme/styles/bbc.placement/bbc.plugin…） */
    hostContext,
    /** 当前视图的 bbc 扩展（placement/plugin/viewId/initialPath/vars 的快捷方式） */
    get bbc() {
      return hostContext.bbc ?? {};
    },
    /** 官方变量 + bbc 变量写回 :root——onThemeChange 里调它即可跟随主题 */
    applyStyles,
    onThemeChange(fn) {
      themeHooks.push(fn);
    },
    onRoute(fn) {
      routeHooks.push(fn);
    },
    onConnection(fn) {
      connHooks.push(fn);
    },
    /** 销毁前回调（存状态用；宿主最多等 2 秒） */
    onTeardown(fn) {
      rpc.onTeardown(fn);
    },

    // ── 七项能力 ──
    /** 当前用户展示字段（无令牌、不含会话内容） */
    getContext: () => rpc.call('bbc/getContext', {}),
    /**
     * 出站请求。target=plugin 走清单 ui.api.baseUrl（壳转发、带委托票，页面拿不到票）；
     * body 传对象会自动 JSON 序列化并带 content-type
     */
    request(method, path, { query, headers, body } = {}) {
      return rpc.call('bbc/request', { target: 'plugin', method, path, query, headers, body });
    },
    /** 主窗口带登录票直调 bbc 接口；只放行清单 ui.bbcApi.allow 的前缀 */
    bbc(method, path, { query, headers, body } = {}) {
      return rpc.call('bbc/request', { target: 'bbc', method, path, query, headers, body });
    },
    storage: {
      get: (key) => rpc.call('bbc/storage.get', { key }).then((r) => r.value),
      set: (key, value) => rpc.call('bbc/storage.set', { key, value }),
      delete: (key) => rpc.call('bbc/storage.delete', { key }),
      keys: () => rpc.call('bbc/storage.keys', {}).then((r) => r.keys ?? []),
    },
    /** 视图内部路由同步给宿主（nav 改宿主地址；dock 记在 tab 上，重挂还原） */
    navigate: (path, replace = false) => rpc.call('bbc/navigate', { path, replace }),
    /** dock = tab 标题（≤80 字）；nav = 页面标题条 */
    setTitle: (title) => rpc.call('bbc/setTitle', { title }),
    /** 外链（仅 http(s)，经系统浏览器） */
    openLink: (url) => rpc.call('ui/open-link', { url }),
    /** 宿主轻提示 */
    toast: (text, level = 'info') => rpc.call('bbc/toast', { level, text }),
  };
  return api;
}

/**
 * hash 路由适配器：沙箱里 pushState 抛 SecurityError，用 location.hash 赋值替代。
 * 返回 { path, go }；宿主侧前进后退（bbc/route-changed）与本页赋值都会触发 onChange。
 * 首次进入自动还原 initialPath（bbc/navigate 报上来的）与 teardown 前存下的 lastRoute
 */
export function createHashHistory(bbc, onChange) {
  let current = null;
  const apply = (path, notifyHost) => {
    current = path;
    location.hash = `#${path}`;
    if (notifyHost) bbc.navigate(path, true).catch(() => undefined);
    onChange(path);
  };
  window.addEventListener('hashchange', () => {
    const path = location.hash.slice(1) || '/';
    if (path === current) return;
    current = path;
    onChange(path);
    // 本页赋值也要同步给宿主（宿主来的那条已在 current 相同处被拦住，不会回声）
    bbc.navigate(path, true).catch(() => undefined);
  });
  return {
    get path() {
      return current ?? location.hash.slice(1) ?? '/';
    },
    /** 启动：initialPath 优先于上次存的 lastRoute */
    async start() {
      let last = null;
      try {
        last = await bbc.storage.get('lastRoute');
      } catch {
        /* 存储不可用就算了 */
      }
      bbc.onTeardown(() => bbc.storage.set('lastRoute', current ?? '/').catch(() => undefined));
      const initial = bbc.bbc.initialPath ?? (last || '/');
      apply(initial === '/' ? '/' : initial, true);
    },
    go: (path) => apply(path, true),
  };
}
