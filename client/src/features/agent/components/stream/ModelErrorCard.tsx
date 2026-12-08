/**
 * 模型错误卡（回合级收尾卡；2026-12-06 模型直连重做）。回合因模型请求失败而中断时
 * 替换原「回合已中断：网关不可达（8011）模型不可用…」一行式错误行，固定四段：
 *   1. 标题——错误类别短语（密钥无效 / 余额不足 / 模型不存在 / 接口地址不对…），
 *      取代此前千篇一律的「模型不可用」
 *   2. 定位行——供应商、模型、主机、HTTP 状态、已完成步数、自动重试次数
 *   3. 上游原文——结构化 message，压两行可展开；密钥形态的串换掩码
 *   4. 建议与动作——建议是卡片里的持久内容（不是一闪而过的提示）；动作按类别给：
 *      去设置（定位到出错的供应商）/ 换模型 / 重试 / 复制详情
 * 口径（utils/modelError）：确定性错误写明「原样重试无效」，但续跑入口保留——用户按
 * 建议修好配置回来，「重试」正是接着干的那一下。旧 WAL 行没有 detail，按错误码兜底。
 * 直播与重开回放同源（error 事件与 turn.error 历史行都带 detail）。
 */

import { useMemo, useState } from 'react';
import { Button, Dropdown, Typography, theme } from 'antd';
import { useNavigate } from 'react-router-dom';
import { AlertCircle, ArrowRightLeft, Check, Copy, RotateCcw, Settings2 } from 'lucide-react';
import type { ErrorDetail, TurnEndInfo } from '../../bridge/types';
import { useAgentStore } from '../../store/agent';
import { DEFAULT_MODEL_KEY, buildModelGroups } from '../../utils/modelPref';
import { buildErrorReport, describeModelError, maskKeyLike, TURN_STOP_LABELS } from '../../utils/modelError';

interface ModelErrorCardProps {
  code: number;
  message: string;
  fatal: boolean;
  turn: TurnEndInfo;
  /** 结构化详情（旧 WAL 行没有） */
  detail?: ErrorDetail;
  /** 续跑入口（仅主时间线末回合传入）：缺省不出「重试」与「换模型并重试」 */
  onRetry?: () => void;
  /** 会话归属（「换模型」切的是这个会话）：缺省不出「换模型」 */
  sessionId?: string;
}

export function ModelErrorCard({ code, message, fatal, turn, detail, onRetry, sessionId }: ModelErrorCardProps) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const providers = useAgentStore((s) => s.providers);
  const defaultModel = useAgentStore((s) => s.defaultModel);
  const [copied, setCopied] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  const copy = describeModelError(detail, code);
  const canResume = turn.resumable && onRetry !== undefined;
  // 失败的那次请求发往哪个模型引用（清单里可能已不存在，只能拼出来比对）
  const failedRef = detail?.providerId && detail.model ? `p:${detail.providerId}:${detail.model}` : null;
  // 出错的供应商还在清单里 → 「去设置」直接打开它的编辑抽屉
  const settingsTarget = detail?.providerId && providers?.some((p) => p.id === detail.providerId)
    ? `/agent/settings?provider=${encodeURIComponent(detail.providerId)}`
    : '/agent/settings?focus=providers';

  const switchItems = useMemo<Array<{ key: string; label: string }>>(() => {
    if (!sessionId || !providers) return [];
    return buildModelGroups(providers, defaultModel)
      .flatMap((g) => g.options)
      .filter((o) => o.value !== failedRef)
      // 默认模型就是失败的那个时，「默认」这一项换不出别的模型
      .filter((o) => !(o.value === DEFAULT_MODEL_KEY && defaultModel === failedRef))
      .map((o) => ({ key: o.value, label: o.sub ? `${o.label} · ${o.sub}` : o.label }));
  }, [sessionId, providers, defaultModel, failedRef]);
  const canSwitch = copy.actions.includes('switch_model') && switchItems.length > 0;

  const pickModel = async (key: string) => {
    if (!sessionId) return;
    setActionError(null);
    try {
      await useAgentStore.getState().switchModelFor(sessionId, key === DEFAULT_MODEL_KEY ? undefined : key);
      // 能续跑就接着跑（换模型正是为了换条路走完这回合）；不能续跑的由用户重发
      if (canResume) useAgentStore.getState().resumeTurn(sessionId);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
  };

  const copyDetail = async () => {
    const text = buildErrorReport({ code, message, fatal, turn, detail });
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      setActionError('复制失败：系统剪贴板不可用');
    }
  };

  // 上游原文：有 detail 时只留上游原话（标题与定位行已交代类别、状态码）；
  // 本地错误（连不上、证书、未配置）没有上游原话，退回协议 message 里的具体说明
  const rawText = maskKeyLike(detail?.upstreamMessage || message);
  const showRaw = rawText !== '' && rawText !== copy.title && !(detail?.reason === 'not_configured' && !detail.upstreamMessage);

  const locate: string[] = [];
  if (detail?.provider) locate.push(detail.provider);
  if (detail?.model) locate.push(detail.model);
  if (detail?.host) locate.push(detail.host);
  if (detail?.httpStatus !== undefined) locate.push(`HTTP ${detail.httpStatus}`);
  locate.push(`已完成 ${turn.steps} 步`);
  if (turn.attempts > 0) locate.push(`已自动重试 ${turn.attempts} 次`);

  const btnSmall = { size: 'small' as const };

  return (
    <div
      data-testid="model-error-card"
      style={{
        alignSelf: 'stretch',
        display: 'flex',
        flexDirection: 'column',
        gap: 6,
        fontSize: 12,
        lineHeight: 1.6,
        color: token.colorError,
        background: token.colorErrorBg,
        border: `1px solid ${token.colorErrorBorder}`,
        borderRadius: token.borderRadius,
        padding: '8px 10px',
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: '2px 8px' }}>
        <AlertCircle size={14} aria-hidden style={{ flex: 'none' }} />
        <span style={{ fontWeight: 600 }}>
          {fatal ? '严重错误' : '回合已中断'}：{copy.title}
        </span>
        {canResume ? (
          <Button
            {...btnSmall}
            type="link"
            icon={<RotateCcw size={12} aria-hidden />}
            onClick={onRetry}
            style={{ padding: 0, height: 'auto', marginLeft: 'auto' }}
            data-testid="model-error-retry"
          >
            重试
          </Button>
        ) : null}
      </div>
      <Typography.Text type="secondary" style={{ fontSize: 12, wordBreak: 'break-word' }}>
        {locate.join(' · ')}
      </Typography.Text>
      <div style={{ color: token.colorText, wordBreak: 'break-word' }}>{copy.hint}</div>
      {showRaw ? (
        <Typography.Paragraph
          type="secondary"
          style={{ fontSize: 12, marginBottom: 0, whiteSpace: 'pre-wrap' }}
          ellipsis={{ rows: 2, expandable: true, symbol: '展开' }}
        >
          上游原文：{rawText}
        </Typography.Paragraph>
      ) : null}
      <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 6, minHeight: 24 }}>
        {copy.actions.includes('settings') ? (
          <Button {...btnSmall} icon={<Settings2 size={12} aria-hidden />} onClick={() => navigate(settingsTarget)} data-testid="model-error-settings">
            {detail?.reason === 'not_configured' ? '去配置' : '去设置'}
          </Button>
        ) : null}
        {canSwitch ? (
          <Dropdown menu={{ items: switchItems, onClick: ({ key }) => void pickModel(key) }} trigger={['click']}>
            <Button {...btnSmall} icon={<ArrowRightLeft size={12} aria-hidden />} data-testid="model-error-switch">
              {canResume ? '换模型并重试' : '换模型'}
            </Button>
          </Dropdown>
        ) : null}
        {copy.actions.includes('copy') || detail ? (
          <Button
            {...btnSmall}
            type="text"
            icon={copied ? <Check size={12} aria-hidden /> : <Copy size={12} aria-hidden />}
            onClick={() => void copyDetail()}
            data-testid="model-error-copy"
          >
            {copied ? '已复制' : '复制详情'}
          </Button>
        ) : null}
        {/* 尾注只给旧记录（没有 detail，标题是兜底文案）：补上停止原因 */}
        {!detail && TURN_STOP_LABELS[turn.reason] ? (
          <Typography.Text type="secondary" style={{ fontSize: 11, marginLeft: 'auto' }}>
            {code} · {TURN_STOP_LABELS[turn.reason]}
          </Typography.Text>
        ) : null}
      </div>
      {actionError ? <Typography.Text type="danger" style={{ fontSize: 12 }}>{actionError}</Typography.Text> : null}
    </div>
  );
}
