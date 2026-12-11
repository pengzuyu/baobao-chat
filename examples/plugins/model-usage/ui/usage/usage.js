/**
 * model-usage 视图逻辑（零依赖原生 JS，纯演示数据）。
 *
 * 与 hello-app 同线的最小桥客户端：ui/initialize 握手 → 变量写回 + 跟随主题变化。
 * 数据当前是内置假数据（页头有「演示数据」标注）；真数据链（RT 聚合 WAL 的
 * assistant.done 行）接入后只替换 makeDemo 的调用点。
 *
 * 沙箱红线（README「⑤ 视图 ui/」）：路由只动 location.hash；不用 localStorage /
 * window.open / 外联 fetch——这里全都不需要。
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
  // 主题/语言变化：重写变量（颜色全在 CSS 变量上，重写即换肤）
  if (m.method === 'ui/notifications/host-context-changed') applyHostContext({ ...host.ctx, ...m.params });
});

function rpc(method, params) {
  return new Promise((resolve, reject) => {
    const id = ++seq;
    pending.set(id, { resolve, reject });
    HOST.postMessage({ jsonrpc: '2.0', id, method, params }, '*');
    setTimeout(() => {
      if (pending.delete(id)) reject(new Error(`${method} 超时`));
    }, 30000);
  });
}

const host = { ctx: null };

async function connect() {
  const result = await rpc('ui/initialize', {
    appInfo: { name: 'model-usage', version: '0.1.0' },
    appCapabilities: {},
    protocolVersion: '2026-01-26',
  });
  HOST.postMessage({ jsonrpc: '2.0', method: 'ui/notifications/initialized' }, '*');
  return result;
}

/** 官方变量 + bbc 变量写回 :root（宿主首帧已注入一份，变化通知到达后重写一遍） */
function applyHostContext(ctx) {
  host.ctx = ctx;
  const vars = { ...(ctx.styles?.variables ?? {}), ...(ctx.bbc?.vars ?? {}) };
  for (const [k, v] of Object.entries(vars)) document.documentElement.style.setProperty(k, v);
  const where = ctx.bbc?.placement === 'nav' ? '整页' : ctx.bbc?.placement === 'dock' ? '右坞页签' : '?';
  document.getElementById('conn').textContent =
    `已连接宿主 · 落位=${where} · 数据源=演示（真数据链待接入）`;
}

// ── 演示数据 ─────────────────────────────────────────────────────────────

/** 确定性伪随机（固定种子，同一范围每次渲染一致，走查可断言） */
function rng(seed) {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 0x100000000;
  };
}

/** days=7/14/30 的一组演示数据：每日 in/out、模型行、会话行（全部由种子派生） */
function makeDemo(days) {
  const r = rng(days * 7919 + 3);
  const daily = [];
  for (let i = days - 1; i >= 0; i--) {
    const d = new Date(Date.now() - i * 86400000);
    const weekend = d.getDay() === 0 || d.getDay() === 6;
    const base = weekend ? 0.25 : 1;
    const inTok = Math.round((180 + r() * 620) * 1000 * base);
    const outTok = Math.round((30 + r() * 160) * 1000 * base);
    daily.push({
      label: `${d.getMonth() + 1}/${d.getDate()}`,
      in: inTok,
      out: outTok,
    });
  }
  const inSum = daily.reduce((a, d) => a + d.in, 0);
  const outSum = daily.reduce((a, d) => a + d.out, 0);
  const models = [
    { name: 'claude-opus-4-6', share: 0.52, cachedRate: 0.71 },
    { name: 'deepseek-v4.1', share: 0.31, cachedRate: 0.44 },
    { name: 'qwen3-max', share: 0.12, cachedRate: 0.09 },
    { name: 'gpt-5.2-mini', share: 0.05, cachedRate: 0.0 },
  ].map((m, i) => {
    const tin = Math.round(inSum * m.share);
    const tout = Math.round(outSum * (m.share * 0.8 + 0.05));
    return {
      name: m.name,
      calls: Math.round((inSum + outSum) / 42000 * m.share) + 6 + i,
      in: tin,
      out: tout,
      cached: Math.round(tin * m.cachedRate),
    };
  });
  const sessions = [
    '插件视图贡献点设计走查',
    '0.1.39 Windows 包出包',
    '检索升级联调',
    'k8s 离线包组装',
    '宣传文案定稿',
  ].map((title, i) => {
    const share = [0.38, 0.24, 0.18, 0.12, 0.08][i];
    const calls = Math.round(40 * share) + 4;
    return { title, calls, total: Math.round((inSum + outSum) * share) };
  });
  const totals = {
    in: inSum,
    out: outSum,
    calls: models.reduce((a, m) => a + m.calls, 0),
    cached: models.reduce((a, m) => a + m.cached, 0),
    // 与上一周期比：种子固定 → 演示涨跌恒定
    inDelta: +(0.12 + days * 0.004).toFixed(2),
    outDelta: +(0.08 + days * 0.003).toFixed(2),
  };
  return { daily, models, sessions, totals };
}

// ── 渲染 ────────────────────────────────────────────────────────────────

function fmtTok(n) {
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(0)}K`;
  return String(n);
}

function render(data) {
  const t = data.totals;
  const pct = (v) => `${v >= 0 ? '+' : ''}${(v * 100).toFixed(0)}%`;
  document.getElementById('kpis').innerHTML = [
    { num: fmtTok(t.in), unit: 'tok', lbl: '输入', delta: t.inDelta },
    { num: fmtTok(t.out), unit: 'tok', lbl: '输出', delta: t.outDelta },
    { num: String(t.calls), unit: '次', lbl: '模型调用', delta: null },
    { num: t.in ? `${Math.round((t.cached / t.in) * 100)}%` : '-', unit: '', lbl: '缓存命中率', delta: null },
  ]
    .map(
      (k) => `<div class="kpi"><div class="num">${k.num}<span class="unit">${k.unit}</span></div>
       <div class="lbl">${k.lbl}</div>
       ${k.delta === null ? '' : `<div class="delta ${k.delta >= 0 ? 'up' : 'down'}">较上期 ${pct(k.delta)}</div>`}</div>`,
    )
    .join('');

  const max = Math.max(...data.daily.map((d) => d.in + d.out));
  document.getElementById('bars').innerHTML = data.daily
    .map((d) => {
      const h = (v) => `${Math.max(1, Math.round((v / max) * 100))}%`;
      return `<div class="bar" title="${d.label}：输入 ${fmtTok(d.in)} / 输出 ${fmtTok(d.out)}">
        <div class="in" style="height:${h(d.in)}"></div>
        <div class="out" style="height:${h(d.out)}"></div>
        <label>${d.label}</label></div>`;
    })
    .join('');

  document.getElementById('models').innerHTML = data.models
    .map(
      (m) => `<tr><td class="name">${m.name}</td><td class="r">${m.calls}</td>
       <td class="r">${fmtTok(m.in)}</td><td class="r">${fmtTok(m.out)}</td>
       <td class="r">${m.cached ? fmtTok(m.cached) : '—'}</td></tr>`,
    )
    .join('');

  const sMax = Math.max(...data.sessions.map((s) => s.total));
  document.getElementById('sessions').innerHTML = data.sessions
    .map(
      (s) => `<tr><td class="name">${s.title}</td><td class="r">${s.calls}</td>
       <td class="r">${fmtTok(s.total)}</td>
       <td><div class="meter"><i style="width:${Math.max(2, Math.round((s.total / sMax) * 100))}%"></i></div></td></tr>`,
    )
    .join('');
}

function load(days) {
  render(makeDemo(days));
  // 真数据链接入点：换成 rpc('bbc/request', …) 或未来的 usage 统计桥方法
}

for (const b of document.querySelectorAll('#range button')) {
  b.addEventListener('click', () => {
    for (const x of document.querySelectorAll('#range button')) x.classList.remove('on');
    b.classList.add('on');
    load(Number(b.dataset.days));
  });
}

// ── 启动 ────────────────────────────────────────────────────────────────

load(14);
connect()
  .then((result) => applyHostContext(result.hostContext ?? {}))
  .catch(() => {
    // 不在 bbc 桥里（例如直接双击打开 index.html 预览）：照常渲染假数据
    document.getElementById('conn').textContent = '未连接宿主（浏览器直接预览模式）';
  });
