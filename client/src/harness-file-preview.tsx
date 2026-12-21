/**
 * 走查夹具：验证 2026-12-28「右坞文件预览」（对话文件展示对标 ZCode）。
 *
 * A. 纯函数：CodeViewer 的分行算法（跨行 span 在行尾闭合/下一行重开，每行标签平衡）、
 *    扩展名→hljs 语言；
 * B. FilePreviewPanel 文本态：行数/行号栏/定位行高亮（path:line）/头部文件名+行号 Tag/
 *    自动换行开关/超限横条/打开→sys_open_path；
 * C. markdown：无行号默认预览渲染（MarkdownText）、带行号默认源码、切换；
 * D. 图片：asset <img>；二进制：兜底文案+「用默认应用打开」；读失败：错误文案；
 * E. 右坞集成：有预览目标即出「预览」tab（文件名），关 tab 清目标。
 * 等待窗口放宽（30s）：机器被并行构建压满时 React 的异步重渲会晚到十几秒。
 * 纯浏览器非壳态回落由 harness-path-reveal 覆盖（无 Provider=普通 code）。
 */
import './harness-fake-tauri';
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { codeLanguageOf, highlightToHtml, splitHighlightedLines } from './shared/components/CodeViewer';
import { FilePreviewPanel } from './features/agent/components/FilePreviewPanel';
import { AgentRightDock } from './features/agent/components/AgentRightDock';
import { useFilePreview, type FilePreviewTarget } from './shared/components/filePreview';
import { WorkspaceProvider } from './shared/components/workspaceContext';
import type { AgentSessionMeta } from './features/agent/bridge/types';
import { callsOf, resetCalls, setFakeInvoke } from './harness-fake-tauri';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el?.textContent !== null && el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

const results: Array<[string, boolean, string]> = [];
const check = (name: string, ok: boolean, detail = '') => {
  results.push([name, ok, detail]);
  log(`${ok ? '✅' : '❌'} ${name}${ok ? '' : ` — ${detail}`}`);
};
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
const waitFor = async (cond: () => boolean, ms = 30000) => {
  const t0 = Date.now();
  while (!cond()) {
    if (Date.now() - t0 > ms) return false;
    await sleep(50);
  }
  return true;
};

/** 60 行 Rust（fn 行与块注释行交替），定位第 40 行 */
const RUST_LINES = Array.from({ length: 60 }, (_, i) => (i % 10 === 9 ? `    /* 第 ${i + 1} 行 */` : `fn step_${i + 1}() -> u32 { ${i + 1} }`));
const RUST_TEXT = RUST_LINES.join('\n') + '\n';
const MD_TEXT = '# 标题\n\n正文 `src/a.rs:12`。\n\n- 项一\n- 项二\n';

type PreviewKind = 'text' | 'image' | 'binary' | 'error' | 'truncated' | 'md';
let previewKind: PreviewKind = 'text';
setFakeInvoke((cmd, _args) => {
  switch (cmd) {
    case 'sys_file_preview': {
      if (previewKind === 'error') throw '文件不存在或已被移动';
      if (previewKind === 'image') return { kind: 'image', text: '', size: 2048, truncated: false, assetPath: '/private/ws/proj/logo.png' };
      if (previewKind === 'binary') return { kind: 'binary', text: '', size: 999, truncated: false };
      if (previewKind === 'md') return { kind: 'text', text: MD_TEXT, size: MD_TEXT.length, truncated: false };
      return { kind: 'text', text: RUST_TEXT, size: previewKind === 'truncated' ? 2_000_000 : RUST_TEXT.length, truncated: previewKind === 'truncated' };
    }
    case 'sys_open_path':
    case 'sys_reveal_path':
    case 'sys_open_with':
    case 'sys_editors_installed':
      return [];
    default:
      return null;
  }
});

const balanced = (html: string) => (html.match(/<span\b/g) ?? []).length === (html.match(/<\/span>/g) ?? []).length;

function sectionA() {
  const lang = ['/x/a.ts', '/x/Dockerfile', '/x/y.yml', '/x/z.unknown', '/x/Makefile', '/x/.env'].map((p) => codeLanguageOf(p) ?? '-').join(',');
  check('A1 扩展名→hljs 语言（Dockerfile/Makefile 按文件名；.env/未知=纯文本）', lang === 'typescript,dockerfile,yaml,-,makefile,-', lang);
  // 跨行块注释 + 多行字符串：hljs 整段高亮后按行切，span 在行尾闭、下一行重开
  const src = '/* a\n b */\nlet s = "x\ny";\nlet z = 1;\n';
  const html = highlightToHtml(src, 'javascript');
  const lines = splitHighlightedLines(html ?? src);
  // 末尾空行=文本以换行结尾的产物（组件层 pop）；第 1/2 行各自平衡，第 2 行重开注释 span，第 3/4 行字符串同理
  // `let` 是否被单独包成 keyword span 随 hljs 在多行字符串后的模式栈而变（两次跑结果不同），只断言结构
  const conds = [!!html, lines.length === 6, lines[5] === '', lines.every(balanced), lines[0].includes('<span'), lines[1].startsWith('<span'), lines[3].startsWith('<span'), /^(<span class="hljs-keyword">let<\/span>|let) z = <span class="hljs-number">1<\/span>;$/.test(lines[4])];
  const ok = conds.every(Boolean);
  check('A2 分行：行数=物理行数（末尾空行由组件 pop）、每行标签平衡、跨行 span 下一行重开', ok, `${JSON.stringify(conds)} ${JSON.stringify(lines)}`);
  const plain = splitHighlightedLines('a &lt; b\nc');
  check('A3 纯文本（无 span）分行原样', plain.length === 2 && plain[0] === 'a &lt; b' && plain[1] === 'c', JSON.stringify(plain));
}

const panel = () => document.querySelector<HTMLElement>('[data-testid=bbc-file-preview]');
const rowsOf = () => document.querySelectorAll('[data-testid=bbc-file-preview] [data-line]');

async function sectionB() {
  previewKind = 'text';
  const target: FilePreviewTarget = { path: '/ws/proj/src/a.rs', line: { start: 40 }, focusId: 1 };
  setStage({ target });
  const ok = await waitFor(() => rowsOf().length > 0);
  const rows = rowsOf();
  check('B1 文本预览：60 行各带 data-line/行号', ok && rows.length === 60 && rows[0].querySelector('.bbc-cv__gutter')?.textContent === '1' && rows[59].querySelector('.bbc-cv__gutter')?.textContent === '60', `${rows.length} | ${panel()?.innerHTML.slice(-200)}`);
  const focus = document.querySelectorAll('[data-testid=bbc-file-preview] .bbc-cv__line--focus');
  check('B2 定位：第 40 行高亮（focus 类 + 起始竖条）', focus.length === 1 && focus[0].getAttribute('data-line') === '40' && focus[0].classList.contains('bbc-cv__line--focus-start'), `${focus.length} | ${focus[0]?.getAttribute('data-line')}`);
  check('B3 高亮生效（hljs 关键字 span）', !!document.querySelector('[data-testid=bbc-file-preview] .hljs-keyword'), '');
  check('B4 头部：文件名 + 行号 Tag', (panel()?.textContent ?? '').includes('a.rs') && (panel()?.textContent ?? '').includes('第 40 行'), panel()?.textContent?.slice(0, 80));
  document.querySelector<HTMLElement>('[data-testid=bbc-file-preview-wrap]')?.click();
  check('B5 自动换行开关 → 容器加 wrap 类', await waitFor(() => !!document.querySelector('.bbc-cv--wrap')), '');
  document.querySelector<HTMLElement>('[data-testid=bbc-file-preview-wrap]')?.click();
  check('B6 再点关闭换行', await waitFor(() => !document.querySelector('.bbc-cv--wrap')), '');
  resetCalls();
  document.querySelector<HTMLElement>('[data-testid=bbc-file-preview-open]')?.click();
  await sleep(20);
  const op = callsOf('sys_open_path');
  check('B7 「打开」→ sys_open_path', op.length === 1 && op[0].args.path === '/ws/proj/src/a.rs', JSON.stringify(op));

  // 同文件再点同一行（focusId 变）：行高亮仍准确
  setStage({ target: { ...target, focusId: 2 } });
  await sleep(200);
  check('B8 再点同一行（focusId 变）→ 高亮仍在第 40 行', document.querySelectorAll('.bbc-cv__line--focus').length === 1 && document.querySelector('.bbc-cv__line--focus')?.getAttribute('data-line') === '40', '');

  // 超限横条
  previewKind = 'truncated';
  setStage({ target: { path: '/ws/proj/out/big.log', focusId: 3 } });
  const trunc = await waitFor(() => (panel()?.textContent ?? '').includes('仅显示前 512 KB'));
  check('B9 超限：横条「仅显示前 512 KB」+ 用默认应用打开', trunc && (panel()?.textContent ?? '').includes('用默认应用打开'), '');
}

async function sectionC() {
  previewKind = 'md';
  setStage({ target: { path: '/ws/proj/README.md', focusId: 10 } });
  const ok = await waitFor(() => !!document.querySelector('[data-testid=bbc-file-preview] .agent-md .agent-md__h--1'));
  check('C1 markdown 无行号 → 默认预览渲染（标题 + 列表）', ok && document.querySelectorAll('[data-testid=bbc-file-preview] .agent-md li').length === 2, document.querySelector('[data-testid=bbc-file-preview] .agent-md')?.textContent?.slice(0, 60));
  document.querySelector<HTMLElement>('[data-testid=bbc-file-preview-md-toggle]')?.click();
  const src = await waitFor(() => rowsOf().length > 0);
  check('C2 切到源码 → 行号代码视图', src && rowsOf().length === 6, String(rowsOf().length));
  setStage({ target: { path: '/ws/proj/README.md', line: { start: 3 }, focusId: 11 } });
  const l = await waitFor(() => !!document.querySelector('[data-testid=bbc-file-preview] [data-line="3"].bbc-cv__line--focus'));
  check('C3 带行号的 markdown → 默认源码并高亮第 3 行', l, '');
}

async function sectionD() {
  previewKind = 'image';
  setStage({ target: { path: '/ws/proj/logo.png', focusId: 20 } });
  const img = await waitFor(() => !!document.querySelector('[data-testid=bbc-file-preview] img[alt="logo.png"]'));
  check('D1 图片 → asset <img>（alt=文件名）', img, document.querySelector('[data-testid=bbc-file-preview] img')?.getAttribute('src') ?? '');
  previewKind = 'binary';
  setStage({ target: { path: '/ws/proj/a.bin', focusId: 21 } });
  await waitFor(() => (panel()?.textContent ?? '').includes('二进制文件'));
  resetCalls();
  const btn = Array.from(document.querySelectorAll<HTMLElement>('[data-testid=bbc-file-preview] button')).find((b) => b.textContent?.includes('用默认应用打开'));
  btn?.click();
  await sleep(20);
  const op = callsOf('sys_open_path');
  check('D2 二进制 → 兜底文案 + 「用默认应用打开」→ sys_open_path', !!btn && op.length === 1 && op[0].args.path === '/ws/proj/a.bin', JSON.stringify(op));
  previewKind = 'error';
  setStage({ target: { path: '/ws/proj/gone.txt', focusId: 22 } });
  const err = await waitFor(() => (panel()?.textContent ?? '').includes('文件不存在或已被移动'));
  check('D3 读失败 → 显示壳侧错误文案 + 打开兜底', err && (panel()?.textContent ?? '').includes('用默认应用打开'), '');
}

async function sectionE() {
  // 右坞：有预览目标即出 tab；关 tab 清目标
  previewKind = 'text';
  useFilePreview.setState({ target: { path: '/ws/proj/src/a.rs', line: { start: 12 }, focusId: 30 } });
  setStage({ dock: true });
  const ok = await waitFor(() => !!document.querySelector('[data-testid=bbc-dock-preview-tab]'));
  const tab = document.querySelector('[data-testid=bbc-dock-preview-tab]');
  check('E1 右坞出「预览」tab：文件名 + 行号', ok && (tab?.textContent ?? '').includes('a.rs') && (tab?.textContent ?? '').includes(':12') && tab?.getAttribute('title') === '/ws/proj/src/a.rs', tab?.outerHTML.slice(0, 160));
  const focused = await waitFor(() => !!document.querySelector('[data-testid=bbc-file-preview] [data-line="12"].bbc-cv__line--focus'));
  check('E2 tab 内容=预览面板（定位第 12 行）', focused, '');
  document.querySelector<HTMLElement>('.agent-dock-tabs .ant-tabs-tab-remove')?.click();
  const closed = await waitFor(() => useFilePreview.getState().target === null);
  check('E3 关 tab → 清目标、tab 消失', closed && !document.querySelector('[data-testid=bbc-dock-preview-tab]'), String(useFilePreview.getState().target));
}

type Stage = { target?: FilePreviewTarget; dock?: boolean };
let setStageExternal: ((s: Stage) => void) | null = null;
function setStage(s: Stage) {
  setStageExternal?.(s);
}

const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
const session = { id: 's1', title: '会话', workspace: '/ws/proj', mode: 'auto-edit' } as unknown as AgentSessionMeta;

function App() {
  const [stage, update] = useState<Stage>({});
  setStageExternal = update;
  const done = useRef(false);
  useEffect(() => {
    if (done.current) return;
    done.current = true;
    (async () => {
      // 不在 App 自身的 passive effect 里同步改状态：让首帧先提交
      await sleep(30);
      sectionA();
      await sectionB();
      await sectionC();
      await sectionD();
      await sectionE();
      const fails = results.filter(([, ok]) => !ok).length;
      log(`\n==== ${results.length - fails}/${results.length} 通过${fails ? `，${fails} 失败` : ''} ====`);
      (window as unknown as { __done?: boolean }).__done = true;
      document.title = 'DONE';
    })();
  }, []);
  return (
    <ConfigProvider>
      <QueryClientProvider client={queryClient}>
        <WorkspaceProvider workspace="/ws/proj">
          <div className="panel" data-testid="panel-host" style={{ height: 480, display: 'flex', flexDirection: 'column' }}>
            {stage.target ? <FilePreviewPanel target={stage.target} /> : null}
          </div>
          {stage.dock ? (
            <div className="panel" data-testid="dock-host" style={{ height: 480 }}>
              <AgentRightDock session={session} runs={[]} />
            </div>
          ) : null}
        </WorkspaceProvider>
      </QueryClientProvider>
      <pre id="log" />
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
