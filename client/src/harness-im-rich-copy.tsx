/**
 * 走查夹具（临时不入库）：验证 2026-12-01「混排一起复制，粘贴重现」+ 灯箱复制图片——
 * ① copyMsgRich：混排 segs（text/img/file 交错）→ ClipboardItem plain+html 双写
 *   （html 含 data-bbc-rich 标记、图片内嵌 data URL、文件段带 data-fid 元数据）；
 * ② 模拟粘贴（ClipboardEvent+DataTransfer 携带标记 html）→ MessageInput 编辑器按段
 *   还原 → 点击发送 collectSendPlan：文字投影/图片小件字节/文件小件齐全且顺序交错；
 * ③ 灯箱工具条「复制图片」按钮渲染与写入（copyImageFromSrc → image/png）。
 * 打桩：fetch 拦 /files/ticket/*（票据 JSON）与 /files/dl（1x1 PNG blob），免服务端；
 * ClipboardItem/navigator.clipboard 捕获 promise 值（OS 剪贴板浏览器自动化不可控，
 * 逻辑链路等价验证；真机手势+OS 剪贴板另行真机走查）。
 */
import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Button, ConfigProvider, Space, Typography } from 'antd';
import { MessageInput } from './features/im/components/MessageInput';
import { InlineImageSeg } from './features/im/components/RichContent';
import { copyMsgRich, parseRichPasteHtml } from './features/im/utils/richClipboard';
import type { ContentSeg, Message, RichSendPlan } from './features/im/model/types';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

/* 1x1 PNG（剪贴板/票据打桩共用字节）；PDF 最小样（文件段下载分流） */
const PNG_B64 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
const PNG_BYTES = Uint8Array.from(atob(PNG_B64), (c) => c.charCodeAt(0));
const PDF_BYTES = Uint8Array.from(Array.from('%PDF-1.4\n%%EOF'), (c) => c.charCodeAt(0));

/* ── fetch 打桩：文件票据/下载免服务端（票据回传携带 fid，下载按 fid 分流类型——
 *    真实服务端回的是文件真实 content-type，insertRichFiles 按 MIME 判 img/file）── */
const origFetch = window.fetch.bind(window);
window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
  const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
  if (url.includes('/files/dl')) {
    const isDoc = url.includes('doc');
    const bytes = isDoc ? PDF_BYTES : PNG_BYTES;
    return new Response(bytes.slice().buffer as ArrayBuffer, {
      headers: { 'content-type': isDoc ? 'application/pdf' : 'image/png' },
    });
  }
  const m = url.match(/\/files\/ticket\/([^/?]+)/);
  if (m) {
    return new Response(
      JSON.stringify({ code: 0, data: { url: `/api/v1/files/dl?t=mock-${m[1]}`, expiresIn: 120 } }),
      { headers: { 'content-type': 'application/json' } },
    );
  }
  return origFetch(input as RequestInfo, init);
};

/* ── 剪贴板打桩：捕获 ClipboardItem promise 值 ── */
let capturedItems: Record<string, Promise<Blob | string>> | null = null;
let clipboardWriteOk = true;
class FakeClipboardItem {
  constructor(items: Record<string, Blob | Promise<Blob>>) {
    capturedItems = items as unknown as Record<string, Promise<Blob | string>>;
  }
}
(window as unknown as { ClipboardItem: unknown }).ClipboardItem = FakeClipboardItem;
Object.defineProperty(navigator, 'clipboard', {
  configurable: true,
  value: {
    write: async () => {
      if (!clipboardWriteOk) throw new Error('stub write denied');
    },
    writeText: async (t: string) => {
      (window as unknown as { __textCaptured?: string }).__textCaptured = t;
    },
  },
});

/** 混排样例消息（text/img/file 交错；file_id 均走打桩票据） */
const MIX_MSG: Message = {
  msgId: 'm1',
  convId: 'c-copy',
  seq: 1,
  clientMsgId: 'cm1',
  senderId: 'u2',
  senderName: '同事甲',
  type: 'text',
  body: {
    text: '前文\n中文\n后文',
    segs: [
      { t: 'text', s: '前文\n' },
      { t: 'img', file_id: 'img1', name: '截图.png', width: 640, height: 480 },
      { t: 'text', s: '中文\n' },
      { t: 'file', file_id: 'doc1', name: '报告.pdf', size: 12345, ext: 'pdf' },
      { t: 'text', s: '后文' },
    ] as ContentSeg[],
  },
  status: 1,
  ts: Date.now(),
};

/* ── ① 复制探针 ── */
async function runCopyProbe() {
  capturedItems = null;
  const ok = await copyMsgRich(MIX_MSG, '旧版兜底文案');
  log(`1 复制调用=${ok ? '✅' : '❌'}（富写入通道已发起）`);
  const cap = capturedItems;
  if (!cap) {
    log('1 ❌ ClipboardItem 未捕获到值');
    return;
  }
  const html = await (cap['text/html'] as unknown as Promise<string>);
  const plain = await (cap['text/plain'] as unknown as Promise<string>);
  const c1 = html.includes('data-bbc-rich="1"');
  const c2 = html.includes('<img data-bbc-rich-seg="img" src="data:image/png;base64,');
  const c3 = html.includes('data-fid="doc1"') && html.includes('data-name="报告.pdf"');
  const c4 = plain === '前文\n[图片]中文\n[文件]报告.pdf后文';
  log(`1 html 标记=${c1 ? '✅' : '❌'} 图片dataURL=${c2 ? '✅' : '❌'} 文件元数据=${c3 ? '✅' : '❌'}`);
  log(`1 plain 投影=${c4 ? '✅' : `❌（${JSON.stringify(plain)}）`}`);
  log(`1 html 原文：${html.slice(0, 400)}`);

  /* ② 粘贴重现：携带该 html 的 synthetic paste 打进下方编辑器 */
  const ed = document.querySelector('[data-testid=chat-input-rich]') as HTMLElement | null;
  if (!ed) {
    log('2 ❌ 未找到混排编辑器');
    return;
  }
  const dt = new DataTransfer();
  dt.setData('text/html', html);
  ed.focus();
  ed.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
  await new Promise((r) => setTimeout(r, 300)); // 文件段取票下载异步插入
  log('2 已派发 paste（html 标记内容），等待发送断言');
}

/* ── ② 发送计划断言（MessageInput onSendRich 回调捕获） ── */
let capturedPlan: RichSendPlan | null = null;
async function runSendAssert() {
  const plan = capturedPlan;
  if (!plan) {
    log('2 ❌ 无发送计划（先「复制→模拟粘贴」再点编辑器「发送」）');
    return;
  }
  const kinds = plan.segs.map((s) => s.t).join(',');
  const c1 = plan.text === '前文\n中文\n后文';
  const c2 = kinds === 'text,img,text,file,text';
  const img = plan.smalls.find((s) => s.kind === 'img');
  const doc = plan.smalls.find((s) => s.kind === 'file');
  const c3 = !!img && img.file.size === PNG_BYTES.length && img.file.type === 'image/png';
  // 文件段经打桩票据下载重现（stub 按 fid 回 PDF 字节）——断言字节已取回且 ext 保留
  const c4 = !!doc && doc.ext === 'pdf' && doc.file.size === PDF_BYTES.length;
  log(`2 文字投影=${c1 ? '✅' : `❌（${JSON.stringify(plan.text)}）`} segs 顺序=${c2 ? '✅' : `❌（${kinds}）`}`);
  log(`2 图片小件字节=${c3 ? '✅' : '❌'} 文件小件取回=${c4 ? '✅' : '❌'}`);

  /* 解析双检：无标记 html 放过（交通用粘贴分支）；有标记嵌套结构解析出项 */
  const foreign = await parseRichPasteHtml('<div><b>外部富文本</b><span style="color:red">无标记</span></div>');
  const nested = await parseRichPasteHtml('<div data-bbc-rich="1">外层<span>包裹</span></div>');
  log(
    `2 无标记放过=${foreign === null ? '✅' : '❌ 误拦'}；嵌套解析=${nested?.length === 2 && nested[0].t === 'text' ? '✅' : '❌'}`,
  );
}

/* ── ③ 灯箱复制图片 ── */
async function runLightboxCopy() {
  const btn = document.querySelector('[data-testid=lightbox-copy]') as HTMLElement | null;
  if (!btn) {
    log('3 ❌ 灯箱工具条无复制按钮（先点开下方小图的灯箱）');
    return;
  }
  capturedItems = null;
  btn.click();
  await new Promise((r) => setTimeout(r, 300));
  const cap = capturedItems;
  const png: unknown = cap?.['image/png'];
  const blob: unknown = png instanceof Promise ? await png : png;
  const ok =
    blob instanceof Blob && blob.type === 'image/png' && blob.size === PNG_BYTES.length;
  log(`3 灯箱复制图片=${ok ? '✅（image/png 字节就位）' : '❌'}`);
}

function App() {
  const [draft, setDraft] = useState('');
  const dataUrl = `data:image/png;base64,${PNG_B64}`;
  return (
    <ConfigProvider>
      <div className="panel">
        <Typography.Title level={5}>① 复制混排 → ② 模拟粘贴 → 发送计划断言</Typography.Title>
        <Space wrap style={{ marginBottom: 8 }}>
          <Button data-testid="copy-run" onClick={() => void runCopyProbe()}>
            复制→模拟粘贴
          </Button>
          <Button data-testid="send-assert" onClick={() => void runSendAssert()}>
            断言发送计划（先点发送）
          </Button>
        </Space>
        <div data-testid="input-host">
          <MessageInput
            convId="c-copy"
            draft={draft}
            onDraftChange={setDraft}
            onSend={() => true}
            onSendRich={(plan) => {
              capturedPlan = plan;
              log(`2 已捕获发送计划：text=${JSON.stringify(plan.text)} segs=${plan.segs.map((s) => s.t).join(',')} smalls=${plan.smalls.length} bigs=${plan.bigs.length}`);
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
      </div>
      <div className="panel">
        <Typography.Title level={5}>③ 灯箱复制图片（compose 小图 → 点开灯箱 → 工具条「复制图片」）</Typography.Title>
        <Button data-testid="lightbox-copy-run" onClick={() => void runLightboxCopy()}>
          断言灯箱复制
        </Button>
        <div data-testid="lightbox-host" style={{ marginTop: 8 }}>
          <InlineImageSeg seg={{ t: 'img', file_id: '', name: '样例.png', width: 640, height: 480 }} mode="compose" previewUrl={dataUrl} />
        </div>
      </div>
      <div className="panel">
        <Button data-testid="err-check" onClick={() => log(`页面错误=${(window as unknown as { __errs: string[] }).__errs.length === 0 ? '✅ 无' : `❌ ${(window as unknown as { __errs: string[] }).__errs.join(' | ')}`}`)}>
          错误检查
        </Button>
        <pre id="log" />
      </div>
    </ConfigProvider>
  );
}

createRoot(document.getElementById('root')!).render(<App />);
