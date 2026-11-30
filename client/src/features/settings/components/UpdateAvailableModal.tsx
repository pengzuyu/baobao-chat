/**
 * 新版本自动提醒弹窗（2026-11-29 拍板：登录后+启动双时机提醒、中央 Modal 触达）。
 * 与「设置·关于」共享 updater store：自动检查发现新版 → promptOpen 置位弹出（挂
 * MainLayout——登录后才有，登录页不弹）；「稍后」只关弹窗不丢 available，关于页
 * 仍可继续更新；下载→安装→重启流程复用 store（与关于页操作状态同源互不冲突）。
 * 必须显式点按钮关闭（maskClosable/keyboard/closable 全禁）——拍板「必须点掉才消失」。
 */

import { Alert, Modal, Progress, Typography } from 'antd';
import type { ReactNode } from 'react';
import { Button } from '../../../shared/ui/Button';
import { useUpdaterStore } from '../updater';

const MB = 1024 * 1024;

export function UpdateAvailableModal() {
  const available = useUpdaterStore((s) => s.available);
  const promptOpen = useUpdaterStore((s) => s.promptOpen);
  const downloading = useUpdaterStore((s) => s.downloading);
  const readyToInstall = useUpdaterStore((s) => s.readyToInstall);
  const progress = useUpdaterStore((s) => s.progress);
  const error = useUpdaterStore((s) => s.error);
  const download = useUpdaterStore((s) => s.download);
  const installAndRelaunch = useUpdaterStore((s) => s.installAndRelaunch);
  const dismissPrompt = useUpdaterStore((s) => s.dismissPrompt);

  const percent =
    progress && progress.total ? Math.min(100, Math.round((progress.received / progress.total) * 100)) : undefined;

  // 主按钮状态机（可用→下载 / 下载中→禁用 / 错误→重试——已装态重试安装、未装态重试下载；
  // readyToInstall 常态下不会停留：download() 完成即自动 installAndRelaunch，此分支仅兜底）
  let primary: ReactNode;
  if (downloading) {
    primary = (
      <Button key="primary" disabled>
        下载中…
      </Button>
    );
  } else if (error && readyToInstall) {
    primary = (
      <Button key="primary" onClick={() => void installAndRelaunch()}>
        重试安装
      </Button>
    );
  } else if (error) {
    primary = (
      <Button key="primary" onClick={() => void download()}>
        重试下载
      </Button>
    );
  } else if (readyToInstall) {
    primary = (
      <Button key="primary" onClick={() => void installAndRelaunch()}>
        重启并安装
      </Button>
    );
  } else {
    primary = (
      <Button key="primary" onClick={() => void download()}>
        立即更新
      </Button>
    );
  }

  return (
    <Modal
      open={promptOpen && !!available}
      title={`发现新版本 v${available?.version ?? ''}`}
      width={480}
      maskClosable={false}
      keyboard={false}
      closable={false}
      footer={
        downloading
          ? [primary] // 下载中不给「稍后」：防误关后进度无处可看（关于页可接手）
          : [
              <Button key="later" variant="secondary" onClick={dismissPrompt}>
                稍后
              </Button>,
              primary,
            ]
      }
    >
      {available?.date ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          发布于 {new Date(available.date).toLocaleString()}
        </Typography.Text>
      ) : null}

      {/* 变更说明（发布登记的 notes；空则给兜底文案） */}
      <Typography.Paragraph type="secondary" style={{ marginTop: 8, marginBottom: 0, whiteSpace: 'pre-wrap' }}>
        {available?.notes || '本次更新包含功能改进与问题修复。'}
      </Typography.Paragraph>

      {/* 下载完成确认态（对齐关于页范式：等用户显式点「重启并安装」，不自动重启） */}
      {readyToInstall && !error ? (
        <Typography.Text style={{ display: 'block', marginTop: 8 }}>下载完成，点击「重启并安装」完成更新。</Typography.Text>
      ) : null}

      {downloading && progress ? (
        <Progress
          percent={percent}
          status={percent === undefined ? 'active' : undefined}
          format={() =>
            percent === undefined
              ? `${(progress.received / MB).toFixed(1)} MB`
              : `${(progress.received / MB).toFixed(1)} / ${((progress.total ?? 0) / MB).toFixed(1)} MB`
          }
          style={{ marginTop: 8 }}
        />
      ) : null}

      {error ? (
        <Alert
          type="error"
          showIcon
          style={{ marginTop: 8 }}
          message={
            <>
              更新失败：{error}
              {/* Linux webview UA 含 "Linux"（macOS/Windows 分别含 Mac/Win）；非 AppImage
                  不支持应用内自更新，引导去关于页官网下载（同 AboutPage UpdateCard） */}
              {/Linux/.test(navigator.userAgent) ? (
                <div>
                  当前为 Linux 包安装（非 AppImage 不支持应用内自更新），请到「设置 · 关于」的官网下载页获取最新安装包。
                </div>
              ) : null}
            </>
          }
        />
      ) : null}
    </Modal>
  );
}
