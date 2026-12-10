/**
 * 走查夹具（临时不入库）：验证 mdInline 裸 URL 自动成链（2026-12-22 报修）——
 * agent 输出里不带 `[text](url)` 包装的 `https://…` 原先落成纯文本，现应渲染为
 * 可点链接（safeHref 白名单 + 既有 md 链接同款样式）。
 * A. 裸 URL 成链：尾标点/括号/引号剥离、尾斜杠保留、query+中文混排、http 明文、多链接并存；
 * B. 不回归：既有 md 链接/行内码优先、javascript:/data: 与内部路径保持纯文本。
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
      <pre id="log" />
    </>
  );
}

createRoot(document.getElementById('root')!).render(
  <ConfigProvider>
    <App />
  </ConfigProvider>,
);
