/**
 * 右坞「文件预览」页签（2026-12-28 对话文件展示对标 ZCode）：点文件芯片/菜单「打开」
 * 进这里——代码/文本（CodeViewer 按需加载，定位高亮 `path:line`）、markdown（预览/源码
 * 切换，带行号默认源码）、图片（asset 协议，壳侧 sys_file_preview 已授权）；二进制/超限/
 * 读失败给「用默认应用打开」兜底。
 * 头部动作：自动换行、复制内容、在 Finder 中显示、打开（默认应用）+ 打开方式（已装编辑器）。
 * 读取走壳 sys_file_preview：文本上限 512KB（超限 truncated，同 ZCode 预览面板）。
 */

import { lazy, Suspense, useEffect, useMemo, useState } from 'react';
import { Button, Dropdown, message, Spin, Tag, Typography, theme } from 'antd';
import type { MenuProps } from 'antd';
import { ChevronDown, Copy, ExternalLink, FileCode2, FolderOpen, Eye, WrapText } from 'lucide-react';
import { convertFileSrc } from '@tauri-apps/api/core';
import type { FilePreviewTarget } from '../../../shared/components/filePreview';
import { FileIcon, fileNameOf, parentDirOf } from '../../../shared/components/fileIcon';
import { relativeToWorkspace, revealLabel } from '../../../shared/components/pathToken';
import { openPathDefault, openWithEditor, rememberEditor, revealPath, useInstalledEditors } from '../../../shared/components/fileActions';
import { useWorkspace } from '../../../shared/components/workspaceContext';
import { MarkdownText } from '../../../shared/components/MarkdownText';

const CodeViewer = lazy(() => import('../../../shared/components/CodeViewer'));

interface PreviewResult {
  kind: 'text' | 'binary' | 'image';
  text: string;
  size: number;
  truncated: boolean;
  assetPath?: string;
}

function errText(e: unknown): string {
  return typeof e === 'string' ? e : e instanceof Error ? e.message : String(e);
}

function fmtSize(n: number): string {
  return n >= 1024 * 1024 ? `${(n / 1024 / 1024).toFixed(1)} MB` : n >= 1024 ? `${Math.round(n / 1024)} KB` : `${n} B`;
}

function isMarkdown(path: string): boolean {
  return /\.(md|mdx|markdown)$/i.test(path);
}

/** 「打开」分裂按钮的下拉：默认应用 + 已装编辑器 + 定位 + 复制（ZCode OpenSplitButton 同构） */
function useOpenMenu(path: string): MenuProps['items'] {
  const editors = useInstalledEditors(true);
  const workspace = useWorkspace();
  const rel = relativeToWorkspace(path, workspace);
  return useMemo(() => {
    const items: MenuProps['items'] = [{ key: 'default', label: '默认应用' }];
    for (const e of editors ?? []) items.push({ key: `editor:${e.id}`, label: e.name });
    items.push({ type: 'divider' }, { key: 'reveal', label: revealLabel() }, { key: 'copy', label: '复制路径' });
    if (rel) items.push({ key: 'copy-rel', label: '复制相对路径' });
    return items;
  }, [editors, rel]);
}

export function FilePreviewPanel({ target }: { target: FilePreviewTarget }) {
  // 切文件整体重挂（模式/换行等状态按文件重置）
  return <PreviewBody key={target.path} target={target} />;
}

function PreviewBody({ target }: { target: FilePreviewTarget }) {
  const { token } = theme.useToken();
  const workspace = useWorkspace();
  const [result, setResult] = useState<PreviewResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [wrap, setWrap] = useState(false);
  const [mdMode, setMdMode] = useState<'preview' | 'source'>(() => (target.line ? 'source' : 'preview'));
  const name = fileNameOf(target.path);
  const dir = parentDirOf(target.path);
  const loading = result === null && error === null;

  useEffect(() => {
    let alive = true;
    setResult(null);
    setError(null);
    void import('@tauri-apps/api/core')
      .then(({ invoke }) => invoke<PreviewResult>('sys_file_preview', { path: target.path }))
      .then((r) => {
        if (alive) setResult(r);
      })
      .catch((e: unknown) => {
        if (alive) setError(errText(e));
      });
    return () => {
      alive = false;
    };
  }, [target.path]);

  const openMenu = useOpenMenu(target.path);
  const onOpenMenuClick: MenuProps['onClick'] = ({ key }) => {
    if (key === 'default') void openPathDefault(target.path);
    else if (key.startsWith('editor:')) {
      const id = key.slice('editor:'.length);
      rememberEditor(id);
      void openWithEditor(id, target.path, target.line?.start);
    } else if (key === 'reveal') void revealPath(target.path);
    else if (key === 'copy') void navigator.clipboard.writeText(target.path).then(() => message.success('已复制路径'), () => message.error('复制失败'));
    else if (key === 'copy-rel') {
      const rel = relativeToWorkspace(target.path, workspace);
      if (rel) void navigator.clipboard.writeText(rel).then(() => message.success('已复制相对路径'), () => message.error('复制失败'));
    }
  };

  const copyContent = () => {
    if (!result?.text) return;
    void navigator.clipboard.writeText(result.text).then(() => message.success('已复制'), () => message.error('复制失败'));
  };

  const isText = result?.kind === 'text';
  const showWrap = isText && !(isMarkdown(target.path) && mdMode === 'preview');

  return (
    <div data-testid="bbc-file-preview" style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, gap: 8 }}>
      <div style={{ flexShrink: 0, display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
        <FileIcon path={target.path} />
        <Typography.Text strong ellipsis style={{ fontSize: 13, minWidth: 0, flexShrink: 1 }} title={target.path}>
          {name}
        </Typography.Text>
        {target.line ? (
          <Tag style={{ marginInlineEnd: 0, fontSize: 10, lineHeight: '16px', paddingInline: 4, flexShrink: 0 }}>
            {target.line.end ? `${target.line.start}-${target.line.end} 行` : `第 ${target.line.start} 行`}
          </Tag>
        ) : null}
        {result?.size ? (
          <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0 }}>
            {fmtSize(result.size)}
          </Typography.Text>
        ) : null}
        <span style={{ marginLeft: 'auto', display: 'inline-flex', alignItems: 'center', gap: 2, flexShrink: 0 }}>
          {isMarkdown(target.path) ? (
            <Button
              size="small"
              variant="text"
              icon={mdMode === 'preview' ? <FileCode2 size={14} aria-hidden /> : <Eye size={14} aria-hidden />}
              title={mdMode === 'preview' ? '查看源码' : '预览渲染'}
              data-testid="bbc-file-preview-md-toggle"
              onClick={() => setMdMode((m) => (m === 'preview' ? 'source' : 'preview'))}
            />
          ) : null}
          {showWrap ? (
            <Button
              size="small"
              variant="text"
              type={wrap ? 'primary' : 'default'}
              icon={<WrapText size={14} aria-hidden />}
              title="自动换行"
              aria-pressed={wrap}
              data-testid="bbc-file-preview-wrap"
              onClick={() => setWrap((w) => !w)}
            />
          ) : null}
          {result?.text ? (
            <Button size="small" variant="text" icon={<Copy size={14} aria-hidden />} title="复制内容" onClick={copyContent} />
          ) : null}
          <Button size="small" variant="text" icon={<FolderOpen size={14} aria-hidden />} title={revealLabel()} onClick={() => void revealPath(target.path)} />
          <Dropdown menu={{ items: openMenu, onClick: onOpenMenuClick }} trigger={['click']}>
            <Button size="small" variant="text" icon={<ChevronDown size={14} aria-hidden />} title="打开方式与更多" data-testid="bbc-file-preview-more" />
          </Dropdown>
          <Button size="small" type="primary" icon={<ExternalLink size={13} aria-hidden />} onClick={() => void openPathDefault(target.path)} data-testid="bbc-file-preview-open">
            打开
          </Button>
        </span>
      </div>
      <Typography.Text type="secondary" ellipsis style={{ fontSize: 11, flexShrink: 0 }} title={dir}>
        {dir}
      </Typography.Text>
      <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', borderTop: `1px solid ${token.colorBorderSecondary}`, background: token.colorBgContainer }}>
        {loading ? (
          <div style={{ display: 'flex', justifyContent: 'center', alignItems: 'center', flex: 1 }}>
            <Spin size="small" />
          </div>
        ) : error ? (
          <FallbackNote text={error} onOpen={() => void openPathDefault(target.path)} />
        ) : result?.kind === 'binary' ? (
          <FallbackNote text="二进制文件，无法在应用内预览" onOpen={() => void openPathDefault(target.path)} />
        ) : result?.kind === 'image' && result.assetPath ? (
          <div style={{ flex: 1, minHeight: 0, overflow: 'auto', padding: 12, textAlign: 'center' }}>
            <img src={convertFileSrc(result.assetPath)} alt={name} style={{ maxWidth: '100%', verticalAlign: 'top' }} />
          </div>
        ) : result ? (
          <>
            {result.truncated ? (
              <div
                style={{
                  flexShrink: 0,
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  padding: '4px 10px',
                  fontSize: 12,
                  color: token.colorWarningText,
                  background: token.colorWarningBg,
                }}
              >
                <span>文件较大（{fmtSize(result.size)}），仅显示前 512 KB</span>
                <Button size="small" variant="text" onClick={() => void openPathDefault(target.path)}>
                  用默认应用打开
                </Button>
              </div>
            ) : null}
            {isMarkdown(target.path) && mdMode === 'preview' ? (
              <div style={{ flex: 1, minHeight: 0, overflow: 'auto', padding: '8px 14px' }}>
                <MarkdownText text={result.text} blockRemoteImages />
              </div>
            ) : (
              <Suspense fallback={<div style={{ padding: 12 }}><Spin size="small" /></div>}>
                <CodeViewer text={result.text} path={target.path} focus={target.line} focusId={target.focusId} wrap={wrap} />
              </Suspense>
            )}
          </>
        ) : null}
      </div>
    </div>
  );
}

/** 预览不了的内容（二进制/读失败）：一句说明 + 打开兜底 */
function FallbackNote({ text, onOpen }: { text: string; onOpen: () => void }) {
  const { token } = theme.useToken();
  return (
    <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', gap: 10, flex: 1, color: token.colorTextTertiary, fontSize: 12, padding: 16, textAlign: 'center' }}>
      <span>{text}</span>
      <Button size="small" icon={<ExternalLink size={13} aria-hidden />} onClick={onOpen}>
        用默认应用打开
      </Button>
    </div>
  );
}
