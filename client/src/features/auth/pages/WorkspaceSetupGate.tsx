/**
 * 根工作空间初始化向导（D40 增量四次收正，2026-11-27）：App 启动最开始检测
 * 规范目录地址索引（workspace-root.json）缺失 → 全屏本页，一次性选择**根工作
 * 空间**位置——所有账号的数据都存这一处（按账号 u-{uid} 隔离），不分用户设置。
 * 默认 ~/.baobaochat（家目录、可见好找），可选其它盘（数据大，Windows 建议避开
 * 系统盘）。完成=workspace_root_set（未初始化同位幂等：选默认只落索引不搬移）
 * → onDone() 解除门禁。浏览器 dev / 壳旧版本无此命令：不进本页。
 */

import { useEffect, useState } from 'react';
import { Card, Flex, Space, Typography, message } from 'antd';
import { Database, FolderOpen, HardDrive, RotateCcw } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDirectory } from '@tauri-apps/plugin-dialog';
import { Button } from '../../../shared/ui/Button';

interface WorkspaceRootInfo {
  initialized: boolean;
  root: string;
  defaultRoot: string;
}

export function WorkspaceSetupGate({ onDone }: { onDone: () => void }) {
  const [info, setInfo] = useState<WorkspaceRootInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [picked, setPicked] = useState<string | null>(null);

  // 拉取默认根展示（失败=壳不可用，按钮回落写死默认路径）
  useEffect(() => {
    void (async () => {
      try {
        setInfo(await invoke<WorkspaceRootInfo>('workspace_root_get'));
      } catch {
        setInfo({ initialized: true, root: '', defaultRoot: '~/.baobaochat' });
      }
    })();
  }, []);

  // 轻提示用 antd 静态 message（与设置页同款卡、main.tsx 全局兜底同口径）。勿用
  // App.useApp()：全仓没有挂 antd <App> Provider，本页又在路由树之外单独渲染，
  // useApp() 取到的是空对象——2026-11-30 Windows 真机「点使用所选目录无任何响应」
  // 的根因（成功/失败两路提示都抛 TypeError：onDone 被跳过、报错被吞）。解禁与提示
  // 解耦：提示出任何问题都不得拦住门禁解除；失败路径只留壳侧原文，不再叠二次异常
  const complete = async (root: string) => {
    setBusy(true);
    try {
      await invoke('workspace_root_set', { newRoot: root });
    } catch (e) {
      message.error(String(e));
      return;
    } finally {
      setBusy(false);
    }
    void message.success('工作空间已就绪');
    onDone();
  };

  const pick = async () => {
    try {
      const dir = await openDirectory({
        directory: true,
        title: '选择根工作空间位置（空目录或新路径）',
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
              选择 BaobaoChat 的数据存储位置
            </Typography.Title>
          </Space>
          <Typography.Text type="secondary">
            所有账号的会话记录、对话历史、定时任务、agent 记忆和任务文件都会保存在这一处
            （各账号相互隔离），随使用逐渐占用磁盘空间。默认位置为{' '}
            <Typography.Text code>{info?.defaultRoot || '~/.baobaochat'}</Typography.Text>
            ；如果系统盘（Windows 通常是 C 盘）空间紧张，建议选择其它盘符下的空目录。
          </Typography.Text>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            位置之后可随时在「设置 · 通用 · 工作空间存储位置」整体迁移，所有账号的数据会一并搬过去。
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
            {/* 仅用户自选过目录后才出现：清掉自选回到默认（「已选择」行隐去、确认文案回到「使用默认位置」） */}
            {picked && (
              <Button
                variant="secondary"
                icon={<RotateCcw size={14} />}
                disabled={busy}
                onClick={() => setPicked(null)}
                data-testid="workspace-setup-reset"
              >
                恢复默认
              </Button>
            )}
            <Button
              variant="primary"
              icon={<HardDrive size={14} />}
              disabled={busy}
              loading={busy}
              onClick={() => void complete(picked ?? info?.defaultRoot ?? '~/.baobaochat')}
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
