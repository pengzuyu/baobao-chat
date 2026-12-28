/**
 * 消息输入区（D03 §3.1；D26-O7 全量 antd 换装）：
 * - Enter 发送 / Shift+Enter 换行（D01 §9）；IME 组合窗防误发（useImeGuard 原样保留）
 * - 两模式统一富文本混排编辑器（2026-11-30 拍板「输入框是什么样，发出去的气泡就是
 *   什么样」；2026-12-01 追拍「机器人对话模式图文混排与普通对话保持一致」——同一
 *   contenteditable 内核+同款卡片，差别只在发送链路）：普通模式文字与内联小图/文件
 *   卡片合成一条 segs 消息（useRichEditor + RichContent 同款组件），点发送即收集
 *   计划交 store 乐观上屏（转圈+上传进度在气泡上），输入框立即清空可继续下一条；
 *   机器人模式附件保持零痕迹——路径引用（选择/拖拽 stat、粘贴落盘）随提问交本机
 *   Agent 不上传，本机提问气泡以携带 path 的 segs 同款混排渲染（RichContent）。
 *   粘贴文件任意类型都收（2026-12-03）；拖入/对话框选择的文件带来源路径，上传成功
 *   登记本机副本（卡片显示定位而非下载）
 * - 引用回复条（INT-IM-04）；编辑态（INT-IM-02，混排消息不可编辑——Edit 仅文本）
 * - 正在输入（INT-IM-11）；@提及（INT-IM-24，投影坐标定位）；草稿（INT-IM-10）
 * - 禁言态 → antd Alert；工具条 → Button(text/icon)+Tooltip；@/斜杠面板自绘内联
 * - 表情面板 Popover 化（2026-11-29）
 */

import { useEffect, useMemo, useRef, useState, type ClipboardEvent as ReactClipboardEvent, type KeyboardEvent } from 'react';
import { Alert, Flex, Popover, Tooltip, Typography, message, theme } from 'antd';
import { AtSign, Bot, Mic, Paperclip, Scissors, Smile, Square, Trash2, X } from 'lucide-react';
import {
  MAX_ATTACHMENTS,
  pickAttachmentPaths,
  readPathFiles,
  savePastedFile,
  savePastedImage,
  statAttachments,
} from '../../../shared/attachments';
import { useFileDrop } from '../../../shared/attachments/hooks';
import type { AttachmentPayload } from '../../agent/bridge/types';
import { Button } from '../../../shared/ui/Button';
import { useImeGuard } from '../../../shared/hooks/useImeGuard';
import { sendTyping } from '../api/im';
import { downloadUrl, getDownloadTicket } from '../api/files';
import { MAX_SEND_FILE_BYTES } from '../utils/sendAttachment';
import { parseRichPasteHtml } from '../utils/richClipboard';
import { isTauriHost } from '../utils/fileDownload';
import { SHOT_IMAGE_EVENT, displayShotHotkey, getShotHotkey, shotImageName, startScreenshot, type ShotImagePayload } from '../utils/screenshot';
import type { ContentSeg, Message, RichSendPlan } from '../model/types';
import { useRichEditor } from './useRichEditor';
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

/** 粘贴图片命名：截图类（WebKit 统一叫 image.png）用「截图-时间戳」；从 Finder 拷贝的图片
 *  文件保留原名（2026-12-03，此前一律改名截图-*，原文件名丢失） */
function pastedImageName(f: File): string {
  const n = f.name?.trim() ?? '';
  if (n && !/^image\.\w+$/i.test(n)) return n;
  return `截图-${pasteStamp()}.${pasteExtOf(f.type)}`;
}

/** 粘贴截图时间戳（yyyyMMdd-HHmmss，本地时区） */
function pasteStamp(): string {
  const d = new Date();
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
}

/** 斜杠命令表（2026-11-11：/agent 进入/退出机器人对话模式；@Agent 触发已下线留作他用） */
const SLASH_COMMANDS: Array<{ cmd: string; desc: string }> = [
  { cmd: '/agent', desc: '进入与机器人对话模式（消息仅本机交 AI 处理不发送，再次执行取消）' },
];

interface MessageInputProps {
  convId: string;
  /** 正在输入上报（INT-IM-11）：群聊默认关（OQ-B03 拍板——大群 typing 广播收益低、扰动高），单聊保持 2.5s 节流 */
  typingEnabled?: boolean;
  /** 广播群普通成员等只读场景（PIM-04：仅发布者可发言） */
  disabled?: boolean;
  disabledHint?: string;
  draft: string;
  onDraftChange: (text: string) => void;
  /** 机器人模式发送（text=投影文字；attachments=本机路径引用零痕迹随提问交 Agent；
   *  segs=携带 path 的内容段仅落本机提问气泡，与普通气泡同款混排渲染）。
   *  返回 false=Agent 处理失败（编辑器内容保留供重发），void/true=已受理 */
  onSend: (text: string, attachments: AttachmentPayload[], segs?: ContentSeg[]) => void | boolean | Promise<boolean | void>;
  /** 普通模式混排发送（2026-12-01「气泡先行」）：计划交 store 上屏乐观气泡并编排
   *  上传/发送；返回 false=拒收（如 @全体被群策略拦）——输入框保留内容不清空 */
  onSendRich: (plan: RichSendPlan) => boolean;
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
  /** 本会话 Agent 回合进行中（2026-12-02 IM 停止入口——此前唯一入口=工作台）：与
   *  agentMode 无关——回合在工作台发起、用户切回聊天页时同样可停；不传=不出停止键 */
  agentCanStop?: boolean;
  onStopAgent?: () => void;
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
  onSendRich,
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
  agentCanStop = false,
  onStopAgent,
  focusSignal,
}: MessageInputProps) {
  const { token } = theme.useToken();
  const [sending, setSending] = useState(false);
  /** 输入框容器聚焦态（混排改造：边框高亮由容器承载，textarea 无边框） */
  const [boxFocused, setBoxFocused] = useState(false);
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
  /** 截图钮 tooltip 显示的当前键位（挂载时读一次；设置页改键后回到本页重挂即刷新） */
  const [shotHotkey, setShotHotkey] = useState('');
  useEffect(() => {
    void getShotHotkey().then(setShotHotkey);
  }, []);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const lastTypingAt = useRef(0);
  /** 混排编辑器（两模式同款，2026-12-01 追拍「机器人对话模式图文混排与普通对话
   *  保持一致」）：普通模式附件=内存 File 发送时上传；机器人模式附件=本机路径
   *  引用零痕迹（insertPath，选择/拖拽 stat、粘贴落盘），发送不经上传 */
  const rich = useRichEditor();
  /** 机器人模式路径附件入编辑器：去重（同路径不重复插）→ stat 取元数据 → 路径卡片 */
  const addAgentPaths = async (paths: string[]) => {
    const known = new Set(rich.attsList().map((a) => a.path).filter(Boolean));
    const fresh = paths.filter((x) => !known.has(x));
    if (fresh.length === 0) return;
    if (rich.attsList().length + fresh.length > MAX_ATTACHMENTS) {
      message.warning(`附件过多（最多 ${MAX_ATTACHMENTS} 个）`);
      return;
    }
    try {
      const metas = await statAttachments(fresh);
      for (const m of metas) {
        if (m.size <= 0) {
          message.warning(`「${m.name}」是空文件，已跳过`);
          continue;
        }
        rich.insertPath(m);
      }
      onRichInput();
    } catch (e: unknown) {
      message.error(e instanceof Error ? e.message : String(e));
    }
  };
  /** paths=与 list 逐项对应的来源本机路径（拖入/对话框选择才有）——上传成功后登记
   *  本机副本，气泡文件卡显示定位而非下载；剪贴板粘贴没有路径 */
  const insertRichFiles = (list: File[], paths?: Array<string | undefined>) => {
    list.forEach((f, i) => {
      if (f.size <= 0) {
        message.warning(`「${f.name}」是空文件，已跳过`);
        return;
      }
      if (f.size > MAX_SEND_FILE_BYTES) {
        message.warning(`「${f.name}」超过 3GB 上限，未添加`);
        return;
      }
      if (rich.attsList().length >= MAX_ATTACHMENTS) {
        message.warning(`附件过多（最多 ${MAX_ATTACHMENTS} 个）`);
        return;
      }
      rich.insertFile(f, f.type.startsWith('image/') ? 'img' : 'file', paths?.[i]);
    });
    onRichInput();
  };
  // 粘贴统一走编辑器自身 onPaste（两模式同款入口；机器人模式图片分支落盘转路径引用，
  // 见 onRichPaste）——document 级粘贴监听（shared usePastedFiles）随 textarea 退役
  // 桌面端整窗拖拽（2026-11-27）：机器人模式附件转路径引用卡片；普通模式全量插入
  // 编辑器（光标处/末尾，混排节点）——原「取首个进弹层」随 FileSendPreview 退役
  const dragOver = useFileDrop(true, (paths) => {
    if (agentMode) {
      void addAgentPaths(paths);
      return;
    }
    void readPathFiles(paths)
      .then((list) => insertRichFiles(list.map((x) => x.file), list.map((x) => x.path)))
      .catch((e: unknown) => message.error(e instanceof Error ? e.message : String(e)));
  });
  // 会话切换/卸载：清混排编辑器（含附件节点 root 卸载与 objectURL 释放）
  useEffect(() => {
    return () => rich.clear();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [convId]);
  // 回复卡「追问」：外部信号触发聚焦（徽标已由 ChatPage 置 agentMode）
  useEffect(() => {
    if (focusSignal) focusTa();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focusSignal]);

  // 截图成品（2026-12-09）：覆盖窗双击完成 → 壳 shot://done（只带路径）→ utils/screenshot
  // 广播本事件。当前挂载的输入框（即当前会话）直接插卡并 preventDefault 标记已消费；
  // 机器人模式与粘贴同口径——路径引用（零痕迹）；普通模式读文件成内存 File 发送时上传，
  // 带 localPath 登记本机副本。禁用态（只读/多选）不消费，留在剪贴板
  useEffect(() => {
    const onShot = (e: Event) => {
      if (disabled) return;
      const p = (e as CustomEvent<ShotImagePayload>).detail;
      e.preventDefault();
      const name = shotImageName();
      if (agentMode) {
        void statAttachments([p.path])
          .then((metas) => {
            // 展示名用「截图-时间戳」（落盘名 shot-<ts>.png 对用户无意义）
            for (const m of metas) rich.insertPath({ ...m, name });
            onRichInput();
            focusTa();
          })
          .catch((err: unknown) => message.error(err instanceof Error ? err.message : String(err)));
        return;
      }
      void readPathFiles([p.path])
        .then((list) => {
          const f = list[0]?.file;
          if (!f) return;
          insertRichFiles([new File([f], name, { type: 'image/png' })], [p.path]);
          focusTa();
        })
        .catch((err: unknown) => message.error(err instanceof Error ? err.message : String(err)));
    };
    window.addEventListener(SHOT_IMAGE_EVENT, onShot);
    return () => window.removeEventListener(SHOT_IMAGE_EVENT, onShot);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [agentMode, disabled]);

  /** 聚焦混排编辑器（光标落投影末尾）；preventScroll 防自动聚焦把消息列表拽到底 */
  const focusTa = () => {
    rich.focusAtEnd();
  };

  // 编辑态：原文本写入混排编辑器（离开编辑态不动草稿；两模式同款）
  useEffect(() => {
    if (editing && 'text' in editing.body) {
      onDraftChange(editing.body.text);
      rich.setPlainText(editing.body.text);
      focusTa();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editing?.msgId]);

  // 模式切换附件随模式清理（2026-12-01 统一编辑器）：两模式附件语义不同——机器人
  // =本机路径引用（零痕迹，误发普通会话=把本机文件泄进会话）；普通=内存 File（上传
  // 服务器，机器人模式无上传链路发不出）。切换即清掉不适用一侧，文字草稿保留
  useEffect(() => {
    const list = rich.attsList();
    const doomed = agentMode ? list.filter((a) => !a.path) : list.filter((a) => a.path);
    if (doomed.length === 0) return;
    for (const a of doomed) rich.removeAtt(a.key);
    message.info(`已切换到${agentMode ? '机器人对话' : '普通'}模式：${doomed.length} 个待发附件已清空（发送链路不同）`);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [agentMode]);

  // 草稿 → 混排编辑器回填：会话切换 / 编辑态回填。守卫：编辑器当前投影与草稿一致
  // 则不动（防「输入→草稿变→回填→光标重置」循环）；附件节点存在时也不动（附件
  // 不在草稿里，回填会抹掉卡片）
  useEffect(() => {
    if (!rich.edRef.current) return;
    if (Object.keys(rich.atts).length > 0) return;
    if (rich.projectionOf() === draft) return;
    rich.setPlainText(draft);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [convId, draft]);

  // 进入会话/切换机器人模式：输入框自动聚焦（2026-12-01 用户要求，免鼠标点击）。
  // 置于草稿回填之后——先恢复内容再落光标（末尾）；禁用态（禁言/多选）无输入框不抢焦点
  useEffect(() => {
    if (!disabled) focusTa();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [convId, agentMode]);

  const mentionList = useMemo(() => {
    if (!mention) return [];
    const q = mention.query.toLowerCase();
    const members = mentionCandidates
      .filter((c) => c.name.toLowerCase().includes(q) || c.uid.includes(q))
      .slice(0, 6);
    return members;
  }, [mention, mentionCandidates]);

  /** 混排编辑器输入同步（两模式共用）：先对账 DOM——退格/剪切删掉的附件卡片要同步
   *  卸载 root + 释放 objectURL + 清元数据（否则 objectURL 泄漏、附件计数虚高）；
   *  再投影 → 草稿/typing/@提及/斜杠 */
  const onRichInput = () => {
    rich.syncFromDom((proj, caret) => {
      // /agent 命令补全（空格即执行）：切换 Agent 模式并清空编辑器（同 textarea 路径）
      const cmd = proj.match(/^\/agent([\s　]|$)/);
      if (cmd) {
        onToggleAgentMode?.();
        rich.clear();
        onDraftChange('');
        setMention(null);
        setSlashOpen(false);
        return;
      }
      onDraftChange(proj.trim() ? proj : ''); // 纯空白投影归一化为空草稿（删空后残留占位 BR 不算草稿）
      maybeTyping();
      detectMention(proj, caret);
      setSlashOpen(/^\/[a-z]*$/i.test(proj));
    });
  };

  /** 自家混排复制粘贴重现（2026-12-01「混排一起复制，粘贴重现」）：剪贴板 html 带
   *  data-bbc-rich 标记 → 按段还原进编辑器（图片转 File 普通模式走上传链；机器人
   *  模式落盘转路径引用零痕迹；文件段凭 file_id 取票下载，机器人模式无上传链路降级
   *  文字占位）；非自家内容不走此分支 */
  const applyRichPasteItems = async (html: string) => {
    const items = await parseRichPasteHtml(html);
    if (!items) return;
    for (const it of items) {
      if (it.t === 'text') {
        // 与 setPlainText 同规则：\n → BR（execCommand insertText 对 \n 不可靠，逐行插）
        const lines = it.s.split('\n');
        lines.forEach((line, i) => {
          if (i > 0) rich.insertLineBreak();
          if (line) rich.insertTextAtCaret(line);
        });
        continue;
      }
      if (it.t === 'img') {
        const name = it.name || `粘贴图片-${pasteStamp()}.${pasteExtOf(it.mime)}`;
        if (agentMode) {
          // 零痕迹：图片字节落盘（agent_paste_image）→ 路径引用卡片
          try {
            const path = await savePastedImage(new Uint8Array(it.bytes));
            await addAgentPaths([path]);
          } catch (err: unknown) {
            message.error(err instanceof Error ? err.message : String(err));
          }
          continue;
        }
        insertRichFiles([new File([it.bytes], name, { type: it.mime })]);
        continue;
      }
      if (agentMode) {
        rich.insertTextAtCaret(`[文件]${it.name ?? ''}`);
        message.info('机器人模式不支持文件卡片粘贴重现，已插入文字占位');
        continue;
      }
      // 文件段凭 file_id 取票下载 → File 重插（发送时重新上传，与拖入同链路）
      try {
        const t = await getDownloadTicket(it.fid);
        const resp = await fetch(downloadUrl(t.url));
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const blob = await resp.blob();
        insertRichFiles([new File([blob], it.name || `文件-${Date.now()}${it.ext ? `.${it.ext}` : ''}`, { type: blob.type })]);
      } catch (err: unknown) {
        message.error(`文件取回失败：${err instanceof Error ? err.message : String(err)}`);
        rich.insertTextAtCaret(`[文件]${it.name ?? ''}`);
      }
    }
    onRichInput();
  };

  /** 编辑器粘贴（2026-12-03 放宽到任意类型文件）：此前只认 image/*，其余类型既不拦截
   * 也不提示——而 WebKit 的默认粘贴对文件什么都不插入（WKWebView 实测），用户看到的是
   * 「粘了没反应」。剪贴板不暴露原路径（types=["Files"]、text/plain 为空），所以：
   *  - 机器人模式：字节落盘 inbox/（savePastedFile）→ 路径引用卡片，零痕迹口径不变；
   *  - 普通模式：当内存 File 插卡（发送时上传；无本机路径可登记）；
   *  图片保留原文件名（截图类仍叫 截图-时间戳）。自家混排 HTML（复制重现标记）按段还原；
   *  纯文本→强制平文本插入（防富文本 HTML 污染 DOM 结构——混排 DOM 只允许文字节点/
   *  BR/附件节点三种） */
  const onRichPaste = (e: ReactClipboardEvent<HTMLDivElement>) => {
    const cd = e.clipboardData;
    if (!cd) return;
    // 自家混排标记先拦（preventDefault 必须在手势内同步；解析/取数在 applyRichPasteItems 异步做）
    const html = cd.getData('text/html');
    if (html?.includes('data-bbc-rich')) {
      e.preventDefault();
      void applyRichPasteItems(html);
      return;
    }
    const files: File[] = [];
    for (const item of Array.from(cd.items)) {
      if (item.kind !== 'file') continue;
      const f = item.getAsFile();
      if (f) files.push(f);
    }
    if (files.length > 0) {
      e.preventDefault();
      if (agentMode) {
        for (const f of files) {
          // 零痕迹：字节落盘 → 路径引用卡片（大小不设限，与发送链路同口径）
          void savePastedFile(f)
            .then((path) => addAgentPaths([path]))
            .catch((err: unknown) => message.error(err instanceof Error ? err.message : String(err)));
        }
        return;
      }
      insertRichFiles(files.map((f) => (f.type.startsWith('image/') ? new File([f], pastedImageName(f), { type: f.type || 'image/png' }) : f)));
      return;
    }
    const text = cd.getData('text/plain');
    if (text) {
      e.preventDefault();
      rich.insertTextAtCaret(text);
      onRichInput();
    }
  };

  /** 编辑器按键：Enter 三态发送 / Shift+Enter 换行 / 面板导航（同 textarea 键位表） */
  const onRichKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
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
    if (e.key === 'Enter' && e.shiftKey) {
      e.preventDefault();
      rich.insertLineBreak();
      onRichInput();
      return;
    }
    if (e.key === 'Escape') {
      if (mention && mentionList.length > 0) {
        setMention(null);
        return;
      }
      if (emojiOpen) setEmojiOpen(false);
      if (slashMatches.length > 0) setSlashOpen(false);
      if (editing) onCancelEdit();
    }
  };

  /** 发送分流：编辑态保存 / 机器人模式交 Agent / 普通模式混排乐观发送 */
  const doSend = () => {
    if (editing) {
      const text = draft.trim();
      if (text) onEditSubmit(text);
      return;
    }
    if (agentMode) {
      // 零痕迹发送（2026-12-01 统一编辑器）：collectAgentPlan 出投影文字+路径附件+
      // 携带 path 的 segs（仅落本机提问气泡）。受理失败不清编辑器（文字与路径卡片
      // 原地保留，直接再按发送即重试）；受理成功才清空
      if (disabled || sending) return;
      const plan = rich.collectAgentPlan();
      if (!plan.text.trim() && plan.atts.length === 0) return;
      const result = onSend(plan.text, plan.atts, plan.atts.length > 0 ? plan.segs : undefined);
      const accept = () => {
        rich.clear();
        onDraftChange(''); // 清空草稿（发送成功或手动清空同步空串，INT-IM-10）
        setMention(null);
      };
      if (result && typeof (result as Promise<boolean>).then === 'function') {
        void (result as Promise<boolean | void>).then(
          (sent) => {
            if (sent === false) return; // 失败：编辑器内容保留供重试
            accept();
          },
          () => undefined, // 异常：同样保留（ChatPage 已弹错误提示）
        );
      } else if (result === false) {
        return;
      } else {
        accept();
      }
      setSending(true);
      setTimeout(() => setSending(false), 300); // 乐观更新即时上屏，此处仅做按钮态节流
      return;
    }
    doRichSend();
  };

  /** 发送（普通模式，2026-12-01「气泡先行」拍板）：点击即收集发送计划交 store——
   *  混排气泡+独立大件气泡即时上屏（转圈+进度在气泡上），上传/串行发送/失败重试
   *  全在 store.sendRich 编排；输入框立即清空不再等待，期间可继续打字发送下一条。
   *  返回 false=ChatPage 拒收（如 @全体被群策略拦），内容保留 */
  const doRichSend = (): boolean => {
    if (disabled) return false;
    const plan = rich.collectSendPlan();
    if (!plan.text.trim() && plan.smalls.length === 0 && plan.bigs.length === 0) return false;
    const accepted = onSendRich(plan);
    if (accepted !== false) {
      rich.clear();
      onDraftChange(''); // 清空草稿（发送成功或手动清空同步空串，INT-IM-10）
      setMention(null);
      setSending(true);
      setTimeout(() => setSending(false), 300); // 乐观上屏即时完成，此处仅做按钮态节流
    }
    return accepted !== false;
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

  /** 表情/@按钮插入：execCommand 光标处插入（两模式同款） */
  const insertText = (insert: string) => {
    rich.insertTextAtCaret(insert);
    onRichInput();
  };

  /** 斜杠命令命中列表（输入 / 即出提示面板） */
  const slashMatches = useMemo(
    () => (slashOpen ? SLASH_COMMANDS.filter((c) => c.cmd.startsWith(draft.toLowerCase())) : []),
    [slashOpen, draft],
  );

  /** 执行命令（面板点击/Enter）：/agent=切换模式+清编辑器与草稿 */
  const execSlash = (cmd: string) => {
    if (cmd === '/agent') onToggleAgentMode?.();
    rich.clear();
    onDraftChange('');
    setSlashOpen(false);
    requestAnimationFrame(() => focusTa());
  };

  /** @提及回填：投影区间替换（replaceRange，两模式同款） */
  const pickMention = (uid: string, name: string) => {
    if (!mention) return;
    const caret = rich.caretPlainOffset();
    rich.replaceRange(mention.start, Math.max(caret, mention.start), `@${name} `);
    onRichInput();
    onMentionPicked?.(uid, name);
    setMention(null);
  };

  const { imeEnterDecision, imeCompositionProps } = useImeGuard();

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
        {/* 截图（2026-12-11 各大 IM 同款入口）：只在桌面壳显示——纯浏览器没有系统能力。
            与 ⌃⌥A / Ctrl+Alt+A 全局快捷键同一链路（startScreenshot），完成品插回本输入框 */}
        {isTauriHost() ? (
          <Tooltip title={shotHotkey ? `截图（${displayShotHotkey(shotHotkey)}）` : '截图'}>
            <Button
              variant="text"
              size="small"
              data-testid="shot-btn"
              style={{ width: 28, height: 28, padding: 0, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', color: token.colorTextSecondary }}
              onClick={() => void startScreenshot()}
            >
              <Scissors size={16} />
            </Button>
          </Tooltip>
        ) : null}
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
        <Tooltip title={agentMode ? '附加文件给 Agent（也可拖入/粘贴）' : '插入文件/图片到输入框（混排后一起发送）'}>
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
              // 桌面壳走原生对话框拿路径：选中的本机文件上传后可登记 file_id→原路径
              // （气泡文件卡显示定位而非下载，2026-12-03）；<input type=file> 拿不到路径，
              // 只留给纯浏览器 dev
              if (!isTauriHost()) {
                fileInputRef.current?.click();
                return;
              }
              void pickAttachmentPaths('选择要发送的文件')
                .then((paths) => (paths.length > 0 ? readPathFiles(paths) : []))
                .then((list) => insertRichFiles(list.map((x) => x.file), list.map((x) => x.path)))
                .catch((e: unknown) => message.error(e instanceof Error ? e.message : String(e)));
            }}
          >
            <Paperclip size={17} />
          </Button>
        </Tooltip>
        {/* 附件选择（D06）：多选插入混排编辑器（2026-11-30 混排改造）；value 置空允许重选同一文件。
            2026-12-03 起仅纯浏览器 dev 走此入口——桌面壳走上方原生对话框（拿得到路径） */}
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
            if (files.length > 0) insertRichFiles(files);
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

      {/* 输入框容器（2026-11-30 混排改造；2026-12-01 两模式统一）：contenteditable
          富文本混排——文字+内联小图/文件卡片同框，与气泡同款渲染；机器人模式仅
          发送链路不同（路径引用零痕迹），卡片视觉完全一致 */}
      <div
        style={{
          border: `1px solid ${boxFocused ? token.colorPrimary : token.colorBorderSecondary}`,
          borderRadius: 10,
          background: token.colorBgContainer,
          padding: '4px 10px 6px',
          display: 'flex',
          flexDirection: 'column',
          gap: 4,
          transition: 'border-color 0.2s',
        }}
      >
        <div style={{ position: 'relative' }}>
          {!draft && Object.keys(rich.atts).length === 0 ? (
            <span
              aria-hidden
              style={{
                position: 'absolute',
                inset: '8px 0 auto 2px',
                pointerEvents: 'none',
                color: token.colorTextQuaternary,
                fontSize: 13,
                userSelect: 'none',
              }}
            >
              {editing
                ? '编辑消息…（Esc 取消）'
                : agentMode
                  ? '向机器人提问；可粘贴/拖入图片与文件一起交给 AI（仅本机不发送）'
                  : '输入消息；直接粘贴/拖入图片与文件，混排后一起发送'}
            </span>
          ) : null}
          <div
            ref={rich.edRef}
            contentEditable
            suppressContentEditableWarning
            role="textbox"
            aria-multiline
            data-testid="chat-input-rich"
            style={{
              minHeight: 84,
              maxHeight: 220,
              overflowY: 'auto',
              outline: 'none',
              fontSize: 13,
              lineHeight: 1.6,
              padding: '8px 2px',
              whiteSpace: 'pre-wrap',
              wordBreak: 'break-word',
              cursor: 'text',
            }}
            onInput={() => onRichInput()}
            onKeyDown={onRichKeyDown}
            onPaste={onRichPaste}
            onFocus={() => setBoxFocused(true)}
            onBlur={() => setBoxFocused(false)}
            {...imeCompositionProps}
          />
        </div>
        <Flex justify="space-between" align="center" gap={8}>
          <Text type="secondary" style={{ fontSize: 12 }}>
            {editing ? 'Enter 保存编辑，Esc 取消' : 'Enter 发送，Shift + Enter 换行'}
          </Text>
          {/* 禁用=无可发内容（文字与附件皆空）或机器人模式发送节流中。
              2026-12-01 乐观先行：附件上传不再锁键——气泡先行上屏，上传期间可继续
              打字发下一条 */}
          <Flex align="center" gap={8}>
            {/* 停止（红色，与工作台输入框同款）：中断本会话 Agent 当前轮，会话保留
                可继续追问。不受发送节流/编辑态影响——编辑旧消息时回合照样能停 */}
            {agentCanStop && onStopAgent ? (
              <Button variant="danger" onClick={onStopAgent} data-testid="agent-stop">
                <Square size={12} aria-hidden />
                停止
              </Button>
            ) : null}
            <Button
              onClick={doSend}
              disabled={(!draft.trim() && Object.keys(rich.atts).length === 0) || (agentMode && sending)}
            >
              {editing ? '保存' : '发送'}
            </Button>
          </Flex>
        </Flex>
      </div>
    </div>
  );
}
