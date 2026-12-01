/**
 * 机器人模式引用上下文（2026-12-01）：用户在聊天页右键「回复/引用」某条消息后切
 * 机器人模式提问——引用内容必须随提问交给 Agent（否则模型不知道引用了什么），
 * 且提问气泡/工作台会话视图要能保持引用状态并点击跳回原消息。
 *
 * 载体=**文本标记内嵌提问全文最前**（无 RT/协议改动）：引用块随 user.text 原样
 * 落 RT 会话 WAL，工作台历史回放天然可见；结构化拆解在各消费点做——
 * - Agent/RT：收全文（引用块就是上下文的一部分）；
 * - 提问气泡/KV 轮次记录/卡头问题/分享拼装/会话自动命名：取剥离后的问题
 *   （splitQuoteBlock().question）；
 * - 本机提问气泡引用条与工作台引用条：由解析结果（QuoteRef）渲染，点击跳
 *   `/im/c/{convId}` 并 setPendingLocate 定位原消息。
 *
 * 格式（两行+空行分隔，Agent 可读、UI 可解析；digest 单行化防解析错位）：
 *   [引用消息 conv={convId} seq={seq}]
 *   {senderName}：{digest}
 *
 * （空行）
 *   {用户问题}
 */

/** 引用来源结构化信息（标记行 ↔ 结构化两用） */
export interface QuoteRef {
  /** 被引用消息所在会话（机器人模式恒=当前会话；工作台跳转定位依据） */
  convId: string;
  /** 被引用消息会话内序号（点击定位依据） */
  seq: number;
  /** 被引用消息发送人显示名（引用条首行） */
  sender: string;
  /** 被引用内容摘要（digestOf 投影，单行化） */
  digest: string;
}

/** 引用消息里的附件段（2026-12-01「图+小文件预取」拍板）：随引用块给 Agent——
 *  预取成功带本机路径（path），未预取（超限/失败/超时）path 为空=指引 Agent 走
 *  im_history 取 120s 下载链接自取 */
export interface QuotedAttachment {
  kind: 'image' | 'file';
  fileId: string;
  name: string;
  /** 字节数（可未知——图片 seg 常无；预取成功后由 stat 回填） */
  size?: number;
  /** 预取落盘的本机绝对路径；undefined=未预取 */
  path?: string;
}

const MARKER_RE = /^\[引用消息 conv=([^\s\]]+) seq=(\d+)\]\n/;
/** 附件行（path='-' 哨兵=未预取；name/path 可含空格，path 贪婪到行尾） */
const ATT_LINE_RE = /^\[引用附件 (image|file) file_id=(\S+) name=(.+?) path=(.*)\]$/;
const ATT_GUIDE_PREFIX = '[引用附件获取]';

/** 引用附件行组（quoteFetch 预取后调用）：未预取的统一附一行 im_history 指引 */
export function quoteAttachLines(atts: QuotedAttachment[], convId: string): string[] {
  if (atts.length === 0) return [];
  const lines = atts.map(
    (a) => `[引用附件 ${a.kind} file_id=${a.fileId} name=${a.name} path=${a.path ?? '-'}]`,
  );
  if (atts.some((a) => !a.path)) {
    lines.push(
      `${ATT_GUIDE_PREFIX} 上方 path=- 的附件未预取，需要本体时可调用 im_history（conv_id=${convId}）读取会话记录——附件行带一次性下载链接（120s 内有效），下载保存到工作空间后再读取。`,
    );
  }
  return lines;
}

/** 引用块 → 提问全文前缀（block 以空行收尾，可直接拼接用户问题） */
export function buildQuoteBlock(ref: QuoteRef, attLines?: string[]): string {
  // digest 单行化：投影里可能带换行（混排多行文字），压平防解析错位
  const digest = ref.digest.replace(/\s*\n\s*/g, ' ').trim();
  const head = [`[引用消息 conv=${ref.convId} seq=${ref.seq}]`, `${ref.sender}：${digest}`];
  return `${[...head, ...(attLines ?? [])].join('\n')}\n\n`;
}

/** 提问全文 → { 引用信息, 剥离后的问题 }。无标记原样返回（quote=null）；
 *  有标记但正文行为空（异常剪裁）也安全降级。
 *  附件行/指引行（2026-12-01）一并剥离——问题文本各消费点（气泡/KV 记录/自动
 *  命名/工作台 UserBlock）都不应看到这些机器行 */
export function splitQuoteBlock(text: string): { quote: QuoteRef | null; question: string } {
  const m = text.match(MARKER_RE);
  if (!m) return { quote: null, question: text };
  const rest = text.slice(m[0].length);
  const nl = rest.indexOf('\n');
  const head = nl >= 0 ? rest.slice(0, nl) : rest;
  let body = nl >= 0 ? rest.slice(nl + 1) : '';
  const colon = head.indexOf('：');
  const quote: QuoteRef = {
    convId: m[1],
    seq: Number(m[2]),
    sender: colon >= 0 ? head.slice(0, colon) : head,
    digest: colon >= 0 ? head.slice(colon + 1) : '',
  };
  // 剥离紧随的附件行/指引行（不存在则原样）
  const lines = body.split('\n');
  let i = 0;
  while (i < lines.length && (ATT_LINE_RE.test(lines[i]) || lines[i].startsWith(ATT_GUIDE_PREFIX))) i += 1;
  if (i > 0) body = lines.slice(i).join('\n');
  // 剥离空行分隔符的前导换行（buildQuoteBlock 以 \n\n 收尾）——问题正文不带空行前缀
  return { quote, question: body.replace(/^\n+/, '') };
}
