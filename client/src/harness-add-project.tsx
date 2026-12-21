/**
 * 走查夹具（2026-12-28 添加项目弹窗）：挂**真实** AddProjectModal + 假 Tauri IPC
 * （git_clone_start 回执后按 __ap.mode 发 git://clone-* 事件；plugin:dialog|open 回 __ap.dialogResult）。
 *   S1 pick 视图两张来源卡片
 *   S2 点 Git 卡片 → 表单；输入地址自动填目录名 + 「将克隆到」拼路径
 *   S3 未选保存位置 → 提交先弹目录选择；取消→留在表单；选了→git_clone_start 参数 camelCase →
 *      进度视图出「正在接收对象」+68% → done 事件 → onCloned(path) + 保存位置记住
 *   S4 再开 → 保存位置已预填不再弹选择 → failed(already_repo) → 错误态出「直接打开已有项目」→ onOpenExisting(path)
 *   S5 start 直接拒（dir_name）→ 字段下方出错误
 * 断言写进 #log（✅/❌）。
 */
declare global {
  interface Window {
    __errs: string[];
    __ap: {
      open: () => void;
      mode: 'done' | 'failed' | 'reject-start';
      dialogResult: string | null;
      cloned: string[];
      existing: string[];
    };
  }
}
import { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { emit, setFakeInvoke, callsOf } from './harness-fake-tauri';

import { AddProjectModal } from './features/agent/components/AddProjectModal';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import './styles/tokens.css';
import './styles/global.css';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  console.log(s);
};

window.__errs = [];
window.__ap = { open: () => undefined, mode: 'done', dialogResult: null, cloned: [], existing: [] };
window.onerror = (e) => {
  window.__errs.push(String(e));
  return false;
};
const origError = console.error.bind(console);
console.error = (...a: unknown[]) => {
  window.__errs.push('console.error: ' + a.map((x) => (x instanceof Error ? x.message : String(x))).join(' ').slice(0, 300));
  origError(...a);
};

setFakeInvoke((cmd, args) => {
  if (cmd === 'plugin:dialog|open') return window.__ap.dialogResult;
  if (cmd === 'git_clone_cancel') return null;
  if (cmd === 'git_clone_start') {
    if (window.__ap.mode === 'reject-start') {
      return Promise.reject({ code: 'dir_name', message: '目录名不能包含路径分隔符' });
    }
    const id = String(args.id);
    const path = `${args.parentDir}/${args.dirName}`;
    void sleep(60).then(() =>
      emit('git://clone-progress', {
        id,
        progress: { phase: 'receive', percent: 68, received: 12436, total: 18288, bytes: '36.80 MiB', speed: '8.20 MiB/s' },
      }),
    );
    void sleep(120).then(() => emit('git://clone-log', { id, line: 'remote: Counting objects: 100% (18288/18288), done.' }));
    void sleep(400).then(() => {
      if (window.__ap.mode === 'done') emit('git://clone-done', { id, path });
      else emit('git://clone-failed', { id, error: { code: 'already_repo', message: '「demo」已经是一个 Git 仓库，可直接作为项目打开', path, log: [] } });
    });
    return { id, path };
  }
  throw new Error(`fake ipc 未配置：${cmd}`);
});

// headless Chrome 把页内 setTimeout 节流到秒级（30s 只走了 11 个 tick），夹具等待改走
// MessageChannel 让出 + performance.now 计时。跑夹具用 out/cdp-run-nofreeze.mjs（带禁节流
// flag）；即便如此本沙箱里 headless 仍偶发整页任务停摆（脚本中途不再推进、无报错）——
// 某一步之后没输出属环境问题，重跑即可，逻辑断言以绿的那次为准
const sleep = (ms: number) =>
  new Promise<void>((resolve) => {
    const end = performance.now() + ms;
    const ch = new MessageChannel();
    ch.port1.onmessage = () => (performance.now() >= end ? resolve() : ch.port2.postMessage(null));
    ch.port2.postMessage(null);
  });
const $ = (sel: string) => document.querySelector(sel) as HTMLElement | null;
/** data-testid 快捷选择 */
const t = (id: string) => $(`[data-testid="${id}"]`);
const ti = (id: string) => t(id) as HTMLInputElement | null;
const click = (el: HTMLElement | null) => el?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
const type = (el: HTMLInputElement | null, value: string) => {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  setter.call(el, value);
  el!.dispatchEvent(new Event('input', { bubbles: true }));
};
const waitFor = async (fn: () => boolean, ms = 3000) => {
  const until = Date.now() + ms;
  while (Date.now() < until) {
    if (fn()) return true;
    await sleep(25);
  }
  return fn();
};

function Stage() {
  // 每次 open 都换 key 重挂弹窗：headless Chrome 里 rc-motion 的离场动画不收尾
  // （rc-dialog MemoChildren 冻结旧 children），夹具重开会看到上一场景的残影——真机
  // 动画 300ms 内收口不受影响；重挂等价于「动画结束后再开」
  const [open, setOpen] = useState(false);
  const [instance, setInstance] = useState(0);
  useEffect(() => {
    window.__ap.open = () => {
      setInstance((n) => n + 1);
      setOpen(true);
    };
  }, []);
  return (
    <AddProjectModal
      key={instance}
      open={open}
      onClose={() => setOpen(false)}
      onPickLocal={() => log('onPickLocal called')}
      onCloned={(p) => {
        window.__ap.cloned.push(p);
        setOpen(false);
      }}
      onOpenExisting={(p) => {
        window.__ap.existing.push(p);
        setOpen(false);
      }}
    />
  );
}

function Harness() {
  useEffect(() => {
    void (async () => {
      window.__ap.mode = 'done';
      window.__ap.dialogResult = null;
      localStorage.removeItem('bbc:git-clone-parent');
      await sleep(400);

      // S1 pick 视图
      window.__ap.open();
      await waitFor(() => !!t('add-project-card-local'));
      const local = t('add-project-card-local');
      const git = t('add-project-card-git');
      log(`${local && git ? '✅' : '❌'} S1 两张来源卡片: local=${!!local} git=${!!git}`);

      // S2 Git 表单 + 自动目录名
      click(git);
      await waitFor(() => !!t('add-project-url'));
      type(ti('add-project-url'), 'https://gitlab.example.com/team/demo.git');
      await sleep(200);
      const dn = ti('add-project-dirname');
      log(`${dn?.value === 'demo' ? '✅' : '❌'} S2 地址→目录名自动填: dirName="${dn?.value}"`);

      // S3 未选保存位置 → 弹目录选择；取消 → 留在表单且未调 start
      click(t('add-project-clone-submit'));
      await sleep(300);
      const startAfterCancel = callsOf('git_clone_start').length;
      log(`${startAfterCancel === 0 && !!t('add-project-url') ? '✅' : '❌'} S3a 取消目录选择留在表单: start calls=${startAfterCancel} form=${!!t('add-project-url')}`);
      // 选了目录 → start 参数 → 进度视图
      window.__ap.dialogResult = '/Users/me/Projects';
      click(t('add-project-clone-submit'));
      await waitFor(() => callsOf('git_clone_start').length === 1);
      const a = callsOf('git_clone_start')[0]?.args ?? {};
      log(
        `${a.url === 'https://gitlab.example.com/team/demo.git' && a.parentDir === '/Users/me/Projects' && a.dirName === 'demo' && typeof a.id === 'string' ? '✅' : '❌'} S3b git_clone_start 参数 camelCase: ${JSON.stringify(a)}`,
      );
      const gotProgress = await waitFor(() => (t('add-project-clone-status')?.textContent ?? '').includes('正在接收对象'));
      const status = t('add-project-clone-status')?.textContent ?? '';
      log(`${gotProgress && status.includes('12,436 / 18,288') ? '✅' : '❌'} S3c 进度视图: "${status}"`);
      const pct = $('[data-testid="add-project-view-progress"]')?.textContent ?? '';
      log(`${pct.includes('68%') ? '✅' : '❌'} S3d 百分比可见: ${pct.includes('68%')}`);
      const done = await waitFor(() => window.__ap.cloned.length === 1);
      log(`${done && window.__ap.cloned[0] === '/Users/me/Projects/demo' ? '✅' : '❌'} S3e done→onCloned(path): ${JSON.stringify(window.__ap.cloned)}`);
      log(`${localStorage.getItem('bbc:git-clone-parent') === '/Users/me/Projects' ? '✅' : '❌'} S3f 保存位置已记住: ${localStorage.getItem('bbc:git-clone-parent')}`);

      // S4 再开：保存位置预填 → 不弹选择；failed(already_repo) → 直接打开已有项目
      window.__ap.mode = 'failed';
      window.__ap.open();
      const reopened = await waitFor(() => !!t('add-project-card-git'));
      log(`${reopened ? '✅' : '❌'} S4 再开弹窗回到来源卡片（key 重挂绕开 headless 离场动画不收口）`);
      if (!reopened) {
        document.title = 'DONE';
        return;
      }
      click(t('add-project-card-git'));
      await waitFor(() => !!t('add-project-url'));
      type(ti('add-project-url'), 'https://gitlab.example.com/team/demo.git');
      await sleep(150);
      const parentVal = ti('add-project-parent')?.value;
      const dialogCallsBefore = callsOf('plugin:dialog|open').length;
      click(t('add-project-clone-submit'));
      await waitFor(() => !!t('add-project-error'));
      const dialogCallsAfter = callsOf('plugin:dialog|open').length;
      log(`${parentVal === '/Users/me/Projects' && dialogCallsAfter === dialogCallsBefore ? '✅' : '❌'} S4a 保存位置预填不再弹选择: parent="${parentVal}" dialogΔ=${dialogCallsAfter - dialogCallsBefore}`);
      const errText = t('add-project-error')?.textContent ?? '';
      const openExisting = t('add-project-open-existing');
      log(`${openExisting && errText.includes('已经是一个 Git 仓库') ? '✅' : '❌'} S4b already_repo 错误态 + 打开已有项目钮: "${errText.slice(0, 40)}"`);
      click(openExisting);
      await waitFor(() => window.__ap.existing.length === 1);
      log(`${window.__ap.existing[0] === '/Users/me/Projects/demo' ? '✅' : '❌'} S4c onOpenExisting(path): ${JSON.stringify(window.__ap.existing)}`);

      // S5 start 直接拒（字段错误）
      window.__ap.mode = 'reject-start';
      window.__ap.open();
      await waitFor(() => !!t('add-project-card-git'));
      click(t('add-project-card-git'));
      await waitFor(() => !!t('add-project-url'));
      type(ti('add-project-url'), 'https://gitlab.example.com/team/demo.git');
      await sleep(150);
      click(t('add-project-clone-submit'));
      const fieldErr = await waitFor(() => document.body.textContent?.includes('目录名不能包含路径分隔符') ?? false);
      const backToForm = !!t('add-project-url');
      log(`${fieldErr && backToForm ? '✅' : '❌'} S5 start 拒绝→字段错误且回表单: fieldErr=${fieldErr} form=${backToForm}`);

      log(window.__errs.length ? `❌ ERRS ${JSON.stringify(window.__errs)}` : '✅ NO-ERRORS');
      document.title = 'DONE';
    })();
  }, []);
  return null;
}

createRoot(document.getElementById('root')!).render(
  <ConfigProvider theme={antdThemeFrom('light')}>
    <div style={{ height: '100%', display: 'flex', flexDirection: 'column', ...(cssVarsFrom('light') as React.CSSProperties) }}>
      <div id="stage" style={{ flex: 1, minHeight: 0 }} />
      <Stage />
      <Harness />
    </div>
  </ConfigProvider>,
);
