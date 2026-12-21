/**
 * 代码查看器（2026-12-28 右坞「文件预览」用）：整文件 highlight.js 高亮 + 行号栏 +
 * 行段定位高亮 + 自动换行开关。按需加载（React.lazy）：比 MdCode 多注册十来门语言，
 * 不进主包。
 *
 * 分行算法：hljs 整段高亮后按 `\n` 切行，跨行的 token span 在行尾闭合、下一行重开
 * （行内 tag 栈）——不逐行 highlight，避免块注释/多行字符串在每行开头断色。
 * 行数按 `split(/\r\n|\r|\n/)`，末尾空串不计（与 ZCode 行数口径一致）。
 * 大文件：文本上限由壳侧 512KB 兜住（≈1 万行），行级 content-visibility 让首屏不卡。
 */

import { useEffect, useMemo, useRef, useState } from 'react';
import hljs from 'highlight.js/lib/core';
import bash from 'highlight.js/lib/languages/bash';
import c from 'highlight.js/lib/languages/c';
import cpp from 'highlight.js/lib/languages/cpp';
import csharp from 'highlight.js/lib/languages/csharp';
import css from 'highlight.js/lib/languages/css';
import diff from 'highlight.js/lib/languages/diff';
import dockerfile from 'highlight.js/lib/languages/dockerfile';
import go from 'highlight.js/lib/languages/go';
import ini from 'highlight.js/lib/languages/ini';
import java from 'highlight.js/lib/languages/java';
import javascript from 'highlight.js/lib/languages/javascript';
import json from 'highlight.js/lib/languages/json';
import kotlin from 'highlight.js/lib/languages/kotlin';
import lua from 'highlight.js/lib/languages/lua';
import makefile from 'highlight.js/lib/languages/makefile';
import markdown from 'highlight.js/lib/languages/markdown';
import php from 'highlight.js/lib/languages/php';
import powershell from 'highlight.js/lib/languages/powershell';
import python from 'highlight.js/lib/languages/python';
import ruby from 'highlight.js/lib/languages/ruby';
import rust from 'highlight.js/lib/languages/rust';
import sql from 'highlight.js/lib/languages/sql';
import swift from 'highlight.js/lib/languages/swift';
import typescript from 'highlight.js/lib/languages/typescript';
import xml from 'highlight.js/lib/languages/xml';
import yaml from 'highlight.js/lib/languages/yaml';

// 注册幂等（MdCode 已注册的 12 门重复注册无副作用）
hljs.registerLanguage('bash', bash);
hljs.registerLanguage('c', c);
hljs.registerLanguage('cpp', cpp);
hljs.registerLanguage('csharp', csharp);
hljs.registerLanguage('css', css);
hljs.registerLanguage('diff', diff);
hljs.registerLanguage('dockerfile', dockerfile);
hljs.registerLanguage('go', go);
hljs.registerLanguage('ini', ini);
hljs.registerLanguage('java', java);
hljs.registerLanguage('javascript', javascript);
hljs.registerLanguage('json', json);
hljs.registerLanguage('kotlin', kotlin);
hljs.registerLanguage('lua', lua);
hljs.registerLanguage('makefile', makefile);
hljs.registerLanguage('markdown', markdown);
hljs.registerLanguage('php', php);
hljs.registerLanguage('powershell', powershell);
hljs.registerLanguage('python', python);
hljs.registerLanguage('ruby', ruby);
hljs.registerLanguage('rust', rust);
hljs.registerLanguage('sql', sql);
hljs.registerLanguage('swift', swift);
hljs.registerLanguage('typescript', typescript);
hljs.registerLanguage('xml', xml);
hljs.registerLanguage('yaml', yaml);

/** 扩展名 → hljs 语言（未登记的回落纯文本；不跑 auto 检测——512KB 上太贵） */
const EXT_LANG: Record<string, string> = {
  ts: 'typescript', tsx: 'typescript', mts: 'typescript', cts: 'typescript',
  js: 'javascript', jsx: 'javascript', mjs: 'javascript', cjs: 'javascript',
  json: 'json', jsonc: 'json', json5: 'json', webmanifest: 'json',
  yaml: 'yaml', yml: 'yaml', toml: 'ini', ini: 'ini', cfg: 'ini', conf: 'ini', properties: 'ini',
  md: 'markdown', mdx: 'markdown', rs: 'rust', py: 'python', pyi: 'python', go: 'go', java: 'java',
  kt: 'kotlin', kts: 'kotlin', swift: 'swift', c: 'c', h: 'c', cpp: 'cpp', cc: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp',
  cs: 'csharp', php: 'php', rb: 'ruby', lua: 'lua', sql: 'sql', sh: 'bash', bash: 'bash', zsh: 'bash', fish: 'bash',
  ps1: 'powershell', psm1: 'powershell', html: 'xml', htm: 'xml', svg: 'xml', xml: 'xml', xsl: 'xml', plist: 'xml',
  vue: 'xml', svelte: 'xml', css: 'css', scss: 'css', less: 'css', dockerfile: 'dockerfile', makefile: 'makefile',
};

export function codeLanguageOf(path: string): string | undefined {
  const leaf = path.replace(/[\\/]+$/, '').split(/[\\/]/).pop()?.toLowerCase() ?? '';
  if (leaf === 'dockerfile' || leaf.startsWith('dockerfile.')) return 'dockerfile';
  if (leaf === 'makefile') return 'makefile';
  const ext = leaf.includes('.') ? leaf.slice(leaf.lastIndexOf('.') + 1) : '';
  return EXT_LANG[ext];
}

/** 整段高亮（语言未注册/解析失败→null，调用方回纯文本转义） */
export function highlightToHtml(text: string, lang: string | undefined): string | null {
  if (!lang || !hljs.getLanguage(lang)) return null;
  try {
    return hljs.highlight(text, { language: lang, ignoreIllegals: true }).value;
  } catch {
    return null;
  }
}

function escapeHtml(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

/** 整段高亮 HTML → 逐行 HTML（跨行 span 在行尾闭合、下一行重开） */
export function splitHighlightedLines(html: string): string[] {
  const lines: string[] = [];
  const stack: string[] = [];
  let cur = '';
  const closeAll = () => {
    for (let i = stack.length - 1; i >= 0; i--) cur += '</span>';
  };
  const emitText = (text: string) => {
    const parts = text.split('\n');
    for (let i = 0; i < parts.length; i++) {
      cur += parts[i];
      if (i < parts.length - 1) {
        closeAll();
        lines.push(cur);
        cur = stack.join('');
      }
    }
  };
  const tagRe = /<(\/?)span\b[^>]*>/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = tagRe.exec(html))) {
    emitText(html.slice(last, m.index));
    if (m[1]) stack.pop();
    else stack.push(m[0]);
    cur += m[0];
    last = tagRe.lastIndex;
  }
  emitText(html.slice(last));
  closeAll();
  lines.push(cur);
  return lines;
}

export interface CodeViewerProps {
  text: string;
  /** 用于按扩展名选语言；无扩展名/未知=纯文本 */
  path?: string;
  /** 定位行段（1 起）；focusId 变化即重新滚动（同文件再点同一行也生效） */
  focus?: { start: number; end?: number };
  focusId?: number;
  wrap?: boolean;
  /** 字号 px */
  fontSize?: number;
}

export default function CodeViewer({ text, path, focus, focusId, wrap = false, fontSize = 12 }: CodeViewerProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const [fontSizePx] = useState(fontSize);

  const lines = useMemo(() => {
    const html = highlightToHtml(text, path ? codeLanguageOf(path) : undefined);
    const raw = html ?? escapeHtml(text);
    const out = splitHighlightedLines(raw);
    // 文本以换行结尾：最后一行是空的，不渲染（行号仍按物理行）
    if (out.length > 1 && out[out.length - 1] === '') out.pop();
    return out;
  }, [text, path]);

  const gutterWidth = `${String(lines.length).length + 1}ch`;
  const focusStart = focus?.start ?? 0;
  const focusEnd = focus?.end ?? focusStart;
  // 行段高亮上限（整段选中的极端引用不把渲染拖垮）
  const HL_CAP = 500;
  const hlStart = focusStart;
  const hlEnd = Math.min(focusEnd, focusStart + HL_CAP);

  useEffect(() => {
    if (!focus) return;
    const el = scrollRef.current?.querySelector<HTMLElement>(`[data-line="${focus.start}"]`);
    if (!el) return;
    el.scrollIntoView({ block: 'center', inline: 'nearest' });
  }, [focus, focusId]);

  return (
    <div
      ref={scrollRef}
      className={`bbc-cv${wrap ? ' bbc-cv--wrap' : ''}`}
      style={{ flex: 1, minHeight: 0, overflow: 'auto', fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace', fontSize: fontSizePx, lineHeight: 1.6 }}
    >
      <div className="bbc-cv__lines" style={{ minWidth: wrap ? 0 : 'max-content' }}>
        {lines.map((html, i) => {
          const n = i + 1;
          const inFocus = focus && n >= hlStart && n <= hlEnd;
          return (
            <div
              key={n}
              data-line={n}
              className={`bbc-cv__line${inFocus ? ' bbc-cv__line--focus' : ''}${n === hlStart ? ' bbc-cv__line--focus-start' : ''}`}
              style={{ contentVisibility: 'auto', containIntrinsicSize: 'auto 19px' }}
            >
              <span className="bbc-cv__gutter" style={{ minWidth: gutterWidth }} aria-hidden>
                {n}
              </span>
              <code dangerouslySetInnerHTML={{ __html: html || '\u200b' }} />
            </div>
          );
        })}
      </div>
    </div>
  );
}
