/**
 * 「应用」面板（D45 §5.2）：左栏插件入口超过 3 个时，栏内只放优先级最高的 2 项，其余经这里
 * 进入——九宫格列出全部 nav 视图（含被隐藏与被管理员禁止上栏的），每项可「固定到导航栏」，
 * 底部「管理插件」。
 */

import { useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Button, Typography, theme } from 'antd';
import { Pin, PinOff } from 'lucide-react';
import { navDecision, pinNavView, readNavPrefs, unpinNavView, type NavPrefs } from './navPrefs';
import { pluginViewPath, type RegisteredView } from './types';
import { ViewIcon } from './ViewIcon';
import { usePluginViews } from './viewRegistry';

function AppTile({ view, prefs, onChange }: { view: RegisteredView; prefs: NavPrefs; onChange: () => void }) {
  const { token } = theme.useToken();
  const navigate = useNavigate();
  const d = navDecision(view, prefs);
  const pinned = prefs.pinned.includes(view.key);
  return (
    <div
      role="button"
      tabIndex={0}
      data-testid={`bbc-app-tile-${view.pluginId}-${view.view.id}`}
      onClick={() => navigate(pluginViewPath(view.pluginId, view.view.id))}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          navigate(pluginViewPath(view.pluginId, view.view.id));
        }
      }}
      style={{
        position: 'relative',
        display: 'flex',
        alignItems: 'center',
        gap: 10,
        minWidth: 0,
        padding: '10px 12px',
        borderRadius: token.borderRadiusLG,
        border: `1px solid ${token.colorBorderSecondary}`,
        background: token.colorBgContainer,
        cursor: 'pointer',
      }}
    >
      <ViewIcon iconDataUrl={view.view.iconDataUrl} size={24} />
      <div style={{ minWidth: 0, flex: 1 }}>
        <div style={{ fontSize: 13, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{view.view.title}</div>
        <Typography.Text type="secondary" style={{ fontSize: 11 }} ellipsis>
          {view.pluginName}
        </Typography.Text>
      </div>
      {d.canPin ? (
        <Button
          variant="text"
          size="small"
          title={pinned ? '取消固定' : '固定到导航栏'}
          aria-label={pinned ? '取消固定' : '固定到导航栏'}
          icon={pinned ? <PinOff size={14} aria-hidden /> : <Pin size={14} aria-hidden />}
          onClick={(e) => {
            e.stopPropagation();
            if (pinned) unpinNavView(view.key);
            else pinNavView(view.key);
            onChange();
          }}
        />
      ) : null}
    </div>
  );
}

export function PluginAppsPage() {
  const { nav, status } = usePluginViews();
  const navigate = useNavigate();
  const [prefs, setPrefs] = useState<NavPrefs>(readNavPrefs);
  return (
    <div data-testid="bbc-plugin-apps" style={{ height: '100%', overflowY: 'auto', padding: '20px 24px' }}>
      <Typography.Title level={5} style={{ marginTop: 0, marginBottom: 4 }}>
        应用
      </Typography.Title>
      <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginBottom: 16 }}>
        已安装插件的界面。图钉 = 固定到左侧导航栏；栏内放不下时从这里打开
      </Typography.Text>
      {status === 'pending' ? (
        <Typography.Text type="secondary" style={{ fontSize: 13 }}>
          正在读取…
        </Typography.Text>
      ) : nav.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 13 }}>
          还没有带界面的插件——安装后会出现在这里
        </Typography.Text>
      ) : (
        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(220px, 1fr))', gap: 10 }}>
          {nav.map((v) => (
            <AppTile key={v.key} view={v} prefs={prefs} onChange={() => setPrefs(readNavPrefs())} />
          ))}
        </div>
      )}
      <div style={{ marginTop: 20 }}>
        <Button onClick={() => navigate('/agent/plugins')}>
          管理插件
        </Button>
      </div>
    </div>
  );
}
