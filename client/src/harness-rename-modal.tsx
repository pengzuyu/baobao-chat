/**
 * 走查夹具（2026-12-24 管理端改名弹窗）：挂**真实** OrgDirectoryPage，window.fetch 换桩
 * （树/用户表/通讯录/工号建议/公开配置）。点用户行「改名」开弹窗，验证：
 *   M1 弹窗出「新工号」「新邮箱」两行只读预览（此前只有一行灰字、邮箱不显示）
 *   M2 打开即按现名预填：工号=现名默认读音（曾毅→zengyi）、邮箱=工号@corp.io
 *   M3 多音字出行；选 ceng → 工号/邮箱两行同步变 cengyi / cengyi@corp.io
 *   M4 两行均 disabled（只读，不可手填——「用户只能选」口径）
 *   M5 保存请求体带 readings=[1,0]
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
    __rm: { patchBody: () => unknown; lastExclude?: string };
  }
}
import { useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { installFakeTauri } from './harness-fake-tauri';

installFakeTauri();

import { OrgDirectoryPage } from './features/admin/pages/OrgDirectoryPage';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable no-console
  console.log(s);
};
window.__errs = [];
window.onerror = (e) => {
  window.__errs.push(String(e));
  return false;
};
window.__rm = { patchBody: () => patchBody };

let patchBody: unknown = null;
const json = (data: unknown) =>
  new Response(JSON.stringify({ code: 0, data }), { status: 200, headers: { 'Content-Type': 'application/json' } });

const realFetch = window.fetch.bind(window);
window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const method = (init?.method ?? 'GET').toUpperCase();
  if (url.includes('/config/public')) return json({ mail_domain: 'corp.io' });
  if (url.includes('/admin/org/tree')) return json({ items: [{ id: '1', name: '总公司', sort: 0, path: '/1/', children: [] }] });
  if (url.includes('/org/users')) {
    return json({ items: [{ uid: 'u-zeng', employee_no: 'zengyi', display_name: '曾毅', org_path: '总公司', dept_id: '1' }], next_cursor: '' });
  }
  if (url.includes('/admin/users/empno-suggest')) {
    const u = new URL(url, location.href);
    const r0 = u.searchParams.get('readings');
    const excl = u.searchParams.get('exclude');
    // 模拟服务端：曾毅 默认 zengyi（重名占位 zengyi02）；改名本人（exclude=u-zeng）占用自己的
    // 旧工号 zengyi → 保号 zengyi（预览=落库值，2026-12-24 报修口径）
    // exclude=本人且选了 ceng（r0=1）也按所选拼回 cengyi——读音选择优先于保号
    const empno = r0 === '1' ? 'cengyi' : excl === 'u-zeng' ? 'zengyi' : 'zengyi02';
    (window.__rm as { lastExclude?: string }).lastExclude = excl ?? undefined;
    return json({
      empno,
      chars: [
        { char: '曾', readings: ['zeng', 'ceng'], picked: 0 },
        { char: '毅', readings: ['yi'], picked: 0 },
      ],
    });
  }
  if (url.includes('/admin/users/u-zeng') && method === 'PATCH') {
    patchBody = init?.body ? JSON.parse(String(init.body)) : null;
    return json({ id: 'u-zeng', employee_no: 'cengyi', display_name: '曾毅', email: 'cengyi@corp.io', status: 1, scopes: [], roles: [] });
  }
  if (url.includes('/admin/users')) {
    return json({ items: [{ id: 'u-zeng', employee_no: 'zengyi', display_name: '曾毅', email: 'zengyi@corp.io', status: 1, scopes: [], roles: [] }], has_more: false, next_cursor: '' });
  }
  if (url.includes('/admin/roles')) return json({ items: [] });
  if (url.includes('/admin/perm-points')) return json({ version: 1, domains: [] });
  return realFetch(input, init);
};

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const $ = (sel: string) => document.querySelector(sel) as HTMLElement | null;
const all = (sel: string) => Array.from(document.querySelectorAll(sel)) as HTMLElement[];
const click = (el: HTMLElement) => el.dispatchEvent(new MouseEvent('click', { bubbles: true }));
const mousedown = (el: HTMLElement) => el.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
const modal = () => $('[data-testid="rename-user-modal"]');
const m = (sel: string) => modal()?.querySelector(sel) as HTMLInputElement | null;

function Harness() {
  useEffect(() => {
    void (async () => {
      await sleep(500);
      const btn = $('[data-testid="user-rename-btn"]');
      if (!btn) {
        log('❌ M0 用户行「改名」按钮未找到');
        document.title = 'DONE';
        return;
      }
      click(btn);
      await sleep(900); // 弹窗开 + 现名预填 → 防抖取工号预览

      const emp = m('[data-testid="rename-user-empno-preview"]');
      const mail = m('[data-testid="rename-user-email-preview"]');
      const picker = modal()?.querySelector('[data-testid="reading-picker"]');
      log(`${emp && mail ? '✅' : '❌'} M1 弹窗出「新工号」「新邮箱」两行: emp=${!!emp} mail=${!!mail}`);
      log(`${emp?.value === 'zengyi' && mail?.value === 'zengyi@corp.io' ? '✅' : '❌'} M2 打开即预填（本人占旧工号应保号 zengyi 非 zengyi02）: emp="${emp?.value}" mail="${mail?.value}"`);
      log(`${(window.__rm as { lastExclude?: string }).lastExclude === 'u-zeng' ? '✅' : '❌'} M2b 预览请求带 exclude=本人 uid: exclude=${(window.__rm as { lastExclude?: string }).lastExclude}`);
      log(`${picker ? '✅' : '❌'} M3a 多音字出读音行: picker=${!!picker}`);
      log(`${emp?.disabled && mail?.disabled ? '✅' : '❌'} M4 两行只读: emp.disabled=${emp?.disabled} mail.disabled=${mail?.disabled}`);

      // 选 ceng → 两行同步
      const sel = modal()?.querySelector('.ant-select-selector') as HTMLElement | null;
      if (sel) {
        mousedown(sel);
        await sleep(300);
        const opt = all('.ant-select-item-option').find((o) => o.textContent?.includes('ceng'));
        if (opt) {
          click(opt);
          await sleep(900);
          const emp2 = m('[data-testid="rename-user-empno-preview"]');
          const mail2 = m('[data-testid="rename-user-email-preview"]');
          log(`${emp2?.value === 'cengyi' && mail2?.value === 'cengyi@corp.io' ? '✅' : '❌'} M3b 选 ceng → 工号/邮箱同步: emp="${emp2?.value}" mail="${mail2?.value}"`);
        } else {
          log('❌ M3b 候选 ceng 项未找到');
        }
      }

      // 保存 → PATCH body 带 readings（姓名未变则按钮 disabled——先改名再保存）
      const nameInput = m('[data-testid="rename-user-name"]');
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(nameInput, '曾毅二');
      nameInput!.dispatchEvent(new Event('input', { bubbles: true }));
      await sleep(900);
      // 改名会作废读音选择——重新选 ceng
      const sel2 = modal()?.querySelector('.ant-select-selector') as HTMLElement | null;
      mousedown(sel2!);
      await sleep(300);
      const opt2 = all('.ant-select-item-option').find((o) => o.textContent?.includes('ceng'));
      click(opt2!);
      await sleep(900);
      const save = m('[data-testid="rename-user-submit"]');
      click(save!);
      await sleep(600);
      const body = window.__rm.patchBody() as { readings?: number[]; display_name?: string } | null;
      log(`${body?.readings?.[0] === 1 && body?.display_name === '曾毅二' ? '✅' : '❌'} M5 保存请求体带 readings: ${JSON.stringify(body?.readings)} name=${body?.display_name}`);

      log(window.__errs.length ? `❌ ERRS ${JSON.stringify(window.__errs)}` : '✅ NO-ERRORS');
      document.title = 'DONE';
    })();
  }, []);
  return null;
}

const qc = new QueryClient();
createRoot(document.getElementById('root')!).render(
  <QueryClientProvider client={qc}>
    <ConfigProvider theme={antdThemeFrom('light')}>
      <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
        <div id="stage" style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
          <OrgDirectoryPage />
        </div>
        <Harness />
      </div>
    </ConfigProvider>
  </QueryClientProvider>,
);
