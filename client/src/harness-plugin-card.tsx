/**
 * 走查夹具（2026-12-15，插件卡片排版规范化）：挂**真实** PluginPage + fetch 桩 + 假 IPC，
 * 五张卡片的内容长短刻意拉满（超长描述 / 空描述、七类徽标 vs 零徽标、必填缺项长串 vs
 * 无配置声明、「更新」钮加身），卡片的尺寸与内部行位必须对得上：
 *   C1 卡片同宽同高（宽 320、高定值）——改前高矮不一
 *   C2 操作钮行底部对齐（并排卡片的按钮纵向位置一致；改前跟内容长短走）
 *   C3 描述块高度一致，且长描述被三行裁掉（scrollHeight > clientHeight，title 带全文）
 *   C4 配置状态槽高度一致（无配置声明也占位、长缺项串只占两行）
 *   C5 按钮不越出卡片右/下边界，操作钮行不换行
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    /** 错误收集（harness-plugin-card.html 里 window.onerror 挂入） */
    __errs: string[];
  }
}
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { installFakeTauri, setFakeInvoke } from './harness-fake-tauri';

installFakeTauri();

import { PluginPage } from './features/eco/pages/PluginPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import type { LocalPlugin, PluginEntry, PluginManifest } from './features/eco/api/plugins';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable no-console
  console.log(s);
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const ok = (c: boolean) => (c ? '✅' : '❌');
const until = async (cond: () => boolean, ms = 8000) => {
  const t0 = Date.now();
  while (!cond()) {
    if (Date.now() - t0 > ms) return false;
    await sleep(40);
  }
  return true;
};

/* ── 夹具数据：描述/徽标/配置五项长短拉满 ── */
const LONG_DESC =
  'GitLab 事件助手：定时巡检关注项目变化与我的待办并逐项开工；MR 详情/变更/流水线/作业日志查询，' +
  '加评论、创建、更新、审批、合并与流水线重试/取消/触发，写操作需 api 令牌、调用前确认；' +
  '附安装配置与定时任务引导技能。这段话故意再长一些，用来把卡片描述顶过三行，' +
  '确认省略号真的出现、卡片高度不受影响——而不是整块把卡片撑高。';

const manifest = (over: Partial<PluginManifest>): PluginManifest => ({
  name: 'x',
  version: '1.0.0',
  description: '',
  components: { skills: 0, mcpServers: 0, commands: 0, agents: 0, hooks: false },
  usesIdentity: false,
  ...over,
});

const entry = (over: Partial<PluginEntry> & { plugin_id: string }): PluginEntry => ({
  id: over.plugin_id,
  name: over.plugin_id,
  description: '',
  category: 'other',
  policy: 3,
  status: 'published',
  current_version: '0.1.3',
  installs: 0,
  updated_at: 0,
  created_at: 0,
  installed: true,
  version: '0.1.3',
  has_update: false,
  ...over,
});

const ENTRIES: PluginEntry[] = [
  // 超长描述 + 七类徽标 + 必填缺项长串（原报障里最乱的那张）
  entry({
    plugin_id: 'g-long-desc',
    name: 'GitLab 事件助手',
    description: LONG_DESC,
    manifest: manifest({
      name: 'GitLab 事件助手',
      components: { mcpServers: 1, skills: 4, commands: 4, agents: 1, hooks: true, ui: 2 },
      configKeys: ['gitlab_url', 'gitlab_token', 'gitlab_group', 'gitlab_project'],
      configSecrets: ['gitlab_token', 'gitlab_webhook_secret'],
    }),
    installs: 12,
  }),
  // 中等描述 + 三项徽标 + 「配置 0/8 · 待填」
  entry({
    plugin_id: 't-mid',
    name: 'TAPD 工作助手',
    description: 'TAPD 工作助手：查我的待办与负责的需求/缺陷/任务、迭代进度、条目详情与评论工时。',
    manifest: manifest({
      name: 'TAPD 工作助手',
      components: { mcpServers: 1, skills: 4, commands: 4, agents: 0, hooks: false },
      configKeys: ['tapd_workspace_id'],
    }),
    installs: 3,
  }),
  // 无配置声明（卡片少一整行）+ 长 id
  entry({
    plugin_id: 'p-no-config-with-a-long-plugin-id',
    name: '代码仓检索',
    description: '代码仓检索：基于 phebs 的公司代码库检索工具，从代码层面定位问题。',
    manifest: manifest({
      name: '代码仓检索',
      components: { mcpServers: 1, skills: 1, commands: 3, agents: 0, hooks: false },
      usesIdentity: true,
    }),
    installs: 7,
  }),
  // 空描述 + 零徽标（最瘦的一张）
  entry({ plugin_id: 'c-empty', name: '代码记录', manifest: manifest({ name: '代码记录', components: { skills: 2, mcpServers: 0, commands: 0, agents: 0, hooks: true } }) }),
  // 「更新」钮加身 + 三行缺项串
  entry({
    plugin_id: 'u-update',
    name: '事件订阅',
    description: '事件订阅：把内网 webhook 收进收件箱并按时段分派给 Agent。',
    has_update: true,
    current_version: '0.2.0',
    version: '0.1.0',
    manifest: manifest({ name: '事件订阅', components: { mcpServers: 1, skills: 1, commands: 0, agents: 0, hooks: false }, configKeys: ['inbox_dir', 'rule_file', 'secret'] }),
  }),
  // 状态标签最多的一张（个人 + 自用 + 身份 + 本地目录 + 政策）：标签行只占一行
  entry({
    plugin_id: 'm-many-tags',
    name: '本地调试助手（一个偏长的插件名用来验省略）',
    description: '本地目录加载的调试插件。',
    owner_user_id: 1,
    status: 'draft',
    policy: 2,
    devSource: '/Users/x/dev/m-many-tags',
    manifest: manifest({
      name: '本地调试助手',
      components: { mcpServers: 2, skills: 1, commands: 0, agents: 0, hooks: false },
      usesIdentity: true,
    }),
  }),
];

const LOCALS: LocalPlugin[] = [
  {
    pluginId: 'g-long-desc',
    enabled: false,
    activeVersion: '0.1.3',
    versions: ['0.1.3'],
    manifest: manifest({ name: 'GitLab 事件助手' }),
    configTotal: 6,
    configSet: 0,
    configRequired: [
      'gitlab_url',
      'gitlab_token',
      'gitlab_group',
      'gitlab_project',
      'gitlab_webhook_secret',
      'gitlab_verify_ssl',
    ],
    configMissing: [
      'gitlab_url',
      'gitlab_token',
      'gitlab_group',
      'gitlab_project',
      'gitlab_webhook_secret',
      'gitlab_verify_ssl',
    ],
    configDecls: [
      { key: 'gitlab_url', label: 'GitLab 地址', required: true },
      { key: 'gitlab_token', label: 'GitLab 访问令牌', type: 'secret', required: true },
      { key: 'gitlab_group', label: 'GitLab 群组路径', required: true },
      { key: 'gitlab_project', label: 'GitLab 项目路径', required: true },
      { key: 'gitlab_webhook_secret', label: 'GitLab Webhook 密钥', type: 'secret', required: true },
      { key: 'gitlab_verify_ssl', label: 'GitLab 证书校验', required: true },
    ],
    activationState: 'config_missing',
  },
  {
    pluginId: 't-mid',
    enabled: true,
    activeVersion: '0.1.3',
    versions: ['0.1.3'],
    manifest: manifest({ name: 'TAPD 工作助手' }),
    configTotal: 8,
    configSet: 0,
    activationState: 'ready',
  },
  {
    pluginId: 'p-no-config-with-a-long-plugin-id',
    enabled: true,
    activeVersion: '0.3.0',
    versions: ['0.3.0'],
    manifest: manifest({ name: '代码仓检索' }),
    activationState: 'ready',
  },
  {
    pluginId: 'c-empty',
    enabled: true,
    activeVersion: '0.1.3',
    versions: ['0.1.3'],
    manifest: manifest({ name: '代码记录' }),
    activationState: 'ready',
  },
  {
    pluginId: 'm-many-tags',
    enabled: true,
    activeVersion: 'dev',
    versions: ['dev'],
    devSource: '/Users/x/dev/m-many-tags',
    manifest: manifest({ name: '本地调试助手' }),
    activationState: 'ready',
  },
  {
    pluginId: 'u-update',
    enabled: false,
    activeVersion: '0.1.0',
    versions: ['0.1.0'],
    manifest: manifest({ name: '事件订阅' }),
    configTotal: 3,
    configSet: 1,
    configRequired: ['inbox_dir', 'rule_file'],
    configMissing: ['inbox_dir', 'rule_file'],
    configDecls: [
      { key: 'inbox_dir', label: '收件箱目录', required: true },
      { key: 'rule_file', label: '规则文件路径', required: true },
    ],
    activationState: 'config_missing',
  },
];

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });
window.fetch = (async (input: RequestInfo | URL) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const u = new URL(url, window.location.href);
  if (u.pathname.endsWith('/eco/plugins/catalog')) return envelope({ items: ENTRIES.map((m) => ({ ...m })) });
  if (u.pathname.endsWith('/eco/plugins/mine')) return envelope({ items: ENTRIES.map((m) => ({ ...m })) });
  if (u.pathname.endsWith('/eco/plugins/nav-policy')) return envelope({});
  if (u.pathname.endsWith('/notifications/unread_count')) return envelope({ count: 0 });
  return envelope({});
}) as typeof window.fetch;

setFakeInvoke((cmd) => {
  if (cmd === 'plugin_list_local') return LOCALS;
  throw new Error(`夹具未配置命令: ${cmd}`);
});

/* ── DOM 探针 ── */
const cards = () => [...document.querySelectorAll('[data-testid^="bbc-plugin-card-"]')] as HTMLElement[];
/** 卡片体直接子节点：0 标题 / 1 状态标签行 / 2 元信息 / 3 描述 / 4 徽标行 / 5 配置状态槽 / 6 操作钮行 */
const kids = (card: HTMLElement) => [...(card.querySelector('.ant-card-body')?.children ?? [])] as HTMLElement[];
const rect = (el: Element) => el.getBoundingClientRect();
const same = (vals: number[]) => vals.length > 0 && vals.every((v) => Math.abs(v - vals[0]) <= 0.5);
const brief = (vals: number[]) => vals.map((v) => v.toFixed(1)).join('/');

function App() {
  const ran = useRef(false);
  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    void (async () => {
      await until(() => cards().length === ENTRIES.length);
      await sleep(400); // 等字体/异步 react-query 落定
      const cs = cards();
      log(`—— 卡片排版断言（${cs.length} 张） ——`);

      // C1 同宽同高
      const wid = cs.map((c) => rect(c).width);
      const hei = cs.map((c) => rect(c).height);
      log(`${ok(same(wid) && same(hei))} C1 卡片同宽同高: 宽[${brief(wid)}] 高[${brief(hei)}]`);

      // C2 操作钮行底部对齐（多行网格下要按相对卡片底边算）
      const rows = cs.map((c) => kids(c).at(-1)!);
      log(
        `${ok(rows.every((r) => !!r.querySelector('button')))} C2a 每张卡片末行都是操作钮行: ${rows
          .map((r) => r.querySelectorAll('button').length)
          .join('/')}`,
      );
      const gaps = cs.map((c, i) => rect(c).bottom - rect(rows[i]).bottom);
      log(`${ok(same(gaps))} C2b 操作钮行贴底距离一致: [${brief(gaps)}]`);

      // C3 描述块同高且长描述被裁
      const descs = cs.map((c) => kids(c)[3]);
      const dh = descs.map((d) => rect(d).height);
      log(`${ok(same(dh) && dh[0] > 0)} C3a 描述块高度一致: [${brief(dh)}]`);
      const long = descs[0];
      const clamp = getComputedStyle(long).webkitLineClamp;
      log(
        `${ok(clamp === '3' && long.scrollHeight > long.clientHeight + 1)} ` +
          `C3b 长描述定三行裁掉（不撑高卡片）: lineClamp=${clamp} scrollHeight=${long.scrollHeight} clientHeight=${long.clientHeight}`,
      );

      // C4 配置状态槽同高（无配置声明那张也占位）
      const slots = cs.map((c) => kids(c)[5]);
      const sh = slots.map((s) => rect(s).height);
      log(`${ok(same(sh) && sh[0] > 0)} C4a 配置状态槽高度一致（无声明也占位）: [${brief(sh)}]`);
      const longSlot = slots[0];
      log(
        `${ok(getComputedStyle(longSlot).webkitLineClamp === '2' && longSlot.scrollHeight > longSlot.clientHeight + 1)} ` +
          `C4b 长缺项串只占两行（超出裁掉）: lineClamp=${getComputedStyle(longSlot).webkitLineClamp} ` +
          `scrollHeight=${longSlot.scrollHeight} clientHeight=${longSlot.clientHeight}`,
      );

      // C5 按钮不越界、不换行
      const overflow: string[] = [];
      let wrapped = '';
      cs.forEach((c, i) => {
        const cr = rect(c);
        for (const b of [...c.querySelectorAll('button')]) {
          const br = rect(b);
          const label = (b.textContent ?? '').trim() || '钮';
          if (br.right > cr.right - 4) overflow.push(`#${i}「${label}」超出右边 ${(br.right - cr.right).toFixed(1)}px`);
          if (br.bottom > cr.bottom - 4) overflow.push(`#${i}「${label}」超出底边 ${(br.bottom - cr.bottom).toFixed(1)}px`);
        }
        const tops = [...rows[i].querySelectorAll('button')].map((b) => rect(b).top);
        if (tops.length > 1 && !same(tops)) wrapped = `第 ${i} 张卡片按钮换行了`;
      });
      log(`${ok(overflow.length === 0)} C5a 按钮不越出卡片边界: ${overflow.length ? overflow.join(' / ') : '无越界'}`);
      log(`${ok(!wrapped)} C5b 操作钮单行不换行: ${wrapped || '全部单行'}`);

      const errs = (window as unknown as { __errs: string[] }).__errs;
      log(errs.length ? `❌ 运行期报错 ${errs.length} 条: ${errs[0]}` : '✅ 运行期零报错');
      document.title = 'DONE';
    })();
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div
        style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light', 'blue') as React.CSSProperties) }}
        data-theme="light"
      >
        <div className="scene-bar">
          <span>插件卡片排版走查 · 上：插件页（同宽同高 / 操作钮对齐 / 描述与配置状态定行）</span>
        </div>
        <div id="stage" style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
          <PluginPage />
        </div>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
const root = createRoot(document.getElementById('root')!);
root.render(
  <QueryClientProvider client={queryClient}>
    <MemoryRouter initialEntries={['/agent/plugins']}>
      <App />
    </MemoryRouter>
  </QueryClientProvider>,
);
