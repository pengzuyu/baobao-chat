/**
 * 添加成员弹窗（组织用户页部门视图）：替代原「输入用户 ID 回车挂靠」的生硬入口——
 * 搜索姓名/工号/邮箱选人（复用管理端用户列表接口），勾选「设为主部门」决定归属：
 * - 勾选（默认）：该组织成为主部门，组织树里挂在它下面；
 * - 不勾：仅兼属（次部门，成员表出「主部门」标签为 —）。
 */

import { useEffect, useState } from 'react';
import { Alert, Checkbox, Flex, Input, Modal, Table, Typography } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { attachDeptMember, fetchUsers } from '../api/admin';
import type { AdminUser } from '../model/types';

export function AddMemberModal({
  open,
  deptId,
  deptName,
  onClose,
  onAdded,
}: {
  open: boolean;
  deptId: string;
  deptName: string;
  onClose: () => void;
  onAdded: (u: AdminUser) => void;
}) {
  const [keywordInput, setKeywordInput] = useState('');
  const [keyword, setKeyword] = useState('');
  const [rows, setRows] = useState<AdminUser[] | null>(null);
  const [picked, setPicked] = useState('');
  const [primary, setPrimary] = useState(true);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState('');

  // 打开/换组织即复位
  useEffect(() => {
    if (!open) return;
    setKeywordInput('');
    setKeyword('');
    setRows(null);
    setPicked('');
    setPrimary(true);
    setErr('');
  }, [open, deptId]);

  // 检索（打开即列默认首批，回车/清空重查）
  useEffect(() => {
    if (!open) return;
    let alive = true;
    setRows(null);
    fetchUsers({ keyword: keyword || undefined, limit: 50 })
      .then((p) => {
        if (alive) setRows(p.items);
      })
      .catch((e) => {
        if (!alive) return;
        setRows([]);
        setErr(errText(e, '用户检索失败'));
      });
    return () => {
      alive = false;
    };
  }, [open, keyword]);

  const pickedUser = rows?.find((u) => u.id === picked) ?? null;

  const columns: ColumnsType<AdminUser> = [
    { title: '姓名', dataIndex: 'display_name', width: 110 },
    { title: '工号', dataIndex: 'employee_no', width: 120, render: (v: string) => <Typography.Text code>{v}</Typography.Text> },
    { title: '邮箱', dataIndex: 'email', render: (v: string) => (v ? <Typography.Text code>{v}</Typography.Text> : '—') },
    {
      title: '状态',
      dataIndex: 'status',
      width: 76,
      render: (v: number) => (v === 3 ? '已注销' : v === 1 ? '启用' : '禁用'),
    },
  ];

  const submit = async () => {
    if (!pickedUser) return;
    setBusy(true);
    setErr('');
    try {
      await attachDeptMember(deptId, pickedUser.id, primary);
      onAdded(pickedUser);
    } catch (e) {
      setErr(errText(e, '添加失败（用户不存在？）'));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open={open}
      title={deptName ? `添加成员 · ${deptName}` : '添加成员'}
      onCancel={onClose}
      destroyOnClose
      width={640}
      data-testid="dir-add-member-modal"
      footer={[
        <Button key="cancel" variant="secondary" onClick={onClose}>
          取消
        </Button>,
        <Button key="ok" loading={busy} disabled={!pickedUser} onClick={() => void submit()} data-testid="dir-add-member-submit">
          {primary ? '添加（设为主部门）' : '添加（兼属）'}
        </Button>,
      ]}
    >
      <Flex vertical gap={8} style={{ marginTop: 8 }}>
        <Input.Search
          allowClear
          placeholder="搜索姓名 / 工号 / 邮箱，回车检索"
          value={keywordInput}
          onChange={(e) => setKeywordInput(e.target.value)}
          onSearch={(v) => setKeyword(v.trim())}
          data-testid="dir-add-member-search"
        />
        <Table<AdminUser>
          rowKey="id"
          size="small"
          columns={columns}
          dataSource={rows ?? []}
          loading={rows === null}
          pagination={{ pageSize: 6, hideOnSinglePage: true }}
          locale={{ emptyText: '无匹配用户' }}
          rowSelection={{
            type: 'radio',
            selectedRowKeys: picked ? [picked] : [],
            onChange: (keys) => setPicked(String(keys[0] ?? '')),
          }}
          onRow={(u) => ({ onClick: () => setPicked(u.id), style: { cursor: 'pointer' } })}
        />
        <Checkbox checked={primary} onChange={(e) => setPrimary(e.target.checked)} data-testid="dir-add-member-primary">
          设为主部门（不勾选=仅兼属该组织，组织树仍按原主部门展示）
        </Checkbox>
        {err ? <Alert type="error" showIcon message={err} /> : null}
      </Flex>
    </Modal>
  );
}
