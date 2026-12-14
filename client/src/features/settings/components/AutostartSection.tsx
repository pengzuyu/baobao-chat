/**
 * 设置 · 通用「开机自启」卡（2026-12-09）：登录系统后自动拉起 BaobaoChat。壳侧
 * sys_get_autostart / sys_set_autostart 走各平台原生登录项（Windows 注册表 Run 键 /
 * macOS LaunchAgent / Linux XDG autostart），默认开（2026-12-26：首次启动自动登记
 * 一次，此后跟随用户操作、关掉后不再自动重开）。开关状态=系统登记项是否存在；
 * 入口指向当前可执行文件——应用放在会被移动/清理的位置（AppImage 放下载目录、dev 构建
 * 在 target/）时登录找不到即不生效，关掉再开一次即按新位置重写。
 * 浏览器 dev 环境无壳命令：整卡降级说明文案（同 WorkspaceLocationSection 口径）。
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { Card, Flex, Space, Switch, Typography, message } from 'antd';
import { Power } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';

interface AutostartState {
  enabled: boolean;
  /** 登录时系统将启动的可执行文件 */
  path: string;
}

/** Tauri 宿主可用性（与 WorkspaceLocationSection 同判定口径） */
function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function AutostartSection() {
  const [state, setState] = useState<AutostartState | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      setState(await invoke<AutostartState>('sys_get_autostart'));
    } catch (e) {
      setState(null);
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    void refresh();
  }, [refresh]);

  const toggle = async (enable: boolean) => {
    if (busy || !state) return;
    setBusy(true);
    try {
      await invoke('sys_set_autostart', { enable });
      setState({ ...state, enabled: enable });
    } catch (e) {
      void message.error(String(e));
    } finally {
      setBusy(false);
    }
  };

  let body: ReactNode;
  if (!isTauri()) {
    body = (
      <Typography.Text type="secondary">桌面端可用：登录系统后自动启动 BaobaoChat</Typography.Text>
    );
  } else if (!state) {
    body = <Typography.Text type="danger">{error || '加载中…'}</Typography.Text>;
  } else {
    body = (
      <Flex align="center" gap={12}>
        <div style={{ flex: 1, minWidth: 0 }}>
          <div>登录系统后自动启动 BaobaoChat</div>
          <Typography.Text type="secondary" style={{ fontSize: 12, wordBreak: 'break-all' }}>
            启动入口：{state.path}（应用移动位置后需关闭再打开一次）
          </Typography.Text>
        </div>
        <Switch
          size="small"
          checked={state.enabled}
          loading={busy}
          onChange={(v) => void toggle(v)}
          data-testid="autostart-switch"
        />
      </Flex>
    );
  }

  return (
    <Card size="small" title={<Space size={6}><Power size={14} /> 开机自启</Space>}>
      {body}
    </Card>
  );
}
