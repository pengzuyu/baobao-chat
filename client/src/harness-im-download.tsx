/**
 * 走查夹具：验证 2026-12-03「聊天文件下载落盘 + 本机副本 + 粘贴任意类型文件」。
 *
 * 背景：三处下载入口走 window.open(票据,'_blank')，桌面壳对新窗口一律丢弃——点下载毫无
 * 反应。改造后卡片动作按「本机副本」而定，下载走壳侧流式落盘。本夹具在纯浏览器里用假
 * Tauri IPC（harness-fake-tauri）把整条链跑通：
 *  A. FileCardSeg 三态静态渲染（下载/定位/下载中）；
 *  B. RichContent 文件卡全链路：批量查询合并 → 点击下载（参数名）→ 进度事件 → 完成转定位
 *     → 定位失败作废登记回落重下 → 失败事件 → rememberLocalCopy 即时生效；
 *  C. MessageInput 粘贴：普通模式任意类型插卡（截图类改名、原名保留）+ 机器人模式落盘转
 *     路径引用；
 *  D. store.sendRich：带来源路径的上传成功后登记本机副本，自己发出的文件卡不出下载箭头；
 *  E. 纯函数：进度文案 / savePastedFile 分流 / useRichEditor localPath 贯通。
 * 真机落盘与事件由壳侧单测（downloads::tests 真实 TCP）+ 真机走查覆盖。
 */
import './harness-fake-tauri';
import { useEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Button, ConfigProvider, Space, Typography } from 'antd';
import { FileCardSeg, RichContent } from './features/im/components/RichContent';
import { MessageInput } from './features/im/components/MessageInput';
import { useRichEditor } from './features/im/components/useRichEditor';
import { useImStore } from './features/im/store/im';
import { downloadPctText, rememberLocalCopy, revealLabel, useFileCopyStore } from './features/im/utils/fileDownload';
import { savePastedFile } from './shared/attachments';
import { localClearAll } from './shared/api/localdb';
import { callsOf, emit, resetCalls, setFakeInvoke } from './harness-fake-tauri';
import type { RichSendPlan } from './features/im/model/types';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

/* ── 壳侧状态打桩：登记表 / 文件存在性 / 定位失败开关 ── */
const registry = new Map<string, string>([
  ['f-known', '/ws/existing.docx'],
  ['f-stale', '/ws/gone.xlsx'],
]);
const existing = new Set<string>(['/ws/existing.docx']);
let revealFailFor: string | null = null;

setFakeInvoke((cmd, args) => {
  switch (cmd) {
    case 'sys_file_copies_get': {
      const items: Array<{ fileId: string; path: string }> = [];
      for (const id of args.fileIds as string[]) {
        const p = registry.get(id);
        if (p && existing.has(p)) items.push({ fileId: id, path: p });
        else if (p) registry.delete(id); // 壳侧顺手清失效登记
      }
      return { items };
    }
    case 'sys_file_copy_put':
      registry.set(args.fileId as string, args.path as string);
      return null;
    case 'sys_file_copy_forget':
      registry.delete(args.fileId as string);
      return null;
    case 'sys_download_file':
      return { path: `/ws/downloads/${args.name as string}` };
    case 'sys_reveal_path':
      if (revealFailFor !== null && args.path === revealFailFor) throw `定位失败：${args.path as string}`;
      return null;
    case 'agent_save_attachment':
      return { path: `/ws/inbox/${args.name as string}` };
    case 'agent_paste_image': {
      // 与壳侧嗅探同口径：只认 png/jpeg/gif/webp 魔数
      const head = atob(args.dataBase64 as string).charCodeAt(0);
      if (![0x89, 0xff, 0x47, 0x52].includes(head)) throw '剪贴板内容不是支持的图片格式';
      return { path: '/ws/inbox/paste-1.png' };
    }
    case 'agent_attach_stat':
      return {
        items: (args.paths as string[]).map((p) => ({
          path: p,
          name: p.split('/').pop(),
          size: 9,
          kind: p.endsWith('.png') ? 'image' : 'file',
        })),
      };
    default:
      throw new Error(`fake ipc：未实现的命令 ${cmd}`);
  }
});

/* ── fetch 打桩：票据 / 秒传预检免服务端 ── */
const origFetch = window.fetch.bind(window);
window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  const json = (data: unknown) =>
    new Response(JSON.stringify({ code: 0, data, trace_id: 'harness' }), { headers: { 'content-type': 'application/json' } });
  const m = url.match(/\/files\/ticket\/([^/?]+)/);
  if (m) return json({ url: `/api/v1/files/dl?t=mock-${m[1]}`, expiresIn: 120 });
  if (url.includes('/files/check')) return json({ file_id: 'srv-777', dedup: true });
  return origFetch(input as RequestInfo, init);
};

/* ── 断言与工具 ── */
const results: Array<[string, boolean, string]> = [];
const check = (name: string, ok: boolean, detail = '') => {
  results.push([name, ok, detail]);
  log(`${ok ? '✅' : '❌'} ${name}${ok ? '' : ` — ${detail}`}`);
};
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
const bodyText = () => document.body.innerText;

const SVG_DOWNLOAD = 'svg.lucide-arrow-down-to-line';
const SVG_LOCATE = 'svg.lucide-folder-open';
const iconOf = (card: Element | undefined | null): string =>
  card?.querySelector(SVG_LOCATE) ? 'locate' : card?.querySelector(SVG_DOWNLOAD) ? 'download' : 'none';
const rcHost = () => document.querySelector('[data-testid=rc-host]');
const cardNamed = (name: string) =>
  Array.from(rcHost()?.querySelectorAll<HTMLElement>('[data-testid^=rich-file-card]') ?? []).find((c) => (c.textContent ?? '').includes(name));
const isDownloading = () => !!rcHost()?.querySelector('[data-testid=rich-file-card-downloading]');
const pctText = () => rcHost()?.querySelector('[data-testid=rich-file-pct]')?.textContent ?? '';

let capturedPlan: RichSendPlan | null = null;
const editorEl = () => document.querySelector<HTMLElement>('[data-testid=chat-input-rich]');
const pasteFiles = (files: File[]): boolean => {
  const dt = new DataTransfer();
  files.forEach((f) => dt.items.add(f));
  const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
  editorEl()!.dispatchEvent(ev);
  return ev.defaultPrevented;
};
const editorCardNames = () =>
  Array.from(document.querySelectorAll('[data-testid=input-host] [data-testid^=rich-file-card]')).map((c) => c.textContent ?? '');

type Stage = 'none' | 'rc' | 'paste' | 'agent' | 'own' | 'probe';
let setStageRef: ((s: Stage) => void) | null = null;
/** 切换渲染阶段并等一拍（React 提交 + 副作用 + 合并查询的 setTimeout(0)） */
async function go(s: Stage, ms = 80): Promise<void> {
  setStageRef?.(s);
  await sleep(ms);
}

async function sectionA() {
  const cardIn = (id: string) => document.querySelector(`[data-testid="${id}"] [data-testid^=rich-file-card]`);
  const dl = cardIn('card-dl');
  const locate = cardIn('card-locate');
  const ing = cardIn('card-dl-ing');
  check('A1 下载态：下载箭头 + 提示', iconOf(dl) === 'download' && dl?.getAttribute('title') === '点击下载到工作空间 downloads/', dl?.outerHTML.slice(0, 160));
  check(
    'A2 定位态：文件夹图标、无下载箭头 + 平台措辞',
    iconOf(locate) === 'locate' && !locate?.querySelector(SVG_DOWNLOAD) && locate?.getAttribute('title') === revealLabel(),
    locate?.outerHTML.slice(0, 160),
  );
  check(
    'A3 下载中：字节数替代图标 + -downloading 标记',
    ing?.getAttribute('data-testid') === 'rich-file-card-downloading' && ing?.querySelector('[data-testid=rich-file-pct]')?.textContent === '已收 25 B',
    ing?.outerHTML.slice(0, 160),
  );
}

async function sectionB() {
  await go('rc');
  const gets = callsOf('sys_file_copies_get');
  check('B1 三张卡挂载只发一次批量查询（合并 invoke）', gets.length === 1 && (gets[0].args.fileIds as string[]).length === 3, JSON.stringify(gets));
  check('B2 已登记且文件仍在 → 定位图标', iconOf(cardNamed('已有的.docx')) === 'locate');
  check('B3 未登记 / 登记已失效 → 下载图标', iconOf(cardNamed('季度报告.pdf')) === 'download' && iconOf(cardNamed('失效的.xlsx')) === 'download');
  resetCalls();
  cardNamed('季度报告.pdf')!.click();
  await sleep(60);
  const dl = callsOf('sys_download_file');
  check(
    'B4 点击 → sys_download_file（url 已拼 API origin / name / fileId）',
    dl.length === 1 && String(dl[0].args.url).endsWith('/api/v1/files/dl?t=mock-f1') && dl[0].args.name === '季度报告.pdf' && dl[0].args.fileId === 'f1',
    JSON.stringify(dl),
  );
  check('B5 下载中：进度态卡片 + 「已收 0 B」', isDownloading() && pctText() === '已收 0 B', pctText());
  rcHost()?.querySelector<HTMLElement>('[data-testid=rich-file-card-downloading]')?.click();
  await sleep(30);
  check('B5b 下载中再点不重复发起', callsOf('sys_download_file').length === 1);
  emit('download://progress', { fileId: 'f1', received: 512, total: 1024 });
  await sleep(20);
  check('B6 进度事件 → 50%', pctText() === '50%', pctText());
  emit('download://done', { fileId: 'f1', path: '/ws/downloads/季度报告.pdf' });
  await sleep(60);
  check(
    'B7 完成事件 → 定位图标 + 进度态收起 + 完成提示（带打开入口）',
    iconOf(cardNamed('季度报告.pdf')) === 'locate' && !isDownloading() && bodyText().includes('已保存到工作空间 downloads/') && bodyText().includes(revealLabel()),
    pctText(),
  );
  resetCalls();
  cardNamed('季度报告.pdf')!.click();
  await sleep(40);
  const rv = callsOf('sys_reveal_path');
  check('B8 再点卡 → sys_reveal_path(落盘路径)', rv.length === 1 && rv[0].args.path === '/ws/downloads/季度报告.pdf', JSON.stringify(rv));
  // 模拟壳侧已登记；随后让定位失败（文件被移走/删除）
  registry.set('f1', '/ws/downloads/季度报告.pdf');
  revealFailFor = '/ws/downloads/季度报告.pdf';
  resetCalls();
  cardNamed('季度报告.pdf')!.click();
  await sleep(80);
  check(
    'B9 定位失败 → 作废登记 + 回落重新下载（进入进度态）',
    callsOf('sys_file_copy_forget').length === 1 && callsOf('sys_download_file').length === 1 && isDownloading(),
    JSON.stringify({ forget: callsOf('sys_file_copy_forget').length, dl: callsOf('sys_download_file').length, downloading: isDownloading() }),
  );
  revealFailFor = null;
  emit('download://failed', { fileId: 'f1', path: '/ws/downloads/季度报告.pdf', error: '下载失败（HTTP 404）' });
  await sleep(60);
  check('B10 失败事件 → 进度态收起 + 错误提示 + 卡片回落下载图标', !isDownloading() && bodyText().includes('下载失败（HTTP 404）') && iconOf(cardNamed('季度报告.pdf')) === 'download');
  resetCalls();
  rememberLocalCopy('f2', '/tmp/own.pdf');
  await sleep(30);
  const put = callsOf('sys_file_copy_put');
  check(
    'B11 rememberLocalCopy → store 即时可见 + 回填壳侧登记',
    useFileCopyStore.getState().copies.f2 === '/tmp/own.pdf' && put.length === 1 && put[0].args.fileId === 'f2' && put[0].args.path === '/tmp/own.pdf',
    JSON.stringify(put),
  );
}

async function sectionC() {
  await go('paste');
  const prevented = pasteFiles([new File(['hi'], 'notes.txt', { type: 'text/plain' })]);
  await sleep(60);
  const afterTxt = editorCardNames();
  check('C1 普通模式粘贴 txt：被拦截（defaultPrevented）+ 编辑器出现文件卡', prevented && afterTxt.some((t) => t.includes('notes.txt')), JSON.stringify(afterTxt));
  const png = [137, 80, 78, 71, 13, 10, 26, 10];
  pasteFiles([
    new File([new Uint8Array(png)], 'image.png', { type: 'image/png' }),
    new File([new Uint8Array(png)], 'photo.jpg', { type: 'image/jpeg' }),
  ]);
  await sleep(80);
  capturedPlan = null;
  // antd Button 会在两个汉字之间插空格（「发 送」），比较时去掉空白
  const sendBtn = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-testid=input-host] button')).find(
    (b) => (b.textContent ?? '').replace(/\s/g, '') === '发送',
  );
  sendBtn?.click();
  await sleep(60);
  // 捕获点在 React 回调里，控制流分析看不见赋值：经函数读回避免被收窄成 never
  const smalls: RichSendPlan['smalls'] = (capturedPlan as RichSendPlan | null)?.smalls ?? [];
  const byName = (re: RegExp) => smalls.find((s) => re.test(s.file.name));
  check(
    'C2 发送计划：三类文件齐全；截图类改名「截图-时间戳」、原文件名保留',
    smalls.length === 3 && !!byName(/^notes\.txt$/) && !!byName(/^截图-\d{8}-\d{6}\.png$/) && !!byName(/^photo\.jpg$/) && smalls.map((s) => s.kind).join(',') === 'file,img,img',
    JSON.stringify(smalls.map((s) => `${s.kind}:${s.file.name}`)),
  );
  check('C3 剪贴板文件没有本机路径（localPath 全空）', smalls.length === 3 && smalls.every((s) => s.localPath === undefined));
}

async function sectionC2() {
  await go('agent');
  resetCalls();
  const prevented = pasteFiles([new File(['%PDF-1.4 spec'], 'spec.pdf', { type: 'application/pdf' })]);
  await sleep(150);
  const sa = callsOf('agent_save_attachment');
  check(
    'C4 机器人模式粘贴 pdf：拦截 → agent_save_attachment（原文件名 + base64）',
    prevented && sa.length === 1 && sa[0].args.name === 'spec.pdf' && sa[0].args.dataBase64 === btoa('%PDF-1.4 spec'),
    JSON.stringify(sa.map((c) => c.args.name)),
  );
  const names = editorCardNames();
  check('C5 落盘路径经 stat 进编辑器（路径引用卡片）', callsOf('agent_attach_stat').length === 1 && names.some((t) => t.includes('spec.pdf')), JSON.stringify(names));
}

async function sectionD() {
  await go('none', 40);
  resetCalls();
  const file = new File(['%PDF-1.4 own'], 'own.pdf', { type: 'application/pdf' });
  useImStore.getState().sendRich('c-dl', {
    text: '',
    segs: [{ t: 'file', file_id: '', name: 'own.pdf', size: 12, ext: 'pdf' }],
    smalls: [{ file, segIdx: 0, kind: 'file', ext: 'pdf', localPath: '/tmp/own.pdf' }],
    bigs: [],
  });
  await sleep(500);
  const put = callsOf('sys_file_copy_put');
  check(
    'D1 上传成功（秒传命中 srv-777）→ sys_file_copy_put(fileId, 来源路径)',
    put.length === 1 && put[0].args.fileId === 'srv-777' && put[0].args.path === '/tmp/own.pdf',
    JSON.stringify(put),
  );
  const msg = useImStore.getState().messagesByConv['c-dl']?.[0];
  const seg = msg && 'segs' in msg.body ? msg.body.segs?.[0] : undefined;
  check(
    'D2 气泡段回填 file_id + 本机副本即时进 store',
    !!seg && seg.t === 'file' && seg.file_id === 'srv-777' && useFileCopyStore.getState().copies['srv-777'] === '/tmp/own.pdf',
    JSON.stringify(msg?.body),
  );
  resetCalls();
  await go('own');
  const card = document.querySelector('[data-testid=own-host] [data-testid^=rich-file-card]');
  check(
    'D3 自己发出的文件卡：定位图标、无下载箭头，且不再查壳（副本已知）',
    iconOf(card) === 'locate' && !card?.querySelector(SVG_DOWNLOAD) && callsOf('sys_file_copies_get').length === 0,
    card?.outerHTML.slice(0, 200),
  );
}

async function sectionE() {
  check(
    'E1 进度文案：已知长度=百分比，未知=已收字节数',
    downloadPctText({ received: 512, total: 1024, path: '' }) === '50%' && downloadPctText({ received: 512, total: null, path: '' }).startsWith('已收 512'),
  );
  resetCalls();
  const png = new File([new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10])], 'image.png', { type: 'image/png' });
  const bmp = new File([new Uint8Array([66, 77, 1, 2])], 'pic.bmp', { type: 'image/bmp' });
  const doc = new File(['abc'], 'readme.md', { type: 'text/markdown' });
  const p1 = await savePastedFile(png, 100 * 1024 * 1024);
  const p2 = await savePastedFile(bmp, 100 * 1024 * 1024);
  const p3 = await savePastedFile(doc, 100 * 1024 * 1024);
  const names = callsOf('agent_save_attachment').map((c) => c.args.name);
  check(
    'E2 savePastedFile 分流：png 走嗅探命名；bmp 嗅探不认 → 保留原名落盘；非图片保留原名',
    p1 === '/ws/inbox/paste-1.png' && callsOf('agent_paste_image').length === 2 && p2 === '/ws/inbox/pic.bmp' && p3 === '/ws/inbox/readme.md' && names.join(',') === 'pic.bmp,readme.md',
    JSON.stringify({ p1, p2, p3, names }),
  );
  let emptyErr = '';
  try {
    await savePastedFile(new File([], 'empty.txt', { type: 'text/plain' }), 100 * 1024 * 1024);
  } catch (e) {
    emptyErr = e instanceof Error ? e.message : String(e);
  }
  check('E3 空文件报错文案', emptyErr.includes('空文件'), emptyErr);
  await go('probe', 120);
}

/** useRichEditor localPath 贯通探针（insertFile → collectSendPlan）；probe 阶段挂载即断言 */
function Probe() {
  const probe = useRichEditor();
  const hostRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const ed = document.createElement('div');
    ed.setAttribute('contenteditable', 'true');
    hostRef.current!.appendChild(ed);
    probe.edRef.current = ed as HTMLDivElement;
    // 插入位置跟随光标（focus 后光标在开头，第二次会插到前面）——按文件名对位，不依赖顺序
    probe.insertFile(new File(['x'], 'with-path.pdf', { type: 'application/pdf' }), 'file', '/tmp/a.pdf');
    probe.insertFile(new File(['x'], 'no-path.pdf', { type: 'application/pdf' }), 'file');
    const smalls = probe.collectSendPlan().smalls;
    const withPath = smalls.find((s) => s.file.name === 'with-path.pdf');
    const noPath = smalls.find((s) => s.file.name === 'no-path.pdf');
    check(
      'E4 useRichEditor：带路径插入 → 发送计划 smalls 携带 localPath；不带=空',
      smalls.length === 2 && withPath?.localPath === '/tmp/a.pdf' && noPath?.localPath === undefined,
      JSON.stringify(smalls.map((s) => [s.file.name, s.localPath])),
    );
    probe.clear();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  return <div ref={hostRef} data-testid="probe-host" />;
}

async function runAll() {
  results.length = 0;
  log('── 走查开始 ──');
  await sectionA();
  await sectionB();
  await sectionC();
  await sectionC2();
  await sectionD();
  await sectionE();
  await go('none', 40);
  await localClearAll(); // D 段触发的 outbox 行不留给其它夹具
  const failed = results.filter(([, ok]) => !ok);
  const errs = (window as unknown as { __errs: string[] }).__errs;
  log(`── 结束：${results.length - failed.length}/${results.length} 通过；页面错误 ${errs.length} 条${errs.length ? '：' + errs.join(' | ') : ''}──`);
  (window as unknown as { __harnessDone?: boolean }).__harnessDone = true;
  document.title = failed.length === 0 && errs.length === 0 ? 'PASS' : `FAIL:${failed.length}/${results.length}`;
}

const RC_SEGS = [
  { t: 'text' as const, s: '文件：' },
  { t: 'file' as const, file_id: 'f1', name: '季度报告.pdf', size: 1024, ext: 'pdf' },
  { t: 'file' as const, file_id: 'f-known', name: '已有的.docx', size: 10, ext: 'docx' },
  { t: 'file' as const, file_id: 'f-stale', name: '失效的.xlsx', size: 10, ext: 'xlsx' },
];
const OWN_SEGS = [{ t: 'file' as const, file_id: 'srv-777', name: 'own.pdf', size: 12, ext: 'pdf' }];

function App() {
  const [stage, setStage] = useState<Stage>('none');
  const [draft, setDraft] = useState('');
  setStageRef = setStage;
  useEffect(() => {
    void runAll();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  return (
    <ConfigProvider>
      <div className="panel">
        <Typography.Title level={5}>A. FileCardSeg 三态</Typography.Title>
        <Space wrap>
          <span data-testid="card-dl">
            <FileCardSeg name="待下载.pdf" size={1024} ext="pdf" />
          </span>
          <span data-testid="card-locate">
            <FileCardSeg name="已副本.docx" size={10} ext="docx" action="locate" />
          </span>
          <span data-testid="card-dl-ing">
            <FileCardSeg name="下载中.zip" size={4096} ext="zip" downloading={{ received: 25, total: null, path: '/ws/x' }} />
          </span>
        </Space>
      </div>
      {stage === 'rc' ? (
        <div className="panel" data-testid="rc-host">
          <Typography.Title level={5}>B. RichContent 文件卡全链路</Typography.Title>
          <RichContent segs={RC_SEGS} />
        </div>
      ) : null}
      {stage === 'paste' || stage === 'agent' ? (
        <div className="panel" data-testid="input-host">
          <Typography.Title level={5}>C. 粘贴（{stage === 'agent' ? '机器人模式' : '普通模式'}）</Typography.Title>
          <MessageInput
            key={stage}
            convId={`c-${stage}`}
            agentMode={stage === 'agent'}
            draft={draft}
            onDraftChange={setDraft}
            onSend={() => true}
            onSendRich={(plan) => {
              capturedPlan = plan;
              return true;
            }}
            replyTo={null}
            onCancelReply={() => undefined}
            editing={null}
            onCancelEdit={() => undefined}
            onEditSubmit={() => undefined}
            mentionCandidates={[]}
          />
        </div>
      ) : null}
      {stage === 'own' ? (
        <div className="panel" data-testid="own-host">
          <Typography.Title level={5}>D. 自己发出的文件卡</Typography.Title>
          <RichContent segs={OWN_SEGS} />
        </div>
      ) : null}
      {stage === 'probe' ? (
        <div className="panel">
          <Probe />
        </div>
      ) : null}
      <div className="panel">
        <Button data-testid="rerun" onClick={() => void runAll()}>
          重新走查
        </Button>
        <span id="summary" style={{ marginLeft: 12 }} />
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
