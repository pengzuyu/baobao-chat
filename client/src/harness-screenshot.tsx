/**
 * 走查夹具（临时不入库）：验证 2026-12-09 截图覆盖窗——
 * ① 挂载即取 shot_info（不调 shot_start，那会把自己关掉）并铺全屏图；
 * ② 拖拽选区 → 尺寸角标 → 工具条出现；
 * ③ 拖选区内部=整体平移（标注随动）；拖右下把手=缩放；
 * ④ 画矩形/箭头标注（canvas 合成像素要真的变）；文字工具点选区出输入框；
 * ⑤ Esc 三段：撤标注 → 退回重选 → 退出（shot_cancel）；
 * ⑥ 双击选区 → shot_chunk 分块送**标注层**透明 PNG（尺寸=选区×scale，只含标注色、不含底图——
 *    底图跨源进 canvas 必污染，成品由壳侧裁切合成）+ shot_finish 带 CSS 像素选区；
 *    无标注时零块直走 shot_finish。
 * 假 IPC 走 harness-fake-tauri（必须第一个 import）；innerWidth/innerHeight 重定义为 800×500。
 */
import './harness-fake-tauri';
import { useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { callsOf, resetCalls, setFakeInvoke } from './harness-fake-tauri';
import { ScreenshotOverlay } from './features/im/components/ScreenshotOverlay';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};
const ok = (c: boolean) => (c ? '✅' : '❌');

// 视口=800×500（组件按 innerWidth/innerHeight 算画布与边界）
Object.defineProperty(window, 'innerWidth', { value: 800, configurable: true });
Object.defineProperty(window, 'innerHeight', { value: 500, configurable: true });

/** 假全屏图：800×500 逻辑（scale=2 → 1600×1000 物理），纯灰底 + 左上角红块（成品裁切对位用） */
// 组件改为先 fetch 探活再交 <img>（拿 HTTP 状态排错）：夹具把 asset:// 的 fetch 桩成 200 空体
const realFetch = window.fetch.bind(window);
window.fetch = (input: RequestInfo | URL, init?: RequestInit) =>
  String(input).startsWith('asset://') ? Promise.resolve(new Response(new Blob([makeFullImage()], { type: 'image/png' }), { status: 200 })) : realFetch(input, init);

let _fullCache = '';
function makeFullImage(): string {
  if (_fullCache) return _fullCache;
  const c = document.createElement('canvas');
  c.width = 1600;
  c.height = 1000;
  const ctx = c.getContext('2d')!;
  ctx.fillStyle = '#808080';
  ctx.fillRect(0, 0, 1600, 1000);
  ctx.fillStyle = '#ff0000';
  ctx.fillRect(0, 0, 200, 200); // 左上 100×100 逻辑像素红块
  _fullCache = c.toDataURL('image/png');
  return _fullCache;
}

let finishPng = '';
let finishChunks = 0;
let finishSel: Record<string, unknown> = {};
const chunks: string[] = [];

setFakeInvoke((cmd, args) => {
  if (cmd === 'shot_info') {
    return { full: '/private/var/folders/xx/T/baobaochat-shot/full-1.png', width: 800, height: 500, scale: 2, pxWidth: 1600, pxHeight: 1000, fileOk: true, fileLen: 2400000 };
  }
  if (cmd === 'shot_chunk') {
    chunks.push(String(args.dataBase64));
    return 0;
  }
  if (cmd === 'shot_finish') {
    finishPng = chunks.join('');
    finishChunks = chunks.length;
    finishSel = { ...args } as Record<string, unknown>;
    chunks.length = 0;
    return null;
  }
  if (cmd === 'shot_cancel') return null;
  if (cmd.startsWith('plugin:window|')) return null;
  throw new Error(`fake ipc 未配置：${cmd}`);
});
// convertFileSrc 返回 asset://…，夹具里把 HTMLImageElement.prototype.src 的 setter 包一层：
// asset:// 开头的改指假全屏图 dataURL，其余原样（new Image() 得到的仍是真 <img>，drawImage 可用）
const srcDesc = Object.getOwnPropertyDescriptor(HTMLImageElement.prototype, 'src')!;
const realSetter = srcDesc.set!;
Object.defineProperty(HTMLImageElement.prototype, 'src', {
  configurable: true,
  get: srcDesc.get,
  set(this: HTMLImageElement, v: string) {
    realSetter.call(this, v.startsWith('asset://') ? makeFullImage() : v);
  },
});
function pointer(target: Element, type: string, x: number, y: number, extra: PointerEventInit = {}): void {
  target.dispatchEvent(
    new PointerEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, pointerId: 1, isPrimary: true, button: 0, buttons: type === 'pointerup' ? 0 : 1, ...extra }),
  );
}
function drag(target: Element, x1: number, y1: number, x2: number, y2: number, steps = 4): void {
  pointer(target, 'pointerdown', x1, y1);
  for (let i = 1; i <= steps; i++) {
    pointer(target, 'pointermove', x1 + ((x2 - x1) * i) / steps, y1 + ((y2 - y1) * i) / steps);
  }
  pointer(target, 'pointerup', x2, y2);
}
function key(k: string): void {
  window.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
}
const host = () => document.querySelector('#shot-host > div') as Element;
const snap = () => (window as unknown as { __shot?: { sel: { x: number; y: number; w: number; h: number } | null; shapes: number; tool: string | null; textEditing: boolean } }).__shot!;
const dims = () => { const s = snap().sel; return s ? `${Math.round(s.w)} × ${Math.round(s.h)}` : 'none'; };
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function run() {
  await sleep(100); // 挂载 + 图片 onload
  const c1 = callsOf('shot_info').length === 1 && callsOf('shot_start').length === 0;
  // 底图就绪（状态角标）+ 未选区整屏暗罩（真机报修「进入截图后看着和真桌面一样」）
  await sleep(50);
  const badge = document.querySelector('[data-testid="shot-status"]')?.textContent ?? '';
  const topCv = document.querySelectorAll('#shot-host canvas')[1] as HTMLCanvasElement | undefined;
  let maskDark = false;
  if (topCv) {
    const d = topCv.getContext('2d')!.getImageData(400, 250, 1, 1).data;
    maskDark = d[3] > 50; // 暗罩是 rgba(0,0,0,0.28) → alpha≈71
  }
  const c1b = badge.includes('就绪') && maskDark;
  log(`1 取信息=shot_info 不碰 shot_start ${ok(c1)} 底图就绪角标+未选区暗罩 ${ok(c1b)}（${badge}）`);

  // ② 拖拽选区 100,100 → 400,300
  drag(host(), 100, 100, 400, 300);
  await sleep(30);
  const c2 = dims() === '300 × 200';
  const toolbar = document.querySelector('[data-testid="shot-toolbar"]') as HTMLElement | null;
  // 工具条布局：单行（高度≈40）、完成/退出按钮在工具条可视矩形内（此前定宽 460 把它们挤出可视区）
  let layoutOk = false;
  if (toolbar) {
    const tr = toolbar.getBoundingClientRect();
    const fin = Array.from(toolbar.querySelectorAll('button')).find((b) => b.title.startsWith('完成'))!;
    const can = Array.from(toolbar.querySelectorAll('button')).find((b) => b.title.startsWith('退出'))!;
    const fr = fin.getBoundingClientRect();
    const cr = can.getBoundingClientRect();
    layoutOk = tr.height <= 44 && fr.right <= tr.right + 0.5 && cr.right <= tr.right + 0.5 && fr.width > 20 && cr.width > 20 && fr.top === cr.top;
  }
  log(`2 选区 300×200 ${ok(c2)} 工具条出现 ${ok(!!toolbar)} 单行且完成/退出在可视区 ${ok(layoutOk)}`);

  // ③ 拖选区内部（默认 tool=null=移动）→ 平移 50,40
  drag(host(), 250, 200, 300, 240);
  await sleep(30);
  const c3 = dims() === '300 × 200' && snap().sel!.x === 150 && snap().sel!.y === 140; // 尺寸不变=平移；位置 +50,+40
  // 拖右下把手（选区右下角）缩放
  drag(host(), 450, 340, 550, 420);
  await sleep(30);
  const c4 = dims() === '400 × 280';
  log(`3 内部拖动=平移(尺寸不变+位置 150,140) ${ok(c3)} 实得 ${JSON.stringify(snap().sel)} 右下把手缩放到 400×280 ${ok(c4)}`);

  // ④ 画矩形标注（红）：选矩形工具 → 选区内拖
  const tools = document.querySelectorAll('[data-tool]');
  const rectBtn = Array.from(tools).find((b) => b.getAttribute('data-tool') === 'rect') as HTMLElement;
  rectBtn.click();
  await sleep(20);
  drag(host(), 200, 180, 300, 260);
  await sleep(30);
  // 箭头
  (Array.from(tools).find((b) => b.getAttribute('data-tool') === 'arrow') as HTMLElement).click();
  await sleep(20);
  drag(host(), 210, 190, 290, 250);
  await sleep(30);
  const undoBtn = Array.from(document.querySelectorAll('button')).find((b) => b.title?.startsWith('撤销')) as HTMLButtonElement;
  const c5 = snap().shapes === 2 && !!undoBtn && !undoBtn.disabled;
  log(`4 画矩形+箭头后 shapes=2 撤销可用 ${ok(c5)} 实得 shapes=${snap().shapes} tool=${snap().tool}`);

  // 文字工具 → 点选区出输入框
  (Array.from(tools).find((b) => b.getAttribute('data-tool') === 'text') as HTMLElement).click();
  await sleep(20);
  pointer(host(), 'pointerdown', 220, 220);
  pointer(host(), 'pointerup', 220, 220);
  await sleep(30);
  await sleep(30);
  const ta = document.querySelector('textarea') as HTMLTextAreaElement | null;
  const c6 = !!ta && snap().textEditing;
  if (ta) {
    // React 受控输入：原生 setter + input 事件（React 的 value tracker 在 prototype 上，须绕过）
    ta.focus();
    const proto = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!;
    proto.set!.call(ta, '批注');
    ta.dispatchEvent(new Event('input', { bubbles: true }));
    await sleep(20);
    ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
  }
  await sleep(30);
  const c7 = !document.querySelector('textarea') && snap().shapes === 3;
  log(`5 文字工具出输入框 ${ok(c6)} 回车提交收起 ${ok(c7)} shapes=${snap().shapes}`);

  // ⑤ Esc 逐层：每按一次撤一条标注（3 条 → 3 次）→ 退回重选 → 退出（shot_cancel）
  key('Escape');
  await sleep(30);
  const stillSel = !!document.querySelector('[data-testid="shot-toolbar"]') && snap().shapes === 2;
  key('Escape');
  await sleep(20);
  key('Escape');
  await sleep(20);
  const allCleared = !!document.querySelector('[data-testid="shot-toolbar"]') && snap().shapes === 0;
  key('Escape');
  await sleep(30);
  const selGone = !document.querySelector('[data-testid="shot-toolbar"]');
  key('Escape');
  await sleep(30);
  const c8 = callsOf('shot_cancel').length === 1;
  log(`6 Esc 撤标注后仍在选区 ${ok(stillSel)} 撤到空仍在选区 ${ok(allCleared)} 再 Esc 退回重选 ${ok(selGone)} 再 Esc 退出 ${ok(c8)}`);

  // ⑥ 重新选区 → 双击完成 → shot_chunk 送标注层 PNG（尺寸=选区×2，含红色标注像素、无底图灰）
  //    + shot_finish 带选区 CSS 像素 (100,100,200,150)
  drag(host(), 100, 100, 300, 250);
  await sleep(30);
  // 选区重选后工具条重挂，重新取
  const t2 = document.querySelectorAll('[data-tool]');
  (Array.from(t2).find((b) => b.getAttribute('data-tool') === 'rect') as HTMLElement).click();
  await sleep(20);
  drag(host(), 120, 120, 180, 180);
  await sleep(30);
  // 切回移动态再双击（双击在画图态会先落一个空标注，无妨；但为贴近用户路径切回）
  (Array.from(t2).find((b) => b.getAttribute('data-tool') === 'move') as HTMLElement).click();
  await sleep(20);
  // 双击=两次完整点击序列（pointerdown/up ×2，300ms 内同点）——不再依赖原生 dblclick 事件
  const tap = (x: number, y: number) => {
    pointer(host(), 'pointerdown', x, y);
    pointer(host(), 'pointerup', x, y);
  };
  // 先画一条红色矩形标注（步骤 6 已撤空），成品要含它
  (Array.from(document.querySelectorAll('[data-tool]')).find((b) => b.getAttribute('data-tool') === 'rect') as HTMLElement).click();
  await sleep(20);
  drag(host(), 120, 120, 180, 180);
  await sleep(20);
  // 切回移动态再双击（画图态下双击的第一击会落一个空标注——组件已处理；这里贴近用户路径）
  (Array.from(document.querySelectorAll('[data-tool]')).find((b) => b.getAttribute('data-tool') === 'move') as HTMLElement).click();
  await sleep(20);
  tap(250, 220);
  tap(250, 220);
  await sleep(120);
  const selOk = finishSel.x === 100 && finishSel.y === 100 && finishSel.w === 200 && finishSel.h === 150;
  const c9 = callsOf('shot_finish').length === 1 && finishChunks >= 1 && selOk;
  // 解码标注层：尺寸 + 红色标注像素 + 选区左上角（选区外的灰底图不该在层里 → 透明）
  let imgW = 0;
  let imgH = 0;
  let hasRed = false;
  let cornerAlpha = -1;
  const decodePng = async (b64: string) => {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const bmp = await createImageBitmap(new Blob([bytes.buffer as ArrayBuffer], { type: 'image/png' }));
    const cc = document.createElement('canvas');
    cc.width = bmp.width;
    cc.height = bmp.height;
    const ctx = cc.getContext('2d')!;
    ctx.drawImage(bmp, 0, 0);
    const d = ctx.getImageData(0, 0, bmp.width, bmp.height).data;
    let red = false;
    for (let i = 0; i < d.length; i += 4) {
      if (d[i] > 200 && d[i + 1] < 80 && d[i + 2] < 80) {
        red = true;
        break;
      }
    }
    // (0,0) 在选区左上角：标注矩形从 (20,20) 起，层里该点应透明（底图没被画进来）
    const corner = ctx.getImageData(0, 0, 1, 1).data;
    return { w: bmp.width, h: bmp.height, red, cornerAlpha: corner[3] };
  };
  if (finishPng) ({ w: imgW, h: imgH, red: hasRed, cornerAlpha } = await decodePng(finishPng));
  const noBg = cornerAlpha === 0;
  const c10 = imgW === 400 && imgH === 300;
  log(`7 双击完成 shot_chunk(${finishChunks} 块标注层)+shot_finish 选区 ${ok(selOk)}（${JSON.stringify(finishSel)}） 标注层 400×300 物理 ${ok(c10)}（实得 ${imgW}×${imgH}） 含红色标注像素 ${ok(hasRed)} 不含底图 ${ok(noBg)}`);

  // ⑧ 「完成」按钮路径（用户报「点完成没反应」——此前夹具只测了双击）：重选区后点工具条完成钮
  resetCalls();
  drag(host(), 100, 100, 300, 250);
  await sleep(30);
  const finishBtn = Array.from(document.querySelectorAll('button')).find((b) => b.title.startsWith('完成')) as HTMLButtonElement | undefined;
  let clickOk = false;
  if (finishBtn) {
    // 只走 pointerup（不调 .click()）：验真机 click 偶发不派发时的兜底路径
    pointer(finishBtn, 'pointerdown', 10, 10);
    pointer(finishBtn, 'pointerup', 10, 10);
    await sleep(150);
    clickOk = callsOf('shot_finish').length === 1;
  }
  const hasBtn = !!finishBtn;
  log(`8 「完成」按钮存在 ${ok(hasBtn)} pointerup 触发 shot_finish ${ok(clickOk)}（残留标注=chunk ${callsOf('shot_chunk').length} 块）`);

  const errs = (window as unknown as { __errs: string[] }).__errs;
  log(`\n结果：${errs.length === 0 && c1 && c1b && c2 && layoutOk && c3 && c4 && c5 && c6 && c7 && stillSel && allCleared && selGone && c8 && c9 && c10 && hasRed && noBg && clickOk ? 'ALL PASS' : 'FAIL'}（errs=${errs.length}）`);
}

function App() {
  useEffect(() => {
    void run();
  }, []);
  return (
    <div id="shot-host">
      <ScreenshotOverlay />
    </div>
  );
}

resetCalls();
createRoot(document.getElementById('root')!).render(<App />);
