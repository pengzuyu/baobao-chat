/**
 * 设置 · 通用「工作空间存储位置」卡（D40 增量四次收正，2026-11-27）：
 * 根工作空间 = 所有账号数据共居的一处（按账号 u-{uid} 隔离），默认
 * ~/.baobaochat，启动向导一次性定位，此处可整体迁移动到任意盘符（Windows
 * 下 AppData 不再占 C 盘）。壳侧 workspace_root_get/set/reset：运行中守卫 →
 * 全部用户一起搬移（同卷 rename/跨卷拷贝）→ 杀 RT + 跟随者重绑 → 索引重写。
 * 浏览器 dev 环境无壳命令：整卡降级说明文案。
 */

import { useCallback, useEffect, useState } from 'react';
import { Card, Space, Typography, message } from 'antd';
import { FolderOpen, RotateCcw } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';
import { Button } from '../../../shared/ui/Button';

interface WorkspaceRootInfo {
  initialized: boolean;
  root: string;
  defaultRoot: string;
  isDefault: boolean;
  loggedIn: boolean;
  userDir: string | null;
  agentWorkspace: string | null;
  workspaceEnvPinned: boolean;
}

interface RelocateResult {
  root: string;
}

/** Tauri 宿主可用性（与 agent/bridge/tauri 同判定口径） */
function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function WorkspaceLocationSection() {
  const [info, setInfo] = useState<WorkspaceRootInfo | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const v = await invoke<WorkspaceRootInfo>('workspace_root_get');
      setInfo(v);
    } catch {
      setInfo(null); // 浏览器 dev 无此命令：降级文案
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const relocate = async (target?: string) => {
    if (busy) return;
    let dir = target;
    if (!dir) {
      try {
        const picked = await openDirectory({
          directory: true,
          title: '选择根工作空间位置（选空目录或新路径，所有账号一起迁移）',
        });
        if (typeof picked !== 'string' || !picked) return; // 用户取消
        dir = picked;
      } catch {
        return;
      }
    }
    setBusy(true);
    try {
      const rep = await invoke<RelocateResult>('workspace_root_set', { newRoot: dir });
      void message.success(`工作空间已迁移至 ${rep.root}`);
    } catch (e) {
      void message.error(String(e));
    } finally {
      setBusy(false);
      void refresh();
    }
  };

  const resetLocation = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const rep = await invoke<RelocateResult>('workspace_root_reset');
      void message.success(`已回默认位置 ${rep.root}`);
    } catch (e) {
      void message.error(String(e));
    } finally {
      setBusy(false);
      void refresh();
    }
  };

  if (!isTauri() || !info) {
    return (
      <Card size="small" title="工作空间存储位置">
        <Typography.Text type="secondary">
          桌面端可用：所有账号的数据集中存于一处（各账号相互隔离），可整体迁移到任意盘符
        </Typography.Text>
      </Card>
    );
  }

  return (
    <Card size="small" title="工作空间存储位置">
      <Space direction="vertical" size={8} style={{ width: '100%' }}>
        <Typography.Text style={{ wordBreak: 'break-all' }}>
          当前位置：{info.root}
          {!info.isDefault && (
            <Typography.Text type="warning">（已自定位置，默认 {info.defaultRoot}）</Typography.Text>
          )}
          {!info.initialized && (
            <Typography.Text type="warning">（未初始化——重启应用将进入位置选择向导）</Typography.Text>
          )}
        </Typography.Text>
        <Typography.Text type="secondary" style={{ wordBreak: 'break-all', fontSize: 12 }}>
          所有账号的会话记录、agent 记忆、定时任务、任务文件都集中存于此（按账号相互隔离）。
          更改会**全部账号一起迁移**（期间需无运行中的会话与定时任务，完成后 Agent 进程自动重启）
          {info.workspaceEnvPinned && '；当前由环境变量 BBC_RT_DEFAULT_WORKSPACE 钉死，搬移不可用'}
        </Typography.Text>
        <Space size={8}>
          <Button
            variant="secondary"
            size="small"
            icon={<FolderOpen size={12} />}
            disabled={busy || info.workspaceEnvPinned}
            onClick={() => void relocate()}
            data-testid="workspace-location-change"
          >
            {busy ? '迁移中…' : '更改位置…'}
          </Button>
          {!info.isDefault && (
            <Button
              variant="secondary"
              size="small"
              icon={<RotateCcw size={12} />}
              disabled={busy || info.workspaceEnvPinned}
              onClick={() => void resetLocation()}
              data-testid="workspace-location-reset"
            >
              回默认位置
            </Button>
          )}
        </Space>
      </Space>
    </Card>
  );
}
