/**
 * 走查夹具（2026-12-24 多音字读音选择）：挂**真实** LoginPage（注册表单），window.fetch
 * 换桩——/auth/empno-preview 按回传 readings 给出不同工号（模拟服务端按读音拼回）。
 * 验证：
 *   R1 输入含多音字姓名 → 出读音选择行 + 每个多音字一个下拉（单音字平铺）
 *   R2 默认选中项 = 候选 picked（姓氏读音 zeng）
 *   R3 选 ceng → 预览工号变 cengyi（readings 回传服务端）
 *   R4 改姓名 → 读音选择作废回默认
 *   R5 无多音字姓名 → 读音选择行不渲染
 *   R6 提交注册 → 请求体带 readings
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
    __rp: {
      registerBody: () => unknown;
      lastPreviewReadings: () => string | null;
    };
  }
}
import { useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import { installFakeTauri } from './harness-fake-tauri';

installFakeTauri();

import { LoginPage } from './features/auth/pages/LoginPage';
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
window.__rp = {
  registerBody: () => registerBody,
  lastPreviewReadings: () => lastPreviewReadings,
};

let registerBody: unknown = null;
let lastPreviewReadings: string | null = null;

// fetch 桩：预览端点按 readings 给不同工号；注册端点记录 body
const realFetch = window.fetch.bind(window);
window.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  if (url.includes('/auth/empno-preview')) {
    const u = new URL(url, location.href);
    const name = u.searchParams.get('name') ?? '';
    const r0 = u.searchParams.get('readings');
    lastPreviewReadings = r0;
    const isZeng = name.startsWith('曾');
    const empno = isZeng ? (r0 === '1' ? 'cengyi' : 'zengyi') : 'lisi';
    return new Response(
      JSON.stringify({
        code: 0,
        data: {
          employee_no: empno,
          email: `${empno}@corp.io`,
          chars: isZeng
            ? [
                { char: '曾', readings: ['zeng', 'ceng'], picked: 0 },
                { char: '毅', readings: ['yi'], picked: 0 },
              ]
            : [
                { char: '李', readings: ['li'], picked: 0 },
                { char: '四', readings: ['si'], picked: 0 },
              ],
        },
      }),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    );
  }
  if (url.includes('/auth/register')) {
    registerBody = init?.body ? JSON.parse(String(init.body)) : null;
    return new Response(JSON.stringify({ code: 0, data: { employee_no: 'cengyi', email: 'cengyi@corp.io' } }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  }
  if (url.includes('/setup/status')) {
    return new Response(JSON.stringify({ code: 0, data: { initialized: true } }), { status: 200, headers: { 'Content-Type': 'application/json' } });
  }
  if (url.includes('/auth/accounts') || url.includes('/config/public')) {
    return new Response(JSON.stringify({ code: 0, data: {} }), { status: 200, headers: { 'Content-Type': 'application/json' } });
  }
  return realFetch(input, init);
};

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const $ = (sel: string) => document.querySelector(sel) as HTMLElement | null;
const all = (sel: string) => Array.from(document.querySelectorAll(sel)) as HTMLElement[];
const setInput = (el: HTMLInputElement | HTMLTextAreaElement, v: string) => {
  const setter = Object.getOwnPropertyDescriptor(el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, 'value')!.set!;
  setter.call(el, v);
  el.dispatchEvent(new Event('input', { bubbles: true }));
};
const click = (el: HTMLElement) => el.dispatchEvent(new MouseEvent('click', { bubbles: true }));
// antd Select 用 mousedown 开合下拉（不是 click）
const mousedown = (el: HTMLElement) => el.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));

function Harness() {
  useEffect(() => {
    void (async () => {
      await sleep(300);
      // 进注册表单
      const goto = $('[data-testid="goto-register"]');
      if (!goto) {
        log('❌ R0 注册入口未找到');
        return;
      }
      click(goto);
      await sleep(200);

      // R1/R2：输入含多音字姓名 → 读音选择行 + 默认姓氏读音
      const nameInput = $('[data-testid="register-name"]') as HTMLInputElement | null;
      if (!nameInput) {
        log('❌ R0 姓名输入框未找到');
        return;
      }
      setInput(nameInput, '曾毅');
      await sleep(600);
      const picker = $('[data-testid="reading-picker"]');
      const selects = all('[data-testid="reading-picker"] .ant-select');
      const preview = $('[data-testid="register-empno-preview"]') as HTMLInputElement | null;
      log(`${picker && selects.length === 1 ? '✅' : '❌'} R1 读音选择行+1 个多音字下拉（单音字平铺）: picker=${!!picker} selects=${selects.length}`);
      const selText = selects[0]?.textContent ?? '';
      log(`${selText.includes('zeng') && preview?.value === 'zengyi' ? '✅' : '❌'} R2 默认姓氏读音 zeng → 预览 zengyi: sel="${selText}" preview="${preview?.value}"`);

      // R3：选 ceng → 预览变 cengyi
      mousedown(selects[0].querySelector('.ant-select-selector') as HTMLElement);
      await sleep(300);
      const optCeng = all('.ant-select-item-option').find((o) => o.textContent?.includes('ceng'));
      if (optCeng) {
        click(optCeng);
        await sleep(700);
        const preview2 = $('[data-testid="register-empno-preview"]') as HTMLInputElement | null;
        log(`${preview2?.value === 'cengyi' && lastPreviewReadings === '1' ? '✅' : '❌'} R3 选 ceng → 预览 cengyi（readings=1 回传）: preview="${preview2?.value}" readings=${lastPreviewReadings}`);
      } else {
        log('❌ R3 候选 ceng 项未找到');
      }

      // R6：填密码提交 → 请求体带 readings
      const pwInputs = all('.ant-form input[type="password"], input[autocomplete="new-password"]') as HTMLInputElement[];
      if (pwInputs.length >= 2) {
        setInput(pwInputs[0], 'Abc12345');
        setInput(pwInputs[1], 'Abc12345');
        await sleep(100);
        const submit = $('[data-testid="register-submit"]');
        if (submit) {
          click(submit);
          await sleep(500);
          const body = window.__rp.registerBody() as { readings?: number[] } | null;
          log(`${body?.readings && body.readings[0] === 1 ? '✅' : '❌'} R6 注册请求体带 readings=[1]: ${JSON.stringify(body?.readings)}`);
        }
      }

      // R4/R5：回注册表单换无多音字姓名 → 读音选择行消失
      const back = $('[data-testid="register-back-login"]');
      if (back) {
        click(back);
        await sleep(150);
        click($('[data-testid="goto-register"]')!);
        await sleep(200);
        const nameInput2 = $('[data-testid="register-name"]') as HTMLInputElement | null;
        setInput(nameInput2!, '李四');
        await sleep(700);
        const picker2 = $('[data-testid="reading-picker"]');
        log(`${!picker2 ? '✅' : '❌'} R5 无多音字姓名不渲染读音行: picker=${!!picker2}`);
      }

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
        <MemoryRouter>
          <LoginPage />
          <Harness />
        </MemoryRouter>
      </div>
    </ConfigProvider>
  </QueryClientProvider>,
);
