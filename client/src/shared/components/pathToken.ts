/**
 * 输出流里的「文件路径」识别与解析（2026-12-10 输出定位）：Agent 正文常用反引号
 * 包产出文件路径（`out/report.xlsx`），工具卡头行更是直接带绝对路径——这里把
 * 这些文本判定为路径并解析成可交给 sys_reveal_path 的本机路径。
 *
 * 识别口径（保守，宁漏勿错）：含分隔符或带字母扩展名、无空白/控制字符、
 * 不是 URL（`xx:` 协议头；`C:\` 盘符与 `file://` 本机文件头除外）、不带 glob/
 * 占位符（`*?[]{}` `<>`）。带参数的命令行（`python a.py --x`）因含空格自然落选。
 *
 * 解析：绝对路径原样；`~/` 交给壳侧展开（HOME 是壳侧事实，前端拿不到）；
 * 相对路径以会话 workspace 为基准（与 RT resolve_against 同语义）——无工作目录
 * 的日常对话没有「相对路径」语义，调用方按 null 处理。
 */

export type ParsedPath =
  | { kind: 'absolute'; path: string; line?: LineRange }
  | { kind: 'home'; path: string; line?: LineRange }
  | { kind: 'relative'; path: string; line?: LineRange };

/** 文件扩展名：点后 ≥1 个字母/数字且以字母开头（排除 `v1.2.3` 的 `.3`、句末缩写） */
const EXT_RE = /\.[A-Za-z0-9]*[A-Za-z][A-Za-z0-9]*$/;
/** URL/协议头（`https:` `mailto:` `tauri:`…）；单字母盘符 `C:` 不在此列 */
const SCHEME_RE = /^[A-Za-z][A-Za-z0-9+.-]*:/;
/** Windows 盘符绝对路径 */
const WIN_DRIVE_RE = /^[A-Za-z]:[\\/]/;
/** 一段路径里的非法字符：空白、控制字符、glob、占位符 */
const BAD_CHAR_RE = /[\s\x00-\x1f*?[\]{}<>|"']/;
/** 行号引用（模型引用代码的 file:line 形态，链接 href 与行内码都带）：`:12` / `:12:5` /
 *  `:12-20` / `#L12` / `#L12-L20`。行号不进定位路径，随路径携带——预览面板定位高亮、
 *  外部编辑器 VS Code 系 `-g path:line`（ZCode 同样只解析不显示在标签里） */
export interface LineRange {
  start: number;
  end?: number;
  col?: number;
}

const HASH_LINE_RE = /#L(\d+)(?:-L?(\d+))?$/i;
const LINE_COL_RE = /:(\d+):(\d+)$/;
const LINE_RANGE_RE = /:(\d+)(?:-(\d+))?$/;

/** 剥掉行号后缀，返回剩余路径与行段（无行号→line 缺省） */
export function splitLineSuffix(s: string): { path: string; line?: LineRange } {
  const m = HASH_LINE_RE.exec(s);
  if (m) {
    const line: LineRange = { start: Number(m[1]) };
    if (m[2]) line.end = Number(m[2]);
    return { path: s.slice(0, m.index), line };
  }
  const lc = LINE_COL_RE.exec(s);
  if (lc) return { path: s.slice(0, lc.index), line: { start: Number(lc[1]), col: Number(lc[2]) } };
  const lr = LINE_RANGE_RE.exec(s);
  if (lr) {
    const line: LineRange = { start: Number(lr[1]) };
    if (lr[2]) line.end = Number(lr[2]);
    return { path: s.slice(0, lr.index), line };
  }
  return { path: s };
}

/** `file://` 本机文件头归一（模型偶尔把本机文件写成 `[名](file:///abs/path)`）：
 *  剥协议头与 `localhost` 主机段、盘符前多余斜杠，其余原样返回 */
export function fileUrlToPath(raw: string): string {
  const m = /^file:\/\/(?:localhost)?(.+)$/i.exec(raw);
  if (!m) return raw;
  return m[1].replace(/^\/(?=[A-Za-z]:[\\/])/, '');
}

/** 文本是否像本机文件路径（纯判定，不解析） */
export function isPathLike(raw: string): boolean {
  const s = raw.trim();
  if (!s || s.length > 1024) return false;
  if (BAD_CHAR_RE.test(s)) return false;
  if (WIN_DRIVE_RE.test(s)) return true;
  if (SCHEME_RE.test(s)) return false;
  // 去掉 ./ 与 ../ 前缀后再看主体，避免 `..`、`.` 这种纯导航符被当成路径
  const body = s.replace(/^(\.\.?\/)+/, '');
  if (!body) return false;
  return s.includes('/') || s.includes('\\') || EXT_RE.test(s);
}

/** 反引号内容 → 可定位路径；不像路径或无扩展名/分隔符依据时为 null */
export function parsePathToken(raw: string): ParsedPath | null {
  // 先剥尾部标点再剥行号后缀：`a.rs:12` 去掉行号才有扩展名依据
  const s = fileUrlToPath(raw.trim()).replace(/[.,;:!?，。；：！？）)]+$/, '');
  const { path, line } = splitLineSuffix(s);
  if (!path || !isPathLike(path)) return null;
  if (WIN_DRIVE_RE.test(path) || path.startsWith('/') || path.startsWith('\\')) {
    return { kind: 'absolute', path, line };
  }
  if (path === '~' || path.startsWith('~/') || path.startsWith('~\\')) {
    return { kind: 'home', path, line };
  }
  return { kind: 'relative', path, line };
}

/** 解析结果 → 交给壳的绝对路径（relative 且无工作目录=无法解析，null） */
export function resolveForReveal(p: ParsedPath, workspace: string | undefined): string | null {
  if (p.kind === 'absolute') return p.path;
  if (p.kind === 'home') return p.path;
  if (!workspace) return null;
  const rel = p.path.replace(/^\.\//, '');
  return joinPath(workspace, rel);
}

function joinPath(base: string, rel: string): string {
  const sep = base.includes('\\') && !base.includes('/') ? '\\' : '/';
  return `${base.replace(/[\\/]+$/, '')}${sep}${rel.replace(/^(\.\/|\.\\)/, '')}`;
}

/** 绝对路径相对工作区的写法（右键「复制相对路径」；不在工作区内或无工作目录→null） */
export function relativeToWorkspace(abs: string, workspace: string | undefined): string | null {
  if (!workspace) return null;
  const norm = (s: string) => s.replace(/\\/g, '/').replace(/\/$/, '');
  const a = norm(abs);
  const w = norm(workspace);
  if (a === w) return '.';
  return a.startsWith(`${w}/`) ? a.slice(w.length + 1) : null;
}

/** 「在 Finder 中显示」的平台措辞（Windows=资源管理器；Linux=文件管理器） */
export function revealLabel(): string {
  const ua = typeof navigator !== 'undefined' ? navigator.userAgent : '';
  if (/Mac/i.test(ua)) return '在 Finder 中显示';
  if (/Win/i.test(ua)) return '在文件资源管理器中显示';
  return '在文件管理器中显示';
}
