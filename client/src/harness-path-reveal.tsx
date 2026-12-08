/**
 * 走查夹具：验证 2026-12-10「输出流路径定位」（markdown 行内码/工具卡参数 hover
 * 定位图标 + 右键菜单 → sys_reveal_path）。
 *
 * A. 纯函数：pathToken 识别/解析口径（命令行、URL、版本号落选；绝对/~/相对三态；
 *    相对路径按 workspace 拼接、无工作目录=null）；
 * B. MarkdownText 渲染：像路径的行内码 → .agent-md__path 容器 + 定位图标；不像路径的
 *    行内码仍是普通 <code>；无 WorkspaceProvider 时相对路径图标禁用（title 提示）；
 * C. 点击定位图标 → sys_reveal_path（相对路径已拼 workspace；~/ 原样交壳）；右键 →
 *    菜单（定位/复制路径）；文件不存在（壳报错）→ antd message 提示；
 * D. ToolBlock 头行：文件家族 path 参数挂定位，搜索家族 query 不挂；
 * E. 空 workspace 会话（useResolveWorkspace）：基准回落壳侧 agentWorkspace，同 uid 多处
 *    挂载只 invoke 一次。
 * 纯浏览器非壳态回落（无 __TAURI_INTERNALS__ → 全部普通 code）由 node 单测覆盖
 * （harness 无法在装了 fake tauri 后再卸）。
 */
import './harness-fake-tauri';
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { MarkdownText } from './shared/components/MarkdownText';
import { isPathLike, parsePathToken, resolveForReveal, revealLabel } from './shared/components/pathToken';
import { useResolveWorkspace, WorkspaceProvider } from './shared/components/workspaceContext';
import { ToolBlock } from './features/agent/components/stream/ToolBlock';
import type { StreamItem } from './features/agent/store/agent';
import { callsOf, resetCalls, setFakeInvoke } from './harness-fake-tauri';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el?.textContent !== null && el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

let revealFailFor: string | null = null;
setFakeInvoke((cmd, args) => {
  switch (cmd) {
    case 'sys_reveal_path':
      if (revealFailFor !== null && args.path === revealFailFor) throw `文件不存在或已被移动：${args.path as string}`;
      return null;
    // 用户工作空间（空 workspace 会话的相对路径基准；按 uid 分区——这里固定给一个）
    case 'workspace_root_get':
      return { agentWorkspace: '/data/u-alice/workspace' };
    default:
      throw new Error(`fake ipc 未配置：${cmd}`);
  }
});

const results: Array<[string, boolean, string]> = [];
const check = (name: string, ok: boolean, detail = '') => {
  results.push([name, ok, detail]);
  log(`${ok ? '✅' : '❌'} ${name}${ok ? '' : ` — ${detail}`}`);
};
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

function sectionA() {
  const like: Array<[string, boolean]> = [
    ['out/clean.csv', true], ['/Users/x/a b.txt', false], ['python a.py --x b.csv', false],
    ['2026-12-08', false], ['v1.2.3', false], ['README.md', true], ['C:\\Users\\x\\a.txt', true],
    ['~/Desktop/a.txt', true], ['https://x.com/a', false], ['**/*.ts', false], ['..', false],
  ];
  const bad = like.filter(([s, exp]) => isPathLike(s) !== exp).map(([s]) => s);
  check('A1 识别口径（命令行/URL/版本号/空白落选，路径入选）', bad.length === 0, bad.join(' | '));
  const kinds = [parsePathToken('/a/b.csv')?.kind, parsePathToken('~/x.md')?.kind, parsePathToken('src/a.rs')?.kind].join(',');
  check('A2 解析三态：绝对/home/相对', kinds === 'absolute,home,relative', kinds);
  const r1 = resolveForReveal(parsePathToken('out/a.csv')!, '/ws/proj');
  const r2 = resolveForReveal(parsePathToken('out/a.csv')!, '');
  const r3 = resolveForReveal(parsePathToken('~/x')!, undefined);
  check('A3 相对路径拼 workspace；无工作目录=null；~ 原样交壳', r1 === '/ws/proj/out/a.csv' && r2 === null && r3 === '~/x', `${r1} | ${r2} | ${r3}`);
  check('A4 平台措辞非空', revealLabel().length > 0, revealLabel());
}

async function sectionB() {
  const paths = () => Array.from(document.querySelectorAll<HTMLElement>('[data-testid=md-host] [data-testid=md-path]'));
  const codes = () => Array.from(document.querySelectorAll<HTMLElement>('[data-testid=md-host] code'));
  check('B1 像路径的行内码 → 定位容器（3 个）', paths().length === 3, String(paths().length));
  check('B2 不像路径的行内码仍是普通 code（无定位容器）', codes().length === 5 && paths().every((p) => p.querySelector('code')), codes().map((c) => c.textContent).join(' | '));
  const byText = (t: string) => paths().find((p) => p.querySelector('code')?.textContent === t);
  const rel = byText('out/clean.csv')?.querySelector<HTMLElement>('.agent-md__path-btn');
  check('B3 相对路径：图标可用，title=平台措辞', rel?.getAttribute('aria-disabled') === 'false' && rel?.getAttribute('title') === revealLabel(), rel?.outerHTML.slice(0, 160));
  const home = byText('~/Desktop/a.txt')?.querySelector<HTMLElement>('.agent-md__path-btn');
  check('B4 ~/ 路径：图标可用', home?.getAttribute('aria-disabled') === 'false');
  const abs = byText('/tmp/x.log')?.querySelector<HTMLElement>('.agent-md__path-btn');
  check('B5 绝对路径：图标可用', abs?.getAttribute('aria-disabled') === 'false');
  const noWs = document.querySelector<HTMLElement>('[data-testid=md-nows] [data-testid=md-path] .agent-md__path-btn');
  check('B6 无 WorkspaceProvider：相对路径图标禁用 + 提示', noWs?.getAttribute('aria-disabled') === 'true' && noWs?.getAttribute('title')?.includes('无工作目录') === true, noWs?.outerHTML.slice(0, 160));

  resetCalls();
  rel!.click();
  await sleep(20);
  home!.click();
  await sleep(20);
  abs!.click();
  await sleep(20);
  const rv = callsOf('sys_reveal_path');
  check(
    'B7 点图标 → sys_reveal_path（相对已拼 workspace，~/ 原样）',
    rv.length === 3 && rv[0].args.path === '/ws/proj/out/clean.csv' && rv[1].args.path === '~/Desktop/a.txt' && rv[2].args.path === '/tmp/x.log',
    JSON.stringify(rv),
  );
}

async function sectionC() {
  const target = Array.from(document.querySelectorAll<HTMLElement>('[data-testid=md-host] [data-testid=md-path]')).find((p) => p.querySelector('code')?.textContent === 'out/clean.csv')!;
  resetCalls();
  target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 200 }));
  await sleep(30);
  const menu = document.querySelector('[data-testid=row-context-menu]');
  check('C1 右键路径 → 菜单弹出（定位/复制路径两项）', !!menu && !!menu.querySelector('[data-testid=path-menu-reveal]') && !!menu.querySelector('[data-testid=path-menu-copy]'), menu?.outerHTML.slice(0, 200));
  (menu!.querySelector('[data-testid=path-menu-reveal]') as HTMLElement).click();
  await sleep(30);
  const rv = callsOf('sys_reveal_path');
  check('C2 菜单「定位」→ sys_reveal_path 并关菜单', rv.length === 1 && rv[0].args.path === '/ws/proj/out/clean.csv' && !document.querySelector('[data-testid=row-context-menu]'), JSON.stringify(rv));

  // 无 Provider 场景的右键：菜单项禁用
  const noWs = document.querySelector<HTMLElement>('[data-testid=md-nows] [data-testid=md-path]')!;
  noWs.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 200 }));
  await sleep(30);
  const item = document.querySelector<HTMLElement>('[data-testid=path-menu-reveal]');
  check('C3 无工作目录：菜单「定位」项禁用', item?.closest('.ant-menu-item')?.classList.contains('ant-menu-item-disabled') === true, item?.outerHTML.slice(0, 120));  window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
  await sleep(20);

  // 壳报错（文件不存在）→ antd message 提示
  resetCalls();
  revealFailFor = '/ws/proj/out/clean.csv';
  target.querySelector<HTMLElement>('.agent-md__path-btn')!.click();
  await sleep(60);
  const notice = Array.from(document.querySelectorAll('.ant-message-notice-content')).some((n) => (n.textContent ?? '').includes('文件不存在或已被移动'));
  check('C4 壳报文件不存在 → 顶部提示', notice, document.querySelector('.ant-message')?.textContent ?? '(无 message)');
  revealFailFor = null;
}

function toolItem(tool: string, args: Record<string, unknown>): Extract<StreamItem, { kind: 'tool' }> {
  return {
    kind: 'tool',
    key: `${tool}-${Math.random()}`,
    call: { callId: `c-${tool}`, tool, args, risk: 'low' },
    result: { ok: true, summary: 'ok', durationMs: 3 },
  } as unknown as Extract<StreamItem, { kind: 'tool' }>;
}

async function sectionD() {
  const host = document.querySelector('[data-testid=tool-host]')!;
  const attach = host.querySelectorAll('[data-testid=tool-param-path]');
  check('D1 ToolBlock：write_file/edit_file 参数挂定位，grep_files query 不挂（2/3）', attach.length === 2, String(attach.length));
  resetCalls();
  attach[0].querySelector<HTMLElement>('.agent-md__path-btn')!.click();
  await sleep(20);
  const rv = callsOf('sys_reveal_path');
  check('D2 工具卡定位 → 绝对路径原样', rv.length === 1 && rv[0].args.path === '/ws/proj/src/a.rs', JSON.stringify(rv));
}

/** 空 workspace 会话：基准回落用户工作空间（useResolveWorkspace） */
function UserWsHost({ id }: { id: string }) {
  const ws = useResolveWorkspace('', 'u-alice');
  return (
    <div className="panel" data-testid={id}>
      <WorkspaceProvider workspace={ws}>
        <MarkdownText text="产出 `out/a.csv`" />
      </WorkspaceProvider>
    </div>
  );
}

async function sectionE() {
  const btns = () => Array.from(document.querySelectorAll<HTMLElement>('[data-testid^=userws-] [data-testid=md-path] .agent-md__path-btn'));
  check('E1 两处挂载最终都可用（用户工作空间异步到位后）', btns().length === 2 && btns().every((b) => b.getAttribute('aria-disabled') === 'false'), btns().map((b) => b.outerHTML.slice(0, 80)).join(' | '));
  check('E2 workspace_root_get 只 invoke 一次（同 uid 缓存）', callsOf('workspace_root_get').length === 1, String(callsOf('workspace_root_get').length));
  resetCalls();
  btns()[0].click();
  await sleep(20);
  const rv = callsOf('sys_reveal_path');
  check('E3 相对路径拼用户工作空间', rv.length === 1 && rv[0].args.path === '/data/u-alice/workspace/out/a.csv', JSON.stringify(rv));
}

function App() {
  const [stage, setStage] = useState<'a' | 'b' | 'c' | 'd' | 'e'>('a');
  const done = useRef(false);
  useEffect(() => {
    if (done.current) return;
    done.current = true;
    (async () => {
      sectionA();
      setStage('b');
      await sleep(80);
      await sectionB();
      await sectionC();
      setStage('d');
      await sleep(80);
      await sectionD();
      setStage('e');
      await sleep(120);
      await sectionE();
      const fails = results.filter(([, ok]) => !ok).length;
      log(`\n==== ${results.length - fails}/${results.length} 通过${fails ? `，${fails} 失败` : ''} ====`);
      (window as unknown as { __done?: boolean }).__done = true;
    })();
  }, []);
  const md = '产出 `out/clean.csv` 和 `~/Desktop/a.txt`，日志在 `/tmp/x.log`。重跑：`python a.py --x b.csv`，版本 `v1.2.3`。';
  return (
    <ConfigProvider>
      <div className="panel" data-testid="md-host">
        <WorkspaceProvider workspace="/ws/proj">
          <MarkdownText text={md} />
        </WorkspaceProvider>
      </div>
      <div className="panel" data-testid="md-nows">
        <MarkdownText text="见 `out/clean.csv`" />
      </div>
      {stage === 'd' ? (
        <div className="panel" data-testid="tool-host" style={{ display: 'flex', flexDirection: 'column' }}>
          <WorkspaceProvider workspace="/ws/proj">
            <ToolBlock item={toolItem('write_file', { path: '/ws/proj/src/a.rs', content: 'x' })} />
            <ToolBlock item={toolItem('grep_files', { pattern: 'TODO', path: 'src' })} />
            <ToolBlock item={toolItem('edit_file', { path: 'src/a.rs', old: 'a', new: 'b' })} />
          </WorkspaceProvider>
        </div>
      ) : null}
      {stage === 'e' ? (
        <>
          <UserWsHost id="userws-1" />
          <UserWsHost id="userws-2" />
        </>
      ) : null}
      <pre id="log" />
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
