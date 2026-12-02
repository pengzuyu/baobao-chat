/**
 * 会话动态入口（D43，2026-12-02）：工作台中栏头部**右上角**的一组 chip，承载「会话现在的状态」。
 * - 位置口径（2026-12-02 用户走查纠偏）：首版放 header 之下的独立一行——占掉 30px 内容区
 *   高度，用户不要；改为进 header 右侧空位，内容区零占用。消息流是时间线（条目位置由
 *   发生时刻决定，会滚走）；「现在在做什么」由是否仍有效决定，须固定可见——此前计划块
 *   挂在回合内、子任务行在过程区，后续输出一推就出视口，「计划 5 项 · 0 完成」这个
 *   当前目标看不到
 * - **类级通用**：容器只管排布与「一次只开一个面板」，内容=分区（LiveSection）——新的
 *   会话级动态内容加一个分区（LiveXxxSection），不再各自去流里找位置
 * - 无内容整组不渲染（不是常驻家具：多数会话没有计划也没有子任务，观感不变）
 * - 分区收起态=摘要文字（常驻可见）；点击向下弹浮层看详情，浮层盖在流上不挤流（不改
 *   流区高度，不触发吸底跳动）；**面板高度封顶**（首版 50vh 把对话整个挡住——同次走查
 *   纠偏），右对齐 chip 向左展开不出屏
 * - 头部空间紧张时 chip 收缩、文字省略号（global.css）；悬停有完整提示
 * - 只属工作台形态（IM 内嵌卡是回合气泡，无此结构）
 */

import { useState, type CSSProperties, type ReactNode } from 'react';
import { Popover, theme } from 'antd';
import { ChevronDown } from 'lucide-react';
import { Button } from '../../../shared/ui/Button';

/** 分区：会话级动态内容的最小登记单元 */
export interface LiveSection {
  /** 分区键（面板开合状态按此记） */
  key: string;
  /** 收起态摘要（常驻可见的那行文字；可省略的部分包 .agent-live-ellipsis） */
  label: ReactNode;
  /** 悬停完整提示（补收起态省略掉的部分） */
  title?: string;
  /** 低调态（如计划全部完成）：文字退为最浅灰——仍是入口，但不再是「正在做」 */
  muted?: boolean;
  /** 头部空间紧张时是否参与收缩（缺省收缩、文字省略号）；短文案分区（如子任务计数）
   *  可关掉——让位给可省略的长文案分区与标题块 */
  shrink?: boolean;
  /** 图标位 */
  icon?: ReactNode;
  /** 展开面板内容；参数=关闭本面板（面板内触发跳转类动作后收起） */
  panel: (close: () => void) => ReactNode;
}

/** 面板外框（各分区共用）：右对齐向左展开；高度封顶 30vh/260px——面板是瞄一眼的
 *  摘要，不是把对话挡住的主舞台；条目多时面板内滚动 */
const PANEL_BOX_STYLE: CSSProperties = {
  width: 'min(340px, calc(100vw - 32px))',
  maxHeight: 'min(30vh, 260px)',
  overflowY: 'auto',
  padding: '4px 4px',
} as const;

export function SessionLiveChips({ sections }: { sections: LiveSection[] }) {
  const { token } = theme.useToken();
  /** 当前展开的分区（一次只开一个：点另一分区即切换，点面板外关闭） */
  const [openKey, setOpenKey] = useState<string | null>(null);
  if (sections.length === 0) return null;
  return (
    <>
      {sections.map((s) => {
        const open = openKey === s.key;
        return (
          <Popover
            key={s.key}
            trigger="click"
            placement="bottomRight"
            arrow={false}
            open={open}
            onOpenChange={(o) => setOpenKey(o ? s.key : null)}
            styles={{ body: { padding: 0 } }}
            content={<div style={PANEL_BOX_STYLE}>{s.panel(() => setOpenKey(null))}</div>}
          >
            <Button
              variant="text"
              size="small"
              className="agent-live-chip"
              title={s.title}
              icon={s.icon}
              style={{
                fontSize: 12,
                flexShrink: s.shrink === false ? 0 : undefined,
                color: s.muted ? token.colorTextTertiary : open ? token.colorText : token.colorTextSecondary,
              }}
            >
              {/* 单元素子节点：antd Button 对 Fragment/多子节点会再包一层无类名 span
                  （min-width:auto 不可缩，省略号失效变硬裁）——这里统一包成可缩的 flex 容器 */}
              <span className="agent-live-label">{s.label}</span>
              <ChevronDown
                size={12}
                aria-hidden
                style={{ flexShrink: 0, color: token.colorTextQuaternary, transition: 'transform .2s', transform: open ? 'rotate(180deg)' : undefined }}
              />
            </Button>
          </Popover>
        );
      })}
    </>
  );
}
