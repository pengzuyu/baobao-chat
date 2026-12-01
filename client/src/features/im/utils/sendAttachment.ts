/**
 * 聊天发送限制与独立附件消息发送。
 * 2026-11-30 混排改造：小附件（≤ INLINE_MAX_BYTES）与文字合成一条 segs 消息；
 * 大附件（> 阈值，传输以分钟计）自动拆为独立 file/video 消息紧随其后——文字不被
 * 大文件传输时间绑架，且大文件走成熟老格式（可编辑性/转发/旧客户端皆无二等公民问题）。
 * 用户 2026-12-01 拍板折中方案。
 */

import { uploadFileSmart, type UploadResult } from '../api/files';
import { sendFileMessage } from '../api/im';
import type { SendAck } from '../model/types';

/** 聊天发送单文件上限（2026-11-30 用户拍板放开至 3GB；agent 附件另有 100MB 壳侧限制
 *  MAX_FILE_MB 不受影响；服务端 S3 模式同值 3GB，relay 中转路径仅服务 ≤8MB 小文件）。
 *  ⚠ 字节数用乘法算（3GB 超 int32，`MB<<20` 位运算回绕成负数——曾致所有文件含
 *  截图被误判「超过 3GB 上限」，2026-11-30 真机复现） */
export const MAX_SEND_FILE_BYTES = 3 * 1024 * 1024 * 1024;

/** 内联合成阈值：≤ 此值的附件与文字同框成一条消息；超过的拆为独立消息紧随其后。
 *  取 8MB=分片上传临界点（≤8MB multipart 直传秒级完成；>8MB 走分片会话本就该独立跟踪进度） */
export const INLINE_MAX_BYTES = 8 * 1024 * 1024;

export function isInlineAttachment(file: File): boolean {
  return file.size <= INLINE_MAX_BYTES;
}

/** 发送类型分流：图片=image；视频=video（附 poster）；其余=file */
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

/** 视频离屏元数据采集 + 端侧截首帧为 poster（JPEG 0.8）；尽力而为，失败返回 null 值 */
async function captureVideoMeta(objectUrl: string): Promise<{ meta: VideoMeta | null; posterFile: File | null }> {
  try {
    const v = document.createElement('video');
    v.muted = true;
    v.preload = 'metadata';
    v.src = objectUrl;
    await new Promise<void>((resolve) => {
      const done = () => resolve();
      v.onloadeddata = done;
      v.onerror = done;
      setTimeout(done, 3000);
    });
    const meta: VideoMeta | null =
      v.duration && Number.isFinite(v.duration)
        ? { durationMs: Math.round(v.duration * 1000), width: v.videoWidth, height: v.videoHeight }
        : null;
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
 * 用已上传结果发送一个独立附件消息（大文件拆分路径；每文件一条消息，body 为老格式）。
 * 上传与发消息拆开：上传可并发，发消息由 store 会话串行链按 DOM 顺序调用（保 seq 顺序）。
 * clientMsgId：乐观气泡先行（2026-12-01）——气泡建时可先占 clientMsgId，上传完成后
 * 复用同一幂等键发送，msg.new 回流按 clientMsgId 去重转正；缺省新生成（兼容旧路径）。
 */
export async function sendStandaloneMessage(
  convId: string,
  file: File,
  uploaded: UploadResult,
  clientMsgId: string = crypto.randomUUID(),
): Promise<SendAck> {
  const kind = sendKindOf(file);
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
    const ack = await sendFileMessage(convId, clientMsgId, 'video', {
      file_id: uploaded.id,
      name: uploaded.name,
      size: uploaded.size,
      ext: uploaded.ext,
      ...(uploaded.contentType ? { contentType: uploaded.contentType } : {}),
      ...(meta ? { duration_ms: meta.durationMs, width: meta.width, height: meta.height } : {}),
      ...(posterId ? { poster_file_id: posterId } : {}),
    });
    return ack;
  }
  return sendFileMessage(convId, clientMsgId, kind, {
    file_id: uploaded.id,
    name: uploaded.name,
    size: uploaded.size,
    ext: uploaded.ext,
    ...(kind === 'image' && uploaded.width && uploaded.height ? { width: uploaded.width, height: uploaded.height } : {}),
    ...(uploaded.contentType ? { contentType: uploaded.contentType } : {}),
  });
}
