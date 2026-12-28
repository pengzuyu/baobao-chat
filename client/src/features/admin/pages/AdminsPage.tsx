/**
 * 管理员管理（2026-12-31「管理员是身份不是账号」）：
 * - 超级管理员（受保护身份，独立于 RBAC 角色）：来源可追溯（平台初始化/部署配置/运维恢复/超管交接），
 *   部署配置指定的超管后台不可转移（请在 BBC_SUPER_ADMIN_UIDS 里调整）；
 *   当前超管可在此发起「转移超管身份」（口令二次验证 → 原子交接：自己降为普通，对方成为新超管）。
 * - 普通管理员：按角色授权（「管理员」等角色）；「添加管理员」从成员里选人 +
 *   勾选要授予的角色；移除 = 收回对应角色授权行。
 * 本页仅平台超级管理员可操作（服务端 requireSuperAdmin 2001 兜底）。
 */

import { useCallback, useEffect, useMemo, useState } from 'react';
import { Alert, Button, Card, Checkbox, Flex, Input, Modal, Select, Space, Table, Tag, Typography, message } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { ArrowRightLeft, Crown, ShieldCheck, Trash2, UserPlus } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { useAuthStore } from '../../auth/store/auth';
import {
  fetchAdminsOverview,
  fetchRoles,
  fetchUsers,
  grantRole,
  revokeRole,
  transferSuperAdmin,
  type AdminEntry,
  type AdminRole,
  type AdminsOverview,
  type SuperAdminEntry,
} from '../api/admin';

/** 超管来源展示（与服务端 orgapi.SuperAdminSource* 同口径） */
const SOURCE_LABEL: Record<string, string> = {
  init: '平台初始化',
  config: '部署配置',
  cli: '运维恢复',
  transfer: '超管交接',
  legacy: '存量管理员（升级迁移）',
};

const STATUS_LABEL: Record<number, { text: string; color: string }> = {
  1: { text: '正常', color: 'green' },
  2: { text: '禁用', color: 'default' },
  3: { text: '已注销', color: 'red' },
};

interface UserOption {
  value: string;
  label: string;
}

export function AdminsPage() {
  const myUid = useAuthStore((s) => s.user?.uid ?? '');
  const refreshPerms = useAuthStore((s) => s.refreshPerms);

  const [overview, setOverview] = useState<AdminsOverview | null>(null);
  const [roles, setRoles] = useState<AdminRole[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // 成员搜索（下拉候选）
  const [userOptions, setUserOptions] = useState<UserOption[]>([]);
  const [searching, setSearching] = useState(false);

  // 转移超管弹层
  const [transferOpen, setTransferOpen] = useState(false);
  const [transferTo, setTransferTo] = useState<string | undefined>(undefined);
  const [transferPwd, setTransferPwd] = useState('');
  const [transferErr, setTransferErr] = useState<string | null>(null);

  // 添加管理员弹层
  const [addOpen, setAddOpen] = useState(false);
  const [addUid, setAddUid] = useState<string | undefined>(undefined);
  const [addRoleIds, setAddRoleIds] = useState<string[]>([]);
  const [addErr, setAddErr] = useState<string | null>(null);

  const reload = useCallback(async () => {
    setError(null);
    try {
      setOverview(await fetchAdminsOverview());
    } catch (e) {
      setError(errText(e, '加载失败'));
    }
  }, []);

  useEffect(() => {
    void reload();
    fetchRoles()
      .then(setRoles)
      .catch(() => setRoles([]));
  }, [reload]);

  const searchUsers = useCallback(async (kw: string) => {
    setSearching(true);
    try {
      const page = await fetchUsers({ keyword: kw.trim() || undefined, status: 1, limit: 20 });
      setUserOptions(
        page.items.map((u) => ({ value: u.id, label: `${u.display_name}（${u.employee_no}）` })),
      );
    } catch {
      setUserOptions([]);
    } finally {
      setSearching(false);
    }
  }, []);

  const mySuperEntry = useMemo(
    () => overview?.super_admins.find((s) => s.user_id === myUid),
    [overview, myUid],
  );

  /** 可授予的角色（排除普通成员默认角色——普通成员不是管理员身份） */
  const grantableRoles = useMemo(() => roles.filter((r) => r.name !== '普通成员'), [roles]);

  const openTransfer = () => {
    setTransferTo(undefined);
    setTransferPwd('');
    setTransferErr(null);
    void searchUsers('');
    setTransferOpen(true);
  };

  const doTransfer = async () => {
    if (!transferTo) {
      setTransferErr('请选择新超级管理员');
      return;
    }
    if (!transferPwd) {
      setTransferErr('请输入当前账号密码以确认交接');
      return;
    }
    setBusy(true);
    setTransferErr(null);
    try {
      await transferSuperAdmin(transferTo, transferPwd);
      setTransferOpen(false);
      void message.success('超级管理员身份已交接；您的账号现为普通成员');
      await refreshPerms().catch(() => undefined);
      await reload();
    } catch (e) {
      setTransferErr(errText(e, '交接失败'));
    } finally {
      setBusy(false);
    }
  };

  const openAdd = () => {
    setAddUid(undefined);
    setAddRoleIds([]);
    setAddErr(null);
    void searchUsers('');
    setAddOpen(true);
  };

  const doAdd = async () => {
    if (!addUid) {
      setAddErr('请选择成员');
      return;
    }
    if (addRoleIds.length === 0) {
      setAddErr('请至少勾选一个角色');
      return;
    }
    setBusy(true);
    setAddErr(null);
    try {
      let firstErr: string | null = null;
      for (const rid of addRoleIds) {
        try {
          await grantRole(addUid, rid);
        } catch (e) {
          firstErr = errText(e, '授权失败');
        }
      }
      if (firstErr) {
        setAddErr(firstErr);
      } else {
        setAddOpen(false);
        void message.success('已授予管理员角色');
      }
      await reload();
    } finally {
      setBusy(false);
    }
  };

  const doRevoke = (row: AdminEntry) => {
    Modal.confirm({
      title: `移除管理员「${row.display_name}」？`,
      content: `将收回角色「${row.role_name}」；其账号与数据保留。`,
      okText: '移除',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: async () => {
        try {
          await revokeRole(row.grant_id);
          void message.success('已移除管理员角色');
          await reload();
        } catch (e) {
          setError(errText(e, '移除失败'));
        }
      },
    });
  };

  const superCols: ColumnsType<SuperAdminEntry> = [
    {
      title: '成员',
      key: 'who',
      render: (_, r) => (
        <Space size={6}>
          <Crown size={14} />
          <span>{r.display_name}</span>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {r.employee_no}
          </Typography.Text>
          {r.user_id === myUid ? <Tag color="blue">当前账号</Tag> : null}
        </Space>
      ),
    },
    {
      title: '授权来源',
      dataIndex: 'source',
      width: 160,
      render: (_, r) =>
        r.config_locked ? (
          <span title="由服务器部署配置 BBC_SUPER_ADMIN_UIDS 指定，请在部署配置中调整">
            <Tag color="geekblue">部署配置 🔒</Tag>
          </span>
        ) : (
          <Tag>{SOURCE_LABEL[r.source] ?? r.source}</Tag>
        ),
    },
    {
      title: '状态',
      dataIndex: 'status',
      width: 90,
      render: (st: number) => {
        const s = STATUS_LABEL[st] ?? { text: String(st), color: 'default' };
        return <Tag color={s.color}>{s.text}</Tag>;
      },
    },
  ];

  const adminCols: ColumnsType<AdminEntry> = [
    {
      title: '成员',
      key: 'who',
      render: (_, r) => (
        <Space size={6}>
          <ShieldCheck size={13} />
          <span>{r.display_name}</span>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {r.employee_no}
          </Typography.Text>
        </Space>
      ),
    },
    { title: '角色', dataIndex: 'role_name', width: 160, render: (v: string) => <Tag>{v}</Tag> },
    {
      title: '操作',
      key: 'ops',
      width: 110,
      render: (_, r) =>
        mySuperEntry ? (
          <Button danger size="small" onClick={() => doRevoke(r)}>
            <Trash2 size={12} /> 移除
          </Button>
        ) : null,
    },
  ];

  const userSelect = (value: string | undefined, onChange: (v: string | undefined) => void, placeholder: string) => (
    <Select
      showSearch
      allowClear
      style={{ width: '100%' }}
      placeholder={placeholder}
      value={value}
      onChange={onChange}
      loading={searching}
      filterOption={false}
      onSearch={(kw) => void searchUsers(kw)}
      options={userOptions}
      notFoundContent="输入姓名/工号搜索启用中的成员"
    />
  );

  return (
    <div data-testid="admin-admins">
      <Flex align="center" gap={8} style={{ marginBottom: 16 }}>
        <Typography.Title level={5} style={{ margin: 0 }}>
          管理员管理
        </Typography.Title>
        <span style={{ flex: 1 }} />
        {mySuperEntry ? (
          <Button onClick={openAdd} data-testid="admin-add-btn">
            <UserPlus size={14} /> 添加管理员
          </Button>
        ) : null}
      </Flex>
      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 8 }} /> : null}

      {overview && !mySuperEntry ? (
        <Alert
          type="info"
          showIcon
          style={{ marginBottom: 12 }}
          message="仅平台超级管理员可添加/移除管理员与交接超管身份；您可以查看当前管理员清单"
        />
      ) : null}

      {overview && overview.super_admins.length === 0 ? (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 12 }}
          message="尚未设置超级管理员"
          description="请在部署配置中填写 BBC_SUPER_ADMIN_UIDS=<管理员 uid>（启动/登录后自动对账），或由运维在服务器执行 bbc-server admin grant --uid <uid> / bbc-server admin bootstrap --empno <工号> --admin-password <密码>。"
          data-testid="admin-no-super-alert"
        />
      ) : null}

      <Card
        size="small"
        title="超级管理员"
        extra={
          mySuperEntry ? (
            mySuperEntry.config_locked ? (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                当前超管由部署配置指定（BBC_SUPER_ADMIN_UIDS），请联系运维调整
              </Typography.Text>
            ) : (
              <Button onClick={openTransfer} data-testid="super-transfer-btn">
                <ArrowRightLeft size={14} /> 转移超管身份
              </Button>
            )
          ) : (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              仅平台超级管理员可交接
            </Typography.Text>
          )
        }
      >
        <Table<SuperAdminEntry>
          rowKey="user_id"
          size="small"
          columns={superCols}
          dataSource={overview?.super_admins ?? []}
          loading={overview === null}
          pagination={false}
          data-testid="super-admins-table"
        />
        <Typography.Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 8 }}>
          超级管理员是受保护身份（不属于普通角色），可授予/移除管理员级角色并交接身份；
          管理员级角色（含 admin 通配）只允许超级管理员授予或收回。
        </Typography.Text>
      </Card>

      <Card size="small" title="普通管理员" style={{ marginTop: 16 }}>
        {overview && overview.admins.length === 0 ? (
          <Typography.Text type="secondary">暂无普通管理员（点击右上「添加管理员」从成员里选择并分配角色）</Typography.Text>
        ) : (
          <Table<AdminEntry>
            rowKey="grant_id"
            size="small"
            columns={adminCols}
            dataSource={overview?.admins ?? []}
            loading={overview === null}
            pagination={false}
            data-testid="admins-table"
          />
        )}
      </Card>

      {/* 转移超管身份 */}
      <Modal
        open={transferOpen}
        title="转移超级管理员身份"
        okText="确认交接"
        cancelText="取消"
        confirmLoading={busy}
        onOk={() => void doTransfer()}
        onCancel={() => setTransferOpen(false)}
        destroyOnClose
      >
        <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
          交接后您将失去超级管理员权限（个人账号与所有数据保留），对方成为新的平台超级管理员。
        </Typography.Paragraph>
        <Flex vertical gap={10}>
          <div>
            <Typography.Text>新超级管理员</Typography.Text>
            {userSelect(transferTo, setTransferTo, '搜索并选择启用中的成员')}
          </div>
          <div>
            <Typography.Text>当前账号密码（二次验证）</Typography.Text>
            <Input.Password
              placeholder="请输入您的登录密码"
              value={transferPwd}
              onChange={(e) => setTransferPwd(e.target.value)}
              data-testid="super-transfer-password"
            />
          </div>
          {transferErr ? <Alert type="error" showIcon message={transferErr} /> : null}
        </Flex>
      </Modal>

      {/* 添加管理员 */}
      <Modal
        open={addOpen}
        title="添加管理员"
        okText="确认授权"
        cancelText="取消"
        confirmLoading={busy}
        onOk={() => void doAdd()}
        onCancel={() => setAddOpen(false)}
        destroyOnClose
      >
        <Flex vertical gap={10}>
          <div>
            <Typography.Text>选择成员</Typography.Text>
            {userSelect(addUid, setAddUid, '搜索并选择启用中的成员（姓名/工号）')}
          </div>
          <div>
            <Typography.Text>分配角色</Typography.Text>
            <Checkbox.Group
              style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 6 }}
              value={addRoleIds}
              onChange={(vals) => setAddRoleIds(vals as string[])}
              options={grantableRoles.map((r) => ({
                value: r.id,
                label: (
                  <span>
                    {r.name}
                    {r.description ? (
                      <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 6 }}>
                        {r.description}
                      </Typography.Text>
                    ) : null}
                  </span>
                ),
              }))}
            />
          </div>
          {addErr ? <Alert type="error" showIcon message={addErr} /> : null}
        </Flex>
      </Modal>
    </div>
  );
}
