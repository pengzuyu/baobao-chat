/**
 * hello-app 演示逻辑（零依赖原生 JS；想省事可以换用 sdk/plugin-sdk 的 connect()，两者同线）。
 *
 * 沙箱里做不到的事（写规范用的口径，逐条都别踩）：
 * - history.pushState / replaceState 抛 SecurityError → 路由用 location.hash 赋值
 * - localStorage / IndexedDB / cookie 不可用 → 数据走 bbc/storage.*
 * - window.open 返回 null → 外链走 ui/open-link
 * - 外联 fetch 被 CSP 拦 → 出站只有 bbc/request
 */

// ── JSON-RPC 客户端（与官方 MCP Apps SDK 同线格式）─────────────────────────

const HOST = window.parent;
let seq = 0;
const pending = new Map();

window.addEventListener('message', (ev) => {
  if (ev.source !== HOST) return; // 只认宿主
  const m = ev.data;
  if (!m || m.jsonrpc !== '2.0') return;
  if (m.id !== undefined && pending.has(m.id)) {
    const p = pending.get(m.id);
    pending.delete(m.id);
    if (m.error) p.reject(Object.assign(new Error(m.error.message), { code: m.error.code }));
    else p.resolve(m.result);
    return;
  }
  if (m.method === 'ui/notifications/host-context-changed') applyHostContext({ ...host.ctx, ...m.params });
  else if (m.method === 'bbc/route-changed') showRoute(m.params?.path);
  else if (m.method === 'ui/resource-teardown') handleTeardown(m);
  else if (m.method === 'bbc/connection-changed') note(`连接状态：${m.params?.status}`);
});

function rpc(method, params) {
  return new Promise((resolve, reject) => {
    const id = ++seq;
    pending.set(id, { resolve, reject });
    // 内容源不透明，宿主收消息不校验 targetOrigin；这里同样只能发 '*'
    HOST.postMessage({ jsonrpc: '2.0', id, method, params }, '*');
    setTimeout(() => {
      if (pending.delete(id)) reject(new Error(`${method} 超时`));
    }, 30000);
  });
}

let host = { ctx: null };

async function connect() {
  const result = await rpc('ui/initialize', {
    appInfo: { name: 'hello-app', version: '1.0.0' },
    appCapabilities: {},
    protocolVersion: '2026-01-26',
  });
  HOST.postMessage({ jsonrpc: '2.0', method: 'ui/notifications/initialized' }, '*');
  return result;
}

/** 官方变量 + bbc 变量写回 :root（宿主首帧已注入一份，变化通知到达后重写一遍） */
function applyStyles(ctx) {
  const vars = { ...(ctx.styles?.variables ?? {}), ...(ctx.bbc?.vars ?? {}) };
  for (const [k, v] of Object.entries(vars)) document.documentElement.style.setProperty(k, v);
}

// ── 演示面板 ─────────────────────────────────────────────────────────────

const out = document.getElementById('out');
const show = (label, value) => {
  out.textContent = `【${label}】\n` + (typeof value === 'string' ? value : JSON.stringify(value, null, 2));
};
const note = (text) => { document.getElementById('sub').textContent = text; };

const PALETTE = [
  '--color-background-primary', '--color-background-secondary', '--color-background-tertiary',
  '--color-text-primary', '--color-text-secondary', '--color-text-tertiary',
  '--color-text-info', '--color-text-success', '--color-text-warning', '--color-text-danger',
  '--color-border-primary', '--color-border-secondary',
  '--color-ring-primary', '--color-background-info',
  '--bbc-primary', '--bbc-primary-light', '--bbc-secondary', '--bbc-bg-overlay',
];

function renderPalette() {
  const root = getComputedStyle(document.documentElement);
  const el = document.getElementById('palette');
  el.innerHTML = '';
  for (const name of PALETTE) {
    const value = root.getPropertyValue(name).trim() || '(无值)';
    const card = document.createElement('div');
    card.className = 'card';
    const sw = document.createElement('div');
    sw.className = 'swatch';
    sw.style.setProperty('--sw', value);
    const label = document.createElement('label');
    label.textContent = `${name} = ${value}`;
    label.title = `${name} = ${value}`;
    card.append(sw, label);
    el.append(card);
  }
}

function showRoute(path) {
  document.getElementById('route').textContent = `宿主地址：/apps/hello-app/panel${path === '/' ? '' : path}`;
}

async function applyHostContext(ctx) {
  host.ctx = ctx;
  applyStyles(ctx);
  renderPalette();
  const bbc = ctx.bbc ?? {};
  note(
    `落位=${bbc.placement ?? '?'} · 插件=${bbc.plugin?.displayName ?? bbc.plugin?.name ?? '?'} v${bbc.plugin?.version ?? '?'} · ` +
    `主题=${ctx.theme ?? '?'} · 语言=${ctx.locale ?? '?'} · 协议=握手完成`,
  );
  // 首次进入：把宿主同步来的内部路由还原到 hash（刷新/重挂不丢）
  if (bbc.initialPath && bbc.initialPath !== '/') location.hash = `#${bbc.initialPath}`;
  showRoute(bbc.initialPath ?? '/');
}

/** 销毁前把状态存进 bbc/storage（宿主最多等 2 秒） */
async function handleTeardown(msg) {
  try {
    await rpc('bbc/storage.set', { key: 'lastRoute', value: location.hash });
    await rpc('bbc/storage.set', { key: 'lastSeen', value: String(Date.now()) });
  } catch { /* 存储失败也让宿主走 */ }
  HOST.postMessage({ jsonrpc: '2.0', id: msg.id, result: {} }, '*');
}

// ── 七项方法按钮 ─────────────────────────────────────────────────────────

document.getElementById('b-context').onclick = async () => {
  show('bbc/getContext', await rpc('bbc/getContext', {}));
};
document.getElementById('b-request').onclick = async () => {
  try {
    const r = await rpc('bbc/request', { target: 'plugin', method: 'GET', path: '/v1/ping' });
    show('bbc/request → plugin（清单 ui.api.baseUrl + /v1/ping；票由宿主附加，页面拿不到）', r);
  } catch (e) {
    show('bbc/request → plugin（后端不可达时的错误形态）', `${e.code ?? ''} ${e.message}`);
  }
};
document.getElementById('b-bbc').onclick = async () => {
  try {
    const r = await rpc('bbc/request', { target: 'bbc', method: 'GET', path: '/directory/me' });
    show('bbc/request → bbc（白名单前缀 /directory/ 内，带登录票）', r);
  } catch (e) {
    show('bbc/request → bbc（错误形态）', `${e.code ?? ''} ${e.message}`);
  }
};
document.getElementById('b-storage').onclick = async () => {
  await rpc('bbc/storage.set', { key: 'demo', value: `存于 ${new Date().toLocaleTimeString()}` });
  const got = await rpc('bbc/storage.get', { key: 'demo' });
  const keys = await rpc('bbc/storage.keys', {});
  show('bbc/storage（set → get → keys）', { got: got.value, keys: keys.keys });
};
document.getElementById('b-navigate').onclick = async () => {
  const p = `/page/${Math.floor(Math.random() * 900) + 100}`;
  await rpc('bbc/navigate', { path: p });
  location.hash = `#${p}`;
  show('bbc/navigate', { path: p, note: '宿主地址已同步；前进后退经 bbc/route-changed 回来' });
};
document.getElementById('b-title').onclick = async () => {
  const t = `示例 (${Math.floor(Math.random() * 90) + 10})`;
  await rpc('bbc/setTitle', { title: t });
  show('bbc/setTitle', { title: t, note: 'dock = tab 标题，nav = 页面标题条' });
};
document.getElementById('b-open').onclick = async () => {
  await rpc('ui/open-link', { url: 'https://example.com' });
  show('ui/open-link', { url: 'https://example.com', note: '经系统浏览器打开' });
};
document.getElementById('b-toast').onclick = async () => {
  await rpc('bbc/toast', { level: 'success', text: '来自 hello-app 的轻提示' });
  show('bbc/toast', { level: 'success', text: '宿主静态 message 弹出' });
};
document.getElementById('b-hash').onclick = () => {
  location.hash = `#/local/${Date.now() % 1000}`;
};
document.getElementById('b-back').onclick = () => history.back();

window.addEventListener('hashchange', () => {
  showRoute(location.hash.slice(1) || '/');
  // 本页改了 hash → 同步给宿主（replace 不压历史）
  rpc('bbc/navigate', { path: location.hash.slice(1) || '/', replace: true }).catch(() => undefined);
});

// ── 启动 ────────────────────────────────────────────────────────────────

connect()
  .then((result) => {
    // 销毁前存过的路由先还出来（teardown 里的 lastRoute）
    return rpc('bbc/storage.get', { key: 'lastRoute' }).then((saved) => {
      const initial = result.hostContext?.bbc?.initialPath ?? '/';
      location.hash = `#${saved.value && location.hash === '' ? saved.value : initial}`;
      applyHostContext(result.hostContext ?? {});
    });
  })
  .catch((e) => note(`握手失败：${e.message}（该视图可能不在 bbc 桥里运行）`));
