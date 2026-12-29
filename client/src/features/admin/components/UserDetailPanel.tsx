/**
 * 用户详情面板（组织用户页选中用户时的右栏）：基本信息 + 所属组织调整 + 账号操作。
 * - 数据：服务端没有单用户 GET——按工号在用户列表接口里精确搜回该行（含 roles/email/
 *   status/disabled_at）；通讯录行（DirectoryUser）补部门归属。禁用后用户从通讯录消失，
 *   面板用 known ref 记住工号继续搜（同实例同 uid，父页以 key={uid} 重挂）。
 * - 所属组织：下拉直接换部门（服务端原子换主部门；也可在左侧拖拽）。
 */

import { useRef } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Avatar, Descriptions, Flex, Select, Space, Tag, Typography, theme } from 'antd';
import { RotateCcw, Trash2 } from 'lucide-react';
import { Button } from '../../../shared/ui/Button';
import { fetchUsers } from '../api/admin';
import type { DirectoryUser } from '../../contacts/api/contacts';
import type { AdminUser } from '../model/types';

export function UserDetailPanel({
  uid,
  dir,
  seed,
  flat,
  orgLabel,
  moveBusy,
  onMove,
  onRename,
  onToggle,
  onDelete,
  onRestore,
  deleteReady,
  onOpenRole,
}: {
  uid: string;
  /** 通讯录行（启用中账号才有；含主部门/路径） */
  dir: DirectoryUser | null;
  /** 列表行带入的种子（表格点姓名进来时已有 AdminUser，组织树点进来为 null） */
  seed: AdminUser | null;
  flat: { id: string; name: string; depth: number }[];
  /** 所属组织路径文案（部门链名；未挂组织为空串） */
  orgLabel: string;
  moveBusy: boolean;
  onMove: (u: { uid: string; display_name: string }, deptId: string) => void;
  onRename: (u: AdminUser) => void;
  onToggle: (u: AdminUser) => void;
  onDelete: (u: AdminUser) => void;
  onRestore: (u: AdminUser) => void;
  deleteReady: (u: AdminUser) => { ok: boolean; tip: string };
  onOpenRole: (r: { id: string; name: string }) => void;
}) {
  const { token } = theme.useToken();
  // 工号兜底记忆：禁用后通讯录不再返回该用户（dir 变 null），详情查询仍需要工号
  const known = useRef({ empno: '', name: '' });
  if (dir) known.current = { empno: dir.employee_no, name: dir.display_name };
  else if (seed) known.current = { empno: seed.employee_no, name: seed.display_name };
  const empno = known.current.empno;
  const displayName = known.current.name || uid.slice(0, 8);

  const detailQ = useQuery({
    queryKey: ['admin', 'user-detail', uid, empno],
    enabled: !!empno,
    queryFn: async () => {
      const page = await fetchUsers({ keyword: empno, limit: 50 });
      return page.items.find((x) => x.id === uid) ?? null;
    },
  });
  // 详情未回来时先用种子/通讯录兜底（避免白屏）；状态未知按启用（操作按钮由详情回来校准）
  const u: AdminUser | null =
    detailQ.data ?? (seed && seed.id === uid ? seed : null) ?? (dir ? { id: dir.uid, employee_no: dir.employee_no, display_name: dir.display_name, status: 1, scopes: [] } : null);
  const status = u?.status ?? 1;
  const roles = u?.roles ?? [];
  const deleteInfo = u ? deleteReady(u) : { ok: false, tip: '用户详情加载中…' };
  const deptId = dir?.dept_id ?? '';

  return (
    <Space direction="vertical" size={16} style={{ width: '100%', maxWidth: 720 }} data-testid="dir-user-detail">
      <Flex align="center" gap={12}>
        <Avatar size={44} style={{ background: token.colorPrimary, flex: 'none' }}>
          {displayName.slice(0, 1)}
        </Avatar>
        <div style={{ minWidth: 0 }}>
          <Flex align="center" gap={8} wrap>
            <Typography.Title level={5} style={{ margin: 0 }}>
              {displayName}
            </Typography.Title>
            {status === 3 ? (
              <Tag data-testid="user-status-deleted">已注销</Tag>
            ) : (
              <Tag color={status === 1 ? 'green' : 'red'}>{status === 1 ? '启用' : '禁用'}</Tag>
            )}
            {u?.super_admin ? <Tag color="gold">超级管理员</Tag> : null}
            {detailQ.isFetching ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                加载中…
              </Typography.Text>
            ) : null}
          </Flex>
          <Typography.Text type="secondary">{empno || '—'}</Typography.Text>
        </div>
      </Flex>

      {detailQ.isError ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          用户详情加载失败（下方账号操作可能不完整，可切走再切回重试）
        </Typography.Text>
      ) : null}

      <Descriptions
        column={1}
        size="small"
        bordered
        labelStyle={{ width: 92 }}
        items={[
          { key: 'empno', label: '工号', children: <Typography.Text code>{empno || '—'}</Typography.Text> },
          { key: 'email', label: '邮箱', children: u?.email ? <Typography.Text code>{u.email}</Typography.Text> : '—' },
          { key: 'org', label: '所属组织', children: orgLabel || '未挂组织（未分组）' },
          {
            key: 'roles',
            label: '角色',
            children:
              roles.length > 0 ? (
                <Space size={4} wrap>
                  {roles.map((r) => (
                    <Tag
                      key={r.role_id}
                      color="geekblue"
                      style={{ cursor: 'pointer', marginInlineEnd: 0 }}
                      onClick={() => onOpenRole({ id: r.role_id, name: r.role_name })}
                      data-testid="user-detail-role-tag"
                    >
                      {r.role_name}
                    </Tag>
                  ))}
                </Space>
              ) : (
                '—'
              ),
          },
        ]}
      />

      {/* 所属组织调整：下拉换部门（与左侧拖拽等价；服务端原子换主部门） */}
      <Flex align="center" gap={8} wrap>
        <Typography.Text>调整所属组织</Typography.Text>
        <Select
          value={deptId}
          loading={moveBusy}
          disabled={moveBusy}
          style={{ width: 260 }}
          onChange={(v: string) => onMove({ uid, display_name: displayName }, v)}
          data-testid="user-detail-dept-select"
          options={[
            { value: '', label: '不挂组织（未分组）' },
            ...flat.map((d) => ({ value: d.id, label: `${'　'.repeat(d.depth)}${d.name}` })),
          ]}
        />
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          换主部门（旧主部门移出，兼属的次部门保留）；也可在左侧把姓名拖到组织上
        </Typography.Text>
      </Flex>

      {/* 账号操作 */}
      {status === 3 ? (
        <Flex gap={8}>
          <Button variant="secondary" icon={<RotateCcw size={13} />} onClick={() => u && onRestore(u)} data-testid="user-detail-restore">
            恢复（回禁用态）
          </Button>
        </Flex>
      ) : u ? (
        <Space wrap size={8}>
          <Button variant="secondary" onClick={() => onRename(u)} data-testid="user-detail-rename">
            改名（重置工号/邮箱）
          </Button>
          {status === 1 ? (
            <Button variant="danger" onClick={() => onToggle(u)} data-testid="user-detail-toggle">
              禁用
            </Button>
          ) : (
            <Button variant="secondary" onClick={() => onToggle(u)} data-testid="user-detail-toggle">
              启用
            </Button>
          )}
          <Button
            variant="text"
            danger
            disabled={!deleteInfo.ok}
            title={deleteInfo.tip}
            icon={<Trash2 size={13} />}
            onClick={() => onDelete(u)}
            data-testid="user-detail-delete"
          >
            删除
          </Button>
        </Space>
      ) : (
        <Typography.Text type="secondary">未取到该用户的管理端详情——账号操作不可用，请稍后重试</Typography.Text>
      )}
    </Space>
  );
}
