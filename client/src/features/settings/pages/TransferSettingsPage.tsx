/**
 * 设置 · 传输（D01 §4.2 / D06 传输管理器 / D13 接线）：
 * - 下载目录：2026-12-03 起跟随当前账号的工作空间（<根工作空间>/u-{uid}/workspace/downloads，
 *   按账号隔离、迁移工作空间时一并搬走）——本页只展示壳侧解析出的实际位置并可打开；要改
 *   位置去「通用」里迁移工作空间根。原「默认下载目录」设备级选项（~/Downloads/<APP_NAME>，
 *   tauri-plugin-dialog 选目录）与之冲突且从未被消费，已退役。
 * - 上/下载限速：Select 挂 onChange 真下发到 transfer store（持久化）；
 *   分块节流实现随 Rust 传输引擎（fetch/XHR 无原生限速，登记）。
 * D26-O3：卡片壳→Card、行→List.Item、目录输入→Input（settings- 系自研类与 doc-link-btn 退役）。
 */

import { useEffect, useState, type ReactNode } from 'react';
import { Card, List, Select, Typography } from 'antd';
import { FolderOpen } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { Button } from '../../../shared/ui/Button';
import { revealPath } from '../../../shared/attachments';
import { useTransferStore, type SpeedLimit } from '../../../shared/store/transfer';

const LIMIT_OPTIONS = [
  { value: 'none', label: '不限速' },
  { value: '1', label: '1 MB/s' },
  { value: '4', label: '4 MB/s' },
  { value: '10', label: '10 MB/s' },
];

/** Tauri 宿主可用性（与 agent/bridge/tauri 同判定口径） */
function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function TransferSettingsPage() {
  const pref = useTransferStore((s) => s.pref);
  const setUpLimit = useTransferStore((s) => s.setUpLimit);
  const setDownLimit = useTransferStore((s) => s.setDownLimit);
  // 下载目录实际位置：壳侧按当前登录用户解析（未登录/纯浏览器为空，行内降级为说明文字）
  const [dlDir, setDlDir] = useState('');
  const [dlErr, setDlErr] = useState('');
  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    invoke<{ path: string }>('sys_downloads_dir')
      .then((rep) => {
        if (alive) setDlDir(rep.path);
      })
      .catch((e: unknown) => {
        if (alive) setDlErr(e instanceof Error ? e.message : String(e));
      });
    return () => {
      alive = false;
    };
  }, []);

  const dirDesc = dlErr
    ? `当前不可用：${dlErr}`
    : dlDir
      ? '聊天里下载的文件保存到这里——跟随当前账号的工作空间（按账号隔离；要改位置请在「通用」里迁移工作空间）'
      : isTauri()
        ? '登录后可查看（跟随当前账号的工作空间）'
        : '桌面壳功能：下载位置跟随当前账号的工作空间';

  const dirControl: ReactNode = dlDir ? (
    <Button
      variant="secondary"
      size="small"
      icon={<FolderOpen size={12} />}
      onClick={() => void revealPath(dlDir).catch(() => undefined)}
      data-testid="transfer-dir-pick"
      title={`${dlDir}（点击打开）`}
    >
      {dlDir}
    </Button>
  ) : (
    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
      —
    </Typography.Text>
  );
  const rows: Array<{ key: string; name: string; desc: string; control: ReactNode }> = [
    {
      key: 'dir',
      name: '下载目录',
      desc: dirDesc,
      control: dirControl,
    },
    {
      key: 'up',
      name: '上传限速',
      desc: '大文件上传对带宽的占用上限（引擎分块节流随阶段二生效）',
      control: (
        <Select
          size="small"
          value={pref.upLimit}
          style={{ width: 140 }}
          options={LIMIT_OPTIONS}
          data-testid="transfer-up-limit"
          onChange={(v) => setUpLimit(v as SpeedLimit)}
        />
      ),
    },
    {
      key: 'down',
      name: '下载限速',
      desc: '同步/下载流量的带宽上限（引擎分块节流随阶段二生效）',
      control: (
        <Select
          size="small"
          value={pref.downLimit}
          style={{ width: 140 }}
          options={LIMIT_OPTIONS}
          data-testid="transfer-down-limit"
          onChange={(v) => setDownLimit(v as SpeedLimit)}
        />
      ),
    },
  ];

  return (
    <div data-testid="settings-transfer">
      <Typography.Title level={5} style={{ margin: 0, marginBottom: 16 }}>
        传输
      </Typography.Title>

      <Card size="small">
        <List
          size="small"
          split
          dataSource={rows}
          renderItem={(row) => (
            <List.Item key={row.key} actions={[row.control]}>
              <div>
                <div>{row.name}</div>
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {row.desc}
                </Typography.Text>
              </div>
            </List.Item>
          )}
        />
      </Card>
    </div>
  );
}
