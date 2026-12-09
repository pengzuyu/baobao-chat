/**
 * 澄清提问卡（D20 ask_user → clarify.request；ZCode AskUserQuestion 形态）：
 * - 问题 + 短标签 Tag + 选项按钮组（multiSelect 多选）+「其他」自由补充 + 提交
 * - 不超时：一直等用户回答；「停止」中断由会话侧收口 cancelled（终态灰显）
 * - 三端共用：工作台流内=本卡；聊天页 Modal / IM 落流卡内嵌条=复用 ClarifyForm
 * - 2026-12-18：ClarifyForm 拆 slot 形态——工作台门控卡（GateDock）里「其他/
 *   补充说明」与「提交回答」固定卡底不参与 gate-body 滚动（用户口径），传入
 *   footer=即出固定形态；Modal/流内不限高场景不传 footer=原布局不变
 * D26-O6：clarify-card/clarify-form/clarify-opt 类退役——内联 token + antd Tag/Input/
 * Typography（listbox 语义与多选行为原样保留）。
 */

import { memo, useMemo, useState } from 'react';
import { Input, Tag, Typography, theme } from 'antd';
import { HelpCircle } from 'lucide-react';
import { Button } from '../../../shared/ui/Button';
import { useImeGuard } from '../../../shared/hooks/useImeGuard';
import type { ClarifyOptionDTO } from '../bridge/types';
import type { StreamItem } from '../store/agent';

type ClarifyItem = Extract<StreamItem, { kind: 'clarify' }>;

export interface ClarifySubmit {
  answers: string[];
  freeText: string;
}

/** 选项作答表单（三端共用：单/多选 + 自由补充 + 提交；waiting 状态渲染）。
 *  footer 传入=固定底栏形态：选项区 flex 收缩内部滚动，「补充/提交」不参与滚动 */
export const ClarifyForm = memo(function ClarifyForm({
  question,
  header,
  options,
  multiSelect,
  onSubmit,
  footer = false,
}: {
  question: string;
  header?: string;
  options: ClarifyOptionDTO[];
  multiSelect: boolean;
  onSubmit: (s: ClarifySubmit) => void;
  /** true=补充输入/提交钮移出滚动区固定卡底（GateDock 门控卡用）；缺省 false=原布局 */
  footer?: boolean;
}) {
  const { token } = theme.useToken();
  const [picked, setPicked] = useState<string[]>([]);
  const [free, setFree] = useState('');
  const [expanded, setExpanded] = useState(false);
  // IME 三态守卫（useImeGuard v3）：此前只查 isComposing，WKWebView 确认键会误提交
  const { imeEnterDecision, imeCompositionProps } = useImeGuard();

  const toggle = (label: string) => {
    setPicked((cur) =>
      multiSelect
        ? cur.includes(label)
          ? cur.filter((l) => l !== label)
          : [...cur, label]
        : cur.includes(label)
          ? [label]
          : [label],
    );
  };
  const submit = () => {
    if (!picked.length && !free.trim()) return;
    onSubmit({ answers: picked, freeText: free.trim() });
  };

  const freeNode = footer ? (
    <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexShrink: 0 }}>
      <Input
        value={free}
        onChange={(e) => setFree(e.target.value)}
        placeholder="补充说明（可选）"
        aria-label="补充说明"
        style={{ fontSize: 13 }}
        onKeyDown={(e) => {
          // IME 三态（useImeGuard v3）：swallow=确认键余波吞掉；ime=交给输入法
          if (e.key !== 'Enter' || e.shiftKey) return;
          const d = imeEnterDecision(e.nativeEvent);
          if (d === 'swallow') e.preventDefault();
          else if (d === 'send') submit();
        }}
        {...imeCompositionProps}
      />
      <Button onClick={submit} disabled={!picked.length && !free.trim()} style={{ flexShrink: 0 }}>
        提交回答
      </Button>
    </div>
  ) : null;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 10, minHeight: 0 }}>
      <div style={{ display: 'flex', alignItems: 'baseline', gap: 8 }}>
        {header ? <Tag style={{ fontSize: 11, lineHeight: '18px', borderRadius: 999, marginInlineEnd: 0, flexShrink: 0 }}>{header}</Tag> : null}
        <Typography.Text strong style={{ fontSize: 13 }}>
          {question}
        </Typography.Text>
      </div>
      {/* 选项区：固定底栏形态下 flex 收缩、自身滚动（flexShrink=1 默认值显式声明）；
          gate-scrollable=滚动层标记（审批形态在 PermissionControls，夹具定位用） */}
      <div
        style={{ display: 'flex', flexDirection: 'column', gap: 6, flex: footer ? '0 1 auto' : undefined, minHeight: 0, overflowY: footer ? 'auto' : undefined }}
        role="listbox"
        aria-multiselectable={multiSelect}
        data-testid={footer ? 'gate-scrollable' : undefined}
      >
        {options.map((o) => {
          const active = picked.includes(o.label);
          return (
            <button
              key={o.label}
              type="button"
              role="option"
              aria-selected={active}
              onClick={() => toggle(o.label)}
              title={o.description}
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 2,
                textAlign: 'left',
                cursor: 'pointer',
                padding: '7px 10px',
                borderRadius: token.borderRadius,
                border: `1px solid ${active ? token.colorPrimary : token.colorBorderSecondary}`,
                background: active ? token.colorPrimaryBg : 'transparent',
              }}
            >
              <Typography.Text style={{ fontSize: 13 }}>{o.label}</Typography.Text>
              {o.description ? (
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {o.description}
                </Typography.Text>
              ) : null}
            </button>
          );
        })}
      </div>
      {footer ? (
        <>
          {freeNode}
          <Typography.Text type="secondary" style={{ fontSize: 12, flexShrink: 0 }}>
            {multiSelect ? '可多选' : '单选'}
            {picked.length ? ` · 已选 ${picked.length}` : ''}
          </Typography.Text>
        </>
      ) : (
        <>
          {expanded ? (
            <Input
              value={free}
              onChange={(e) => setFree(e.target.value)}
              placeholder="补充说明（可选）"
              aria-label="补充说明"
              style={{ fontSize: 13 }}
              onKeyDown={(e) => {
                // IME 三态（useImeGuard v3）：swallow=确认键余波吞掉；ime=交给输入法
                if (e.key !== 'Enter' || e.shiftKey) return;
                const d = imeEnterDecision(e.nativeEvent);
                if (d === 'swallow') e.preventDefault();
                else if (d === 'send') submit();
              }}
              {...imeCompositionProps}
            />
          ) : (
            <Button variant="text" size="small" style={{ alignSelf: 'flex-start', padding: 0, height: 'auto', fontSize: 12 }} onClick={() => setExpanded(true)}>
              其他 / 补充说明…
            </Button>
          )}
          <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
            <Button onClick={submit} disabled={!picked.length && !free.trim()}>
              提交回答
            </Button>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {multiSelect ? '可多选' : '单选'}
              {picked.length ? ` · 已选 ${picked.length}` : ''}
            </Typography.Text>
          </div>
        </>
      )}
    </div>
  );
});
/** 工作台流内提问卡（终态折叠为「已回答：xxx」/「已中断」摘要行） */
export const ClarifyCard = memo(function ClarifyCard({
  item,
  onRespond,
}: {
  item: ClarifyItem;
  onRespond: (questionId: string, s: ClarifySubmit) => void;
}) {
  const { token } = theme.useToken();
  const waiting = item.answer === null;
  const settled = useMemo(() => {
    if (!item.answer) return null;
    if (item.answer.decision === 'cancelled') return { text: '已中断（提问未回答）', dim: true };
    return { text: `已回答：${item.answer.answers}`, dim: false };
  }, [item.answer]);

  return (
    <div
      data-question-id={item.request.questionId}
      style={{
        alignSelf: 'stretch',
        border: `1px solid ${waiting ? token.colorPrimary : token.colorBorderSecondary}`,
        borderRadius: token.borderRadiusLG,
        background: token.colorBgContainer,
        overflow: 'hidden',
        opacity: waiting ? 1 : 0.85,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '10px 14px', background: token.colorPrimaryBg }}>
        <HelpCircle size={14} aria-hidden style={{ color: token.colorPrimary }} />
        <Typography.Text strong style={{ fontSize: 12 }}>
          Agent 提问
        </Typography.Text>
      </div>
      <div style={{ padding: 14, display: 'flex', flexDirection: 'column', gap: 8 }}>
        {waiting ? (
          <ClarifyForm
            question={item.request.question}
            header={item.request.header}
            options={item.request.options}
            multiSelect={item.request.multiSelect}
            onSubmit={(s) => onRespond(item.request.questionId, s)}
          />
        ) : (
          <Typography.Text type={settled?.dim ? 'secondary' : undefined} style={{ fontSize: 12 }}>
            {settled?.text}
          </Typography.Text>
        )}
      </div>
    </div>
  );
});
