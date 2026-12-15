/**
 * markdown 行内标记渲染（MarkdownText/MdTable 共用；自 MarkdownText 抽出避免
 * MdTable ↔ MarkdownText 循环依赖）。
 * 链接出站协议白名单（javascript:/data: 等拒绝）是降级渲染的最小 XSS 防线。
 */

import type { ReactNode } from 'react';
import { PathCode, PathLink } from './PathReveal';
import { fileUrlToPath, parsePathToken } from './pathToken';

function safeHref(url: string): string | null {
  const u = url.trim();
  if (/^(https?:\/\/|\/)/i.test(u)) return u;
  return null;
}

/** 剥离 URL 尾部的包裹符号与句读标点，返回 (干净 URL, 余尾)。收尾 `)`/`]` 若在
 * URL 内无配对（wiki 类 a_(b) 路径配对括号保留）剥出；引号/中文标点恒剥出。 */
function trimBareUrl(url: string): [string, string] {
  let end = url.length;
  while (end > 0) {
    const ch = url[end - 1];
    if ('"\'）】》」』。，、；：！？'.includes(ch)) { end -= 1; continue; }
    if (ch === ')' || ch === ']') {
      // 含收尾括号在内计数，open < 0 = 该括号在 URL 内无配对 → 属外层包裹
      let open = 0;
      for (let k = 0; k < end; k += 1) {
        const c = url[k];
        if (c === '(' || c === '[') open += 1;
        else if (c === ')' || c === ']') open -= 1;
      }
      if (open < 0) { end -= 1; continue; }
    }
    break;
  }
  return [url.slice(0, end), url.slice(end)];
}

/** 行内标记渲染：`code` → <code>，**bold** → <strong>，*em* → <em>，
 * ~~del~~ → <del>，[text](url) → <a target=_blank>（url 是无协议头的本机路径或
 * `file://` 本机文件头 → 文件芯片，与行内码路径同口径：存在可定位 / 不存在显路径），![alt](url) → <img>（D24），
 * 裸 URL（https://… 无包装）→ 自动成链（safeHref 白名单同款锚）。
 * em 的环视断言（lookbehind）拒绝 `2*3*4` 类运算式误判：开/闭星号紧邻单词字符不匹配。
 * blockImages=true 时图片渲染为占位块不加载（D39：插件 readme 防 beacon——
 * 不可信内容的远程图片一拉即回拨第三方，安装意愿/IP 泄露）。 */
export function renderInline(text: string, keyPrefix: string, blockImages = false): ReactNode[] {
  const out: ReactNode[] = [];
  const re = /(`[^`]+`|\*\*[^*]+\*\*|~~[^~]+~~|(?<![\w*])\*(?!\s)([^*]+?)(?<!\s)\*(?![\w*])|!?\[[^\]]*\]\([^)\s]+\)|https?:\/\/[A-Za-z0-9\-._~!$&'()*+,;=:@/?#%[\]]+)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(text)) !== null) {
    if (m.index > last) out.push(text.slice(last, m.index));
    const token = m[0];
    if (token.startsWith('`')) {
      // 行内码：像文件路径 → 可定位（2026-12-10）；否则普通 <code>
      out.push(<PathCode key={`${keyPrefix}-c${i}`} raw={token.slice(1, -1)} />);
    } else if (token.startsWith('**')) {
      // 包裹型标记内容递归（2026-12-26 报修 `**[文字](url)**` 整段露链接语法——
      // 内容原为纯文本直出，链接/行内码/裸 URL 嵌在内层不可见；递归深度有界：
      // 内层正则的包裹分支不含外层包裹符（[^*]+ 等），链接/裸 URL 分支终止于元素
      out.push(<strong key={`${keyPrefix}-b${i}`}>{renderInline(token.slice(2, -2), `${keyPrefix}-b${i}`)}</strong>);
    } else if (token.startsWith('~~')) {
      out.push(<del key={`${keyPrefix}-d${i}`}>{renderInline(token.slice(2, -2), `${keyPrefix}-d${i}`)}</del>);
    } else if (token.startsWith('*')) {
      out.push(<em key={`${keyPrefix}-i${i}`}>{renderInline(token.slice(1, -1), `${keyPrefix}-i${i}`)}</em>);
    } else if (token.startsWith('![')) {
      // 图片 ![alt](url)
      const im = /^!\[([^\]]*)\]\(([^)\s]+)\)$/.exec(token);
      if (im) {
        const href = safeHref(im[2]);
        out.push(blockImages && href
          ? <span key={`${keyPrefix}-imgb${i}`} className="agent-md__img-blocked" title={href}>图片已屏蔽</span>
          : href
            ? <img key={`${keyPrefix}-img${i}`} className="agent-md__img" src={href} alt={im[1]} loading="lazy" />
            : token);
      } else {
        out.push(token);
      }
    } else {
      // 链接 [text](url)；不命中即裸 URL（token 由主正则保证 https?:// 开头）
      const lm = /^\[([^\]]*)\]\(([^)\s]+)\)$/.exec(token);
      if (lm) {
        const href = safeHref(lm[2]);
        // 无协议头的 href 是本机文件引用（模型按「[file:line](path:line)」引用代码；
        // 2026-12-27 报修原先 safeHref 拒掉后整段露 `[text](path)` 语法）→ 文件芯片，
        // `#` 后是文档内锚点不参与路径；`file:///abs` 是同一引用的另一种写法（模型
        // 想做成可点链接时给出），剥协议头按本机路径解析
        const target = fileUrlToPath(lm[2].split('#')[0]);
        const fileRef = href ? null : parsePathToken(target);
        out.push(fileRef
          ? <PathLink key={`${keyPrefix}-f${i}`} raw={target} text={lm[1] || target} />
          : href
            ? <a key={`${keyPrefix}-a${i}`} className="agent-md__a" href={href} target="_blank" rel="noreferrer noopener">{lm[1] || href}</a>
            : token);
      } else {
        const [u, tail] = trimBareUrl(token);
        const href = safeHref(u);
        out.push(href
          ? <a key={`${keyPrefix}-a${i}`} className="agent-md__a" href={href} target="_blank" rel="noreferrer noopener">{u}</a>
          : token);
        if (tail) out.push(tail);
      }
    }
    last = m.index + token.length;
    i += 1;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}
