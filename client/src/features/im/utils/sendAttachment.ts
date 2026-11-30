/**
 * 附件消息发送流（2026-11-30 待发区改造：自 FileSendPreview.sendWholeFlow 迁移，
 * Modal 确认弹层退役——附件直接进输入框待发区，点发送统一走此链路）：
 * 智能上传（check 秒传 → ≤8MB multipart 直传 → >8MB 分片会话）→
 * 视频端侧离屏截首帧 poster → msg.send type=image|file|video body{file_id,...}。
 * 失败抛 ApiError（带 trace_id；错误文案已随 ApiError.message 透出）。
 */

import { uploadFileSmart } from '../api/files';
import { sendFileMessage } from '../api/im';

/** 发送类型分流：图片=image（可带 caption）；视频=video（附 poster）；其余=file */
export type SendKind = 'image' | 'file' | 'video';

export function sendKindOf(file: File): SendKind {
  return file.type.startsWith('image/') ? 'image' : file.type.startsWith('video/') ? 'video' : 'file';
}

/** 视频元数据（duration 供气泡角标/服务端 ≤10min 校验；宽高随 body 透传） */
export interface VideoMeta {
  durationMs: number;
  width: number;
  height: number;
}

/**
 * 视频离屏元数据采集 + 端侧截首帧为 poster（JPEG 0.8）。
 * meta/poster 均尽力而为：加载失败返回 null 值——duration/宽高/poster 皆可缺省。
 */
export async function captureVideoMeta(
  objectUrl: string,
): Promise<{ meta: VideoMeta | null; posterFile: File | null }> {
  try {
    const v = document.createElement('video');
    v.muted = true;
    v.preload = 'metadata';
    v.src = objectUrl;
    await new Promise<void>((resolve) => {
      const done = () => resolve();
      v.onloadeddata = done;
      v.onerror = done;
      setTimeout(done, 3000); // 加载卡住兜底（poster/元数据可缺省，不阻塞发送）
    });
    const meta: VideoMeta | null =
      v.duration && Number.isFinite(v.duration)
        ? { durationMs: Math.round(v.duration * 1000), width: v.videoWidth, height: v.videoHeight }
        : null;
    // seek 至近首帧再截（0.1s 或时长中点取小；黑屏首帧规避）
    v.currentTime = Math.min(0.1, (v.duration || 1) / 2);
    await new Promise<void>((resolve) => {
      const done = () => resolve();
      v.onseeked = done;
      setTimeout(done, 1500);
    });
    const canvas = document.createElement('canvas');
    canvas.width = v.videoWidth;
    canvas.height = v.videoHeight;
    canvas.getContext('2d')?.drawImage(v, 0, 0);
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, 'image/jpeg', 0.8));
    const posterFile = blob && blob.size > 0 ? new File([blob], `poster-${Date.now()}.jpg`, { type: 'image/jpeg' }) : null;
    return { meta, posterFile };
  } catch {
    return { meta: null, posterFile: null };
  }
}

/**
 * 上传+发送单个附件消息：进度回调驱动待发区 chip 进度条；任一步失败抛 ApiError。
 * caption（随图说明）随 Modal 确认弹层一并退役（服务端字段兼容保留，暂无入口）。
 */
export async function sendAttachmentMessage(
  convId: string,
  file: File,
  onProgress?: (pct: number, phase?: 'dedup' | 'direct' | 'chunked' | 'resuming') => void,
): Promise<void> {
  const kind = sendKindOf(file);
  const uploaded = await uploadFileSmart(file, convId, onProgress);
  if (kind === 'video') {
    const url = URL.createObjectURL(file);
    let meta: VideoMeta | null = null;
    let posterFile: File | null = null;
    try {
      ({ meta, posterFile } = await captureVideoMeta(url));
    } finally {
      URL.revokeObjectURL(url);
    }
    let posterId: string | undefined;
    if (posterFile) {
      const poster = await uploadFileSmart(posterFile, convId);
      posterId = poster.id;
    }
    await sendFileMessage(convId, crypto.randomUUID(), 'video', {
      file_id: uploaded.id,
      name: uploaded.name,
      size: uploaded.size,
      ext: uploaded.ext,
      ...(uploaded.contentType ? { contentType: uploaded.contentType } : {}),
      ...(meta ? { duration_ms: meta.durationMs, width: meta.width, height: meta.height } : {}),
      ...(posterId ? { poster_file_id: posterId } : {}),
    });
    return;
  }
  await sendFileMessage(convId, crypto.randomUUID(), kind, {
    file_id: uploaded.id,
    name: uploaded.name,
    size: uploaded.size,
    ext: uploaded.ext,
    ...(kind === 'image' && uploaded.width && uploaded.height ? { width: uploaded.width, height: uploaded.height } : {}),
    ...(uploaded.contentType ? { contentType: uploaded.contentType } : {}),
  });
}
