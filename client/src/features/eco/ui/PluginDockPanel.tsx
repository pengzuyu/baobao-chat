/**
 * 右坞里的插件视图面板（D45 §5.3）：顶部 28px 工具条（插件名 · 重新加载 · 插件详情），
 * 下面满高就是视图。宽度沿用右坞（默认 400、280–760 可拖）。
 */

import { useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { theme } from 'antd';
import { ExternalLink, RotateCw } from 'lucide-react';
import { useAgentStore } from '../../agent/store/agent';
import { Button } from '../../../shared/ui/Button';
import { PluginView } from './PluginView';
import type { RegisteredView } from './types';

interface PluginDockPanelProps {
  view: RegisteredView;
  /** 右坞 tab 的 key——视图报上来的内部路由 / 标题记在 tab 上 */
  tabKey: string;
  /** 视图内部路由的当前段 */
  path: string;
  /** 即将卸载（隐藏实例超限被淘汰、tab 被关）：先让视图存状态，完成后调 onRetired */
  retiring?: boolean;
  onRetired?: () => void;
}

export function PluginDockPanel({ view, tabKey, path, retiring, onRetired }: PluginDockPanelProps) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const setTab = useAgentStore((s) => s.setPluginDockTab);
  const [reloadKey, setReloadKey] = useState(0);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}>
      <div
        style={{
          flexShrink: 0,
          height: 28,
          display: 'flex',
          alignItems: 'center',
          gap: 2,
          paddingInline: '8px 4px',
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
          fontSize: 12,
          color: token.colorTextSecondary,
        }}
      >
        <span style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={view.pluginName}>
          {view.pluginName}
          {view.dev ? '（本地目录）' : ''}
        </span>
        <Button
          variant="text"
          size="small"
          title="重新加载"
          aria-label="重新加载"
          icon={<RotateCw size={14} aria-hidden />}
          onClick={() => setReloadKey((k) => k + 1)}
        />
        <Button
          variant="text"
          size="small"
          title="插件详情"
          aria-label="插件详情"
          icon={<ExternalLink size={14} aria-hidden />}
          onClick={() => navigate('/agent/plugins', { state: { openPlugin: view.pluginId } })}
        />
      </div>
      <div style={{ flex: 1, minHeight: 0 }}>
        <PluginView
          view={view}
          placement="dock"
          path={path}
          reloadKey={reloadKey}
          retiring={retiring}
          onRetired={onRetired}
          onNavigate={(p) => setTab(tabKey, { path: p })}
          onTitle={(t) => setTab(tabKey, { title: t })}
          testId="bbc-plugin-dock-view"
        />
      </div>
    </div>
  );
}
