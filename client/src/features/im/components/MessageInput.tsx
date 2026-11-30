/**
 * 消息输入区（D03 §3.1；D26-O7 全量 antd 换装）：
 * - Enter 发送 / Shift+Enter 换行（D01 §9）；IME 组合窗防误发（useImeGuard 原样保留）
 * - textarea → antd Input.TextArea（autoSize；键盘/光标/选区操作经 ref 直达原生 textarea 保真）
 * - 引用回复条（INT-IM-04）：replyTo 悬浮于输入框上，可关闭（内联 Flex + token）
 * - 编辑态（INT-IM-02）：原 bubble 文本转入输入框，Enter 提交 PATCH
 * - 正在输入（INT-IM-11）：输入事件 2.5s 节流发 msg.typing（stop 不发，静默；群聊默认关，OQ-B03）
 * - @提及（INT-IM-24）：输入 @ 触发成员过滤面板（参与者取自已加载消息的去重发送者）
 * - 草稿存 feature store（500ms 防抖 PATCH state 多端同步，INT-IM-10）
 * - 禁言态 → antd Alert；工具条 → Button(text/icon)+Tooltip；@/斜杠面板自绘内联（键盘导航保真）
 * - 表情面板 Popover 化（2026-11-29）：锚定 Smile 按钮上方弹出（placement=topLeft），
 *   点外部自动关闭（trigger=click），表情包点击即发送且发送后关闭；Emoji 插入保持
 *   面板打开支持连续插入（Esc/Smile 关闭）
 * - 普通模式附件待发区（2026-11-30 待发区改造，FileSendPreview Modal 退役）：
 *   选文件（多选）/拖入/粘贴截图 → chip 待发区零上传只呈现，可逐个删除、可追加；
 *   点发送 → 文本先发（乐观上屏）→ 附件逐条上传+发送（chip 进度条，失败标红可重试）
 */

import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { Alert, Flex, Input, Popover, Tooltip, Typography, message, theme } from 'antd';
import type { InputRef } from 'antd';
import { AtSign, Bot, Mic, Paperclip, Smile, Square, Trash2, X } from 'lucide-react';
import {
  MAX_ATTACHMENTS,
  MAX_FILE_MB,
  pathsToFiles,
  pickAttachmentPaths,
  savePastedImage,
  statAttachments,
} from '../../../shared/attachments';
import { AttachmentStrip, type StripItem } from '../../../shared/attachments/components';
import { useFileDrop, useImagePaste } from '../../../shared/attachments/hooks';
import type { AttachmentPayload } from '../../agent/bridge/types';
import { ApiError, errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { useImeGuard } from '../../../shared/hooks/useImeGuard';
import { sendTyping } from '../api/im';
import { sendAttachmentMessage, sendKindOf } from '../utils/sendAttachment';
import type { Message } from '../model/types';
import { EmojiPicker } from './EmojiPicker';
import type { StickerItem } from '../api/stickers';

const { Text } = Typography;

/** 语音条上限（60s；服务端 Send 同规则兜底） */
const VOICE_MAX_MS = 60_000;
/** 短于 1s 视为误触丢弃 */
const VOICE_MIN_MS = 800;

/** 录音容器后缀（Safari/WKWebView=mp4，Chrome=webm） */
function voiceExtOf(mime: string): string {
  if (mime.includes('mp4')) return 'm4a';
  if (mime.includes('ogg')) return 'ogg';
  return 'webm';
}

/** 粘贴截图文件名后缀（mime→ext；未知回落 png——截图工具绝大多数输出 png） */
function pasteExtOf(mime: string): string {
  if (mime.includes('jpeg')) return 'jpg';
  const table: Record<string, string> = {
    'image/png': 'png',
    'image/gif': 'gif',
    'image/webp': 'webp',
    'image/bmp': 'bmp',
  };
  return table[mime] ?? 'png';
}

/** 粘贴截图时间戳（yyyyMMdd-HHmmss，本地时区） */
function pasteStamp(): string {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
}

/** 普通模式附件待发区条目（File + chip 投影；strip.path=伪 id 仅供 key/删除，非本机路径） */
interface PendingFile {
  file: File;
  strip: StripItem;
}

/** 斜杠命令表（2026-11-11：/agent 进入/退出机器人对话模式；@Agent 触发已下线留作他用） */
const SLASH_COMMANDS: Array<{ cmd: string; desc: string }> = [
  { cmd: '/agent', desc: '进入与机器人对话模式（消息仅本机交 AI 处理不发送，再次执行取消）' },
];

/**
 * antd TextArea ref（结构子集）：focus 走 antd 封装，光标/选区直达底层原生
 * textarea——insertText/@回填/斜杠补全的光标操作与原生路径完全一致（保真）。
 */
interface TaRefLike {
  focus: (options?: unknown) => void;
  resizableTextArea?: { textArea: HTMLTextAreaElement | null };
}

interface MessageInputProps {
  convId: string;
  /** 正在输入上报（INT-IM-11）：群聊默认关（OQ-B03 拍板——大群 typing 广播收益低、扰动高），单聊保持 2.5s 节流 */
  typingEnabled?: boolean;
  /** 广播群普通成员等只读场景（PIM-04：仅发布者可发言） */
  disabled?: boolean;
  disabledHint?: string;
  draft: string;
  onDraftChange: (text: string) => void;
  /** 发送（text=草稿原文）。机器人模式下第二参=附件待发区（2026-11-26）；
   *  返回 false=Agent 处理失败（还原草稿与附件），void/true=已受理（清空） */
  onSend: (text: string, attachments: AttachmentPayload[]) => void | boolean | Promise<boolean | void>;
  /** 引用回复目标（null=普通发送）；发送后由父层清除 */
  replyTo: Message | null;
  onCancelReply: () => void;
  /** 编辑目标（null=普通发送）；Enter 提交 onEditSubmit 后由父层清除 */
  editing: Message | null;
  onCancelEdit: () => void;
  onEditSubmit: (text: string) => void;
  /** @提及候选（uid→名称；空则 @ 面板不出现） */
  mentionCandidates: Array<{ uid: string; name: string }>;
  /** @选择后回填（写入 mentions range 由父层随发送携带） */
  onMentionPicked?: (uid: string, name: string) => void;
  /** 语音条发送（audio_clip：父层走 upload→msg.send，气泡由 msg.new 回流） */
  onSendVoice?: (file: File, durationMs: number) => void;
  /** 表情包点击即发送（0022 sticker；不传=表情面板无「表情包」页签） */
  onPickSticker?: (item: StickerItem) => void;
  /** Agent 模式（D18 §3.1）：点亮后本条消息交给内嵌 Agent 处理（不传=不显示入口） */
  agentMode?: boolean;
  onToggleAgentMode?: () => void;
  /** 聚焦信号（2026-11-26 回复卡「追问」：递增计数触发输入框聚焦） */
  focusSignal?: number;
}

export function MessageInput({
  convId,
  typingEnabled = true,
  disabled = false,
  disabledHint,
  draft,
  onDraftChange,
  onSend,
  replyTo,
  onCancelReply,
  editing,
  onCancelEdit,
  onEditSubmit,
  mentionCandidates,
  onMentionPicked,
  onSendVoice,
  onPickSticker,
  agentMode,
  onToggleAgentMode,
  focusSignal,
}: MessageInputProps) {
  const { token } = theme.useToken();
  const [sending, setSending] = useState(false);
  const [emojiOpen, setEmojiOpen] = useState(false);
  /** 录音态（recorder 引用经 ref 持有，state 仅驱动 UI） */
  const [recording, setRecording] = useState(false);
  const [voiceSec, setVoiceSec] = useState(0);
  /** 录音失败提示（权限/不支持；3s 自清） */
  const [voiceErr, setVoiceErr] = useState('');
  const recorderRef = useRef<MediaRecorder | null>(null);
  const startedAtRef = useRef(0);
  const chunksRef = useRef<Blob[]>([]);
  const cancelFlagRef = useRef(false);
  const voiceTimerRef = useRef<number | null>(null);
  /** @面板：起始位置 + 过滤词（截到最后一个 @ 之后的片段） */
  const [mention, setMention] = useState<{ start: number; query: string } | null>(null);
  const [mentionIdx, setMentionIdx] = useState(0);
  /** 斜杠命令面板（2026-11-11：/ 开头且未断词时开启） */
  const [slashOpen, setSlashOpen] = useState(false);
  const taRef = useRef<TaRefLike>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const lastTypingAt = useRef(0);
  /** 机器人模式附件待发区（2026-11-26：回形针/粘贴两入口；仅 agentMode 使用与显示） */
  const [agentAtts, setAgentAtts] = useState<StripItem[]>([]);
  const addAgentPaths = async (paths: string[]) => {
    const fresh = paths.filter((x) => !agentAtts.some((a) => a.path === x));
    if (fresh.length === 0) return;
    if (agentAtts.length + fresh.length > MAX_ATTACHMENTS) {
      message.warning(`附件过多（最多 ${MAX_ATTACHMENTS} 个）`);
      return;
    }
    try {
      const metas = await statAttachments(fresh);
      setAgentAtts((prev) => [...prev, ...metas]);
    } catch (e: unknown) {
      message.error(e instanceof Error ? e.message : String(e));
    }
  };
  /** 普通模式附件待发区（2026-11-30 待发区改造：三入口汇合，零上传只呈现） */
  const [pendingFiles, setPendingFiles] = useState<PendingFile[]>([]);
  const pendingSeq = useRef(0);
  /** 发送循环快照读用镜像（发送中新追加的留给下一轮） */
  const pendingRef = useRef<PendingFile[]>([]);
  pendingRef.current = pendingFiles;
  /** 批量发送中（发送循环进行期锁发送入口，chip 自带进度条反馈） */
  const [bulkSending, setBulkSending] = useState(false);
  const addPendingFiles = (list: File[]) => {
    const accepted: PendingFile[] = [];
    for (const f of list) {
      if (f.size <= 0) {
        message.warning(`「${f.name}」是空文件，已跳过`);
        continue;
      }
      if (f.size > MAX_FILE_MB << 20) {
        message.warning(`「${f.name}」超过 ${MAX_FILE_MB}MB 上限，未添加`);
        continue;
      }
      if (pendingRef.current.length + accepted.length >= MAX_ATTACHMENTS) {
        message.warning(`附件过多（最多 ${MAX_ATTACHMENTS} 个）`);
        break;
      }
      const kind = sendKindOf(f) === 'image' ? 'image' : 'file';
      accepted.push({
        file: f,
        strip: {
          path: `local-${++pendingSeq.current}`, // 伪 id：chip key/删除标识，非本机路径
          name: f.name,
          size: f.size,
          kind,
          ...(kind === 'image' ? { previewUrl: URL.createObjectURL(f) } : {}),
        },
      });
    }
    if (accepted.length > 0) setPendingFiles((prev) => [...prev, ...accepted]);
  };
  /** 删除待发附件（含 objectURL 释放；失败/待发态均可删） */
  const removePending = (key: string) => {
    setPendingFiles((prev) => {
      const hit = prev.find((p) => p.strip.path === key);
      if (hit?.strip.previewUrl) URL.revokeObjectURL(hit.strip.previewUrl);
      return prev.filter((p) => p.strip.path !== key);
    });
  };
  /** chip 状态补丁（发送循环驱动进度/失败态） */
  const patchPending = (key: string, patch: Partial<StripItem>) => {
    setPendingFiles((prev) =>
      prev.map((p) => (p.strip.path === key ? { ...p, strip: { ...p.strip, ...patch } } : p)),
    );
  };
  // 粘贴图片（两模式分流）：agent=落盘路径引用（agent_paste_image，零痕迹链路）；
  // 普通=截图进待发区（友好命名，mime 定扩展名）——2026-11-30 聊天页发截图入口
  useImagePaste(true, (file) => {
    if (agentMode) {
      void file
        .arrayBuffer()
        .then((buf) => savePastedImage(new Uint8Array(buf)))
        .then((path) => addAgentPaths([path]))
        .catch((e: unknown) => message.error(e instanceof Error ? e.message : String(e)));
      return;
    }
    addPendingFiles([new File([file], `截图-${pasteStamp()}.${pasteExtOf(file.type)}`, { type: file.type || 'image/png' })]);
  });
  // 桌面端整窗拖拽（2026-11-27 补齐回形针 tooltip 许诺的「拖入」）：agentMode
  // 附件走路径引用（statAttachments 校验，与点击/粘贴同径）；普通模式全量入
  // 待发区（2026-11-30 起，原「取首个进弹层」随 FileSendPreview 退役）
  const dragOver = useFileDrop(true, (paths) => {
    if (agentMode) {
      void addAgentPaths(paths);
      return;
    }
    void pathsToFiles(paths)
      .then((files) => addPendingFiles(files))
      .catch((e: unknown) => message.error(e instanceof Error ? e.message : String(e)));
  });
  // 会话切换/卸载：清待发区并释放预览 objectURL（跨会话残留会发错会话）
  useEffect(() => {
    return () => {
      for (const p of pendingRef.current) {
        if (p.strip.previewUrl) URL.revokeObjectURL(p.strip.previewUrl);
      }
    };
  }, [convId]);
  // 回复卡「追问」：外部信号触发聚焦（徽标已由 ChatPage 置 agentMode）
  useEffect(() => {
    if (focusSignal) focusTa();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focusSignal]);

  /** 底层原生 textarea（光标/选区操作直达；antd 封装下同样持有 selectionStart 等） */
  const taEl = () => taRef.current?.resizableTextArea?.textArea ?? null;
  const focusTa = () => taRef.current?.focus();

  // 编辑态：原文本转入输入框（离开编辑态不动草稿）
  useEffect(() => {
    if (editing && 'text' in editing.body) {
      onDraftChange(editing.body.text);
      focusTa();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editing?.msgId]);

  const mentionList = useMemo(() => {
    if (!mention) return [];
    const q = mention.query.toLowerCase();
    const members = mentionCandidates
      .filter((c) => c.name.toLowerCase().includes(q) || c.uid.includes(q))
      .slice(0, 6);
    return members;
  }, [mention, mentionCandidates]);

  /** 批量发送待发附件：串行逐条（上传→msg.send，seq 顺序稳定），chip 进度反馈；
   *  单条失败标红留区（其余继续），末尾汇总提示——再次点发送即只重试残留失败项 */
  const sendPendingAll = async () => {
    const queue = pendingRef.current;
    setBulkSending(true);
    let lastErr: unknown = null;
    try {
      for (const p of queue) {
        const key = p.strip.path;
        patchPending(key, { uploading: true, progress: 0, failed: false });
        try {
          await sendAttachmentMessage(convId, p.file, (pct) => patchPending(key, { progress: pct }));
          removePending(key); // 成功即出区（含 objectURL 释放）
        } catch (e) {
          lastErr = e;
          patchPending(key, { uploading: false, failed: true });
        }
      }
    } finally {
      setBulkSending(false);
    }
    if (lastErr) {
      const trace = lastErr instanceof ApiError && lastErr.traceId ? `（trace: ${lastErr.traceId}）` : '';
      message.error(`${errText(lastErr, '发送失败，请重试')}${trace}`, 5);
    }
  };

  const doSend = () => {
    if (editing) {
      const text = draft.trim();
      if (text) onEditSubmit(text);
      return;
    }
    const text = draft.trim();
    if ((!text && agentAtts.length === 0) || disabled || sending) return;
    if (agentMode) {
      const atts: AttachmentPayload[] = agentAtts.map(({ path, name, size, kind }) => ({ path, name, size, kind }));
      const result = onSend(text, atts);
      const restore = () => {
        setAgentAtts(atts); // Agent 失败还原附件待发区（草稿在 store 未动，无需还原）
      };
      if (result && typeof (result as Promise<boolean>).then === 'function') {
        void (result as Promise<boolean | void>).then(
          (sent) => {
            if (sent === false) {
              restore();
              return;
            }
            onDraftChange('');
            setAgentAtts([]);
            setMention(null);
          },
          () => restore(),
        );
      } else if (result === false) {
        restore();
        return;
      } else {
        onDraftChange(''); // 清空草稿（发送成功或手动清空同步空串，INT-IM-10）
        setAgentAtts([]);
        setMention(null);
      }
      setSending(true);
      setTimeout(() => setSending(false), 300); // 乐观更新即时上屏，此处仅做按钮态节流
      return;
    }
    // 普通模式（2026-11-30 待发区改造）：文本先发（乐观上屏不变），附件随后
    // 批量上传+逐条发送；批量进行中 bulkSending 锁重入，失败项残留可再点重试
    if ((!text && pendingFiles.length === 0) || bulkSending) return;
    if (text) onSend(text, []);
    onDraftChange(''); // 清空草稿（发送成功或手动清空同步空串，INT-IM-10）
    setMention(null);
    if (pendingFiles.length > 0) void sendPendingAll();
    setSending(true);
    setTimeout(() => setSending(false), 300); // 乐观更新即时上屏，此处仅做按钮态节流
  };

  /** typing 节流 2.5s（INT-IM-11；stop 不发）；群聊 typingEnabled=false 不上报（OQ-B03） */
  const maybeTyping = () => {
    if (!typingEnabled) return;
    const now = Date.now();
    if (now - lastTypingAt.current >= 2500) {
      lastTypingAt.current = now;
      sendTyping(convId);
    }
  };

  // ── 语音条（audio_clip）：点击 Mic 开始 → 工具条切录音条 → 完成/取消/60s 自动停 ──

  const stopVoice = (cancel: boolean) => {
    cancelFlagRef.current = cancel;
    recorderRef.current?.stop(); // 收尾（取流释放/上抛）在 onstop
  };

  const clearVoiceTimer = () => {
    if (voiceTimerRef.current !== null) {
      clearInterval(voiceTimerRef.current);
      voiceTimerRef.current = null;
    }
  };

  const startVoice = async () => {
    if (recording) return;
    if (!navigator.mediaDevices?.getUserMedia || typeof MediaRecorder === 'undefined') {
      setVoiceErr('当前环境不支持录音');
      return;
    }
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      const recorder = new MediaRecorder(stream);
      chunksRef.current = [];
      cancelFlagRef.current = false;
      recorder.ondataavailable = (e) => {
        if (e.data.size > 0) chunksRef.current.push(e.data);
      };
      startedAtRef.current = Date.now();
      recorder.onstop = () => {
        stream.getTracks().forEach((t) => t.stop());
        clearVoiceTimer();
        setRecording(false);
        setVoiceSec(0);
        const canceled = cancelFlagRef.current;
        const duration = Date.now() - startedAtRef.current;
        recorderRef.current = null;
        if (canceled || duration < VOICE_MIN_MS || chunksRef.current.length === 0) return;
        const blob = new Blob(chunksRef.current, { type: recorder.mimeType || 'audio/webm' });
        const ext = voiceExtOf(recorder.mimeType || 'audio/webm');
        onSendVoice?.(new File([blob], `voice-${startedAtRef.current}.${ext}`, { type: blob.type }), duration);
      };
      recorder.start();
      recorderRef.current = recorder;
      setRecording(true);
      setVoiceSec(0);
      voiceTimerRef.current = window.setInterval(() => {
        const elapsed = Date.now() - startedAtRef.current;
        setVoiceSec(Math.floor(elapsed / 1000));
        if (elapsed >= VOICE_MAX_MS) stopVoice(false);
      }, 250);
    } catch {
      setVoiceErr('无法访问麦克风（请检查系统权限）');
    }
  };

  // 卸载兜底：录音中离开页面释放麦克风与定时器
  useEffect(
    () => () => {
      if (recorderRef.current?.state === 'recording') {
        cancelFlagRef.current = true;
        recorderRef.current.stop();
      }
      clearVoiceTimer();
    },
    [],
  );

  // 录音失败提示 3s 自清
  useEffect(() => {
    if (!voiceErr) return;
    const t = setTimeout(() => setVoiceErr(''), 3000);
    return () => clearTimeout(t);
  }, [voiceErr]);

  /** @面板探测（INT-IM-24；全角＠归一）。输入与工具条插入共用——此前仅
   * textarea onChange 触发，@按钮直插 draft 不弹面板（2026-11-10 真机反馈） */
  const detectMention = (v: string, cursor: number) => {
    const before = v.slice(0, cursor).replaceAll('＠', '@');
    const at = before.lastIndexOf('@');
    if (at >= 0 && (at === 0 || /\s/.test(before[at - 1] ?? ' '))) {
      const query = before.slice(at + 1);
      if (!query.includes(' ') && query.length <= 12) {
        setMention({ start: at, query });
        setMentionIdx(0);
        return;
      }
    }
    setMention(null);
  };

  const insertText = (insert: string) => {
    const ta = taEl();
    const start = ta?.selectionStart ?? draft.length;
    const end = ta?.selectionEnd ?? draft.length;
    const next = draft.slice(0, start) + insert + draft.slice(end);
    onDraftChange(next);
    if (insert.includes('@')) detectMention(next, start + insert.length); // 工具条插入同触发面板
    requestAnimationFrame(() => {
      if (ta) {
        ta.selectionStart = ta.selectionEnd = start + insert.length;
        ta.focus();
      }
    });
  };

  const onChange = (v: string) => {
    // /agent 命令补全（空格即执行）：切换 Agent 模式（再执行=取消）并吃掉命令词
    const cmd = v.match(/^\/agent([\s　]|$)/);
    if (cmd) {
      onToggleAgentMode?.();
      const rest = v.slice(cmd[0].length);
      onDraftChange(rest);
      requestAnimationFrame(() => {
        const ta = taEl();
        if (ta) {
          ta.selectionStart = ta.selectionEnd = rest.length;
          ta.focus();
        }
      });
      return;
    }
    onDraftChange(v);
    maybeTyping();
    const pos = taEl()?.selectionStart ?? v.length;
    detectMention(v, pos);
    setSlashOpen(/^\/[a-z]*$/i.test(v));
  };

  /** 斜杠命令命中列表（输入 / 即出提示面板） */
  const slashMatches = useMemo(
    () => (slashOpen ? SLASH_COMMANDS.filter((c) => c.cmd.startsWith(draft.toLowerCase())) : []),
    [slashOpen, draft],
  );

  /** 执行命令（面板点击/Enter）：/agent=切换模式+清草稿 */
  const execSlash = (cmd: string) => {
    if (cmd === '/agent') onToggleAgentMode?.();
    onDraftChange('');
    setSlashOpen(false);
    requestAnimationFrame(() => focusTa());
  };

  const pickMention = (uid: string, name: string) => {
    if (mention) {
      const pos = taEl()?.selectionStart ?? draft.length;
      const before = draft.slice(0, pos);
      const after = draft.slice(pos);
      const replaced = `${before.slice(0, mention.start)}@${name} ${after}`;
      onDraftChange(replaced);
      onMentionPicked?.(uid, name);
      setMention(null);
      requestAnimationFrame(() => {
        const ta = taEl();
        if (ta) {
          const caret = mention.start + name.length + 2;
          ta.selectionStart = ta.selectionEnd = caret;
          ta.focus();
        }
      });
    }
  };

  const { imeEnterDecision, imeCompositionProps } = useImeGuard();
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    // @面板导航：↑↓（Enter/Esc 归入下方统一处理；D03 §3.2 富文本输入框）
    if (mention && mentionList.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setMentionIdx((i) => (i + 1) % mentionList.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setMentionIdx((i) => (i - 1 + mentionList.length) % mentionList.length);
        return;
      }
    }
    // Enter 三态（useImeGuard v3）：ime=组合中交给输入法；swallow=确认键余波，吞掉不换行；
    // send=按面板优先级执行（@选中 > 斜杠执行 > 发送）
    if (e.key === 'Enter' && !e.shiftKey) {
      const d = imeEnterDecision(e.nativeEvent);
      if (d === 'swallow') {
        e.preventDefault();
        return;
      }
      if (d === 'send') {
        e.preventDefault();
        if (mention && mentionList.length > 0) {
          const it = mentionList[mentionIdx];
          pickMention(it.uid, it.name);
          return;
        }
        if (slashMatches.length > 0) {
          execSlash(slashMatches[0].cmd);
          return;
        }
        doSend();
      }
      return;
    }
    if (e.key === 'Escape') {
      // 面板逐个关（@优先），全关后 Esc 才取消编辑
      if (mention && mentionList.length > 0) {
        setMention(null);
        return;
      }
      if (emojiOpen) setEmojiOpen(false);
      if (slashMatches.length > 0) setSlashOpen(false);
      if (editing) onCancelEdit();
    }
  };

  /** 面板浮层公共内联样式（锚定输入区容器 absolute；原自研面板类退役） */
  const panelStyle: React.CSSProperties = {
    position: 'absolute',
    bottom: '100%',
    left: 12,
    zIndex: 20,
    minWidth: 220,
    background: token.colorBgContainer,
    border: `1px solid ${token.colorBorderSecondary}`,
    borderRadius: token.borderRadius,
    boxShadow: token.boxShadowSecondary,
    overflow: 'hidden',
  };

  if (disabled) {
    return (
      <div style={{ flexShrink: 0, borderTop: `1px solid ${token.colorBorderSecondary}`, padding: '8px 12px' }}>
        <Alert type="info" showIcon message={disabledHint ?? '该会话仅发布者可发言'} />
      </div>
    );
  }

  return (
    <div
      style={{
        position: 'relative', // @提及/表情/斜杠面板 absolute 锚定基准（缺失则漂到窗口左上，2026-11-10 真机）
        flexShrink: 0,
        borderTop: `1px solid ${dragOver ? token.colorPrimary : agentMode ? `color-mix(in srgb, ${token.colorPrimary} 45%, transparent)` : token.colorBorderSecondary}`,
        padding: '8px 12px 12px',
        display: 'flex',
        flexDirection: 'column',
        gap: 4,
        background: agentMode ? `color-mix(in srgb, ${token.colorPrimary} 6%, transparent)` : undefined,
        outline: dragOver ? `1px dashed ${token.colorPrimary}` : undefined,
        outlineOffset: -2,
        borderRadius: 4,
      }}
    >
      {agentMode && agentAtts.length > 0 ? (
        <AttachmentStrip items={agentAtts} onRemove={(p) => setAgentAtts((prev) => prev.filter((x) => x.path !== p))} />
      ) : null}
      {/* 普通模式附件待发区（2026-11-30：零上传只呈现，可删可追加；发送循环驱动进度/失败态） */}
      {!agentMode && pendingFiles.length > 0 ? (
        <AttachmentStrip items={pendingFiles.map((p) => p.strip)} onRemove={removePending} />
      ) : null}
      {/* 引用回复条 / 编辑条（互斥；编辑优先） */}
      {editing ? (
        <Flex
          align="center"
          gap={8}
          style={{
            padding: '4px 8px',
            background: token.colorFillQuaternary,
            borderLeft: `3px solid ${token.colorWarning}`,
            borderRadius: 4,
            fontSize: 12,
          }}
        >
          <span style={{ color: token.colorWarning, fontWeight: 500, flexShrink: 0 }}>编辑消息</span>
          <Button variant="text" size="small" title="取消编辑 (Esc)" style={{ padding: 2, height: 'auto', color: token.colorTextQuaternary }} onClick={onCancelEdit}>
            <X size={13} />
          </Button>
        </Flex>
      ) : replyTo ? (
        <Flex
          align="center"
          gap={8}
          style={{
            padding: '4px 8px',
            background: token.colorFillQuaternary,
            borderLeft: `3px solid ${token.colorPrimary}`,
            borderRadius: 4,
            fontSize: 12,
          }}
        >
          <span style={{ color: token.colorPrimary, fontWeight: 500, flexShrink: 0 }}>回复 {replyTo.senderName}</span>
          <span style={{ color: token.colorTextSecondary, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', flex: 1 }}>
            {replyTo.ext?.reply_digest ? '' : 'text' in replyTo.body ? replyTo.body.text.slice(0, 60) : ''}
          </span>
          <Button variant="text" size="small" title="取消回复" style={{ padding: 2, height: 'auto', color: token.colorTextQuaternary }} onClick={onCancelReply}>
            <X size={13} />
          </Button>
        </Flex>
      ) : null}

      <Flex gap={4} align="center">
        {onToggleAgentMode ? (
          <Tooltip title={agentMode ? 'Agent 模式已开启（点击关闭）' : 'Agent 模式：消息仅本机交 AI 处理，不发送到会话'}>
            <Button
              variant="text"
              size="small"
              data-testid="agent-mode-btn"
              style={{
                width: 28,
                height: 28,
                padding: 0,
                display: 'inline-flex',
                alignItems: 'center',
                justifyContent: 'center',
                color: agentMode ? token.colorPrimary : token.colorTextSecondary,
                background: agentMode ? 'var(--bbc-primary-light)' : 'transparent',
              }}
              onClick={() => onToggleAgentMode()}
            >
              <Bot size={17} />
            </Button>
          </Tooltip>
        ) : null}
        <Popover
          trigger="click"
          placement="topLeft"
          arrow={false}
          open={emojiOpen}
          onOpenChange={setEmojiOpen}
          destroyTooltipOnHide
          styles={{ body: { padding: 6 } }}
          content={
            <EmojiPicker
              onPick={(e) => insertText(e)}
              onPickSticker={(item) => {
                onPickSticker?.(item); // 表情包点击即发送（0022）
                setEmojiOpen(false); // 发送即关面板
              }}
            />
          }
        >
          <Tooltip title="表情">
            <Button
              variant="text"
              size="small"
              style={{ width: 28, height: 28, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', color: token.colorTextSecondary }}
            >
              <Smile size={17} />
            </Button>
          </Tooltip>
        </Popover>
        <Tooltip title="提及 @（输入 @ 也触发）">
          <Button
            variant="text"
            size="small"
            style={{ width: 28, height: 28, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', color: token.colorTextSecondary }}
            onClick={() => insertText('@')}
          >
            <AtSign size={17} />
          </Button>
        </Tooltip>
        <Tooltip title={agentMode ? '附加文件给 Agent（也可拖入/粘贴）' : '发送文件/图片（可多选，也可拖入窗口/粘贴截图）'}>
          <Button
            variant="text"
            size="small"
            data-testid="attach-btn"
            style={{ width: 28, height: 28, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', color: agentMode ? token.colorPrimary : token.colorTextSecondary }}
            onClick={() => {
              if (agentMode) {
                void pickAttachmentPaths().then((paths) => {
                  if (paths.length > 0) void addAgentPaths(paths);
                });
                return;
              }
              fileInputRef.current?.click();
            }}
          >
            <Paperclip size={17} />
          </Button>
        </Tooltip>
        {/* 附件选择（D06）：多选直入待发区（2026-11-30 起不再弹预览层）；value 置空允许重选同一文件 */}
        <input
          ref={fileInputRef}
          type="file"
          multiple
          style={{ display: 'none' }}
          data-testid="attach-input"
          accept="*/*"
          onChange={(e) => {
            const files = Array.from(e.target.files ?? []);
            e.target.value = '';
            if (files.length > 0) addPendingFiles(files);
          }}
        />
        {/* 语音入口机器人模式下隐藏（2026-11-27）：录音会走 sendVoiceFlow 直接发进
            会话（对其他人可见），违背机器人模式「消息仅本机零痕迹」不变量——
            文件/粘贴/拖拽三附件入口均已分流，语音暂无「给 Agent」通道故整入口收起 */}
        {!agentMode && (
          <Tooltip title="语音（最长 60 秒）">
            <Button
              variant="text"
              size="small"
              data-testid="voice-btn"
              style={{ width: 28, height: 28, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', color: token.colorTextSecondary }}
              onClick={() => void startVoice()}
            >
              <Mic size={17} />
            </Button>
          </Tooltip>
        )}
        {/* 机器人模式徽标（行末右上角；margin-left:auto 只推自己，操作按钮保持原位） */}
        {agentMode ? (
          <Button
            size="small"
            data-testid="agent-mode-badge"
            title="机器人对话模式：消息仅本机交 AI 处理不发送到会话，点击退出"
            style={{
              marginInlineStart: 'auto',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 4,
              fontSize: 11,
              padding: '2px 8px',
              height: 'auto',
              borderRadius: 999,
              color: token.colorPrimary,
              background: `color-mix(in srgb, ${token.colorPrimary} 10%, transparent)`,
              border: `1px solid color-mix(in srgb, ${token.colorPrimary} 35%, transparent)`,
            }}
            onClick={() => onToggleAgentMode?.()}
          >
            <Bot size={12} />
            机器人对话模式
          </Button>
        ) : null}
      </Flex>

      {/* 录音条（语音进行中替代输入提示；完成=上抛发送，取消/超短丢弃） */}
      {recording ? (
        <Flex
          align="center"
          gap={8}
          data-testid="voice-bar"
          style={{
            padding: '6px 10px',
            background: token.colorFillQuaternary,
            border: `1px solid ${token.colorBorderSecondary}`,
            borderRadius: token.borderRadius,
            fontSize: 13,
          }}
        >
          <span style={{ width: 8, height: 8, borderRadius: '50%', background: token.colorError }} />
          <span style={{ flex: 1, fontVariantNumeric: 'tabular-nums', color: token.colorTextSecondary }}>
            录音中 {Math.floor(voiceSec / 60)}:{String(voiceSec % 60).padStart(2, '0')} / 1:00
          </span>
          <Button variant="text" size="small" title="取消（丢弃）" style={{ color: token.colorTextSecondary }} icon={<Trash2 size={14} />} onClick={() => stopVoice(true)} />
          <Button
            variant="primary"
            size="small"
            title="完成并发送"
            data-testid="voice-send"
            style={{ width: 24, height: 24, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center' }}
            icon={<Square size={12} fill="currentColor" />}
            onClick={() => stopVoice(false)}
          />
        </Flex>
      ) : null}
      {voiceErr ? (
        <Alert type="error" message={voiceErr} style={{ fontSize: 12 }} />
      ) : null}

      {mention && mentionList.length > 0 ? (
        <div style={panelStyle}>
          {mentionList.map((c, i) => (
            <button
              key={c.uid}
              type="button"
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 8,
                width: '100%',
                padding: '6px 10px',
                border: 'none',
                background: i === mentionIdx ? token.colorFillTertiary : 'transparent',
                cursor: 'pointer',
                fontSize: 13,
              }}
              onMouseEnter={() => setMentionIdx(i)}
              onClick={() => pickMention(c.uid, c.name)}
            >
              <span style={{ color: token.colorText }}>{c.name}</span>
              <span style={{ color: token.colorTextQuaternary, fontSize: 12 }}>{c.uid}</span>
            </button>
          ))}
        </div>
      ) : null}

      {/* 斜杠命令面板（2026-11-11：/ 提示；Enter/点击执行） */}
      {slashMatches.length > 0 ? (
        <div style={panelStyle} data-testid="slash-panel">
          {slashMatches.map((c) => (
            <button
              key={c.cmd}
              type="button"
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 8,
                width: '100%',
                padding: '6px 10px',
                border: 'none',
                background: 'transparent',
                cursor: 'pointer',
                fontSize: 13,
              }}
              onClick={() => execSlash(c.cmd)}
            >
              <span style={{ color: token.colorText, display: 'inline-flex', alignItems: 'center' }}>
                <Bot size={12} style={{ marginRight: 4, verticalAlign: -1 }} />
                {c.cmd}
              </span>
              <span style={{ color: token.colorTextQuaternary, fontSize: 12 }}>
                {agentMode ? '当前已在机器人模式，执行=退出' : c.desc}
              </span>
            </button>
          ))}
        </div>
      ) : null}

      <Input.TextArea
        ref={taRef as React.Ref<InputRef>}
        data-testid="chat-input-textarea"
        autoSize={{ minRows: 3, maxRows: 10 }}
        placeholder={editing ? '编辑消息…（Esc 取消）' : `写入 ${convId} …`}
        value={draft}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
        {...imeCompositionProps}
      />
      <Flex justify="space-between" align="center" gap={8}>
        <Text type="secondary" style={{ fontSize: 12 }}>
          {editing ? 'Enter 保存编辑，Esc 取消' : 'Enter 发送，Shift + Enter 换行'}
        </Text>
        {/* 禁用=无可发内容（文字与待发附件皆空）或发送进行中（含附件批量上传） */}
        <Button
          onClick={doSend}
          disabled={(!draft.trim() && (agentMode ? agentAtts.length === 0 : pendingFiles.length === 0)) || sending || bulkSending}
        >
          {editing ? '保存' : bulkSending ? '发送中…' : '发送'}
        </Button>
      </Flex>
    </div>
  );
}
