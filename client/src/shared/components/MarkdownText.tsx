/**
 * markdown 手写渲染器（GFM 子集；React 元素直出无 v-html，零 XSS 面）：
 * 围栏代码（MdCode：语言标签/复制/highlight.js 子集高亮）/表格（MdTable：表头
 * 三态排序+筛选、对齐）/标题/引用块/水平线/无序+有序列表（两级嵌套/任务项）/
 * 粗体/斜体/删除线/行内码/链接/图片（D24 补链接图片有序列表；富渲染增强补齐
 * 引用/hr/嵌套/任务/删除线/斜体/表格对齐，配色 token 化见 global.css .agent-md 段）。
 * 原实现于 features/agent/StreamMessage（PAG-03 §3.3 降级规范），
 * D18 内嵌 Agent 卡起移入 shared 供 im 落流卡/活动卡与 agent 工作台共用。
 * 已知边界（登记不修）：三级以上列表嵌套拍平、`\*` 转义、`_em_` 下划线斜体
 * （标识符误伤故只认 `*em*`）。
 */

import { memo, type ReactNode } from 'react';
import { MdCode } from './MdCode';
import { MdTable } from './MdTable';
import { PathMenuProvider } from './PathReveal';
import { renderInline } from './mdInline';
import { useWorkspace } from './workspaceContext';

/* ─────────────── 块级解析（GFM 子集） ─────────────── */

const FENCE_RE = /^```/;
const TABLE_RE = /^\s*\|/;
const HEADING_RE = /^(#{1,3})\s+(.*)$/;
const HR_RE = /^ {0,3}(-{3,}|\*{3,}|_{3,})\s*$/;
const QUOTE_RE = /^\s*>/;
const LIST_RE = /^(\s*)([-*]|\d+[.)])\s+(.*)$/;
/** 表格分隔行单元格（:--- / :--: / ---:）→ 对齐方式 */
const ALIGN_RE = /^(:?)(-{2,})(:?)$/;

/** 表格行切单元格：按**未转义**的 `|` 切，并把 `\|` 还原成字面竖线（GFM 口径——
 * 单元格内容里的竖线必须写 `\|`，行内码内的竖线同样要转义）。原先裸 `split('|')`
 * 会把 `\|` 当分隔符切开：单元格数目超出表头、内容右移、行内码跨两格露 `\`
 * （2026-12-16 报修：`owner==我 \|\| shared` 让「做法」列被劈成三段）。
 * 已知边界：只认 `\|`，其余反斜杠（Windows 路径、正则转义）原样保留。 */
function splitRow(line: string): string[] {
  const cells: string[] = [];
  let cur = '';
  for (let j = 0; j < line.length; j += 1) {
    const ch = line[j];
    if (ch === '\\' && line[j + 1] === '|') {
      cur += '|';
      j += 1;
    } else if (ch === '|') {
      cells.push(cur);
      cur = '';
    } else {
      cur += ch;
    }
  }
  cells.push(cur);
  // 行首尾的竖线只是表格边框：去掉首空段与尾空段（行尾允许带空格）
  if (cells.length > 0 && cells[0].trim() === '') cells.shift();
  if (cells.length > 0 && cells[cells.length - 1].trim() === '') cells.pop();
  return cells.map((c) => c.trim());
}

function cellAlign(c: string): 'left' | 'center' | 'right' | null {
  const m = ALIGN_RE.exec(c);
  if (!m) return null;
  if (m[1] && m[3]) return 'center';
  if (m[3]) return 'right';
  return 'left';
}

/** 列表项（两级嵌套拍平为父子；task = GFM 任务项 `- [ ]` / `- [x]`） */
type ListItem = { text: string; task: boolean; done: boolean };

function parseTaskItem(text: string): ListItem {
  const tm = /^\[([ xX])\]\s*(.*)$/.exec(text);
  if (!tm) return { text, task: false, done: false };
  return { text: tm[2], task: true, done: tm[1].toLowerCase() === 'x' };
}

/** 列表项渲染（任务项 checkbox + 文本；flex 容器内文本须独立 span，防匿名 flex item
 * 拆散行内流；children 供嵌套子列表挂载） */
function TaskLi({ item, keyPrefix, blockImages, children }: {
  item: ListItem; keyPrefix: string; blockImages?: boolean; children?: ReactNode;
}) {
  const cls = item.task
    ? `agent-md__task${item.done ? ' agent-md__task--done' : ''}`
    : undefined;
  return (
    <li className={cls}>
      {item.task && (
        <span className={`agent-md__checkbox${item.done ? ' agent-md__checkbox--on' : ''}`}>
          {item.done ? '✓' : ''}
        </span>
      )}
      <span className="agent-md__task-text">{renderInline(item.text, keyPrefix, blockImages)}</span>
      {children}
    </li>
  );
}

function renderBlocks(lines: string[], keyPrefix: string, blockImages = false): ReactNode[] {
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;

  while (i < lines.length) {
    const line = lines[i];

    // 围栏代码块（```lang 头；MdCode 带语言标签/复制按钮/高亮）
    if (FENCE_RE.test(line)) {
      const lang = line.slice(3).trim();
      const buf: string[] = [];
      i += 1;
      while (i < lines.length && !FENCE_RE.test(lines[i])) {
        buf.push(lines[i]);
        i += 1;
      }
      i += 1; // 跳过闭合围栏（流式中未闭合则吃到行尾）
      blocks.push(<MdCode key={key++} code={buf.join('\n')} lang={lang} />);
      continue;
    }

    // 表格（连续 | 行；首行=表头，第二行为分隔行时取对齐，GFM 之外的分隔行按数据行；
    // MdTable 提供表头排序/筛选交互）
    if (TABLE_RE.test(line)) {
      const raw: string[][] = [];
      let aligns: ('left' | 'center' | 'right')[] | null = null;
      while (i < lines.length && TABLE_RE.test(lines[i])) {
        const cells = splitRow(lines[i]);
        if (raw.length <= 1 && cells.length > 0 && cells.every((c) => ALIGN_RE.test(c))) {
          aligns = cells.map((c) => cellAlign(c) ?? 'left');
        } else {
          raw.push(cells);
        }
        i += 1;
      }
      const [head = [], ...body] = raw;
      blocks.push(<MdTable key={key++} head={head} rows={body} aligns={aligns} blockImages={blockImages} />);
      continue;
    }

    // 标题
    const heading = HEADING_RE.exec(line);
    if (heading) {
      const level = heading[1].length;
      const Tag = (level === 1 ? 'h4' : level === 2 ? 'h5' : 'h6') as 'h4' | 'h5' | 'h6';
      blocks.push(<Tag key={key++} className={`agent-md__h agent-md__h--${level}`}>{renderInline(heading[2], `${keyPrefix}-h${key}`, blockImages)}</Tag>);
      i += 1; // 根因修复（2026-11-13 真机「打开文章整页卡死」）：漏此行则 # 开头行 continue 后 i 永不推进 → 无限 push 主线程死循环
      continue;
    }

    // 引用块（剥一层 `>` 前缀后递归，`>> 嵌套` 自然多轮递归）
    if (QUOTE_RE.test(line)) {
      const buf: string[] = [];
      while (i < lines.length && QUOTE_RE.test(lines[i])) {
        buf.push(lines[i].replace(/^\s*>\s?/, ''));
        i += 1;
      }
      blocks.push(
        <blockquote key={key++} className="agent-md__quote">
          <div className="agent-md agent-md--inner">{renderBlocks(buf, `${keyPrefix}-q${key}`, blockImages)}</div>
        </blockquote>,
      );
      continue;
    }

    // 水平线（须在列表前判定：`---`/`***` 独行）
    if (HR_RE.test(line)) {
      blocks.push(<hr key={key++} className="agent-md__hr" />);
      i += 1;
      continue;
    }

    // 列表（无序/有序统一收集；顶层标记类型切换即分家保持 ul/ol 旧口径；
    // 缩进 ≥2 空格为二级，挂到上一顶层项）
    if (LIST_RE.test(line)) {
      const firstOrdered = /^\s*\d/.test(line);
      const items: (ListItem & { children: ListItem[] })[] = [];
      while (i < lines.length) {
        const lm = LIST_RE.exec(lines[i]);
        if (!lm) break;
        const level = lm[1].length >= 2 ? 1 : 0;
        const ordered = /\d/.test(lm[2][0]);
        if (level === 0 && ordered !== firstOrdered) break;
        const item = parseTaskItem(lm[3]);
        if (level === 1 && items.length > 0) {
          items[items.length - 1].children.push(item);
        } else {
          items.push({ ...item, children: [] });
        }
        i += 1;
      }
      const Tag = firstOrdered ? 'ol' : 'ul';
      blocks.push(
        <Tag key={key++} className={`agent-md__list${firstOrdered ? ' agent-md__list--ordered' : ''}`}>
          {items.map((it, li) => (
            <TaskLi key={li} item={it} keyPrefix={`${keyPrefix}-l${key}-${li}`} blockImages={blockImages}>
              {it.children.length > 0 && (
                <ul className="agent-md__list agent-md__list--nested">
                  {it.children.map((ch, ci) => (
                    <TaskLi key={ci} item={ch} keyPrefix={`${keyPrefix}-ln${key}-${li}-${ci}`} blockImages={blockImages} />
                  ))}
                </ul>
              )}
            </TaskLi>
          ))}
        </Tag>,
      );
      continue;
    }

    // 空行
    if (line.trim() === '') {
      i += 1;
      continue;
    }

    // 段落（收集到空行/新块为止）
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() !== '' &&
      !FENCE_RE.test(lines[i]) &&
      !TABLE_RE.test(lines[i]) &&
      !HEADING_RE.test(lines[i]) &&
      !QUOTE_RE.test(lines[i]) &&
      !HR_RE.test(lines[i]) &&
      !LIST_RE.test(lines[i])
    ) {
      para.push(lines[i]);
      i += 1;
    }
    blocks.push(
      <p key={key++} className="agent-md__p">
        {renderInline(para.join('\n'), `${keyPrefix}-p${key}`, blockImages)}
      </p>,
    );
  }
  return blocks;
}

/** memo（2026-11-11 卡顿修复）：流式期间只有正在生长的那条消息 text 变化，
 * 历史消息 text 引用稳定 → 跳过全量 markdown 重解析（O(全列表×每token) 主线程杀手） */
export const MarkdownText = memo(function MarkdownText({ text, blockRemoteImages }: {
  text: string;
  /** D39：插件 readme 专用——远程图片渲染占位块不加载（防 beacon）；
   * 默认 false，agent 流/im 卡/知识库文章零影响 */
  blockRemoteImages?: boolean;
}) {
  // 输出定位（2026-12-10）：行内码路径的 hover 定位/右键菜单；相对路径基准取
  // 会话工作目录 context（无 Provider=仅绝对路径可定位）
  const workspace = useWorkspace();
  return (
    <PathMenuProvider workspace={workspace}>
      <div className="agent-md">{renderBlocks(text.split('\n'), 'md', blockRemoteImages ?? false)}</div>
    </PathMenuProvider>
  );
});
