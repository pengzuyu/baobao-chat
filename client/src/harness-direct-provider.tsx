/**
 * 走查夹具（2026-12-07 模型直连）：模型错误卡各类 / 探测四态 / 8013 引导 / 供应商卡密钥只写不读。
 * 挂真实组件（ModelErrorCard、AgentSettingsPage、AgentComposeView）+ harness-fake-tauri 假壳命令
 * （ai_provider_* / agent_switch_model / agent_resume / session_history），断言写进 #log（✅/❌）。
 *   P 纯函数：详情解析两种键名 / 17 类文案与确定性错误提示 / 复制详情掩码 / 引用解析与失效判定
 *   C 错误卡：类别标题、定位行、「原样重试无效」、按钮集合、不可续跑不出重试、旧记录兜底、掩码
 *   U 供应商卡（2026-12-08 卡片版）：卡片列表与主/备标记、星标切换主模型、编辑进配置页、
 *     测试连接四态、建议地址一键改用、新增两步（选厂商卡片 → 配置页）、接口习惯
 *     （预设落盘 / 自定义可选 / 改了地址回落自动 / 存量记录回显）
 *   G 引导：8013 卡「去配置」定位到供应商卡；建会话页未配置提示条
 *   S 仓库：error 事件与历史回放都带结构化详情、压缩退化原因、失效自愈提示
 */
import './harness-fake-tauri';
import { calls, setFakeInvoke } from './harness-fake-tauri';

import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from 'react-router-dom';
import { ConfigProvider } from 'antd';
import { AgentSettingsPage } from './features/agent/pages/AgentSettingsPage';
import { AgentComposeView } from './features/agent/components/AgentComposeView';
import { ModelErrorCard } from './features/agent/components/stream/ModelErrorCard';
import { useAgentStore } from './features/agent/store/agent';
import { normalizeEvent } from './features/agent/bridge/tauri';
import { parseErrorDetail, type AgentEvent, type TurnEndInfo } from './features/agent/bridge/types';
import type { ModelProvider } from './features/agent/api/modelProviders';
import { buildErrorReport, describeModelError } from './features/agent/utils/modelError';
import { DEFAULT_MODEL_KEY, buildModelGroups, isModelPrefStale, isModelRef, resolveRememberedModel } from './features/agent/utils/modelPref';
import { parseModelRef } from './features/agent/api/modelProviders';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const g = window as unknown as Record<string, any>;
const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = performance.now();
  while (!cond() && performance.now() - t0 < ms) await sleep(50);
  return cond();
};
const ok = (c: boolean) => (c ? '✅' : '❌');
const q = (sel: string) => document.querySelector(sel) as HTMLElement | null;
const txt = (sel: string) => q(sel)?.textContent ?? '';
const callsOf = (cmd: string) => calls.filter((c) => c.cmd === cmd);

/* ── 假壳命令：本机供应商清单（线型 snake_case，同 ai_provider_commands public_provider） ── */
type Wire = { id: string; name: string; base_url: string; models: Array<{ id: string; label?: string | null }>; has_key: boolean; key_hint: string; profile?: string; updated_at: number };
let store: { providers: Wire[]; default_model: string | null } = {
  providers: [
    // prov-a 故意不带 profile：升级前保存的存量记录就是这个形态（读回 = 自动）
    { id: 'prov-a', name: '智谱开放平台', base_url: 'https://open.bigmodel.cn/api/paas/v4', models: [{ id: 'glm-5.3' }, { id: 'glm-4.7-flash', label: 'Flash' }], has_key: true, key_hint: 'sk-a…f9c2', updated_at: 1 },
    { id: 'prov-b', name: '本地 Ollama', base_url: 'http://localhost:11434/v1', models: [{ id: 'qwen3:8b', label: null }], has_key: false, key_hint: '', profile: 'ollama', updated_at: 1 },
  ],
  default_model: 'p:prov-a:glm-5.3',
};
let probeMode: 'ok' | 'rejected' | 'unverifiable' | 'bad_endpoint' = 'ok';
let newSeq = 0;
let listServedPayload = '';
/** 初始清单的线型原件（场景间复位用） */
const WIRE_PROVIDERS: Wire[] = store.providers;
const historyFor: Record<string, unknown[]> = {};
let retryClicks = 0;

setFakeInvoke((cmd, args) => {
  switch (cmd) {
    case 'ai_provider_list':
      listServedPayload = JSON.stringify(store);
      return store;
    case 'ai_provider_set_default':
      store = { ...store, default_model: String(args.model) };
      return null;
    case 'ai_provider_save': {
      const p = args.provider as { id?: string; name: string; baseUrl: string; apiKey?: string; models: Array<{ id: string }>; profile?: string };
      // 新增的逐个编号（壳里是 uuid；固定 ID 会让后建的覆盖先建的）
      const id = p.id || `p-new-${++newSeq}`;
      const prev = store.providers.find((x) => x.id === id);
      const next: Wire = { id, name: p.name, base_url: p.baseUrl, models: p.models, has_key: !!(p.apiKey || prev?.has_key), key_hint: p.apiKey ? 'sk-n…w123' : prev?.key_hint ?? '', profile: p.profile ?? prev?.profile ?? '', updated_at: 2 };
      store = { providers: [...store.providers.filter((x) => x.id !== id), next], default_model: store.default_model };
      return { provider: next, default_model: store.default_model };
    }
    case 'ai_provider_probe': {
      // 回执带运行时解析出的接口习惯：声明优先；没声明按地址识别（智谱域名 → zhipu，
      // 认不出 → generic）
      if (probeMode === 'ok')
        return {
          status: 'ok',
          elapsed_ms: 123,
          model_count: 2,
          models: ['glm-5.3', 'glm-4.7-flash'],
          profile: args.profile || (/bigmodel\.cn/.test(String(args.baseUrl)) ? 'zhipu' : 'generic'),
        };
      if (probeMode === 'rejected') return { status: 'rejected', elapsed_ms: 90, error: { reason: 'auth', message: '密钥无效或无权限（HTTP 401）：Invalid API key' } };
      if (probeMode === 'unverifiable') return { status: 'unverifiable', elapsed_ms: 30004, error: { reason: 'connect_failed', message: '连不上模型服务（连接超时）' } };
      return { status: 'bad_endpoint', elapsed_ms: 40, error: { reason: 'bad_endpoint', message: '接口地址不对（HTTP 404）：404 page not found' }, suggested_base_url: 'https://example.invalid/v1' };
    }
    case 'session_history':
      return { items: historyFor[String(args.sessionId)] ?? [] };
    case 'agent_switch_model':
    case 'agent_resume':
      return null;
    default:
      return { items: [] };
  }
});

const FE_PROVIDERS: ModelProvider[] = WIRE_PROVIDERS.map((p) => ({
  id: p.id,
  name: p.name,
  baseUrl: p.base_url,
  profile: p.profile ?? '',
  models: p.models.map((m) => ({ id: m.id, ...(m.label ? { label: m.label } : {}) })),
  hasKey: p.has_key,
  keyHint: p.key_hint,
  updatedAt: p.updated_at,
}));

/* ── P 纯函数 ── */
function pureChecks(): void {
  const snake = parseErrorDetail({ reason: 'auth', http_status: 401, upstream_code: '1002', upstream_message: '无效的令牌', provider_id: 'prov-a', provider: '智谱', model: 'glm-5.3', host: 'open.bigmodel.cn', retryable: false, attempts: 0 });
  const camel = parseErrorDetail({ reason: 'auth', httpStatus: 401, upstreamCode: '1002', upstreamMessage: '无效的令牌', providerId: 'prov-a', provider: '智谱', model: 'glm-5.3', host: 'open.bigmodel.cn', retryable: false, attempts: 0 });
  log(
    `P1 详情解析：snake ${ok(snake?.httpStatus === 401 && snake.providerId === 'prov-a' && snake.retryable === false)} · camel 与 snake 等价 ${ok(JSON.stringify(camel) === JSON.stringify(snake))} · 坏输入不崩 ${ok(parseErrorDetail('x') === undefined && parseErrorDetail({ http_status: 'x' })?.reason === 'unknown')}`,
  );

  const KINDS = ['not_configured', 'auth', 'billing', 'rate_limit', 'model_not_found', 'content_blocked', 'context_overflow', 'bad_request', 'server_error', 'overloaded', 'connect_failed', 'timeout', 'tls', 'bad_endpoint', 'stream_interrupted', 'protocol', 'unknown'];
  const allTitled = KINDS.filter((k) => k !== 'unknown').every((k) => describeModelError({ reason: k }, 8011).title !== '请求失败' && describeModelError({ reason: k }, 8011).hint.length > 8);
  const DET = ['not_configured', 'auth', 'billing', 'model_not_found', 'tls', 'bad_endpoint'];
  const detHint = DET.every((k) => describeModelError({ reason: k }, 8011).hint.includes('原样重试无效'));
  const byCode = describeModelError(undefined, 8013).title === '尚未配置模型供应商' && describeModelError(undefined, 8010).title === '上下文超长' && describeModelError(undefined, 8011).title === '模型不可用';
  const param = describeModelError({ reason: 'bad_request', param: 'thinking' }, 8011).title;
  log(`P2 文案表：17 类都有标题与建议 ${ok(allTitled)} · 确定性 6 类写明原样重试无效 ${ok(detHint)} · 旧记录按码兜底 ${ok(byCode)} · 点名参数 ${ok(param.includes('thinking'))}`);

  const rep = buildErrorReport({
    code: 8011,
    message: '上游回显 sk-abcdefghijklmnopqrstuvwx 被拒',
    fatal: false,
    turn: { reason: 'gateway_rejected', steps: 3, attempts: 0, resumable: true },
    detail: { reason: 'auth', httpStatus: 401, host: 'open.bigmodel.cn', provider: '智谱', providerId: 'prov-a', model: 'glm-5.3', retryable: false },
  });
  log(`P3 复制详情：密钥掩码 ${ok(!rep.includes('abcdefghijklmnopqrstuvwx') && rep.includes('sk-ab…'))} · 含主机 ${ok(rep.includes('主机：open.bigmodel.cn'))} · 无「网关」措辞 ${ok(!rep.includes('网关'))}`);

  const pr = parseModelRef('p:3f2a-c1_q:qwen3:8b');
  const staleGone = isModelPrefStale('p:gone:m', FE_PROVIDERS);
  const resolved = resolveRememberedModel('p:gone:m', FE_PROVIDERS);
  const groups = buildModelGroups(FE_PROVIDERS, 'p:prov-a:glm-5.3');
  const defSub = groups[0]?.options[0]?.sub ?? '';
  log(
    `P4 引用：uuid+含冒号模型 ${ok(pr?.providerId === '3f2a-c1_q' && pr?.modelId === 'qwen3:8b')} · 非引用 ${ok(parseModelRef('default') === null && parseModelRef('p::m') === null)} · 旧数字 ID 识别为引用但判失效 ${ok(isModelRef('p:1:glm') && isModelPrefStale('p:1:glm', FE_PROVIDERS))} · 失效回退默认 ${ok(staleGone && resolved === undefined)} · 分组默认项带模型名 ${ok(groups[0]?.options[0]?.value === DEFAULT_MODEL_KEY && defSub.includes('glm-5.3'))}（sub=${JSON.stringify(defSub)}）`,
  );
  g.__dbg = { calls, setDefault: () => callsOf('ai_provider_set_default').map((c) => JSON.stringify(c.args)) };
}

/* ── 视图 ── */
const turn: TurnEndInfo = { reason: 'gateway_rejected', steps: 3, attempts: 0, resumable: true };
const onRetry = () => {
  retryClicks += 1;
};

function CardsView() {
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12, padding: 16, maxWidth: 720 }}>
      <div data-testid="case-auth">
        <ModelErrorCard
          code={8011}
          message="密钥无效或无权限（HTTP 401）：无效的令牌"
          fatal={false}
          turn={turn}
          detail={{ reason: 'auth', httpStatus: 401, providerId: 'prov-a', provider: '智谱开放平台', model: 'glm-5.3', host: 'open.bigmodel.cn', retryable: false }}
          onRetry={onRetry}
          sessionId="s1"
        />
      </div>
      <div data-testid="case-8013">
        <ModelErrorCard code={8013} message="尚未配置模型供应商" fatal={false} turn={{ reason: 'gateway_rejected', steps: 0, attempts: 0, resumable: true }} detail={{ reason: 'not_configured', retryable: false }} onRetry={onRetry} sessionId="s1" />
      </div>
      <div data-testid="case-overflow">
        <ModelErrorCard code={8010} message="上下文超长" fatal={false} turn={{ reason: 'context_overflow', steps: 5, attempts: 0, resumable: false }} detail={{ reason: 'context_overflow', httpStatus: 400, retryable: false }} sessionId="s1" />
      </div>
      <div data-testid="case-ratelimit">
        <ModelErrorCard
          code={8011}
          message="限流"
          fatal={false}
          turn={{ reason: 'gateway_rejected', steps: 1, attempts: 2, resumable: true }}
          detail={{ reason: 'rate_limit', httpStatus: 429, providerId: 'prov-a', model: 'glm-5.3', retryable: true, attempts: 2 }}
          onRetry={onRetry}
          sessionId="s1"
        />
      </div>
      <div data-testid="case-old">
        <ModelErrorCard code={8011} message="模型不可用" fatal={false} turn={turn} onRetry={onRetry} />
      </div>
      <div data-testid="case-mask">
        <ModelErrorCard
          code={8011}
          message="x"
          fatal={false}
          turn={turn}
          detail={{ reason: 'bad_request', httpStatus: 400, param: 'thinking', upstreamMessage: `unknown param, key ${'sk-' + 'abcdefghijklmnopqrstuvwx'} rejected` }}
        />
      </div>
    </div>
  );
}

function NavControl() {
  const nav = useNavigate();
  const loc = useLocation();
  useEffect(() => {
    g.__nav = (to: string) => nav(to);
  }, [nav]);
  useEffect(() => {
    g.__loc = loc.pathname + loc.search;
  }, [loc]);
  return null;
}

/** 往受控输入框里写值（React 受控：要走原生 setter + input 事件） */
function setInput(el: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
}
const btnByText = (root: ParentNode | null, text: string) =>
  Array.from(root?.querySelectorAll('button') ?? []).find((b) => (b.textContent ?? '').includes(text)) as HTMLElement | undefined;

async function runAll() {
  useAgentStore.setState({
    bridgeKind: 'tauri',
    ready: true,
    providers: FE_PROVIDERS,
    defaultModel: 'p:prov-a:glm-5.3',
    modelPref: 'p:prov-a:glm-5.3',
    modelBySession: {},
    streams: {},
    historyLoadedBySession: {},
    sessions: [],
    activeSessionId: null,
  } as never);
  await sleep(300);
  pureChecks();

  // ---- C 错误卡 ----
  const auth = txt('[data-testid=case-auth]');
  log(
    `C1 认证失败卡：标题 ${ok(auth.includes('回合已中断：密钥无效或无权限'))} · 定位行 ${ok(auth.includes('智谱开放平台') && auth.includes('glm-5.3') && auth.includes('open.bigmodel.cn') && auth.includes('HTTP 401') && auth.includes('已完成 3 步'))} · 写明原样重试无效 ${ok(auth.includes('原样重试无效'))} · 重试+去设置 ${ok(!!q('[data-testid=case-auth] [data-testid=model-error-retry]') && !!q('[data-testid=case-auth] [data-testid=model-error-settings]'))} · 只显主机 ${ok(!auth.includes('https://'))}`,
  );
  log(`C2 未配置卡：标题 ${ok(txt('[data-testid=case-8013]').includes('尚未配置模型供应商'))} · 按钮文案「去配置」 ${ok(txt('[data-testid=case-8013] [data-testid=model-error-settings]') === '去配置')}`);
  log(
    `C3 上下文超长：不可续跑不出重试 ${ok(!q('[data-testid=case-overflow] [data-testid=model-error-retry]'))} · 仍可换模型 ${ok(!!q('[data-testid=case-overflow] [data-testid=model-error-switch]') && txt('[data-testid=case-overflow] [data-testid=model-error-switch]') === '换模型')}`,
  );
  log(`C4 限流：自动重试次数 ${ok(txt('[data-testid=case-ratelimit]').includes('已自动重试 2 次'))} · 入口「换模型并重试」 ${ok(txt('[data-testid=case-ratelimit] [data-testid=model-error-switch]') === '换模型并重试')}`);
  const old = txt('[data-testid=case-old]');
  log(`C5 旧记录（无 detail）兜底：标题 ${ok(old.includes('模型不可用'))} · 尾注停止原因无网关措辞 ${ok(old.includes('请求被模型服务拒绝') && !old.includes('网关'))}`);
  const mask = txt('[data-testid=case-mask]');
  log(`C6 点名参数与掩码：标题 ${ok(mask.includes('参数 thinking'))} · 密钥换掩码 ${ok(!mask.includes('abcdefghijklmnopqrstuvwx'))}`);

  q('[data-testid=case-auth] [data-testid=model-error-retry]')?.click();
  log(`C7 重试入口回调 ${ok(retryClicks === 1)}`);

  // 换模型并重试：下拉 → 选另一个模型 → 先切模型后续跑
  q('[data-testid=case-ratelimit] [data-testid=model-error-switch]')?.click();
  const menuReady = await until(() => Array.from(document.querySelectorAll('.ant-dropdown-menu-item')).some((el) => (el.textContent ?? '').includes('qwen3:8b')));
  const item = Array.from(document.querySelectorAll('.ant-dropdown-menu-item')).find((el) => (el.textContent ?? '').includes('qwen3:8b')) as HTMLElement | undefined;
  item?.click();
  const switched = await until(() => callsOf('agent_switch_model').length === 1 && callsOf('agent_resume').length === 1);
  const sw = callsOf('agent_switch_model')[0]?.args;
  log(`C8 换模型并重试：下拉含清单模型 ${ok(menuReady)} · 切到所选 ${ok(sw?.sessionId === 's1' && sw?.model === 'p:prov-b:qwen3:8b')}（args=${JSON.stringify(sw)}）· 随后续跑 ${ok(switched && callsOf('agent_resume')[0].args.sessionId === 's1')}`);
}

async function runProviderCard() {
  const FORM = '[data-testid=agent-my-prov-form]'; // 弹框第二步：某一家厂商的配置页
  const formEl = () => q(FORM);
  const formTxt = () => txt(FORM);
  const cardTxt = () => txt('[data-testid=agent-my-providers]');
  const roles = () =>
    Array.from(document.querySelectorAll('[data-testid=agent-prov-role]'))
      .map((el) => el.textContent ?? '')
      .join(' | ');

  // ---- G1 8013 卡「去配置」→ 定位到供应商卡 ----
  q('[data-testid=case-8013] [data-testid=model-error-settings]')?.click();
  const g1 = await until(() => g.__loc === '/agent/settings?focus=providers');
  const g1Card = await until(() => !!q('[data-testid=agent-my-providers]'));
  log(`G1 8013「去配置」：跳转带定位参数 ${ok(g1)}（${g.__loc}）· 供应商卡渲染 ${ok(g1Card)}`);

  // ---- U1 卡片列表：清单不回明文、密钥只显掩码、主/备标记、星标设主模型 ----
  await until(() => document.querySelectorAll('[data-testid=agent-my-providers] [data-testid^=agent-prov-card]').length === 2);
  const noKey = !/api_key|apiKey/.test(listServedPayload);
  await sleep(300);
  const onStar = q('[data-testid=agent-prov-default-star-on]');
  const onStarOk = onStar?.getAttribute('aria-label') === 'glm-5.3 是主模型';
  const starLabels = Array.from(document.querySelectorAll('[data-testid^="agent-prov-default-star"]')).map((b) => `${b.getAttribute('data-testid')}:${b.getAttribute('aria-label')}`);
  const rolesBefore = roles();
  const flashStar = Array.from(document.querySelectorAll('[data-testid=agent-prov-default-star]')).find(
    (b) => b.getAttribute('aria-label') === '把 glm-4.7-flash 设为主模型',
  ) as HTMLElement | undefined;
  flashStar?.click();
  const setOk = await until(() => callsOf('ai_provider_set_default').length === 1 && store.default_model === 'p:prov-a:glm-4.7-flash');
  const flipped = await until(() => q('[data-testid=agent-prov-default-star-on]')?.getAttribute('aria-label') === 'glm-4.7-flash 是主模型');
  const text1 = cardTxt();
  const setArgs = JSON.stringify(callsOf('ai_provider_set_default').map((c) => c.args));
  log(
    `U1 供应商卡片：清单载荷不含密钥字段 ${ok(noKey)} · 初始主模型 ${ok(onStarOk)} · 点星标设主模型 ${ok(setOk && callsOf('ai_provider_set_default')[0]?.args.model === 'p:prov-a:glm-4.7-flash')}（args=${setArgs}）· 界面翻转 ${ok(flipped)} · 密钥只显掩码 ${ok(text1.includes('sk-a…f9c2') && text1.includes('未设置（无鉴权）'))} · 主模型行 ${ok(text1.includes('主模型：'))} · 主/备标记 ${ok(rolesBefore === '主 | 备用 1')}（${rolesBefore}） · 接口习惯（存量记录回显自动、声明过的显示厂商） ${ok(text1.includes('接口习惯：自动') && text1.includes('接口习惯：Ollama'))} · 星标 ${starLabels.join(' | ')}`,
  );

  // ---- U1b 卡片套卡片：内层供应商卡的底色须与外层容器不同（12-08 走查：同为白底，每张卡不显眼）----
  const outerBg = getComputedStyle(q('[data-testid=agent-my-providers]')!).backgroundColor;
  const innerBgs = Array.from(document.querySelectorAll<HTMLElement>('[data-testid^=agent-prov-card]')).map(
    (el) => getComputedStyle(el).backgroundColor,
  );
  const insetOk = innerBgs.length > 0 && innerBgs.every((bg) => bg !== outerBg && bg !== 'rgba(0, 0, 0, 0)');
  log(`U1b 卡片套卡片：内层 ${innerBgs.length} 张卡的底色都不同于外层容器 ${ok(insetOk)}（外层 ${outerBg}；内层 ${[...new Set(innerBgs)].join(' / ')}）`);

  /** 在 antd Select 的下拉里按文字点一项。antd Select 靠 **mousedown** 展开（合成的
   *  click 不触发）；下拉渲染在 body 末尾的浮层里，首次展开后 DOM 常驻（收起时只是
   *  不可见），所以「是否展开」看 input 的 aria-expanded、选项只取当前可见的 */
  const pickOption = async (select: HTMLElement | null, text: string) => {
    select?.querySelector('.ant-select-selector')?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, view: window }));
    const expanded = () => select?.querySelector('input')?.getAttribute('aria-expanded') === 'true';
    const ready = await until(expanded);
    const visibleOptions = () => Array.from(document.querySelectorAll('.ant-select-dropdown .ant-select-item-option')).filter((el) => (el as HTMLElement).offsetParent !== null);
    const opt = visibleOptions().find((el) => (el.textContent ?? '').includes(text)) as HTMLElement | undefined;
    opt?.click();
    await sleep(150);
    return ready && opt !== undefined && !expanded();
  };
  /** 配置页里手填一个模型 ID（保存的前置条件） */
  const addManualModel = async (id: string) => {
    const manual = formEl()?.querySelector('input[placeholder^="手动输入模型 ID"]') as HTMLInputElement | null;
    if (manual) setInput(manual, id);
    await sleep(100);
    btnByText(formEl(), '添加')?.click();
    await sleep(100);
  };
  /** 右上角「新增供应商」→ 选厂商卡片 → 进配置页 */
  const openCreateWith = async (vendor: string) => {
    q('[data-testid=agent-my-prov-new]')?.click();
    const picker = await until(() => !!q('[data-testid=agent-my-prov-picker]'));
    q(`[data-testid=agent-my-prov-pick-${vendor}]`)?.click();
    // 「创建」在弹框底栏（不在配置页容器里）
    const inForm = await until(() => !!q('[data-testid=agent-my-prov-save]'));
    return picker && inForm;
  };
  const saveForm = async () => {
    const before = callsOf('ai_provider_save').length;
    q('[data-testid=agent-my-prov-save]')?.click();
    const saved = await until(() => callsOf('ai_provider_save').length === before + 1);
    const payload = callsOf('ai_provider_save').at(-1)?.args.provider as { baseUrl?: string; profile?: string; models?: Array<{ id: string }> } | undefined;
    const closed = await until(() => {
      const modal = document.querySelector('.ant-modal');
      return !modal || modal.className.includes('-leave');
    });
    return { saved, payload, closed };
  };

  // ---- U2 编辑（卡片「编辑」直接进配置页）：密钥占位提示掩码、测试连接用盘上密钥 ----
  btnByText(q('[data-testid=agent-my-providers]'), '编辑')?.click();
  const opened = await until(() => !!q(`${FORM} [data-testid=agent-my-prov-probe]`));
  await sleep(200);
  const ph = (formEl()?.querySelector('input[type=password]') as HTMLInputElement | null)?.placeholder ?? '';
  q(`${FORM} [data-testid=agent-my-prov-probe]`)?.click();
  const probed = await until(() => formTxt().includes('连接成功'));
  const probeArgs = callsOf('ai_provider_probe').at(-1)?.args;
  const tags = formEl()?.querySelectorAll('.ant-tag-checkable').length ?? 0;
  const habit = formTxt().includes('将按「智谱」的接口习惯处理');
  const presetNoSelect = q(`${FORM} [data-testid=agent-my-prov-profile]`) === null;
  const noBackWhenEditing = q(`${FORM} [data-testid=agent-my-prov-back]`) === null;
  log(
    `U2 编辑态：卡片「编辑」进配置页 ${ok(opened)} · 编辑时不出现「重选供应商」 ${ok(noBackWhenEditing)} · 密钥占位带掩码 ${ok(ph.includes('sk-a…f9c2') && ph.includes('不改则留空'))} · 测试连接用已存密钥 ${ok(probeArgs?.apiKey === null && probeArgs?.providerId === 'prov-a')} · 探测带预设的接口习惯 ${ok(probeArgs?.profile === 'zhipu')} · 拉到候选点选项 ${ok(tags === 2)} · 结果文案 ${ok(probed && formTxt().includes('连接成功（123ms · 上游 2 个模型）'))} · 结果显示识别出的习惯 ${ok(habit)} · 预设厂商不出接口习惯下拉 ${ok(presetNoSelect)}`,
  );

  // ---- U3 测试连接四态 ----
  const probeBtn = () => q(`${FORM} [data-testid=agent-my-prov-probe]`);
  probeMode = 'rejected';
  probeBtn()?.click();
  const r1 = await until(() => formTxt().includes('连接被拒：密钥无效或无权限'));
  const r1b = await until(() => formTxt().includes('检查 API Key 是否正确'));
  probeMode = 'unverifiable';
  probeBtn()?.click();
  const r2 = await until(() => formTxt().includes('无法验证连接') && formTxt().includes('这不等于密钥错误'));
  probeMode = 'bad_endpoint';
  probeBtn()?.click();
  const r3 = await until(() => formTxt().includes('接口地址不对'));
  q('[data-testid=agent-my-prov-adopt-url]')?.click();
  const r4 = await until(() => formEl()?.querySelector('input[value="https://example.invalid/v1"]') !== null);
  log(`U3 四态：被拒带类别与建议 ${ok(r1 && r1b)} · 无法验证 ${ok(r2)} · 地址不对 ${ok(r3)} · 一键改用建议地址 ${ok(r4)}`);

  // ---- U4 新增：选厂商卡片 → 配置页 → 手填模型后保存，载荷形态 ----
  const via4 = await openCreateWith('zhipu');
  const namePrefilled = (formEl()?.querySelector('input[placeholder="名称（随厂商自动填，可改）"]') as HTMLInputElement | null)?.value;
  await addManualModel('glm-5.3');
  const s4 = await saveForm();
  log(
    `U4 新增保存：选厂商卡片进配置页 ${ok(via4)} · 名称随厂商自动填 ${ok(namePrefilled === '智谱开放平台')} · 提交 ${ok(s4.saved)} · 保存后弹框关闭 ${ok(s4.closed)} · 载荷（camelCase、未填密钥不带 apiKey、选了预设带它的接口习惯） ${ok(JSON.stringify(s4.payload) === JSON.stringify({ name: '智谱开放平台', baseUrl: 'https://open.bigmodel.cn/api/paas/v4', models: [{ id: 'glm-5.3' }], profile: 'zhipu' }))}`,
  );

  // ---- U5 选厂商弹框：厂商卡片统一尺寸、带图标；自定义地址可选接口习惯并随保存落盘 ----
  q('[data-testid=agent-my-prov-new]')?.click();
  const picker = await until(() => document.querySelectorAll('[data-testid^=agent-my-prov-pick-]').length === 9);
  await sleep(200);
  const cards = Array.from(document.querySelectorAll('[data-testid^=agent-my-prov-pick-]')) as HTMLElement[];
  const sizes = new Set(cards.map((c) => {
    const r = c.getBoundingClientRect();
    return `${Math.round(r.width)}x${Math.round(r.height)}`;
  }));
  const withLogo = cards.filter((c) => ((c.querySelector('[data-testid=agent-prov-logo]') as HTMLElement | null)?.style.mask ?? '').includes('url(')).length;
  q('[data-testid=agent-my-prov-pick-custom]')?.click();
  // 点了卡片：选厂商页收起，进到这一家的配置页
  const via5 = await until(() => q('[data-testid=agent-my-prov-picker]') === null);
  const customForm = await until(() => !!q(`${FORM} [data-testid=agent-my-prov-profile]`) && !!q('[data-testid=agent-my-prov-save]'));
  const customDefault = txt(`${FORM} [data-testid=agent-my-prov-profile]`);
  const hasBack = !!q(`${FORM} [data-testid=agent-my-prov-back]`);
  const urlInput = () => formEl()?.querySelector('input[placeholder="https://…/v1"]') as HTMLInputElement | null;
  const customUrl = await until(() => urlInput() !== null);
  // 自定义没有预设名称：名称必填
  const nameInput = formEl()?.querySelector('input[placeholder^="名称（必填"]') as HTMLInputElement | null;
  setInput(nameInput as HTMLInputElement, '内网 vLLM');
  setInput(urlInput() as HTMLInputElement, 'http://10.0.0.8:8000/v1');
  await sleep(100);
  await addManualModel('qwen3-32b');
  const pickedVllm = await pickOption(q(`${FORM} [data-testid=agent-my-prov-profile]`), 'vLLM');
  const vllmShown = txt(`${FORM} [data-testid=agent-my-prov-profile]`).includes('vLLM');
  const s5 = await saveForm();
  const cardAfter5 = await until(() => cardTxt().includes('接口习惯：vLLM'));
  const role5 = Array.from(document.querySelectorAll('[data-testid=agent-my-providers] [data-testid^=agent-prov-card]')).find((c) => (c.textContent ?? '').includes('接口习惯：vLLM'))?.querySelector('[data-testid=agent-prov-role]')?.textContent;
  log(
    `U5 选厂商弹框：${cards.length} 张厂商卡片 ${ok(picker)} · 尺寸统一 ${ok(sizes.size === 1)}（${[...sizes].join(',')}）· 都带图标、其中 ${withLogo} 张是厂商图标 ${ok(cards.every((c) => c.querySelector('[data-testid=agent-prov-logo]') !== null) && withLogo === 8)} · 点卡片进配置页、可返回重选 ${ok(via5 && hasBack)} · 自定义地址出「接口习惯」下拉、默认自动 ${ok(customForm && customDefault.includes('自动（按地址识别）'))} · 地址输入框切到手填 ${ok(customUrl)} · 名称必填有提示 ${ok(nameInput !== null)} · 选 vLLM ${ok(pickedVllm && vllmShown)} · 随保存落盘 ${ok(s5.saved && s5.payload?.profile === 'vllm' && s5.payload?.baseUrl === 'http://10.0.0.8:8000/v1')}（profile=${JSON.stringify(s5.payload?.profile)}）· 卡片回显 ${ok(cardAfter5)} · 顺位 ${ok(role5 === '备用 3')}（${role5}）`,
  );

  // ---- U6 预设厂商改了地址：接口习惯回落自动（按改后的地址识别，不替用户猜） ----
  const via6 = await openCreateWith('zhipu');
  setInput(formEl()?.querySelector('input[placeholder="随厂商自动填，可改"]') as HTMLInputElement, 'https://example.invalid/v1');
  await sleep(100);
  await addManualModel('some-model');
  const s6 = await saveForm();
  log(
    `U6 预设厂商改了地址：接口习惯回落自动 ${ok(via6 && s6.saved && s6.payload?.profile === '' && s6.payload?.baseUrl === 'https://example.invalid/v1')}（profile=${JSON.stringify(s6.payload?.profile)}）`,
  );

  // ---- U7 切换主模型：点另一家卡片上的星标 → 那家成为主，其余按卡片顺序重排备用 ----
  const starB = Array.from(document.querySelectorAll('[data-testid=agent-prov-default-star]')).find(
    (b) => b.getAttribute('aria-label') === '把 qwen3:8b 设为主模型',
  ) as HTMLElement | undefined;
  starB?.click();
  const switched = await until(() => store.default_model === 'p:prov-b:qwen3:8b');
  await sleep(300);
  const rolesAfter = roles();
  const mainCard = txt('[data-testid=agent-prov-card-main]');
  log(
    `U7 切换主模型：设为主 ${ok(switched)} · 那家卡片标「主」 ${ok(mainCard.includes('本地 Ollama') && mainCard.includes('qwen3:8b'))} · 其余按顺序标备用 ${ok(rolesAfter === '备用 1 | 主 | 备用 2 | 备用 3 | 备用 4')}（${rolesAfter}）`,
  );
}

async function runGuides() {
  // ---- G2 清空清单 → 建会话页提示条 → 去配置 ----
  store = { providers: [], default_model: null };
  await useAgentStore.getState().loadProviders();
  g.__nav('/agent/new');
  const hint = await until(() => (txt('[data-testid=compose-setup-hint]') ?? '').includes('尚未配置模型供应商'));
  btnByText(q('[data-testid=compose-setup-hint]'), '去配置')?.click();
  const g2 = await until(() => g.__loc === '/agent/settings?focus=providers');
  const empty = await until(() => txt('[data-testid=agent-my-providers]').includes('尚未配置模型供应商'));
  log(`G2 建会话页：未配置提示条 ${ok(hint)} · 「去配置」跳转 ${ok(g2)} · 设置卡空态 ${ok(empty)}`);

  // 有供应商但没设默认
  store = { providers: [{ ...WIRE_PROVIDERS[1]! }], default_model: null };
  await useAgentStore.getState().loadProviders();
  g.__nav('/agent/new');
  await sleep(300);
  const noDefault = (txt('[data-testid=compose-setup-hint]') ?? '').includes('尚未设置默认模型');
  log(`G3 有供应商无默认：提示条区分文案 ${ok(noDefault)}`);
}

async function runStore() {
  // ---- S 仓库：直播事件与历史回放 ----
  store = { providers: WIRE_PROVIDERS.map((p) => ({ ...p })), default_model: 'p:prov-a:glm-5.3' };
  await useAgentStore.getState().loadProviders();
  const s1 = { id: 's1', title: '会话一', workspace: '', mode: 'auto-edit', status: 'idle', createdAt: 1, updatedAt: 1 };
  const s2 = { id: 's2', title: '会话二', workspace: '', mode: 'auto-edit', status: 'error', createdAt: 1, updatedAt: 2 };
  useAgentStore.setState({ sessions: [s1, s2], activeSessionId: 's1', streams: {}, historyLoadedBySession: { s1: true }, modelBySession: { s1: 'p:prov-a:glm-5.3' }, modelPref: 'p:prov-a:glm-5.3' } as never);
  const handle = (e: AgentEvent) => useAgentStore.getState().handleEvent(e);
  handle(
    normalizeEvent({
      type: 'error',
      session_id: 's1',
      code: 8011,
      message: 'x',
      fatal: false,
      turn: { reason: 'gateway_rejected', steps: 1, attempts: 0, resumable: true },
      detail: { reason: 'auth', http_status: 401, provider_id: 'prov-a', retryable: false },
    })!,
  );
  const e = useAgentStore.getState().streams.s1?.at(-1);
  log(`S1 直播错误事件：结构化详情进流 ${ok(e?.kind === 'error' && e.detail?.reason === 'auth' && e.detail.httpStatus === 401 && e.detail.providerId === 'prov-a')}`);
  // S5 续跑消隐（2026-12-20 报修「重试了错误卡还挂在那」）：resumeTurn 置 dismissed。
  // S5c 换模型同步会话模型（输入框 chip 数据源 modelBySession）：switchModelFor 落表
  useAgentStore.getState().resumeTurn('s1');
  const dismissed = (useAgentStore.getState().streams.s1 ?? []).find((it) => it.kind === 'error');
  log(`S5 续跑消隐：错误卡置已处置 ${ok(dismissed?.kind === 'error' && dismissed.dismissed === true)}`);
  await useAgentStore.getState().switchModelFor('s1', 'p:prov-b:qwen3:8b');
  const afterSwitch = useAgentStore.getState();
  log(`S5c 换模型同步：会话模型落表（输入框 chip 数据源） ${ok(afterSwitch.modelBySession.s1 === 'p:prov-b:qwen3:8b')} · 常用模型跟随 ${ok(afterSwitch.modelPref === 'p:prov-b:qwen3:8b')}`);
  // S5b 续跑失败（运行时拒 8002）：消隐不回滚，出「无法续跑」系统行兜底
  setFakeInvoke((cmd) => (cmd === 'agent_resume' ? Promise.reject(new Error('8002 上一回合已结束')) : undefined));
  const s1b = { id: 's1', title: '会话一', workspace: '', mode: 'auto-edit' as const, status: 'idle' as const, createdAt: 1, updatedAt: 1 };
  const s2b = { ...s2, mode: 'auto-edit' as const, status: 'error' as const };
  useAgentStore.setState({ sessions: [s1b, s2b], streams: { ...useAgentStore.getState().streams, s1: [{ kind: 'error', key: 'e-1', code: 8011, message: 'x', fatal: false, turn: { reason: 'gateway_rejected', steps: 1, attempts: 0, resumable: true }, detail: { reason: 'timeout' } }] } as never });
  useAgentStore.getState().resumeTurn('s1');
  await sleep(200);
  const s1stream = useAgentStore.getState().streams.s1 ?? [];
  log(`S5b 续跑被拒：卡已消隐 ${ok((s1stream.find((it) => it.kind === 'error') as { dismissed?: boolean } | undefined)?.dismissed === true)} · 出「无法续跑」提示 ${ok(s1stream.some((it) => it.kind === 'system' && it.text.includes('无法续跑')))}`);
  setFakeInvoke(null);
  handle({ type: 'compactionEvent', sessionId: 's1', phase: 'done', freedTokens: 1200, degraded: true, degradedReason: '密钥无效或无权限（HTTP 401）' });
  const c = useAgentStore.getState().streams.s1?.at(-1);
  handle({ type: 'modelSwitched', sessionId: 's1', reason: 'stale' });
  const m = useAgentStore.getState().streams.s1?.at(-1);
  const after = useAgentStore.getState();
  log(
    `S2 压缩退化原因透出 ${ok(c?.kind === 'system' && c.text.includes('摘要模型未响应：密钥无效'))} · S3 失效自愈提示 ${ok(m?.kind === 'system' && m.text.includes('已改用默认模型'))} · 会话模型回默认 ${ok(after.modelBySession.s1 === 'default')} · 常用模型不被自愈改写 ${ok(after.modelPref === 'p:prov-a:glm-5.3')}`,
  );

  historyFor.s2 = [
    {
      kind: 'error',
      code: 8011,
      message: 'y',
      fatal: false,
      turn: { reason: 'gateway_rejected', steps: 2, attempts: 1, resumable: true },
      detail: { reason: 'rate_limit', httpStatus: 429, upstreamCode: '1305', upstreamMessage: 'too many requests', provider: '智谱开放平台', providerId: 'prov-a', model: 'glm-5.3', host: 'open.bigmodel.cn', retryable: true, attempts: 1 },
    },
    { kind: 'compaction', freedTokens: 3000, degraded: true, degradedReason: '摘要模型超时' },
  ];
  await useAgentStore.getState().loadHistoryIfEmpty('s2');
  const h = useAgentStore.getState().streams.s2 ?? [];
  log(
    `S4 历史回放：camelCase 详情 ${ok(h[0]?.kind === 'error' && h[0].detail?.upstreamCode === '1305' && h[0].detail?.httpStatus === 429)} · 压缩退化原因 ${ok(h[1]?.kind === 'system' && h[1].text.includes('摘要模型超时'))}`,
  );
}

async function all() {
  try {
    await runAll();
    await runProviderCard();
    await runGuides();
    await runStore();
  } catch (err) {
    log(`EX 夹具异常：${err instanceof Error ? err.stack ?? err.message : String(err)}`);
  }
  log(`E  运行期错误：${(g.__errs as string[] | undefined)?.length === 0 ? '无 ✅' : ((g.__errs as string[]) ?? []).join(' | ')}`);
  log('DONE');
}

function AutoRun() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void sleep(500).then(all);
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', ...(cssVarsFrom('light') as React.CSSProperties) }} data-theme="light">
        <MemoryRouter initialEntries={['/']}>
          <NavControl />
          <Routes>
            <Route path="/" element={<CardsView />} />
            <Route path="/agent/settings" element={<AgentSettingsPage />} />
            <Route path="/agent/new" element={<AgentComposeView workspace="" pluginCommands={[]} />} />
          </Routes>
        </MemoryRouter>
      </div>
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<AutoRun />);
