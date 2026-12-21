/**
 * 走查夹具：验证 2026-12-10「输出流路径定位」（markdown 行内码/工具卡参数 hover
 * 定位图标 + 右键菜单 → sys_reveal_path）。
 *
 * A. 纯函数：pathToken 识别/解析口径（命令行、URL、版本号落选；绝对/~/相对三态；
 *    相对路径按 workspace 拼接、无工作目录=null）；
 * B. MarkdownText 渲染三态（2026-12-10 走查改）：像路径且文件存在 → 芯片（常显图标）；
 *    像路径但不存在 → 普通行内码不出图标；不像路径 → 普通行内码。存在性批量查询
 *    （同 tick 合并一次 invoke、同路径缓存）；
 * C. 点图标 → sys_reveal_path（相对路径已拼 workspace；~/ 原样交壳）；右键 → 菜单
 *    （定位/复制路径）；壳报文件不存在 → 顶部提示 + 作废缓存芯片退回行内码；
 * D. ToolBlock 头行：文件家族 path 参数（文件存在）挂芯片，搜索家族 query/不存在的
 *    路径不挂；
 * E. 空 workspace 会话（useResolveWorkspace）：基准回落壳侧 agentWorkspace，同 uid 多处
 *    挂载只 invoke 一次。
 * F. markdown 链接目标是本机路径（2026-12-27）：`[file:line](path:line)` → 存在出芯片（链接文字 +
 *    图标，title=完整路径）/ 不存在显路径原文不露语法；行内码 `a.rs:40` 行号剥离后同样可定位。
 * 纯浏览器非壳态回落（无 __TAURI_INTERNALS__ → 全部普通 code）由 node 单测覆盖
 * （harness 无法在装了 fake tauri 后再卸）。
 */
import './harness-fake-tauri';
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { MarkdownText } from './shared/components/MarkdownText';
import { isPathLike, parsePathToken, relativeToWorkspace, resolveForReveal, revealLabel, splitLineSuffix } from './shared/components/pathToken';
import { useResolveWorkspace, WorkspaceProvider } from './shared/components/workspaceContext';
import { ToolBlock } from './features/agent/components/stream/ToolBlock';
import type { StreamItem } from './features/agent/store/agent';
import { fileIconName } from './shared/components/fileIcon';
import { callsOf, resetCalls, setFakeInvoke } from './harness-fake-tauri';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el?.textContent !== null && el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

let revealFailFor: string | null = null;
/** 夹具里的「存在」集合（壳侧 sys_paths_exist 打桩：值=是否目录；其余一律不存在） */
const existing = new Map<string, boolean>([
  ['/ws/proj/out/clean.csv', false],
  ['~/Desktop/a.txt', false],
  ['/tmp/x.log', false],
  ['/ws/proj/src/a.rs', false],
  ['/ws/proj/src', true],
  ['/data/u-alice/workspace/out/a.csv', false],
]);
setFakeInvoke((cmd, args) => {
  switch (cmd) {
    case 'sys_reveal_path':
    case 'sys_open_path':
      if (revealFailFor !== null && args.path === revealFailFor) throw `文件不存在或已被移动：${args.path as string}`;
      return null;
    case 'sys_paths_exist':
      // revealFailFor 置位=该文件「已被移走」：存在性同样报不存在（与壳侧事实一致）
      return (args.paths as string[]).map((p) =>
        revealFailFor !== null && p === revealFailFor ? { exists: false, dir: false } : existing.has(p) ? { exists: true, dir: existing.get(p)! } : { exists: false, dir: false },
      );
    case 'sys_editors_installed':
      return [
        { id: 'vscode', name: 'Visual Studio Code' },
        { id: 'zed', name: 'Zed' },
      ];
    case 'sys_open_with':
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
/** 条件轮询（负载下固定 sleep 会抖红——2026-12-27 三跑三样）：cond 成立即返回，超时返回 false */
const waitFor = async (cond: () => boolean, ms = 4000) => {
  const t0 = Date.now();
  while (!cond()) {
    if (Date.now() - t0 > ms) return false;
    await sleep(50);
  }
  return true;
};
const chips = (host: string) => Array.from(document.querySelectorAll<HTMLElement>(`[data-testid=${host}] [data-testid=md-path]`));
const hostCodes = (host: string) => Array.from(document.querySelectorAll<HTMLElement>(`[data-testid=${host}] .agent-md code`));
const chipText = (c: Element) => c.querySelector('code')?.textContent ?? '';
/** 芯片上的文件类型图标（Material Icon <img>；2026-12-28 起整块芯片可点） */
const icon = (c: Element) => c.querySelector<HTMLImageElement>('img');
const byText = (host: string, t: string) => chips(host).find((c) => chipText(c) === t);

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
  const sl = ['a.rs:12', 'a.rs:12:5', 'a.rs:12-20', 'a.rs#L12', 'a.rs#L12-L20', 'a.rs']
    .map((s) => {
      const x = splitLineSuffix(s);
      return `${x.path}|${x.line ? `${x.line.start}${x.line.end ? `-${x.line.end}` : ''}${x.line.col ? `:${x.line.col}` : ''}` : ''}`;
    })
    .join(' ; ');
  check('A5 行号段解析：:12 / :12:5 / :12-20 / #L12 / #L12-L20 / 无', sl === 'a.rs|12 ; a.rs|12:5 ; a.rs|12-20 ; a.rs|12 ; a.rs|12-20 ; a.rs|', sl);
  const rel = [relativeToWorkspace('/ws/proj/src/a.rs', '/ws/proj'), relativeToWorkspace('/other/x', '/ws/proj'), relativeToWorkspace('/x', undefined), relativeToWorkspace('/ws/proj', '/ws/proj')].join(',');
  check('A6 相对路径：工作区内→相对；界外/无工作目录→null；自身→.', rel === 'src/a.rs,,,.', rel);
  check('A7 解析结果携带行段', parsePathToken('src/a.rs:12-20')?.line?.start === 12 && parsePathToken('src/a.rs:12-20')?.line?.end === 20, JSON.stringify(parsePathToken('src/a.rs:12-20')));
}

async function sectionB() {
  // 正文：6 个行内码——4 个像路径（out/clean.csv、~/Desktop/a.txt、/tmp/x.log、目录 /ws/proj/src），其中
  // /tmp/x.log 之后被标不存在；外加 1 个示意绝对路径（/Users/xxx/.../x.xlsx）与命令行、版本号
  const texts = chips('md-host').map(chipText).sort();
  check('B1 文件存在的像路径行内码 → 芯片（类型图标）', JSON.stringify(texts) === JSON.stringify(['/tmp/x.log', '/ws/proj/src', 'out/clean.csv', '~/Desktop/a.txt']) && chips('md-host').every((c) => !!icon(c)), JSON.stringify(texts));
  check('B2 芯片图标常显（不靠 hover）', chips('md-host').every((c) => getComputedStyle(icon(c)!).display !== 'none'));
  const all = hostCodes('md-host').map((c) => c.textContent);
  check(
    'B3 不存在/不像路径 → 普通行内码（不出图标、不在芯片里）',
    ['/Users/xxx/.baobaochat/u-01a2…/workspace/reports/x.xlsx', 'python a.py --x b.csv', 'v1.2.3'].every((t) => {
      const c = hostCodes('md-host').find((x) => x.textContent === t);
      return !!c && !c.closest('.agent-md__chip');
    }) && all.length === 7,
    all.join(' | '),
  );
  const ex = callsOf('sys_paths_exist');
  check('B4 存在性批量查询：同 tick 合并为一次 invoke', ex.length === 1 && (ex[0].args.paths as string[]).length === 5, JSON.stringify(ex));
  const rel = byText('md-host', 'out/clean.csv')!;
  check('B5 芯片 title=完整路径；图标按类型（csv→table）', rel.getAttribute('title') === '/ws/proj/out/clean.csv' && fileIconName('/ws/proj/out/clean.csv') === 'table' && fileIconName('/x/a.ts') === 'typescript' && fileIconName('/x/.gitignore') === 'git' && fileIconName('/x/README.md') === 'readme' && fileIconName('/x/whatever') === 'document', rel.outerHTML.slice(0, 160));
  const dir = byText('md-host', '/ws/proj/src')!;
  check('B6 目录 → folder 图标（芯片仍在）', !!dir && !!icon(dir) && fileIconName('/ws/proj/src', true) === 'folder', dir?.outerHTML.slice(0, 160));
}

async function sectionC() {
  resetCalls();
  byText('md-host', 'out/clean.csv')!.click();
  await sleep(20);
  byText('md-host', '~/Desktop/a.txt')!.click();
  byText('md-host', '/ws/proj/src')!.click();
  await sleep(20);
  const rv = callsOf('sys_open_path');
  check(
    'C1 点芯片 → sys_open_path（无预览面板回落系统打开；相对已拼 workspace，~/ 原样，目录进目录）',
    rv.length === 3 && rv[0].args.path === '/ws/proj/out/clean.csv' && rv[1].args.path === '~/Desktop/a.txt' && rv[2].args.path === '/ws/proj/src',
    JSON.stringify(rv),
  );

  const target = byText('md-host', 'out/clean.csv')!;
  resetCalls();
  target.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 200 }));
  await sleep(30);
  const menu = document.querySelector('[data-testid=row-context-menu]');
  check(
    'C2 右键芯片 → 菜单（打开/定位/打开方式▸/复制路径/复制相对路径）',
    !!menu && !!menu.querySelector('[data-testid=path-menu-open]') && !!menu.querySelector('[data-testid=path-menu-reveal]') && !!menu.querySelector('[data-testid=path-menu-open-with]') && !!menu.querySelector('[data-testid=path-menu-copy]') && !!menu.querySelector('[data-testid=path-menu-copy-rel]'),
    menu?.outerHTML.slice(0, 200),
  );
  (menu!.querySelector('[data-testid=path-menu-reveal]') as HTMLElement).click();
  await sleep(30);
  const rv2 = callsOf('sys_reveal_path');
  check('C3 菜单「定位」→ sys_reveal_path 并关菜单', rv2.length === 1 && rv2[0].args.path === '/ws/proj/out/clean.csv' && !document.querySelector('[data-testid=row-context-menu]'), JSON.stringify(rv2));

  // 壳报错（文件已不在）→ 顶部提示 + 作废存在性缓存 → 芯片退回普通行内码
  resetCalls();
  revealFailFor = '/ws/proj/out/clean.csv';
  target.click();
  await waitFor(() => callsOf('sys_paths_exist').length > 0);
  const notice = Array.from(document.querySelectorAll('.ant-message-notice-content')).some((n) => (n.textContent ?? '').includes('文件不存在或已被移动'));
  check('C4 壳报文件不存在 → 顶部提示', notice, document.querySelector('.ant-message')?.textContent ?? '(无 message)');
  await waitFor(() => { const c = hostCodes('md-host').find((x) => x.textContent === 'out/clean.csv'); return !!c && !c.closest('.agent-md__chip'); });
  const gone = hostCodes('md-host').find((c) => c.textContent === 'out/clean.csv');
  check('C5 打开失败后作废缓存 → 重查（文件已移走）→ 退回普通行内码', !!gone && !gone.closest('.agent-md__chip') && callsOf('sys_paths_exist').length === 1, `${!!gone} | parent=${gone?.parentElement?.className} | 重查次数=${callsOf('sys_paths_exist').length}`);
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
  await waitFor(() => host.querySelectorAll('[data-testid=tool-param-path]').length > 0);
  const attach = host.querySelectorAll<HTMLElement>('[data-testid=tool-param-path]');
  check('D1 ToolBlock：文件存在的 write_file 参数挂芯片；grep query / 不存在的路径不挂（1/3）', attach.length === 1 && attach[0].textContent === '/ws/proj/src/a.rs', String(attach.length));
  if (!attach.length) return;
  resetCalls();
  attach[0].click();
  await sleep(20);
  const rv = callsOf('sys_open_path');
  check('D2 工具卡点芯片 → 打开，绝对路径原样', rv.length === 1 && rv[0].args.path === '/ws/proj/src/a.rs', JSON.stringify(rv));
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
  await waitFor(() => document.querySelectorAll('[data-testid^=userws-] [data-testid=md-path]').length > 0);
  const icons = Array.from(document.querySelectorAll<HTMLElement>('[data-testid^=userws-] [data-testid=md-path]'));
  check('E1 两处挂载最终都出芯片（用户工作空间异步到位后）', icons.length === 2, String(icons.length));
  check('E2 workspace_root_get 只 invoke 一次（同 uid 缓存）', callsOf('workspace_root_get').length === 1, String(callsOf('workspace_root_get').length));
  if (!icons.length) return;
  resetCalls();
  icons[0].click();
  await sleep(20);
  const rv = callsOf('sys_open_path');
  check('E3 相对路径拼用户工作空间', rv.length === 1 && rv[0].args.path === '/data/u-alice/workspace/out/a.csv', JSON.stringify(rv));
}

/** F. markdown 链接目标是本机路径（2026-12-27 报修「很多文件输出都没有对应的文件路径」）：
 *  模型按 `[file:line](path:line)` 引用代码，原先 safeHref 拒掉相对 href 后整段露链接语法。 */
const LINK_MD = [
  '- [a.rs:12](src/a.rs:12) 存在 → 芯片',
  '- [12-20](src/a.rs:12) 标签只是行范围',
  '- [说明](src/gone.rs:7) 不存在 → 路径原文',
  '- [文档](README.md#安装) 锚点不参与路径',
  '- 行内码带行号 `src/a.rs:40` 同样可定位',
  '- [网页](https://example.com/x) 仍是外链',
  '- [伪协议](javascript:alert(1)) 仍原文',
].join('\n');

async function sectionF() {
  await waitFor(() => document.querySelectorAll('[data-testid=md-path-link]').length > 0);
  const tok = [
    parsePathToken('src/a.rs:12')?.path, parsePathToken('a.rs:12:5')?.path, parsePathToken('C:\\x\\a.rs:12')?.path,
    parsePathToken('12:30')?.path, parsePathToken('https://x.com/a:12')?.path, parsePathToken('src/a.rs:')?.path,
  ].join(' | ');
  check('F1 行号后缀剥离：file:line / :line:col / 盘符路径；时间/URL 非路径', tok === 'src/a.rs | a.rs | C:\\x\\a.rs |  |  | src/a.rs', tok);

  const host = document.querySelector('[data-testid=link-host]')!;
  const chips = Array.from(host.querySelectorAll<HTMLElement>('[data-testid=md-path-link]'));
  const chipText = (c: Element) => c.querySelector('code')?.textContent ?? '';
  check('F2 存在的路径链接 → 芯片（类型图标 + 链接文字）', chips.length === 2 && chipText(chips[0]) === 'a.rs:12' && chipText(chips[1]) === '12-20' && chips.every((c) => !!icon(c)), chips.map(chipText).join(','));
  if (!chips.length) return;
  check('F3 芯片 title=完整路径:起始行', chips[0]?.getAttribute('title') === '/ws/proj/src/a.rs:12', chips[0]?.getAttribute('title') ?? '');
  resetCalls();
  chips[0].click();
  await sleep(20);
  const rv = callsOf('sys_open_path');
  check('F4 点芯片 → 打开（行号不进路径）', rv.length === 1 && rv[0].args.path === '/ws/proj/src/a.rs', JSON.stringify(rv));

  const codes = Array.from(host.querySelectorAll('.agent-md code')).map((c) => c.textContent);
  const plainCode = (t: string) => { const c = Array.from(host.querySelectorAll('.agent-md code')).find((x) => x.textContent === t); return !!c && !c.closest('.agent-md__chip'); };
  const first4 = Array.from(host.querySelectorAll('li')).slice(0, 4).map((li) => li.textContent ?? '').join(' | ');
  check('F5 不存在的路径链接 → 路径原文普通行内码（不出芯片、不露 ]( 语法）', plainCode('src/gone.rs:7') && plainCode('README.md') && !first4.includes('](') && !first4.includes('#安装'), `${codes.join(' | ')} || ${first4}`);
  const inline = byText('link-host', 'src/a.rs:40');
  resetCalls();
  inline?.click();
  await sleep(20);
  const rv2 = callsOf('sys_open_path');
  check('F6 行内码 `src/a.rs:40` → 芯片且打开去掉行号', !!inline && rv2.length === 1 && rv2[0].args.path === '/ws/proj/src/a.rs', `${!!inline} | ${JSON.stringify(rv2)}`);

  const web = Array.from(host.querySelectorAll('a.agent-md__a')).find((x) => x.getAttribute('href') === 'https://example.com/x');
  const badAnchor = Array.from(host.querySelectorAll('a')).some((x) => /^javascript:/i.test(x.getAttribute('href') ?? ''));
  check('F7 http(s) 链接仍是 <a>；伪协议仍原文不成锚', !!web && !badAnchor && (host.textContent ?? '').includes('[伪协议](javascript:alert(1))'), `${!!web} | bad=${badAnchor}`);

  resetCalls();
  chips[0].dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 200 }));
  await sleep(30);
  const menu = document.querySelector('[data-testid=row-context-menu]');
  check('F8 右键链接芯片 → 菜单', !!menu && !!menu.querySelector('[data-testid=path-menu-reveal]'), menu?.outerHTML.slice(0, 120));
  (document.querySelector('[data-testid=row-context-menu] [data-testid=path-menu-reveal]') as HTMLElement | null)?.click();
  await sleep(30);

  // 打开方式子菜单（2026-12-28 P2）：hover 展开 antd 子菜单弹层 → 选编辑器 → sys_open_with 带行号
  resetCalls();
  chips[0].dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 300, clientY: 200 }));
  await waitFor(() => !!document.querySelector('[data-testid=row-context-menu] [data-testid=path-menu-open-with]'));
  const sub = document.querySelector<HTMLElement>('[data-testid=row-context-menu] .ant-menu-submenu-title');
  sub?.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  sub?.dispatchEvent(new MouseEvent('mouseenter', { bubbles: true }));
  const opened = await waitFor(() => Array.from(document.querySelectorAll('.ant-menu-submenu-popup .ant-menu-item')).some((li) => (li.textContent ?? '').includes('Visual Studio Code')));
  const editorItem = Array.from(document.querySelectorAll<HTMLElement>('.ant-menu-submenu-popup .ant-menu-item')).find((li) => (li.textContent ?? '').includes('Visual Studio Code'));
  editorItem?.click();
  await sleep(30);
  const ow = callsOf('sys_open_with');
  check(
    'F9 「打开方式」▸ VS Code → sys_open_with（编辑器 id + 路径 + 行号）',
    opened && ow.length === 1 && ow[0].args.editorId === 'vscode' && ow[0].args.path === '/ws/proj/src/a.rs' && ow[0].args.line === 12 && !document.querySelector('[data-testid=row-context-menu]'),
    `${opened} | ${JSON.stringify(ow)}`,
  );
  check('F10 上次选的编辑器记入 localStorage', localStorage.getItem('bbc:path-open-editor') === 'vscode', String(localStorage.getItem('bbc:path-open-editor')));
}

function App() {
  const [stage, setStage] = useState<'a' | 'b' | 'c' | 'd' | 'e' | 'f'>('a');
  const done = useRef(false);
  useEffect(() => {
    if (done.current) return;
    done.current = true;
    (async () => {
      sectionA();
      setStage('b');
      await sleep(120);
      await sectionB();
      await sectionC();
      setStage('d');
      await sleep(900);
      await sectionD();
      setStage('e');
      await sleep(900);
      await sectionE();
      setStage('f');
      await sleep(600);
      await sectionF();
      const fails = results.filter(([, ok]) => !ok).length;
      log(`\n==== ${results.length - fails}/${results.length} 通过${fails ? `，${fails} 失败` : ''} ====`);
      (window as unknown as { __done?: boolean }).__done = true;
      document.title = 'DONE';
    })();
  }, []);
  const md = '产出 `out/clean.csv` 和 `~/Desktop/a.txt`，日志在 `/tmp/x.log`，源码在 `/ws/proj/src`。示意 `/Users/xxx/.baobaochat/u-01a2…/workspace/reports/x.xlsx`。重跑：`python a.py --x b.csv`，版本 `v1.2.3`。';
  return (
    <ConfigProvider>
      <div className="panel" data-testid="md-host">
        <WorkspaceProvider workspace="/ws/proj">
          <MarkdownText text={md} />
        </WorkspaceProvider>
      </div>
      {stage === 'd' ? (
        <div className="panel" data-testid="tool-host" style={{ display: 'flex', flexDirection: 'column' }}>
          <WorkspaceProvider workspace="/ws/proj">
            <ToolBlock item={toolItem('write_file', { path: '/ws/proj/src/a.rs', content: 'x' })} />
            <ToolBlock item={toolItem('grep_files', { pattern: 'TODO', path: 'src' })} />
            <ToolBlock item={toolItem('edit_file', { path: 'src/gone.rs', old: 'a', new: 'b' })} />
          </WorkspaceProvider>
        </div>
      ) : null}
      {stage === 'e' ? (
        <>
          <UserWsHost id="userws-1" />
          <UserWsHost id="userws-2" />
        </>
      ) : null}
      {stage === 'f' ? (
        <div className="panel" data-testid="link-host">
          <WorkspaceProvider workspace="/ws/proj">
            <MarkdownText text={LINK_MD} />
          </WorkspaceProvider>
        </div>
      ) : null}
      <pre id="log" />
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
