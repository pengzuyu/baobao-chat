/**
 * 文件类型图标（2026-12-28 对话文件展示对标 ZCode）：按文件名/扩展名映射到 Material Icon
 * Theme 的着色 SVG（MIT，精选 67 个素材在 assets/file-icons，许可证同目录）。素材自带品牌色，
 * 不随主题重染（同 ZCode DESIGN.md「文件类型图标保留自身描述色」）；目录=folder，认不出=document。
 *
 * 解析顺序同 ZCode resolveIconName：文件名别名（.gitignore→git、Dockerfile→docker、
 * *-lock 文件→lock）→ 多段 stem 逐段回退（README.md→readme、CMakeLists.txt→cmake）→
 * 扩展名 → 兜底 document。
 */

import { useState } from 'react';

const ICONS = import.meta.glob('../../assets/file-icons/*.svg', { eager: true, query: '?url', import: 'default' }) as Record<string, string>;

const NAME_ICONS: Record<string, string> = {
  readme: 'readme',
  '.gitignore': 'git',
  '.gitattributes': 'git',
  '.gitmodules': 'git',
  '.dockerignore': 'docker',
  dockerfile: 'docker',
  makefile: 'makefile',
  '.env': 'settings',
  cmakelists: 'cmake',
  nginx: 'nginx',
  'package-lock': 'lock',
  'npm-shrinkwrap': 'lock',
  'go.sum': 'lock',
  'flake.lock': 'lock',
  'poetry.lock': 'lock',
};

const EXT_ICONS: Record<string, string> = {
  ts: 'typescript', tsx: 'react_ts', mts: 'typescript', cts: 'typescript',
  js: 'javascript', mjs: 'javascript', cjs: 'javascript', jsx: 'react',
  vue: 'vue', svelte: 'svelte',
  css: 'css', scss: 'sass', sass: 'sass', less: 'less',
  html: 'html', htm: 'html',
  json: 'json', jsonc: 'json', json5: 'json', jsonl: 'json', ndjson: 'json', webmanifest: 'json',
  md: 'markdown', mdx: 'markdown', markdown: 'markdown',
  py: 'python', pyi: 'python', go: 'go', rs: 'rust', java: 'java', kt: 'kotlin', kts: 'kotlin', swift: 'swift',
  c: 'c', h: 'cpp', cpp: 'cpp', cc: 'cpp', cxx: 'cpp', hpp: 'cpp', hh: 'cpp',
  cs: 'csharp', dart: 'dart', php: 'php', rb: 'ruby', lua: 'lua', scala: 'scala', ex: 'elixir', exs: 'elixir', hs: 'haskell', r: 'r', m: 'matlab',
  sh: 'console', bash: 'console', zsh: 'console', fish: 'console', ksh: 'console',
  ps1: 'powershell', psm1: 'powershell', psd1: 'powershell',
  sql: 'database', ddl: 'database', dml: 'database',
  yaml: 'yaml', yml: 'yaml', toml: 'toml',
  ini: 'settings', cfg: 'settings', conf: 'settings', properties: 'settings', env: 'settings',
  xml: 'xml', xsl: 'xml', xslt: 'xml', plist: 'xml', svg: 'svg', proto: 'proto', graphql: 'graphql', gql: 'graphql',
  png: 'image', jpg: 'image', jpeg: 'image', gif: 'image', webp: 'image', bmp: 'image', avif: 'image', ico: 'image',
  pdf: 'pdf',
  xlsx: 'table', xls: 'table', xlsm: 'table', csv: 'table', tsv: 'table',
  doc: 'word', docx: 'word', ppt: 'powerpoint', pptx: 'powerpoint', key: 'key',
  zip: 'zip', '7z': 'zip', tar: 'zip', gz: 'zip', tgz: 'zip', bz2: 'zip', xz: 'zip', rar: 'zip', zst: 'zip', deb: 'zip', rpm: 'zip',
  txt: 'document', text: 'document', rst: 'document', adoc: 'document', log: 'log',
  jar: 'jar', dll: 'dll', so: 'dll', dylib: 'dll', exe: 'exe', app: 'exe', msi: 'exe',
  pem: 'certificate', crt: 'certificate', cer: 'certificate', der: 'certificate', p12: 'certificate',
  gradle: 'gradle', map: 'css-map', lock: 'lock', cmake: 'cmake',
};

export const DEFAULT_FILE_ICON = 'document';
export const FOLDER_ICON = 'folder';

/** 路径最后一段（目录尾斜杠先剥掉；Windows 分隔符同样处理） */
export function fileNameOf(path: string): string {
  const p = path.replace(/[\\/]+$/, '');
  const seg = p.split(/[\\/]/).filter(Boolean);
  return seg[seg.length - 1] ?? p;
}

/** 父目录（展示用；根目录下→空串） */
export function parentDirOf(path: string): string {
  const p = path.replace(/[\\/]+$/, '');
  const i = Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'));
  return i > 0 ? p.slice(0, i) : '';
}

/** 图标名（素材文件名，不带 .svg） */
export function fileIconName(path: string, isDir = false): string {
  if (isDir) return FOLDER_ICON;
  const leaf = fileNameOf(path).toLowerCase();
  const parts = leaf.split('.');
  for (let i = parts.length; i >= 1; i--) {
    const cand = parts.slice(0, i).join('.');
    if (cand && NAME_ICONS[cand]) return NAME_ICONS[cand];
  }
  const ext = parts.length > 1 ? parts[parts.length - 1] : '';
  return EXT_ICONS[ext] ?? DEFAULT_FILE_ICON;
}

/** 图标 URL（素材缺失回落 document） */
export function fileIconSrc(path: string, isDir = false): string {
  const name = fileIconName(path, isDir);
  return ICONS[`../../assets/file-icons/${name}.svg`] ?? ICONS[`../../assets/file-icons/${DEFAULT_FILE_ICON}.svg`] ?? '';
}

/** 着色 SVG <img>，素材缺失/onError 回落 document——与 ZCode FileDisplayIcon 同口径。
 *  默认 16px（行内芯片与预览面板头部同用） */
export function FileIcon({ path, isDir = false, size = 16, className }: { path: string; isDir?: boolean; size?: number; className?: string }) {
  const [src, setSrc] = useState(() => fileIconSrc(path, isDir));
  return (
    <img
      src={src}
      width={size}
      height={size}
      alt=""
      aria-hidden
      draggable={false}
      className={className}
      style={{ flexShrink: 0, objectFit: 'contain', display: 'inline-block', verticalAlign: 'middle' }}
      onError={() => {
        const fallback = fileIconSrc('x.unknownext');
        if (src !== fallback) setSrc(fallback);
      }}
    />
  );
}
