/**
 * 视图图标（D45 §5.2）：svg 用 CSS mask + currentColor 着色——与现有 Lucide 图标同观感，
 * 深色方案、主题色切换都跟手；png 直接 <img>；清单没给图标用通用应用图标。
 */

import { AppWindow } from 'lucide-react';

export function ViewIcon({ iconDataUrl, size = 18 }: { iconDataUrl?: string; size?: number }) {
  if (iconDataUrl?.startsWith('data:image/svg')) {
    // 壳给的是 base64 数据地址，里面没有引号，直接放进 url()
    const mask = `url("${iconDataUrl}") center / contain no-repeat`;
    return (
      <span
        aria-hidden
        style={{ width: size, height: size, display: 'inline-block', flexShrink: 0, background: 'currentColor', WebkitMask: mask, mask }}
      />
    );
  }
  if (iconDataUrl?.startsWith('data:image/png')) {
    return <img src={iconDataUrl} width={size} height={size} alt="" style={{ display: 'block', objectFit: 'contain' }} />;
  }
  return <AppWindow size={size} strokeWidth={1.8} aria-hidden />;
}
