/**
 * 混排内容段渲染（2026-11-30 混排气泡改造）：
 * - RichContent：segs → 文字（pre-wrap）/内联小图/文件卡片 按序渲染，气泡侧使用；
 *   段携带 path 且无 file_id=本机提问气泡段（机器人模式零痕迹，2026-12-01 两模式
 *   统一混排）：图片 asset 直出、文件卡 Finder 定位；
 * - InlineImageSeg：小尺寸预览（用户拍板「宽高弄小一点，详情自己点开看」），
 *   点击 antd Image 灯箱；票据拉流失败显错误态（可重试）；compose 模式直用本地
 *   objectURL（未上传）+ 上传进度遮罩；
 * - FileCardSeg：文件按扩展名分族换图标/配色（文档/表格/演示/代码/压缩包/音视频/其他），
 *   bubble 模式=按「本机副本」定动作（已知且仍在 → 在文件管理器中定位；否则下载到
 *   用户工作空间 downloads/，2026-12-03）；compose 模式=无动作（进度条/失败态）。
 * 输入框侧（MessageInput 混排编辑器）经 createRoot 把 compose 模式组件挂进
 * contenteditable——与气泡逐字节同款样式（用户拍板「输入框和气泡展示方式一样」）。
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { Flex, Image as AntImage, Progress, Typography, message, theme } from 'antd';
import { LoadingOutlined } from '@ant-design/icons';
import {
  AlertTriangle,
  ArrowDownToLine,
  Copy,
  File,
  FileArchive,
  FolderOpen,
  FileAudio,
  FileBarChart,
  FileCode,
  FileSpreadsheet,
  FileText,
  FileVideo,
  RotateCcw,
  type LucideIcon,
} from 'lucide-react';
import { assetUrlSafe, revealPath } from '../../../shared/attachments';
import { downloadUrl, getDownloadTicket } from '../api/files';
import type { ContentSeg, FileSeg, ImgSeg, UploadSeg } from '../model/types';
import { copyImageFromSrc } from '../utils/richClipboard';
import { downloadPctText, openFile, revealLabel, useFileCopy, type DownloadProgress } from '../utils/fileDownload';
import { formatBytes } from '../../../shared/utils/format';

const { Text } = Typography;

/** 灯箱预览配置（查看大图 mask + 工具条前置「复制图片」）：此前灯箱里复制拿到的
 *  是消息文字（2026-12-01 用户报）——复制图片按钮直接把图像数据写剪贴板（统一转
 *  PNG），粘贴到输入框/外部应用重现原图。ctrl 可选：控制态显隐（原图懒加载用）。
 *  rootClassName 统一挂 bbc-image-lightbox（global.css 按原图尺寸展示的覆写锚点） */
function imagePreview(src: string, ctrl?: { visible?: boolean; onVisibleChange?: (v: boolean) => void }) {
  return {
    src,
    ...ctrl,
    rootClassName: 'bbc-image-lightbox',
    mask: <Text style={{ fontSize: 11, color: '#fff' }}>查看大图</Text>,
    toolbarRender: (node: React.ReactElement) => (
      <>
        <span
          title="复制图片"
          data-testid="lightbox-copy"
          style={{ color: '#fff', cursor: 'pointer', padding: '0 10px', display: 'inline-flex', alignItems: 'center' }}
          onClick={() => {
            void copyImageFromSrc(src).then((ok) => {
              if (ok) void message.success('图片已复制，可粘贴发送或保存');
              else void message.warning('图片复制失败');
            });
          }}
        >
          <Copy size={15} />
        </span>
        {node}
      </>
    ),
  };
}

/** 图片小图上限（用户拍板「高度和宽度都弄小一点」；点击灯箱看原图） */
export const INLINE_IMG_MAX_W = 180;
export const INLINE_IMG_MAX_H = 130;

/**
 * 等比收进 maxW×maxH 的显示尺寸（未知尺寸返回空 → 包裹层收缩包住 img）。
 * ⚠ rc-image 把 width/height props 放到外层包裹 div、style 只到 img——原图自然尺寸
 * 直传会把包裹层（遮罩 inset:0 锚定其上）撑成整张原图大小，「查看大图」遮罩盖满
 * 整个气泡（2026-12-01 用户报）；必须传收幅后的值，上限留给 img 的 CSS 兜底。
 */
export function fitImgSize(w?: number, h?: number, maxW = INLINE_IMG_MAX_W, maxH = INLINE_IMG_MAX_H): { width?: number; height?: number } {
  if (!w || !h || w <= 0 || h <= 0) return {};
  const scale = Math.min(maxW / w, maxH / h, 1);
  return { width: Math.max(1, Math.round(w * scale)), height: Math.max(1, Math.round(h * scale)) };
}

/**
 * 灯箱原图懒加载：enabled（灯箱打开）才取 origin 票据 → blob → objectURL；失败静默
 * 回落缩略。此前混排内联小图的灯箱恒显 240 缩略「查看还是缩小版」（2026-12-02 用户报）
 * ——与气泡独立图片 ImageCard 同口径，收口此 hook 共用（ImageCard 亦已切换）。
 * fileId 变化（组件复用）时回收旧图并复位，复位后自动重取。
 */
export function useLightboxOrigin(fileId: string, enabled: boolean) {
  const [originUrl, setOriginUrl] = useState<string | null>(null);
  const originRef = useRef<string | null>(null);
  useEffect(() => {
    if (!enabled || originUrl || !fileId) return;
    let alive = true;
    (async () => {
      try {
        const t = await getDownloadTicket(fileId, 'origin');
        const resp = await fetch(downloadUrl(t.url));
        if (!resp.ok) return;
        const blob = await resp.blob();
        if (!alive) return;
        const u = URL.createObjectURL(blob);
        originRef.current = u;
        setOriginUrl(u);
      } catch {
        /* 原图取失败：灯箱继续展示缩略 */
      }
    })();
    return () => {
      alive = false;
    };
  }, [enabled, originUrl, fileId]);
  // fileId 变化：回收旧原图并复位（触发上方 effect 重取）
  useEffect(() => {
    if (originRef.current) URL.revokeObjectURL(originRef.current);
    originRef.current = null;
    setOriginUrl(null);
  }, [fileId]);
  // 卸载回收
  useEffect(
    () => () => {
      if (originRef.current) URL.revokeObjectURL(originRef.current);
      originRef.current = null;
    },
    [],
  );
  return originUrl;
}

/* ── 文件分族（ext → 图标/配色/标签）── */

interface FileKind {
  icon: LucideIcon;
  color: string;
  label: string;
}

/** 扩展名分族表（未命中回落 File 灰阶；显示名=ext 大写徽标） */
const FILE_KINDS: Array<{ exts: string[]; kind: FileKind }> = [
  { exts: ['doc', 'docx', 'pdf', 'txt', 'md', 'rtf', 'pages'], kind: { icon: FileText, color: '#1677ff', label: '文档' } },
  { exts: ['xls', 'xlsx', 'csv', 'numbers'], kind: { icon: FileSpreadsheet, color: '#52c41a', label: '表格' } },
  { exts: ['ppt', 'pptx', 'key'], kind: { icon: FileBarChart, color: '#fa8c16', label: '演示' } },
  { exts: ['zip', 'rar', '7z', 'tar', 'gz', 'bz2'], kind: { icon: FileArchive, color: '#d4a017', label: '压缩包' } },
  { exts: ['mp4', 'mov', 'avi', 'mkv', 'webm', 'flv'], kind: { icon: FileVideo, color: '#722ed1', label: '视频' } },
  { exts: ['mp3', 'wav', 'm4a', 'flac', 'ogg', 'aac'], kind: { icon: FileAudio, color: '#13c2c2', label: '音频' } },
  {
    exts: ['xml', 'json', 'html', 'js', 'ts', 'tsx', 'jsx', 'py', 'java', 'go', 'rs', 'sh', 'sql', 'yml', 'yaml', 'css', 'c', 'cpp', 'h'],
    kind: { icon: FileCode, color: '#2f54eb', label: '代码' },
  },
];

function fileKindOf(ext?: string): FileKind {
  const e = (ext ?? '').toLowerCase();
  for (const k of FILE_KINDS) if (k.exts.includes(e)) return k.kind;
  return { icon: File, color: '#8c8c8c', label: '文件' };
}

/* ── 内联小图 ── */

interface InlineImageProps {
  seg: ImgSeg;
  /** compose=本地预览未上传（progress 遮罩）；bubble=票据拉流 */
  mode?: 'bubble' | 'compose';
  /** compose：本地 objectURL + 上传态（uploading 显式标志驱动遮罩，progress 初值 0 不算上传中） */
  previewUrl?: string;
  progress?: number;
  uploading?: boolean;
  failed?: boolean;
  /** 乐观气泡失败态动作（2026-12-01 气泡先行）：重传 / 移除该段（仅混排传） */
  onRetry?: () => void;
  onRemoveSeg?: () => void;
}

/** 图片错误态（用户拍板「显示不了就展示错误状态」）；onRemoveSeg 存在时附移除入口 */
function ImageErrorCard({ name, onRetry, onRemoveSeg }: { name?: string; onRetry?: () => void; onRemoveSeg?: () => void }) {
  const { token } = theme.useToken();
  return (
    <Flex
      align="center"
      gap={6}
      data-testid="rich-image-error"
      style={{
        padding: '10px 12px',
        fontSize: 12,
        color: token.colorError,
        background: token.colorFillQuaternary,
        borderRadius: 8,
        maxWidth: INLINE_IMG_MAX_W,
      }}
    >
      <AlertTriangle size={14} />
      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>图片无法展示{name ? `（${name}）` : ''}</span>
      {onRetry ? (
        <a
          onClick={(e) => {
            e.stopPropagation();
            onRetry();
          }}
        >
          重试
        </a>
      ) : null}
      {onRemoveSeg ? (
        <a
          aria-label="移除该图片"
          onClick={(e) => {
            e.stopPropagation();
            onRemoveSeg();
          }}
          style={{ color: token.colorTextTertiary }}
        >
          移除
        </a>
      ) : null}
    </Flex>
  );
}

export function InlineImageSeg({ seg, mode = 'bubble', previewUrl, progress, uploading, failed, onRetry, onRemoveSeg }: InlineImageProps) {
  const { token } = theme.useToken();
  const [objUrl, setObjUrl] = useState<string | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const urlRef = useRef<string | null>(null);
  // 灯箱控制态 + 原图懒加载（2026-12-02 用户报「查看还是缩小版」）：此前 preview 恒传
  // 240 缩略 src——打开时才懒取 origin，取到后灯箱自动换原图（失败回落缩略）
  const [zoom, setZoom] = useState(false);
  const originUrl = useLightboxOrigin(seg.file_id, zoom);

  const load = useCallback(async (fileId: string) => {
    setLoadFailed(false);
    try {
      const t = await getDownloadTicket(fileId, '240');
      const resp = await fetch(downloadUrl(t.url));
      if (!resp.ok) throw new Error(`status ${resp.status}`);
      const blob = await resp.blob();
      const u = URL.createObjectURL(blob);
      if (urlRef.current) URL.revokeObjectURL(urlRef.current);
      urlRef.current = u;
      setObjUrl(u);
    } catch {
      setLoadFailed(true);
    }
  }, []);

  useEffect(() => {
    if (mode !== 'bubble') return;
    void load(seg.file_id);
    return () => {
      if (urlRef.current) URL.revokeObjectURL(urlRef.current);
      urlRef.current = null;
    };
  }, [mode, seg.file_id, load]);

  if (mode === 'compose' && failed) return <ImageErrorCard name={seg.name} onRetry={onRetry} onRemoveSeg={onRemoveSeg} />;
  if (mode === 'bubble' && loadFailed) return <ImageErrorCard name={seg.name} onRetry={() => void load(seg.file_id)} />;

  const src = mode === 'compose' ? previewUrl : objUrl;
  if (!src) {
    return (
      <div
        data-testid="rich-image-loading"
        style={{ width: INLINE_IMG_MAX_W, height: 96, background: token.colorBgLayout, borderRadius: 8 }}
      />
    );
  }
  // 收幅后的显示尺寸必须给包裹层（rc-image width/height 落包裹 div），遮罩/进度遮罩
  // 才恰好覆盖图片框——原图自然尺寸直传会把遮罩撑满整个气泡（见 fitImgSize 注）
  const fit = fitImgSize(seg.width, seg.height);
  return (
    <span onClick={(e) => e.stopPropagation()} style={{ position: 'relative', display: 'inline-block', lineHeight: 0 }}>
      <AntImage
        data-testid="rich-image"
        src={src}
        alt={seg.name ?? '图片'}
        width={fit.width}
        height={fit.height}
        style={{
          maxWidth: INLINE_IMG_MAX_W,
          maxHeight: INLINE_IMG_MAX_H,
          objectFit: 'contain',
          borderRadius: 8,
          display: 'block',
        }}
        preview={imagePreview(originUrl ?? src, { visible: zoom, onVisibleChange: setZoom })}
      />
      {mode === 'compose' && uploading ? (
        <span
          style={{
            position: 'absolute',
            inset: 0,
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            background: 'rgba(0,0,0,0.35)',
            borderRadius: 8,
            padding: 6,
          }}
        >
          <LoadingOutlined spin style={{ color: '#fff', fontSize: 18 }} data-testid="rich-image-uploading" />
          <span style={{ position: 'absolute', bottom: 6, left: '10%', width: '80%' }}>
            <Progress percent={progress} showInfo={false} size={['100%', 4]} strokeColor="#fff" style={{ margin: 0 }} />
          </span>
        </span>
      ) : null}
    </span>
  );
}

/* ── 文件卡片 ── */

interface FileCardSegProps {
  name?: string;
  size?: number;
  ext?: string;
  /** bubble=点卡执行动作（onOpen 注入）；compose=进度/失败态（无动作） */
  mode?: 'bubble' | 'compose';
  progress?: number;
  failed?: boolean;
  /** bubble 模式卡片动作：download=下载到用户工作空间；locate=已知本机副本，在文件管理器中定位
   *  （2026-12-03：自己发出的文件/下载过的文件不再出下载箭头） */
  action?: 'download' | 'locate';
  /** 下载进行中（bubble）：百分比+进度条替代动作图标，点卡不重复触发 */
  downloading?: DownloadProgress;
  /** bubble 模式点卡动作（由 RichContent 注入） */
  onOpen?: () => void;
  /** compose 点击 × 移除（bubble 无） */
  onRemove?: () => void;
  /** 乐观气泡失败态：重传该文件（2026-12-01 气泡先行；编辑器上传不再驻留） */
  onRetry?: () => void;
  /** 大附件（> 内联阈值）：compose 模式显示「单独发送」角标——不与文字合成一条，
   *  发送时拆为独立消息紧随其后（2026-12-01 折中方案） */
  standalone?: boolean;
  /** compose 模式上传中标志（驱动进度条；初值 progress=0 不等于上传中） */
  uploading?: boolean;
}

export function FileCardSeg({
  name,
  size,
  ext,
  mode = 'bubble',
  progress,
  failed,
  action = 'download',
  downloading,
  onOpen,
  onRemove,
  onRetry,
  standalone,
  uploading: uploadingProp,
}: FileCardSegProps) {
  const { token } = theme.useToken();
  const kind = fileKindOf(ext);
  const Icon = kind.icon;
  // 上传态由显式 uploading 标志驱动（progress 初值 0 不能当「上传中」——否则待发卡片
  // 误显进度条且 standalone 角标被挡）
  const uploading = mode === 'compose' && !failed && uploadingProp === true;
  const isDownloading = mode === 'bubble' && !!downloading;
  // 下载进度条：已知长度按比例（封顶 99）；未知长度走 antd 活动态
  const dlPercent = downloading?.total && downloading.total > 0 ? Math.min(99, Math.floor((downloading.received / downloading.total) * 100)) : 0;
  const cardTitle =
    mode !== 'bubble' ? undefined : isDownloading ? '下载中…' : action === 'locate' ? revealLabel() : '点击下载到工作空间 downloads/';
  return (
    <Flex
      align="center"
      gap={8}
      data-testid={`rich-file-card${failed ? '-failed' : ''}${standalone ? '-standalone' : ''}${isDownloading ? '-downloading' : ''}`}
      title={cardTitle}
      style={{
        position: 'relative',
        padding: '6px 10px',
        borderRadius: 8,
        border: `1px solid ${failed ? token.colorError : standalone && mode === 'compose' ? token.colorWarning : token.colorBorderSecondary}`,
        background: token.colorBgContainer,
        minWidth: 190,
        maxWidth: 260,
        overflow: 'hidden',
        cursor: mode === 'bubble' && !isDownloading ? 'pointer' : 'default',
      }}
      onClick={(e) => {
        e.stopPropagation();
        if (mode === 'bubble' && !isDownloading) onOpen?.();
      }}
    >
      <Flex
        align="center"
        justify="center"
        style={{ width: 30, height: 30, flexShrink: 0, borderRadius: 6, background: `${kind.color}1a`, color: kind.color }}
      >
        <Icon size={16} />
      </Flex>
      <div style={{ minWidth: 0, flex: 1 }}>
        <Text ellipsis title={name} style={{ fontSize: 12, maxWidth: 150, display: 'block' }}>
          {name ?? '未命名文件'}
        </Text>
        <Text type="secondary" style={{ fontSize: 11 }}>
          {kind.label}
          {ext ? ` · ${ext.toUpperCase()}` : ''}
          {size !== undefined ? ` · ${formatBytes(size)}` : ''}
        </Text>
      </div>
      {mode === 'bubble' ? (
        isDownloading ? (
          // 进度态：动作图标换百分比（未知长度显已收字节数）
          <Text type="secondary" data-testid="rich-file-pct" style={{ fontSize: 11, flexShrink: 0, fontVariantNumeric: 'tabular-nums' }}>
            {downloadPctText(downloading!)}
          </Text>
        ) : action === 'locate' ? (
          <FolderOpen size={14} style={{ flexShrink: 0, color: token.colorTextTertiary }} />
        ) : (
          <ArrowDownToLine size={14} style={{ flexShrink: 0, color: token.colorTextTertiary }} />
        )
      ) : null}
      {/* 大附件角标：提示该文件不内联合成、将紧随混排消息单独发送 */}
      {mode === 'compose' && standalone && !uploading ? (
        <span
          title="大文件将单独发送（不与文字合成一条），紧随本条消息之后"
          style={{
            position: 'absolute',
            top: 0,
            right: 0,
            fontSize: 10,
            lineHeight: '14px',
            padding: '0 5px',
            color: '#fff',
            background: token.colorWarning,
            borderRadius: '0 8px 0 6px',
          }}
        >
          单独发送
        </span>
      ) : null}
      {uploading ? (
        <Progress
          percent={progress ?? 0}
          showInfo={false}
          size={['100%', 3]}
          style={{ position: 'absolute', left: 0, bottom: 0, margin: 0 }}
        />
      ) : null}
      {isDownloading ? (
        <Progress
          percent={dlPercent}
          status="active"
          showInfo={false}
          size={['100%', 3]}
          style={{ position: 'absolute', left: 0, bottom: 0, margin: 0 }}
        />
      ) : null}
      {/* 失败态动作（乐观气泡）：重传/移除；上传成功转正前不再有其它入口 */}
      {mode === 'compose' && failed ? (
        <>
          <a
            data-testid="rich-file-retry"
            onClick={(e) => {
              e.stopPropagation();
              onRetry?.();
            }}
            style={{ flexShrink: 0, fontSize: 12, color: token.colorPrimary, padding: '0 2px' }}
          >
            <RotateCcw size={12} style={{ verticalAlign: -2, marginRight: 2 }} />
            重试
          </a>
          {onRemove ? (
            <a
              aria-label={`移除附件 ${name ?? ''}`}
              onClick={(e) => {
                e.stopPropagation();
                onRemove();
              }}
              style={{ flexShrink: 0, fontSize: 12, color: token.colorTextTertiary, padding: '0 2px' }}
            >
              ×
            </a>
          ) : null}
        </>
      ) : null}
      {mode === 'compose' && !failed && onRemove ? (
        <a
          aria-label={`移除附件 ${name ?? ''}`}
          onClick={(e) => {
            e.stopPropagation();
            onRemove();
          }}
          style={{ flexShrink: 0, fontSize: 12, color: token.colorTextTertiary, padding: '0 2px', ...(standalone ? { marginTop: 12 } : {}) }}
        >
          ×
        </a>
      ) : null}
    </Flex>
  );
}

/** 本机路径小图（提问气泡零痕迹段）：asset 直出+灯箱，样式与 compose 小图一致；
 *  加载失败（重启后壳授权失效/纯浏览器 dev 无 asset 协议）降级错误卡——与旧
 *  AttachmentList 的降级行为对齐 */
function LocalPathImage({ seg }: { seg: ImgSeg }) {
  const [broken, setBroken] = useState(false);
  const src = assetUrlSafe(seg.path!);
  const fit = fitImgSize(seg.width, seg.height);
  if (broken || !src) return <ImageErrorCard name={seg.name} />;
  return (
    <span onClick={(e) => e.stopPropagation()} style={{ position: 'relative', display: 'inline-block', lineHeight: 0 }}>
      <AntImage
        src={src}
        alt={seg.name ?? '图片'}
        width={fit.width}
        height={fit.height}
        style={{
          maxWidth: INLINE_IMG_MAX_W,
          maxHeight: INLINE_IMG_MAX_H,
          objectFit: 'contain',
          borderRadius: 8,
          display: 'block',
        }}
        preview={imagePreview(src)}
        onError={() => setBroken(true)}
      />
    </span>
  );
}

/** RichContent：气泡侧混排段渲染（输入框侧组件同款，见 InlineImageSeg/FileCardSeg）。
 *  uploads（2026-12-01 乐观先行）：sending 期未上传完成的段按 compose 形态渲染
 *  （本地预览+进度/失败重试），file_id 回填后自动切回票据渲染 */
export function RichContent({
  segs,
  uploads,
  onUploadRetry,
  onUploadRemove,
}: {
  segs: ContentSeg[];
  uploads?: UploadSeg[];
  onUploadRetry?: (idx: number) => void;
  onUploadRemove?: (idx: number) => void;
}) {
  return (
    <span style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }} data-testid="rich-content">
      {segs.map((seg, i) => {
        if (seg.t === 'text') return <span key={i}>{seg.s}</span>;
        // 本机提问气泡段（机器人模式零痕迹，2026-12-01）：seg 携带 path 且无 file_id——
        // 图片 asset 直出+灯箱（与普通气泡同款小图）；文件卡点击 Finder 定位（非下载）
        if (seg.t === 'img' && !seg.file_id && seg.path) {
          return (
            <span key={i} style={{ display: 'inline-block', verticalAlign: 'bottom', margin: '2px 0' }}>
              <LocalPathImage seg={seg} />
            </span>
          );
        }
        if (seg.t === 'file' && !seg.file_id && seg.path) {
          return (
            <span key={i} style={{ display: 'inline-block', verticalAlign: 'middle', margin: '2px 4px 2px 0' }}>
              <FileCardSeg
                name={seg.name}
                size={seg.size}
                ext={seg.ext}
                mode="bubble"
                action="locate"
                onOpen={() => void revealPath(seg.path!).catch(() => undefined)}
              />
            </span>
          );
        }
        // 乐观期未就绪段（file_id 占位空串）：compose 形态（进度/失败态），转正后走票据
        const up = uploads?.find((u) => u.idx === i);
        if (!seg.file_id && up) {
          const failed = up.failed === true;
          return seg.t === 'img' ? (
            <span key={i} style={{ display: 'inline-block', verticalAlign: 'bottom', margin: '2px 0' }}>
              <InlineImageSeg
                seg={seg}
                mode="compose"
                previewUrl={up.previewUrl}
                progress={up.progress}
                uploading={!failed}
                failed={failed}
                onRetry={onUploadRetry ? () => onUploadRetry(i) : undefined}
                onRemoveSeg={onUploadRemove ? () => onUploadRemove(i) : undefined}
              />
            </span>
          ) : (
            <span key={i} style={{ display: 'inline-block', verticalAlign: 'middle', margin: '2px 4px 2px 0' }}>
              <FileCardSeg
                name={up.name ?? seg.name}
                size={up.size ?? seg.size}
                ext={up.ext ?? seg.ext}
                mode="compose"
                progress={up.progress}
                uploading={!failed}
                failed={failed}
                onRetry={onUploadRetry ? () => onUploadRetry(i) : undefined}
                onRemove={onUploadRemove ? () => onUploadRemove(i) : undefined}
              />
            </span>
          );
        }
        if (seg.t === 'img')
          return (
            <span key={i} style={{ display: 'inline-block', verticalAlign: 'bottom', margin: '2px 0' }}>
              <InlineImageSeg seg={seg} />
            </span>
          );
        return <FileSegView key={i} seg={seg} />;
      })}
    </span>
  );
}

/** 气泡文件卡（服务端 file_id）：动作按本机副本而定——已知且文件仍在=在文件管理器中定位，
 *  否则下载到用户工作空间（2026-12-03 取代 window.open：桌面壳对新窗口一律丢弃） */
function FileSegView({ seg }: { seg: FileSeg }) {
  const { path, downloading } = useFileCopy(seg.file_id);
  return (
    <span style={{ display: 'inline-block', verticalAlign: 'middle', margin: '2px 4px 2px 0' }}>
      <FileCardSeg
        name={seg.name}
        size={seg.size}
        ext={seg.ext}
        action={path ? 'locate' : 'download'}
        downloading={downloading}
        onOpen={() => void openFile(seg.file_id, seg.name)}
      />
    </span>
  );
}
