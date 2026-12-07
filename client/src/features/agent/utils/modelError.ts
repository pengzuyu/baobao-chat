/**
 * 模型错误的文案单源（2026-12-06 模型直连）：运行时归出的错误类别（detail.reason）
 * → 错误卡的标题 / 建议 / 动作按钮。纯函数，错误卡与「复制详情」共用。
 *
 * 此前所有模型错误都压成 8011 加五种停止原因，密钥无效、余额不足、模型不存在、
 * 地址填错在界面上长得一样，也没有「去哪儿修」的入口。直连后用户自己配供应商，
 * 出错时必须说清楚：是什么错、在哪修、重试有没有用。
 *
 * 口径：
 * - 建议是卡片里的持久内容，不是一闪而过的提示
 * - 确定性错误（detail.retryable=false）写明「原样重试无效」；续跑入口仍然保留
 *   ——用户按建议修好配置回来，「重试」正是接着干的那一下
 * - 旧 WAL 行没有 detail：按错误码给兜底文案
 */

import type { ErrorDetail } from '../bridge/types';

export type ModelErrorAction = 'retry' | 'switch_model' | 'settings' | 'copy';

export interface ModelErrorCopy {
  /** 类别短语（错误卡标题） */
  title: string;
  /** 给人看的解释与建议 */
  hint: string;
  /** 建议动作（渲染顺序）；是否真的可点另由 turn.resumable / 清单状态决定 */
  actions: ModelErrorAction[];
}

const COPY: Record<string, ModelErrorCopy> = {
  not_configured: {
    title: '尚未配置模型供应商',
    hint: '原样重试无效：还没有可用的模型供应商。在设置里添加一个（Base URL、API Key、模型）并设为默认模型，再回来点「重试」接着跑。',
    actions: ['settings', 'retry'],
  },
  auth: {
    title: '密钥无效或无权限',
    hint: '这类错误原样重试无效。到供应商控制台确认密钥有效、未过期，且账号有权使用该模型；在设置里更新密钥后再点「重试」。',
    actions: ['settings', 'retry'],
  },
  billing: {
    title: '额度或余额不足',
    hint: '这类错误原样重试无效。到供应商处充值，或换一个还有额度的模型/供应商。',
    actions: ['settings', 'switch_model', 'retry'],
  },
  rate_limit: {
    title: '请求过于频繁（限流）',
    hint: '供应商限流，稍等片刻再试通常就好；也可以换一个模型。',
    actions: ['retry', 'switch_model'],
  },
  model_not_found: {
    title: '模型不存在或无权使用',
    hint: '这类错误原样重试无效。在设置里核对该供应商的模型 ID（模型清单可以手填），或换一个模型。',
    actions: ['switch_model', 'settings', 'retry'],
  },
  content_blocked: {
    title: '内容被供应商安全策略拦截',
    hint: '这次请求的内容触发了供应商的安全过滤。换一个模型可能可用，也可以调整提问内容后重试。',
    actions: ['switch_model', 'retry'],
  },
  context_overflow: {
    title: '上下文超长',
    hint: '本轮对话已超出模型的上下文窗口，无法原样续跑。新开一个会话，或换一个上下文窗口更大的模型后重发；附件、长文件较多时可以先删减。',
    actions: ['switch_model'],
  },
  bad_request: {
    title: '请求被供应商拒绝',
    hint: '供应商不接受这次请求的参数（运行时已按常见情况自适应过）。请「复制详情」反馈给维护者。',
    actions: ['copy', 'retry'],
  },
  server_error: {
    title: '供应商服务出错',
    hint: '供应商侧故障，稍后重试通常可以恢复；也可以换一个模型。',
    actions: ['retry', 'switch_model'],
  },
  overloaded: {
    title: '供应商过载',
    hint: '供应商当前负载过高，稍等片刻再试，或换一个模型。',
    actions: ['retry', 'switch_model'],
  },
  connect_failed: {
    title: '连接不上模型服务',
    hint: '检查网络是否能访问该地址、Base URL 是否填对（须带版本路径，如 /v1）。公司内网访问外网可能需要代理。',
    actions: ['settings', 'retry'],
  },
  timeout: {
    title: '等待模型响应超时',
    hint: '供应商长时间没有返回，可能是网络慢或模型在处理超长输入。稍后重试，或换一个更快的模型。',
    actions: ['retry', 'switch_model'],
  },
  tls: {
    title: '证书校验失败',
    hint: '这类错误原样重试无效。供应商地址的 TLS 证书不被信任（自签证书、企业代理替换了证书）。请换用证书正常的地址，或联系网络管理员。',
    actions: ['settings', 'retry'],
  },
  bad_endpoint: {
    title: '接口地址不对',
    hint: '原样重试无效：Base URL 可能填错了，须指向 OpenAI 兼容接口的根地址并带版本路径（如 …/v1）。到设置里用「测试连接」核对。',
    actions: ['settings', 'retry'],
  },
  stream_interrupted: {
    title: '模型响应中断',
    hint: '回复中途连接断开。直接重试即可接着跑；频繁出现时检查网络。',
    actions: ['retry', 'switch_model'],
  },
  protocol: {
    title: '供应商返回了无法解析的内容',
    hint: '供应商的响应不符合 OpenAI 兼容格式，无法原样续跑。请「复制详情」反馈给维护者；也可以换一个模型后再发。',
    actions: ['copy', 'switch_model'],
  },
  unknown: {
    title: '请求失败',
    hint: '原因未归类。请「复制详情」反馈给维护者。',
    actions: ['copy', 'retry'],
  },
};

/** 停止原因文案（turn.reason 标识 → 中文）。前三个标识是服务端网关时代留下的线上
 *  取值，模型直连后沿用不改（旧 WAL 回放不破），措辞里的「网关」退役；有 detail 时
 *  错误卡以类别标题为准，这里只作兜底与「复制详情」用 */
export const TURN_STOP_LABELS: Record<string, string> = {
  gateway_unreachable: '连接不上模型服务',
  stream_interrupted: '模型响应中断',
  gateway_rejected: '请求被模型服务拒绝',
  context_overflow: '上下文超限',
  protocol_error: '协议错误',
  completed: '已完成',
  truncated: '输出被截断',
  steps_exhausted: '步数用尽',
  'user-interrupt': '已停止',
};

/** 旧记录（没有 detail）按错误码兜底 */
const FALLBACK_BY_CODE: Record<number, ModelErrorCopy> = {
  8013: COPY.not_configured,
  8010: COPY.context_overflow,
  8011: {
    title: '模型不可用',
    hint: '这条错误由旧版本记录，未保留错误类别。可以直接重试；反复失败请到设置里核对供应商配置。',
    actions: ['retry', 'settings'],
  },
};

/** 类别标题（探测结果与错误卡共用一份措辞） */
export function modelErrorTitle(reason: string | undefined): string {
  return (reason && COPY[reason]?.title) || '请求失败';
}

/** 错误 → 文案与建议 */
export function describeModelError(detail: ErrorDetail | undefined, code: number): ModelErrorCopy {
  if (detail?.reason && COPY[detail.reason]) {
    const base = COPY[detail.reason];
    // 参数被点名：标题直接指出是哪个参数
    if (detail.reason === 'bad_request' && detail.param) {
      return { ...base, title: `请求被供应商拒绝（参数 ${detail.param}）` };
    }
    return base;
  }
  return FALLBACK_BY_CODE[code] ?? { title: '出错了', hint: '请「复制详情」反馈给维护者。', actions: ['copy'] };
}

/** 形如密钥的串换成掩码（sk-…/Bearer …）。运行时已按真实密钥值替换过，这里是
 *  显示前的第二道：上游偶尔回显别的凭据形态 */
export function maskKeyLike(text: string): string {
  return text
    .replace(/(bearer\s+)[A-Za-z0-9._\-]{8,}/gi, '$1***')
    .replace(/\bsk-[A-Za-z0-9_\-]{12,}/g, (m) => `${m.slice(0, 5)}…${m.slice(-4)}`);
}

/** 「复制详情」的文本：结构化错误原样成文，方便求助。只含主机名，不含完整地址 */
export function buildErrorReport(input: {
  code: number;
  message: string;
  fatal: boolean;
  turn?: { reason: string; steps: number; attempts: number; resumable: boolean };
  detail?: ErrorDetail;
}): string {
  const { code, message, fatal, turn, detail } = input;
  const copy = describeModelError(detail, code);
  const lines: string[] = ['BaobaoChat Agent · 模型错误', `记录时间：${new Date().toLocaleString('zh-CN')}`];
  lines.push(detail?.reason ? `类别：${detail.reason}（${copy.title}）` : `类别：未记录（${copy.title}）`);
  lines.push(`错误码：${code}${fatal ? '（严重错误）' : ''}`);
  if (turn) {
    lines.push(`停止原因：${turn.reason}（${TURN_STOP_LABELS[turn.reason] ?? turn.reason}）`);
    lines.push(`已完成步数：${turn.steps} · 自动重试：${turn.attempts} 次 · 可续跑：${turn.resumable ? '是' : '否'}`);
  }
  if (detail) {
    if (detail.provider || detail.providerId) lines.push(`供应商：${detail.provider || '（未命名）'} [${detail.providerId ?? '-'}]`);
    if (detail.model) lines.push(`模型：${detail.model}`);
    if (detail.host) lines.push(`主机：${detail.host}`);
    if (detail.httpStatus !== undefined) lines.push(`HTTP 状态：${detail.httpStatus}`);
    if (detail.upstreamCode) lines.push(`上游错误码：${detail.upstreamCode}`);
    if (detail.param) lines.push(`上游点名参数：${detail.param}`);
    if (detail.retryable !== undefined) lines.push(`原样重试有效：${detail.retryable ? '可能' : '否（确定性错误）'}`);
    if (detail.upstreamMessage) lines.push(`上游原文：${maskKeyLike(detail.upstreamMessage)}`);
  }
  lines.push(`消息：${maskKeyLike(message)}`);
  return lines.join('\n');
}
