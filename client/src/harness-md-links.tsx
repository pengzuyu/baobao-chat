/**
 * 走查夹具（临时不入库）：验证 mdInline 裸 URL 自动成链（2026-12-22 报修）——
 * agent 输出里不带 `[text](url)` 包装的 `https://…` 原先落成纯文本，现应渲染为
 * 可点链接（safeHref 白名单 + 既有 md 链接同款样式）。
 * A. 裸 URL 成链：尾标点/括号/引号剥离、尾斜杠保留、query+中文混排、http 明文、多链接并存；
 * B. 不回归：既有 md 链接/行内码优先、javascript:/data: 与内部路径保持纯文本。
 * C. 包裹型标记内容递归（2026-12-26）：`**[文字](url)**`/`*[x](url)*` 内链接成锚、
 *    加粗内行内码/裸 URL 可见、`2*3*4` 不误判、伪协议递归后仍拒绝。
 * D. `file://` 本机文件链接（2026-12-27 报修）：`[名](file:///abs)` 原先 safeHref/
 *    parsePathToken 两头都不认，整段露 markdown 语法 → 剥协议头当本机路径（芯片/路径原文）。
 * E. 表格单元格内转义竖线（2026-12-16 报修）：`\|` 被裸 split('|') 当分隔符切开 →
 *    单元格数与表头不符、内容右移；修=按未转义竖线切并还原 `\|`。
 * 直挂 MarkdownText（无 WorkspaceProvider=路径不可定位，不影响链接断言），断言挂载后自动跑。
 */
import { useEffect, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { ConfigProvider } from 'antd';
import { MarkdownText } from './shared/components/MarkdownText';

const log = (s: string) => {
  const el = document.getElementById('log');
  if (el) el.textContent += `${s}\n`;
  // eslint-disable-next-line no-console
  console.log(s);
};

const URL_CASES = [
  '文档在 https://example.com/docs/guide 页面底部。',
  '压缩包 https://example.com/files/a.tar.gz。好',
  '括号内 (见 https://example.com/a_(b)_c) 括号配平。',
  '全括号 (https://example.com/x) 应整段成链。',
  '引号 "https://example.com/x" 引号剥离。',
  '斜杠结尾 https://example.com/dir/ 保留。',
  '带查询 https://example.com/search?q=中文&x=1 混排。',
  'http 明文 http://intranet.example.local:30808 也识别。',
  '多链接一句 https://a.com/x 和 https://b.com/y?q=1 并存。',
].join('\n');

const SAFE_CASES = [
  '既有链接 [Guide](https://example.com/g) 与裸 URL https://example.com/g 同段并存。',
  '行内码 `https://example.com/inside` 不得成链。',
  '反例 javascript:alert(1) 与 data:text/plain,hi 保持纯文本。',
  '内部路径 /etc/passwd 与 /workspace/a.txt 保持纯文本。',
].join('\n');

/** C. 包裹型标记内容递归（2026-12-26 报修 `**[文字](url)**` 整段露链接语法） */
const WRAP_CASES = [
  '已发送：**[#195 评论区](https://github.com/bmeddeb/phebs/pull/195#issuecomment-7608907426)**，请查收。',
  '加粗套行内码：**路径 `a/b.ts` 说明**',
  '加粗套裸 URL：**见 https://example.com/nested 页**。',
  '斜体套链接：*[指南](https://example.com/guide)*',
  '运算式 2*3*4 不误判。',
  '反例：**[x](javascript:alert(1))** 保持纯文本。',
].join('\n');

/** D. `file://` 本机文件链接（2026-12-27 报修：整段露 `[名](file:///abs)` 语法） */
const FILE_CASES = [
  '点击直达：[小海灵指南-v4.docx](file:///Users/x/.baobaochat/u-1/workspace/inbox/小海灵指南-v4.docx)（1.3 MB，400 段）。',
  'localhost 主机段：[a.md](file://localhost/Users/x/a.md) 归一。',
  'Windows 盘符：[C盘.txt](file:///C:/Users/x/C盘.txt) 去前导斜杠。',
  '反例：[空头](file://) 保持原文不动。',
].join('\n');

/** E. 表格单元格内转义竖线（2026-12-16 报修：`owner==我 \|\| shared` 把「做法」列劈成三段） */
const TABLE_CASES = [
  '| 方案 | 做法 | 代价 |',
  '|---|---|---|',
  '| **A. 数据源共享标记** | `InstanceStore` 加 `shared` 字段，`allFor` 返回 `owner==我 \\|\\| shared`；数据源列表加「共享给全员」开关 | 4 个 Store 的 InstanceDef + allFor 一处 |',
  '| **B. 令牌带回** | 令牌仍属于人 | 概念绕回去 |',
].join('\n');

/** host 内取 href 恰为指定值的锚 */
function anchorWithHref(host: ParentNode, href: string): HTMLAnchorElement | undefined {
  return Array.from(host.querySelectorAll('a.agent-md__a'))
    .find((x) => x.getAttribute('href') === href) as HTMLAnchorElement | undefined;
}

function App() {
  const ranRef = useRef(false);
  useEffect(() => {
    if (ranRef.current) return;
    ranRef.current = true;
    setTimeout(() => {  // rAF 在后台标签页会被暂停，断言用 setTimeout 驱动
      const a = document.querySelector('[data-testid=a-host]')!;
      const b = document.querySelector('[data-testid=b-host]')!;

      // A1 基本成链（前后中文，不吞「页面」）
      const a1 = anchorWithHref(a, 'https://example.com/docs/guide');
      log(`A1 基本成链: ${a1 ? '✅' : '❌'}`);
      // A2 句号剥离：锚后紧邻余文以「。好」开头（同段后续行并入同一 <p> 文本节点）
      const a2 = anchorWithHref(a, 'https://example.com/files/a.tar.gz');
      const a2tail = a2?.nextSibling?.textContent ?? '';
      log(`A2 句号剥离: ${a2 && a2tail.startsWith('。好') ? '✅' : `❌ tail=${a2tail}`}`);
      // A3 配对括号留在链内，收尾 unmatched 括号剥离
      const a3 = anchorWithHref(a, 'https://example.com/a_(b)_c');
      const a4 = anchorWithHref(a, 'https://example.com/x');
      const xParen = anchorWithHref(a, 'https://example.com/x)');
      log(`A3 括号配平: ${a3 ? '✅' : '❌'}`);
      log(`A4 全括号整段成链: ${a4 && !xParen ? '✅' : `❌ a4=${!!a4} 带括号锚=${!!xParen}`}`);
      log(`A5 引号剥离: ${anchorWithHref(a, 'https://example.com/x') ? '✅' : '❌'}`);
      log(`A6 尾斜杠保留: ${anchorWithHref(a, 'https://example.com/dir/') ? '✅' : '❌'}`);
      // A7 query+中文混排：RFC3986 字符集不含裸 CJK（正确行为——裸 CJK 非法，
      // 服务端已百分号编码的 URL 完整成链），断言 = 截到 ?q= 且余文含中文原样回显
      const a7 = anchorWithHref(a, 'https://example.com/search?q=');
      const a7tail = a7?.nextSibling?.textContent ?? '';
      log(`A7 query 截断+中文余文: ${a7 && a7tail.startsWith('中文&x=1 混排') ? '✅' : `❌ tail=${a7tail}`}`);
      log(`A8 http 明文: ${anchorWithHref(a, 'http://intranet.example.local:30808') ? '✅' : '❌'}`);
      const a9x = anchorWithHref(a, 'https://a.com/x');
      const a9y = anchorWithHref(a, 'https://b.com/y?q=1');
      log(`A9 多链接并存: ${a9x && a9y ? '✅' : '❌'}`);

      // B1 既有 md 链接（text=Guide）与裸 URL 同段并存，两条锚同 href
      const gLinks = Array.from(b.querySelectorAll('a.agent-md__a'))
        .filter((x) => x.getAttribute('href') === 'https://example.com/g');
      const b1ok = gLinks.length === 2 && gLinks.some((x) => x.textContent === 'Guide');
      log(`B1 既有链接+裸 URL 并存: ${b1ok ? '✅' : `❌ n=${gLinks.length}`}`);
      // B2 行内码不成链
      const b2code = Array.from(b.querySelectorAll('code'))
        .some((x) => (x.textContent ?? '').includes('https://example.com/inside'));
      log(`B2 行内码不成链: ${!anchorWithHref(b, 'https://example.com/inside') && b2code ? '✅' : '❌'}`);
      // B3 伪协议保持纯文本，全页无危险锚
      const badAnchors = Array.from(b.querySelectorAll('a'))
        .filter((x) => /^(javascript:|data:)/i.test(x.getAttribute('href') ?? ''));
      const b3txt = (b.textContent ?? '').includes('javascript:alert(1)');
      log(`B3 伪协议纯文本: ${badAnchors.length === 0 && b3txt ? '✅' : `❌ bad=${badAnchors.length}`}`);
      // B4 内部路径保持纯文本（无 / 开头锚）
      const slashAnchors = Array.from(b.querySelectorAll('a'))
        .filter((x) => (x.getAttribute('href') ?? '').startsWith('/'));
      log(`B4 内部路径纯文本: ${slashAnchors.length === 0 ? '✅' : `❌ ${slashAnchors.length}`}`);

      // C. 包裹型标记内容递归：链接/行内码/裸 URL 在加粗/斜体/删除线内可见
      const c = document.querySelector('[data-testid=c-host]')!;
      // C1 主报修形态：加粗内链接成锚（href 含片段号），语法不外露
      const c1 = anchorWithHref(c, 'https://github.com/bmeddeb/phebs/pull/195#issuecomment-7608907426');
      log(`C1 加粗套链接成锚: ${c1 ? '✅' : '❌'}`);
      // C2 加粗内容含行内码
      const c2 = Array.from(c.querySelectorAll('strong code'))
        .some((x) => x.textContent === 'a/b.ts');
      log(`C2 加粗套行内码: ${c2 ? '✅' : '❌'}`);
      // C3 加粗套裸 URL 同样成链
      const c3 = anchorWithHref(c, 'https://example.com/nested');
      log(`C3 加粗套裸 URL: ${c3 ? '✅' : '❌'}`);
      // C4 斜体内链接
      const c4em = Array.from(c.querySelectorAll('em a.agent-md__a'))
        .some((x) => x.getAttribute('href') === 'https://example.com/guide');
      log(`C4 斜体套链接: ${c4em ? '✅' : '❌'}`);
      // C5 运算式仍不误判成 em
      const c5em = Array.from(c.querySelectorAll('em'))
        .some((x) => (x.textContent ?? '').includes('3*4'));
      log(`C5 运算式不误判: ${!c5em ? '✅' : '❌'}`);
      // C6 伪协议递归后仍拒绝（无 javascript: 锚）
      const c6bad = Array.from(c.querySelectorAll('a'))
        .filter((x) => /^(javascript:|data:)/i.test(x.getAttribute('href') ?? ''));
      const c6txt = (c.textContent ?? '').includes('[x](javascript:alert(1))');
      log(`C6 伪协议仍拒绝: ${c6bad.length === 0 && c6txt ? '✅' : `❌ bad=${c6bad.length}`}`);

      // D. file:// 本机文件链接：剥协议头后按路径渲染（无壳=路径原文内码，不露 md 语法）
      const d = document.querySelector('[data-testid=d-host]')!;
      const dText = d.textContent ?? '';
      const dCodes = Array.from(d.querySelectorAll('code')).map((x) => x.textContent ?? '');
      const d1 = dCodes.includes('/Users/x/.baobaochat/u-1/workspace/inbox/小海灵指南-v4.docx');
      log(`D1 file:///abs 剥头成路径: ${d1 && !dText.includes('](file:///Users') ? '✅' : `❌ codes=${JSON.stringify(dCodes)}`}`);
      log(`D2 localhost 主机段归一: ${dCodes.includes('/Users/x/a.md') ? '✅' : '❌'}`);
      // 盘符前多余斜杠去掉（Windows 盘符路径原样带冒号）
      log(`D3 Windows 盘符去前导斜杠: ${dCodes.includes('C:/Users/x/C盘.txt') ? '✅' : '❌'}`);
      log(`D4 file:// 裸协议头保持原文: ${dText.includes('[空头](file://)') ? '✅' : '❌'}`);

      // E. 表格内转义竖线：`\|` 还原成字面竖线，单元格数目与表头一致、内容不右移
      const e = document.querySelector('[data-testid=e-host]')!;
      const ths = e.querySelectorAll('th');
      const trs = Array.from(e.querySelectorAll('tbody tr'));
      const tdCounts = trs.map((r) => r.querySelectorAll('td').length);
      log(`E1 表头三列: ${ths.length === 3 ? '✅' : `❌ ${ths.length}`}`);
      log(`E2 每行三格: ${tdCounts.length === 2 && tdCounts.every((n) => n === 3) ? '✅' : `❌ ${JSON.stringify(tdCounts)}`}`);
      const eCodes = Array.from(e.querySelectorAll('tbody td code')).map((x) => x.textContent ?? '');
      log(`E3 转义竖线还原: ${eCodes.includes('owner==我 || shared') ? '✅' : `❌ codes=${JSON.stringify(eCodes)}`}`);
      log(`E4 无残留反斜杠: ${!(e.textContent ?? '').includes('\\') ? '✅' : '❌'}`);
      const e5 = (trs[1]?.querySelectorAll('td')[2]?.textContent ?? '').trim();
      log(`E5 内容不右移: ${e5 === '概念绕回去' ? '✅' : `❌ 「${e5}」`}`);

      log('走查完成');
    }, 300);
  }, []);
  return (
    <>
      <div className="panel">
        <h5>A. 裸 URL 成链（含边界剥离）</h5>
        <div data-testid="a-host">
          <MarkdownText text={URL_CASES} />
        </div>
      </div>
      <div className="panel">
        <h5>B. 不回归：既有 token 优先、伪协议安全</h5>
        <div data-testid="b-host">
          <MarkdownText text={SAFE_CASES} />
        </div>
      </div>
      <div className="panel">
        <h5>C. 包裹型标记内容递归（加粗/斜体内链接可见）</h5>
        <div data-testid="c-host">
          <MarkdownText text={WRAP_CASES} />
        </div>
      </div>
      <div className="panel">
        <h5>D. file:// 本机文件链接（剥协议头按路径渲染）</h5>
        <div data-testid="d-host">
          <MarkdownText text={FILE_CASES} />
        </div>
      </div>
      <div className="panel">
        <h5>E. 表格单元格内转义竖线（`\|` 还原）</h5>
        <div data-testid="e-host">
          <MarkdownText text={TABLE_CASES} />
        </div>
      </div>
      <pre id="log" />
    </>
  );
}

createRoot(document.getElementById('root')!).render(
  <ConfigProvider>
    <App />
  </ConfigProvider>,
);
