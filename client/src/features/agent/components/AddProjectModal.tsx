/**
 * 添加项目弹窗（2026-12-28）：工作台项目区「+」的入口——两张来源卡片：
 * - **本地目录**：原「打开项目目录」流程（页面层弹系统目录选择器，取消选择时弹窗保持打开）
 * - **Git 仓库**：填地址 + 保存位置 + 目录名 → 壳侧克隆（真实进度 / 可取消 / 失败保留表单重试）
 *   → 成功后页面层按本地目录同一条链路登记项目并进新会话。
 * 克隆只是项目的导入方式不是项目类型：弹窗不保存任何 Git 信息，目标目录就是普通本地项目。
 */

import { useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { Alert, Form, Input, Modal, Progress, Spin, Typography, message, theme } from 'antd';
import { ArrowLeft, Check, Circle, Folder, FolderOpen, GitBranch } from 'lucide-react';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';

import { Button } from '../../../shared/ui/Button';
import {
  cancelGitClone,
  lastCloneParent,
  rememberCloneParent,
  startGitClone,
  suggestDirName,
  type CloneError,
  type CloneHandle,
  type CloneProgress,
} from '../utils/gitClone';

export interface AddProjectModalProps {
  open: boolean;
  onClose: () => void;
  /** 点「本地目录」卡片：页面层弹系统目录选择器；取消选择时弹窗保持打开 */
  onPickLocal: () => void;
  /** 克隆成功：页面层登记项目 + 进新会话（弹窗由页面层关闭） */
  onCloned: (path: string) => void;
  /** 目标位置已经是 Git 仓库：按本地目录直接打开 */
  onOpenExisting: (path: string) => void;
}

type View = 'pick' | 'form' | 'progress';

const PHASE_TEXT: Record<CloneProgress['phase'], string> = {
  prepare: '正在准备仓库（远程枚举 / 压缩对象）…',
  receive: '正在接收对象…',
  resolve: '正在解析增量…',
  checkout: '正在检出工作目录…',
};

/** 弹层/错误归一（桥抛出的对象或任意值） */
function asCloneError(e: unknown, fallback = '克隆失败'): CloneError {
  if (e && typeof e === 'object' && typeof (e as CloneError).code === 'string') {
    const c = e as CloneError;
    return { code: c.code, message: c.message || fallback, path: c.path, log: c.log };
  }
  return { code: 'unknown', message: typeof e === 'string' && e ? e : fallback };
}

/** 展示用路径拼接（保存位置可能是 Windows 的 `\` 或 unix 的 `/`） */
function joinPath(parent: string, name: string): string {
  if (!parent) return name;
  const sep = /[\\/]$/.test(parent) ? '' : parent.includes('\\') && !parent.includes('/') ? '\\' : '/';
  return `${parent}${sep}${name}`;
}

function pickParentDir(): Promise<string | null> {
  return openDirectory({ directory: true, multiple: false, title: '选择克隆保存位置（仓库会克隆到该目录下的新子目录）' })
    .then((v) => (typeof v === 'string' ? v : null))
    .catch(() => null); // 浏览器演示桥无系统对话框
}

export function AddProjectModal({ open, onClose, onPickLocal, onCloned, onOpenExisting }: AddProjectModalProps) {
  // 视图态放在弹窗层：标题/可关闭性跟视图走，关闭时复位到来源卡片
  const [view, setView] = useState<View>('pick');
  useEffect(() => {
    if (!open) setView('pick');
  }, [open]);
  const busy = view === 'progress';
  return (
    <Modal
      open={open}
      onCancel={onClose}
      width={560}
      destroyOnClose
      maskClosable={false}
      closable={!busy}
      keyboard={!busy}
      title={view === 'pick' ? '添加项目' : '克隆 Git 仓库'}
      footer={null}
      data-testid="add-project-modal"
    >
      {open ? (
        <AddProjectBody view={view} setView={setView} onClose={onClose} onPickLocal={onPickLocal} onCloned={onCloned} onOpenExisting={onOpenExisting} />
      ) : null}
    </Modal>
  );
}

function AddProjectBody({
  view,
  setView,
  onClose,
  onPickLocal,
  onCloned,
  onOpenExisting,
}: Omit<AddProjectModalProps, 'open'> & { view: View; setView: (v: View) => void }) {
  const { token } = theme.useToken();
  const [url, setUrl] = useState('');
  const [parentDir, setParentDir] = useState(() => lastCloneParent());
  const [dirName, setDirName] = useState('');
  const [dirNameTouched, setDirNameTouched] = useState(false);
  const [error, setError] = useState<CloneError | null>(null);
  const [showLog, setShowLog] = useState(false);
  const [progress, setProgress] = useState<CloneProgress | null>(null);
  const [logLines, setLogLines] = useState<string[]>([]);
  const [cancelling, setCancelling] = useState(false);
  const handleRef = useRef<CloneHandle | null>(null);
  // 弹窗已关（成功导航/手动关）后克隆线程才回报：不再碰组件状态，也不再触发页面动作
  const disposed = useRef(false);
  useEffect(() => {
    disposed.current = false;
    return () => {
      disposed.current = true;
    };
  }, []);

  const submit = async () => {
    const u = url.trim();
    if (!u) {
      setError({ code: 'url', message: '请填写仓库地址' });
      return;
    }
    let parent = parentDir.trim();
    if (!parent) {
      parent = (await pickParentDir()) ?? '';
      if (!parent) return; // 用户取消了保存位置选择：留在表单
      setParentDir(parent);
    }
    const name = dirName.trim() || suggestDirName(u);
    if (!name) {
      setError({ code: 'dir_name', message: '无法从地址识别目录名，请手动填写项目目录名' });
      return;
    }
    setError(null);
    try {
      const handle = await startGitClone(
        { url: u, parentDir: parent, dirName: name },
        {
          onProgress: (p) => {
            if (!disposed.current) setProgress(p);
          },
          onLog: (line) => {
            if (!disposed.current) setLogLines((prev) => [...prev.slice(-199), line]);
          },
        },
      );
      if (disposed.current) {
        // 起克隆到切视图之间的空档里弹窗被关了：不让它后台默默跑完
        void cancelGitClone(handle.id);
        return;
      }
      handleRef.current = handle;
      // 校验不过上面就抛了（留在表单），到这才切进度视图
      setProgress(null);
      setLogLines([]);
      setShowLog(false);
      setCancelling(false);
      setView('progress');
      const path = await handle.done;
      rememberCloneParent(parent);
      if (disposed.current) return;
      message.success(`项目 ${name} 已克隆并添加到工作台`);
      onCloned(path);
    } catch (e) {
      if (disposed.current) return;
      setCancelling(false);
      handleRef.current = null;
      const ce = asCloneError(e);
      if (ce.code === 'cancelled') {
        // 用户主动取消：回到表单继续改，不算错误
        setView('form');
        return;
      }
      setError(ce);
      setView('form');
    }
  };

  const cancel = async () => {
    setCancelling(true);
    const handle = handleRef.current;
    if (!handle) {
      setView('form');
      setCancelling(false);
      return;
    }
    await cancelGitClone(handle.id);
  };

  const target = useMemo(() => joinPath(parentDir.trim(), dirName.trim() || suggestDirName(url) || '…'), [parentDir, dirName, url]);

  /* ── 进度视图 ── */
  const connected = progress !== null || logLines.length > 0;
  const phase = progress?.phase ?? null;
  const downloading = connected && (phase === null || phase === 'prepare' || phase === 'receive');
  const checkingOut = phase === 'checkout';
  const downloaded = phase === 'resolve' || phase === 'checkout';
  const showBar = phase === 'receive' || phase === 'resolve' || phase === 'checkout';
  const detail =
    progress && progress.received != null && progress.total != null
      ? `${progress.received.toLocaleString()} / ${progress.total.toLocaleString()} 个对象${progress.bytes ? ` · ${progress.bytes}` : ''}${progress.speed ? ` · ${progress.speed}` : ''}`
      : logLines.length > 0
        ? logLines[logLines.length - 1]
        : '';
  const stepIcon = (done: boolean, active: boolean) =>
    done ? (
      <Check size={14} aria-hidden style={{ color: token.colorPrimary }} />
    ) : active ? (
      <Spin size="small" />
    ) : (
      <Circle size={14} aria-hidden style={{ color: token.colorTextQuaternary }} />
    );
  const stepStyle: CSSProperties = { display: 'flex', alignItems: 'center', gap: 8, fontSize: 13, lineHeight: '24px', color: token.colorText };
  const stepStyleMuted: CSSProperties = { ...stepStyle, color: token.colorTextTertiary };

  /* ── 来源卡片（pick 视图）── */
  const insetCard: CSSProperties = { background: token.colorFillTertiary, borderColor: token.colorBorder };
  const iconBox: CSSProperties = {
    width: 40,
    height: 40,
    borderRadius: 10,
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    background: token.colorPrimaryBg,
    color: token.colorPrimary,
    flexShrink: 0,
  };
  const sourceCard = (key: 'local' | 'git', icon: ReactNode, title: string, desc: string, action: string, onClick: () => void) => (
    <button
      type="button"
      onClick={onClick}
      data-testid={`add-project-card-${key}`}
      style={{ padding: 0, border: 'none', background: 'transparent', textAlign: 'inherit', font: 'inherit', color: 'inherit', cursor: 'pointer' }}
    >
      <div
        style={{
          ...insetCard,
          height: 150,
          borderRadius: token.borderRadiusLG,
          border: `1px solid ${token.colorBorder}`,
          padding: 16,
          display: 'flex',
          flexDirection: 'column',
          alignItems: 'flex-start',
          gap: 8,
          transition: 'border-color .15s, background .15s',
        }}
        className="bbc-add-project-card"
      >
        <div style={iconBox}>{icon}</div>
        <div style={{ fontSize: 15, fontWeight: 600, lineHeight: '22px' }}>{title}</div>
        <div style={{ fontSize: 12, lineHeight: '18px', color: token.colorTextSecondary }}>{desc}</div>
        <div style={{ marginTop: 'auto', fontSize: 12, color: token.colorPrimary }}>{action} →</div>
      </div>
    </button>
  );

  const fieldError = (code: string) => (error?.code === code ? { validateStatus: 'error' as const, help: error.message } : {});

  const isAlreadyRepo = error?.code === 'already_repo' && !!error.path;

  return (
    <div data-testid={`add-project-view-${view}`}>
      {view === 'progress' ? (
        <div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 12, marginBottom: 12 }}>
            <div style={{ ...iconBox, width: 36, height: 36 }}>
              <GitBranch size={18} aria-hidden />
            </div>
            <div style={{ minWidth: 0, flex: 1 }}>
              <div style={{ fontWeight: 600, fontSize: 14, wordBreak: 'break-all' }} data-testid="add-project-clone-name">
                {dirName.trim() || suggestDirName(url)}
              </div>
              <div style={{ fontSize: 12, color: token.colorTextSecondary, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{url.trim()}</div>
            </div>
            {showBar && progress ? (
              <div style={{ fontVariantNumeric: 'tabular-nums', fontSize: 13, color: token.colorTextSecondary, flexShrink: 0 }}>{progress.percent}%</div>
            ) : null}
          </div>
          <div style={{ fontSize: 13, marginBottom: 8, minHeight: 20 }} data-testid="add-project-clone-status">
            {showBar && progress ? PHASE_TEXT[progress.phase] : <Spin size="small" />}{' '}
            {!showLog && detail ? (
              <span style={{ color: token.colorTextTertiary }}>
                {' · '}
                {detail}
              </span>
            ) : null}
          </div>
          {showBar && progress ? <Progress percent={progress.percent} status="active" showInfo={false} size="small" /> : null}
          <div style={{ marginTop: 12, display: 'flex', flexDirection: 'column', gap: 2 }}>
            <div style={connected ? stepStyle : stepStyleMuted}>{stepIcon(connected, false)} 连接远程仓库</div>
            <div style={connected ? stepStyle : stepStyleMuted}>{stepIcon(downloaded, downloading)} 下载仓库内容</div>
            <div style={checkingOut ? stepStyle : stepStyleMuted}>{stepIcon(false, checkingOut)} 检出工作目录</div>
            <div style={stepStyleMuted}>{stepIcon(false, false)} 添加到工作台</div>
          </div>
          <div style={{ marginTop: 12 }}>
            <Typography.Link onClick={() => setShowLog((v) => !v)} style={{ fontSize: 12 }}>
              {showLog ? '收起详细日志' : '查看详细日志'}
            </Typography.Link>
          </div>
          {showLog ? (
            <pre data-testid="add-project-clone-log" style={{ margin: '8px 0 0', padding: 8, maxHeight: 160, overflow: 'auto', fontSize: 11, lineHeight: '16px', background: token.colorFillQuaternary, borderRadius: token.borderRadius, whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>
              {logLines.join('\n') || '（暂无输出）'}
            </pre>
          ) : null}
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, marginTop: 16 }}>
            <Button variant="secondary" onClick={() => void cancel()} loading={cancelling} data-testid="add-project-clone-cancel">
              {cancelling ? '正在取消…' : '取消克隆'}
            </Button>
          </div>
        </div>
      ) : view === 'pick' ? (
        <div>
          <Typography.Text type="secondary">选择项目来源，开始与 Agent 协作</Typography.Text>
          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 16, marginTop: 12 }}>
            {sourceCard(
              'local',
              <FolderOpen size={20} aria-hidden />,
              '本地目录',
              '打开本机已有的项目文件夹',
              '选择目录',
              onPickLocal,
            )}
            {sourceCard(
              'git',
              <GitBranch size={20} aria-hidden />,
              'Git 仓库',
              '从远程 Git 仓库克隆到本机',
              '克隆仓库',
              () => {
                setError(null);
                setView('form');
              },
            )}
          </div>
          <style>{`.bbc-add-project-card:hover{border-color:${token.colorPrimary} !important;background:${token.colorPrimaryBg} !important}`}</style>
        </div>
      ) : (
        <div>
          <Button variant="text" size="small" onClick={() => { setError(null); setView('pick'); }} icon={<ArrowLeft size={13} />} data-testid="add-project-back">
            返回
          </Button>
          {error ? (
            <Alert
              type="error"
              showIcon
              style={{ marginTop: 8 }}
              data-testid="add-project-error"
              message={isAlreadyRepo ? '该目录已经是 Git 仓库' : '克隆失败'}
              description={
                <div>
                  <div>{error.message}</div>
                  {isAlreadyRepo ? (
                    <div style={{ marginTop: 8 }}>
                      <Button size="small" onClick={() => onOpenExisting(error.path ?? '')} data-testid="add-project-open-existing">
                        直接打开已有项目
                      </Button>
                    </div>
                  ) : null}
                  {error.log && error.log.length > 0 ? (
                    <>
                      <div style={{ marginTop: 6 }}>
                        <Typography.Link onClick={() => setShowLog((v) => !v)} style={{ fontSize: 12 }}>
                          {showLog ? '收起详细错误' : '查看详细错误'}
                        </Typography.Link>
                      </div>
                      {showLog ? (
                        <pre data-testid="add-project-error-log" style={{ margin: '6px 0 0', padding: 8, maxHeight: 160, overflow: 'auto', fontSize: 11, lineHeight: '16px', background: token.colorFillQuaternary, borderRadius: token.borderRadius, whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>
                          {error.log.join('\n')}
                        </pre>
                      ) : null}
                    </>
                  ) : null}
                </div>
              }
            />
          ) : null}
          <Form layout="vertical" style={{ marginTop: error ? 12 : 8 }}>
            <Form.Item label="仓库地址" required {...fieldError('url')} extra="支持 HTTPS / SSH 地址，如 https://gitlab.example.com/team/demo.git 或 git@host:team/demo.git">
              <Input
                value={url}
                placeholder="https://gitlab.example.com/team/demo.git"
                autoFocus
                onChange={(e) => {
                  setUrl(e.target.value);
                  if (!dirNameTouched) setDirName(suggestDirName(e.target.value));
                  if (error?.code === 'url') setError(null);
                }}
                onPressEnter={() => void submit()}
                data-testid="add-project-url"
              />
            </Form.Item>
            <Form.Item label="保存位置" required {...fieldError('parent_dir')} extra="仓库会克隆到该目录下的新子目录；下次默认沿用这个位置">
              <div style={{ display: 'flex', gap: 8 }}>
                <Input
                  value={parentDir}
                  placeholder="选择或填写一个目录"
                  onChange={(e) => {
                    setParentDir(e.target.value);
                    if (error?.code === 'parent_dir') setError(null);
                  }}
                  data-testid="add-project-parent"
                />
                <Button
                  variant="secondary"
                  icon={<Folder size={14} aria-hidden />}
                  onClick={() => void pickParentDir().then((p) => { if (p) { setParentDir(p); if (error?.code === 'parent_dir') setError(null); } })}
                  data-testid="add-project-browse"
                >
                  浏览…
                </Button>
              </div>
            </Form.Item>
            <Form.Item label="项目目录名" required {...fieldError('dir_name')} extra={<span style={{ wordBreak: 'break-all' }}>将克隆到：<Typography.Text code>{target}</Typography.Text></span>}>
              <Input
                value={dirName}
                placeholder="随仓库地址自动填写，可改"
                onChange={(e) => {
                  setDirNameTouched(true);
                  setDirName(e.target.value);
                  if (error?.code === 'dir_name') setError(null);
                }}
                onPressEnter={() => void submit()}
                data-testid="add-project-dirname"
              />
            </Form.Item>
          </Form>
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <Button variant="secondary" onClick={onClose}>
              取消
            </Button>
            <Button onClick={() => void submit()} data-testid="add-project-clone-submit">
              克隆并打开
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
