/**
 * 外观方案预览缩略图（2026-12-02 多套深色）：一个小矩形里同时画出框架层（导航/列表）、
 * 内容层（消息流）与面板层（输入框）——用户点之前就能看到每套方案的层次与色温，
 * 这是多套主题选择器的通行做法（Chrome/VS Code 主题选择均带预览）。
 * 色值直接取 SCHEMES 注册表（静态，不依赖当前主题——预览的是「那套方案」而不是当前态）。
 * 消费方：设置页「外观」卡片式单选 + MainLayout 头像下拉菜单项（紧凑尺寸）。
 */

import { SCHEMES, type ThemeScheme } from './themeConstants';

export function SchemePreview({ scheme, width = 56, height = 36 }: { scheme: ThemeScheme; width?: number; height?: number }) {
  const s = SCHEMES[scheme];
  // 左侧留出框架层（模拟导航+会话列表），右侧为内容区，内容区底部一条输入框
  const listWidth = Math.round(width * 0.3);
  const inputHeight = Math.max(5, Math.round(height * 0.18));
  return (
    <span
      aria-hidden
      style={{
        position: 'relative',
        display: 'inline-block',
        width,
        height,
        flexShrink: 0,
        borderRadius: 6,
        overflow: 'hidden',
        background: s.chrome,
        border: `1px solid ${s.border}`,
      }}
    >
      {/* 内容区 */}
      <span
        style={{
          position: 'absolute',
          top: 3,
          right: 3,
          bottom: 3,
          left: listWidth,
          borderRadius: 3,
          background: s.canvas,
          overflow: 'hidden',
        }}
      >
        {/* 输入框（面板层） */}
        <span
          style={{
            position: 'absolute',
            left: 2,
            right: 2,
            bottom: 2,
            height: inputHeight,
            borderRadius: 2,
            background: s.panel,
          }}
        />
      </span>
    </span>
  );
}
