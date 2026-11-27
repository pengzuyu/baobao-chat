/**
 * 设置 · 通用「工作空间存储位置」卡（D40 增量，2026-11-27 二次拍板）：
 * 账号数据根（会话库/记忆/定时任务/技能/插件）+ 默认工作区可整体挪到任意位置
 * ——Windows 上 AppData 全在 C 盘，用户可指到其它盘；~/.baobaochat 只留地址
 * 索引（accounts/<uid>.json）。壳侧 workspace_location_get/set/reset：
 * 运行中守卫 → 整目录搬移（同卷 rename/跨卷拷贝）→ 杀 RT + 跟随者重绑
 * （定时任务/附件授权，与换账号同一条链）→ 索引重写。
 * 浏览器 dev 环境无壳命令：整卡降级说明文案。
 */

import { useCallback, useEffect, useState } from 'react';
import { Card, Space, Typography, message } from 'antd';
import { FolderOpen, RotateCcw } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';
import { Button } from '../../../shared/ui/Button';

interface WorkspaceLocation {
  uid: string;
  loggedIn: boolean;
  /** 地址索引存在=已初始化（缺失=首次登录走 setup 向导） */
  initialized: boolean;
  userDir: string | null;
  /** 当前生效的数据根父目录（索引指向；未初始化为 null） */
  dataRoot: string | null;
  defaultDataRoot: string;
  isDefault: boolean;
  agentWorkspace: string | null;
  workspaceEnvPinned: boolean;
}

interface RelocateResult {
  userDir: string;
  agentWorkspace: string;
}

/** Tauri 宿主可用性（与 agent/bridge/tauri 同判定口径） */
function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function WorkspaceLocationSection() {
  const [info, setInfo] = useState<WorkspaceLocation | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const v = await invoke<WorkspaceLocation>('workspace_location_get');
      setInfo(v);
    } catch {
      setInfo(null); // 浏览器 dev 无此命令：降级文案
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const relocate = async (target?: string) => {
    if (!info?.loggedIn || busy) return;
    let dir = target;
    if (!dir) {
      try {
        const picked = await openDirectory({
          directory: true,
          title: '选择工作空间存储位置（选空目录或新路径）',
        });
        if (typeof picked !== 'string' || !picked) return; // 用户取消
        dir = picked;
      } catch {
        return;
      }
    }
    setBusy(true);
    try {
      const rep = await invoke<RelocateResult>('workspace_location_set', { newRoot: dir });
      void message.success(`工作空间已迁移至 ${rep.userDir}`);
    } catch (e) {
      void message.error(String(e));
    } finally {
      setBusy(false);
      void refresh();
    }
  };

  const resetLocation = async () => {
    if (!info?.loggedIn || busy) return;
    setBusy(true);
    try {
      const rep = await invoke<RelocateResult>('workspace_location_reset');
      void message.success(`已回默认位置 ${rep.userDir}`);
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
          桌面端可用：会话记录、任务文件等随登录账号存放，可整体挪动到任意盘符（Windows 下 AppData 不再占 C 盘）
        </Typography.Text>
      </Card>
    );
  }

  return (
    <Card size="small" title="工作空间存储位置">
      <Space direction="vertical" size={8} style={{ width: '100%' }}>
        {!info.loggedIn ? (
          <Typography.Text type="secondary">登录后可查看与调整（位置随登录账号各自独立）</Typography.Text>
        ) : (
          <>
            <Typography.Text style={{ wordBreak: 'break-all' }}>
              当前位置：{info.userDir ?? '—'}
              {!info.isDefault && info.dataRoot && (
                <Typography.Text type="warning">（已自定位置，数据根 {info.dataRoot}）</Typography.Text>
              )}
              {info.loggedIn && !info.initialized && (
                <Typography.Text type="warning">（未初始化——重新登录将进入位置选择向导）</Typography.Text>
              )}
            </Typography.Text>
            <Typography.Text type="secondary" style={{ wordBreak: 'break-all', fontSize: 12 }}>
              存放：会话记录与对话历史、agent 记忆、定时任务、技能与插件{info.agentWorkspace ? `、任务文件区（${info.agentWorkspace}）` : ''}
              。更改会整体搬移现有数据（期间需无运行中的会话与定时任务，完成后 Agent 进程自动重启）
              {info.workspaceEnvPinned && '；当前工作区由环境变量 BBC_RT_DEFAULT_WORKSPACE 钉死，搬移不可用'}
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
          </>
        )}
      </Space>
    </Card>
  );
}
