/**
 * 工作空间初始化向导（D40 增量三次收正，2026-11-27）：首次登录检测到地址索引
 * 缺失（workspace_location_get.initialized=false）→ 登录链置 needsSetup → 本页
 * 全屏替代主界面。选择该账号的数据存储位置（会话记录/任务文件/记忆等，随使用
 * 增长占用空间；Windows 建议选非系统盘）——一键「使用默认位置」或自选目录。
 * 完成=workspace_location_set（未初始化同位初始化幂等：选默认只落索引不搬移）
 * → finishWorkspaceSetup() 解除门禁。浏览器 dev / 壳旧版本无此命令：不进本页。
 */

import { useEffect, useState } from 'react';
import { Card, Flex, Space, Typography, App } from 'antd';
import { Database, FolderOpen, HardDrive } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';
import { Button } from '../../../shared/ui/Button';
import { finishWorkspaceSetup, useAuthStore } from '../store/auth';

interface WorkspaceLocationInfo {
  initialized: boolean;
  userDir: string | null;
  defaultDataRoot: string;
  agentWorkspace: string | null;
}

export function WorkspaceSetupGate() {
  const userName = useAuthStore((s) => s.user?.name);
  const { message } = App.useApp();
  const [info, setInfo] = useState<WorkspaceLocationInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [picked, setPicked] = useState<string | null>(null);

  // 拉取默认位置展示（失败=壳不可用，按钮回落写死默认路径；needsSetup 门禁本身
  // 由登录链检测置位，此处仅取展示数据）
  useEffect(() => {
    void (async () => {
      try {
        setInfo(await invoke<WorkspaceLocationInfo>('workspace_location_get'));
      } catch {
        setInfo({
          initialized: true,
          userDir: null,
          defaultDataRoot: '',
          agentWorkspace: null,
        });
      }
    })();
  }, []);

  const complete = async (root: string) => {
    setBusy(true);
    try {
      await invoke('workspace_location_set', { newRoot: root });
      void message.success('工作空间已就绪');
      finishWorkspaceSetup();
    } catch (e) {
      void message.error(String(e));
    } finally {
      setBusy(false);
    }
  };

  const pick = async () => {
    try {
      const dir = await openDirectory({
        directory: true,
        title: '选择数据存储位置（空目录或新路径）',
      });
      if (typeof dir === 'string' && dir) setPicked(dir);
    } catch {
      /* 用户取消 */
    }
  };

  return (
    <Flex align="center" justify="center" style={{ height: '100vh', background: '#f5f6f8' }}>
      <Card style={{ width: 520 }}>
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <Space size={10}>
            <Database size={22} />
            <Typography.Title level={4} style={{ margin: 0 }}>
              选择你的数据存储位置
            </Typography.Title>
          </Space>
          <Typography.Text type="secondary">
            {userName ? `${userName}，欢迎！` : '欢迎！'}你的会话记录、对话历史、定时任务、agent
            记忆和任务文件都会保存在这个位置，随使用逐渐占用磁盘空间。程序默认放在{' '}
            <Typography.Text code>{info?.defaultDataRoot || '~/.baobaochat/data'}</Typography.Text>
            ；如果你的系统盘（Windows 通常是 C 盘）空间紧张，建议选择其它盘符下的空目录。
          </Typography.Text>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            位置之后可随时在「设置 · 通用 · 工作空间存储位置」整体迁移动，已有数据会一并搬过去。
          </Typography.Text>
          {picked && (
            <Typography.Text style={{ wordBreak: 'break-all' }}>
              已选择：<Typography.Text code>{picked}</Typography.Text>
            </Typography.Text>
          )}
          <Flex gap={8} justify="end">
            <Button variant="secondary" icon={<FolderOpen size={14} />} disabled={busy} onClick={() => void pick()}>
              选择其它目录…
            </Button>
            <Button
              variant="primary"
              icon={<HardDrive size={14} />}
              disabled={busy}
              loading={busy}
              onClick={() => void complete(picked ?? info?.defaultDataRoot ?? '~/.baobaochat/data')}
              data-testid="workspace-setup-confirm"
            >
              {busy ? '初始化中…' : picked ? '使用所选目录' : '使用默认位置'}
            </Button>
          </Flex>
        </Space>
      </Card>
    </Flex>
  );
}
