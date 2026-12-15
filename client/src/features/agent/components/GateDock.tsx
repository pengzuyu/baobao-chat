/**
 * 门控对话框（2026-12-03 用户口径：审批/提问占位渲染在消息流下方、可向下折叠；
 * 取代 2026-11-25 的「浮于输入框上方的悬浮卡」）：渲染当前会话全部未决
 * permission/clarify 条目。
 * - 占位不遮挡：本组件是消息滚动区的兄弟节点（文档流内 flex 项）——流的可视区
 *   = 对话框上方的全部空间，任何滚动位置消息都在对话框上方。旧案=absolute 浮层
 *   压在滚动区底部 + 宿主页量高垫流内容 padding，只保吸底那一条，上滚看历史即被盖
 * - 折叠/展开：点标题栏切换。折叠=收起控件只留标题行（已选选项/改过的命令保留
 *   ——控件隐藏不卸载），不改等待状态；新条目默认展开（key=条目 key）
 * - 停止入口：Composer 在门控期间不渲染（用户口径：输入区全部去掉，高度让给
 *   agent 输出），中断回合的唯一入口=标题栏红色「停止」（Composer 停止钮同款同源）
 * - 矮窗口限高：展开态卡 maxHeight=宿主容器高的一半（容器查询单位 cqh，宿主页
 *   包裹层声明 container-type:size），内容在卡内滚动、标题栏常驻；不支持 cqh 的
 *   内核退回不限高
 * - 吸底联动不在本组件：对话框出没/折叠改变的是消息滚动区的高度，宿主页的
 *   ResizeObserver 直接观察滚动容器统一贴底（一处覆盖窗口缩放等全部来源）
 * - 控件复用：PermissionControls（审批）/ ClarifyForm（提问），与流内落定态同款
 *   ——门控卡走 footer 固定底栏形态：「其他/补充说明+提交」「允许/拒绝」常驻卡底
 *   不随 gate-body 滚动（2026-12-18 用户口径；滚动只发生在内容层 gate-scrollable
 *   / ClarifyForm 选项区），未限高时布局与原平铺一致
 * - IM 聊天页形态不同（antd Modal 居中，EmbeddedAgentSync），不经本组件
 */

import { memo, useState } from 'react';
import { Tag, Typography, theme } from 'antd';
import { ChevronDown, ChevronUp, HelpCircle, ShieldAlert, Square } from 'lucide-react';
import type { StreamItem } from '../store/agent';
import { RISK_LABELS } from '../bridge/types';
import { PermissionControls, riskTagColor, type PermissionDecision } from './PermissionCard';
import { ClarifyForm, type ClarifySubmit } from './ClarifyCard';
import { Button } from '../../../shared/ui/Button';

type PermItem = Extract<StreamItem, { kind: 'permission' }>;
type ClarifyItem = Extract<StreamItem, { kind: 'clarify' }>;

export type GateItem = PermItem | ClarifyItem;

/** 标题栏摘要：审批=命令/路径（其它形态回落工具名）；提问=问题原文 */
export function gateSummary(it: GateItem): string {
  if (it.kind === 'clarify') return it.request.question;
  const p = it.request.preview;
  if (p.kind === 'command') return `$ ${p.command}`;
  if (p.kind === 'read' || p.kind === 'read-sensitive' || p.kind === 'write') return p.path;
  return it.request.tool;
}

/** 单张门控卡：标题栏（图标+标题+摘要+停止+折叠箭头）+ 可收起的控件区 */
const GateCard = memo(function GateCard({
  item,
  onRespond,
  onClarify,
  onStop,
}: {
  item: GateItem;
  onRespond: (d: PermissionDecision) => void;
  onClarify: (questionId: string, s: ClarifySubmit) => void;
  onStop: () => void;
}) {
  const { token } = theme.useToken();
  const [collapsed, setCollapsed] = useState(false);
  const isPerm = item.kind === 'permission';
  const toggle = () => setCollapsed((v) => !v);

  return (
    <div
      data-testid="gate-card"
      data-gate-kind={isPerm ? 'permission' : 'clarify'}
      data-collapsed={collapsed ? '1' : '0'}
      style={{
        display: 'flex',
        flexDirection: 'column',
        width: 'min(680px, 100%)',
        // 展开态限高：卡内滚动，标题栏（含停止）常驻不被挤出视口
        maxHeight: collapsed ? undefined : '50cqh',
        borderRadius: 10,
        border: `1px solid ${isPerm ? token.colorWarningBorder : token.colorPrimaryBorder}`,
        background: token.colorBgContainer,
        boxShadow: token.boxShadowSecondary,
        overflow: 'hidden',
        flexShrink: 0,
      }}
    >
      <div
        role="button"
        tabIndex={0}
        aria-expanded={!collapsed}
        data-testid="gate-toggle"
        title={collapsed ? '展开（查看/处理）' : '向下折叠（查看上方消息）'}
        onClick={toggle}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            toggle();
          }
        }}
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          padding: '8px 12px',
          background: isPerm ? token.colorWarningBg : token.colorPrimaryBg,
          cursor: 'pointer',
          userSelect: 'none',
          flexShrink: 0,
          minWidth: 0,
        }}
      >
        {isPerm ? (
          <ShieldAlert size={14} aria-hidden style={{ color: token.colorWarning, flexShrink: 0 }} />
        ) : (
          <HelpCircle size={14} aria-hidden style={{ color: token.colorPrimary, flexShrink: 0 }} />
        )}
        <Typography.Text strong style={{ fontSize: 13, flexShrink: 0 }}>
          {isPerm ? '等待审批' : 'Agent 提问'}
        </Typography.Text>
        {isPerm ? (
          <>
            <Tag color={riskTagColor(item.request.risk)} style={{ fontSize: 10, lineHeight: '16px', paddingInline: 5, marginInlineEnd: 0, flexShrink: 0 }}>
              {RISK_LABELS[item.request.risk]}
            </Tag>
            <Typography.Text code copyable={false} style={{ fontSize: 12, background: 'transparent', border: 'none', padding: 0, flexShrink: 0 }}>
              {item.request.tool}
            </Typography.Text>
          </>
        ) : null}
        {/* 提问卡标题栏不放 header 标签：控件区首行已有同款，重复；折叠态摘要
            即问题原文 */}
        <Typography.Text type="secondary" ellipsis style={{ fontSize: 12, flex: 1, minWidth: 0 }}>
          {gateSummary(item)}
        </Typography.Text>
        {/* 停止：中断当前回合（未决审批/提问一并作废）——门控期间 Composer 不渲染，
            这是唯一停止入口；阻止冒泡免得同时触发折叠 */}
        <Button variant="danger" size="small" data-testid="gate-stop" onClick={(e) => { e.stopPropagation(); onStop(); }} title="中断当前回合（未决的审批/提问一并作废）">
          <Square size={12} aria-hidden />
          停止
        </Button>
        {collapsed ? <ChevronUp size={14} aria-hidden style={{ flexShrink: 0, color: token.colorTextTertiary }} /> : <ChevronDown size={14} aria-hidden style={{ flexShrink: 0, color: token.colorTextTertiary }} />}
      </div>
      {/* 控件区（2026-12-18 用户口径：补充输入/提交、允许/拒绝固定卡底，不参与
          滚动）：折叠=隐藏不卸载（已选选项/改过的命令/粒度选择保留），展开再回来
          原样。卡限高时滚动收进控件区内部的滚动层（gate-scrollable）——
          overscroll contain 阻断滚动链：滚到底继续滚不得串到上方消息流（会被判
          成用户上滚而退出贴底）；gate-actions=固定底栏（flexShrink 0，按钮恒可点） */}
      <div data-testid="gate-body" style={{ display: collapsed ? 'none' : 'flex', flexDirection: 'column', padding: 14, minHeight: 0, flex: '1 1 auto', overscrollBehavior: 'contain' }}>
        {isPerm ? (
          <PermissionControls item={item} onRespond={onRespond} footer />
        ) : (
          <ClarifyForm
            question={item.request.question}
            header={item.request.header}
            options={item.request.options}
            multiSelect={item.request.multiSelect}
            onSubmit={(s) => onClarify(item.request.questionId, s)}
            footer
          />
        )}
      </div>
    </div>
  );
});

export interface GateDockProps {
  /** 未决门控条目（宿主页筛 outcome===null / answer===null 传入；顺序渲染） */
  items: GateItem[];
  onRespond: (d: PermissionDecision) => void;
  onClarify: (questionId: string, s: ClarifySubmit) => void;
  /** 中断当前回合（标题栏红色「停止」）：门控期间 Composer 不渲染，唯一停止入口 */
  onStop: () => void;
}

export function GateDock({ items, onRespond, onClarify, onStop }: GateDockProps) {
  const { token } = theme.useToken();
  if (items.length === 0) return null;
  return (
    <div
      data-testid="gate-dock"
      style={{
        flexShrink: 0,
        display: 'flex',
        flexDirection: 'column',
        alignItems: 'center',
        gap: 8,
        // 与 Composer 外框同款（输入区被对话框替换的观感）：同底色+顶部分隔线
        padding: '8px 12px 12px',
        borderTop: `1px solid ${token.colorBorderSecondary}`,
        background: token.colorBgContainer,
        // 多项堆叠兜底（常态 1 项）：整层不超容器一半，超出层内滚动（contain 同上）
        maxHeight: 'calc(50cqh + 21px)',
        overflowY: 'auto',
        overscrollBehavior: 'contain',
      }}
    >
      {items.map((it) => (
        <GateCard key={it.key} item={it} onRespond={onRespond} onClarify={onClarify} onStop={onStop} />
      ))}
    </div>
  );
}
