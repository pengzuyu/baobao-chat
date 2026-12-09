/**
 * 设置 · 个人资料（2026-11-17 个人签名模块）：
 * - 账号信息只读（姓名/工号/所属组织——显示名仍管理面/注册口径，不可自助改）
 * - 个人签名自助编辑：trim 后 ≤100 字、可清空（服务端同口径校验）；
 *   展示位仅单聊会话侧栏对端名片（ConvInfoSidebar），通讯录不展示——用户拍板；
 *   他人被动刷新感知（无 WS 广播）：保存后 invalidate 通讯录缓存即时拉新
 * - 账号与安全危险区（2026-12-19 批3自助注销）：服务端开关 BBC_SELF_CANCEL 默认关，
 *   关闭时整个区块不渲染；开启后口令二次确认 → 服务端挂冷静期+断链 → 本地登出。
 *   冷静期内重新登录即撤销注销（Telegram 口径），冷静期到点未登录转终态
 */

import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Card, Descriptions, Flex, Input, Space, Typography } from 'antd';
import { fetchAllDirectoryUsers } from '../../contacts/api/contacts';
import { apiUpdateMyProfile } from '../../auth/api/auth';
import { useAuthStore } from '../../auth/store/auth';
import { useSelfCancelEnabled } from '../../../shared/publicConfig';
import { ApiError, errText } from '../../../shared/api/http';
import { Avatar as UserAvatar } from '../../../shared/ui/Avatar';
import { Button } from '../../../shared/ui/Button';

export function ProfileSettingsPage() {
  const queryClient = useQueryClient();
  const user = useAuthStore((s) => s.user);
  const setSignature = useAuthStore((s) => s.setSignature);

  // 账号信息走通讯录缓存（与单聊名片同源 ['org','users','all']；含工号/组织链路）
  const usersQuery = useQuery({ queryKey: ['org', 'users', 'all'], queryFn: fetchAllDirectoryUsers });
  const me = user ? usersQuery.data?.find((u) => u.uid === user.uid) : undefined;

  // 草稿制：draft=null 跟随服务端真值，编辑后本地暂存直至保存/放弃
  const current = me?.signature ?? user?.signature ?? '';
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? current;
  const dirty = draft !== null && draft !== current;
  const [saved, setSaved] = useState(false);

  const saveMutation = useMutation({
    mutationFn: (sig: string) => apiUpdateMyProfile(sig),
    onSuccess: (sig) => {
      setSignature(sig); // auth store 同步（编辑初值/多端一致兜底）
      setDraft(null);
      setSaved(true);
      void queryClient.invalidateQueries({ queryKey: ['org', 'users'] });
    },
  });

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <Typography.Title level={5} style={{ margin: 0 }}>
        个人资料
      </Typography.Title>

      <Card size="small" title="账号信息">
        <Flex align="center" gap={16} wrap="wrap">
          <UserAvatar name={user?.name || '?'} size={56} />
          <div style={{ minWidth: 260, flex: 1, maxWidth: 480 }}>
            <Descriptions
              size="small"
              column={1}
              items={[
                { key: 'name', label: '姓名', children: me?.display_name ?? user?.name ?? '-' },
                {
                  key: 'empno',
                  label: '工号',
                  children: <Typography.Text code>{me?.employee_no ?? '-'}</Typography.Text>,
                },
                { key: 'org', label: '所属组织', children: me?.org_path || '未分组' },
              ]}
            />
          </div>
        </Flex>
      </Card>

      <Card size="small" title="个人签名">
        <Flex vertical gap={8}>
          <Input
            value={value}
            maxLength={100}
            showCount
            placeholder="写一句签名，展示在单聊会话名片上（留空即清除）"
            onChange={(e) => {
              setDraft(e.target.value);
              setSaved(false);
            }}
            style={{ maxWidth: 480 }}
            data-testid="profile-signature-input"
          />
          <Space size={8} wrap align="center">
            <Button
              size="small"
              loading={saveMutation.isPending}
              disabled={!dirty}
              onClick={() => saveMutation.mutate(value)}
              data-testid="profile-signature-save"
            >
              保存
            </Button>
            {saved && !dirty ? <Typography.Text type="success">已保存</Typography.Text> : null}
            {saveMutation.isError ? (
              <Typography.Text type="danger" data-testid="profile-signature-error">
                保存失败：{saveMutation.error instanceof Error ? saveMutation.error.message : '未知错误'}
              </Typography.Text>
            ) : null}
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              最长 100 字；展示位仅单聊会话详情名片，对方打开时自动刷新
            </Typography.Text>
          </Space>
        </Flex>
      </Card>

      <SelfCancelSection />
    </Space>
  );
}

/** 账号与安全危险区（2026-12-19 批3）：开关关闭不渲染；口令确认 → cancelAccount 链 */
function SelfCancelSection() {
  const enabled = useSelfCancelEnabled();
  const cancelAccount = useAuthStore((s) => s.cancelAccount);
  const [pwd, setPwd] = useState('');
  const [err, setErr] = useState('');
  const [confirming, setConfirming] = useState(false);

  const m = useMutation({
    mutationFn: () => cancelAccount(pwd),
    onSuccess: () => {
      // cancelAccount 内部走登出清理链→整页重载，到这里即已卸载（兜底清空表单）
      setPwd('');
      setConfirming(false);
    },
    onError: (e) => {
      if (e instanceof ApiError) e.claim();
      setErr(errText(e, '注销失败，请稍后再试'));
    },
  });

  if (!enabled) return null;
  return (
    <Card size="small" title="账号与安全" style={{ borderColor: 'transparent' }}>
      <Flex vertical gap={8} data-testid="self-cancel-section">
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          注销后立即全端下线、退出所有群、凭证与手机号擦除；工号释放、聊天历史保留（他人见「已注销」标识）。
          提交后有冷静期——期内重新登录即自动撤销注销；冷静期到点未登录则永久注销，不可恢复。
        </Typography.Text>
        {confirming ? (
          <Space direction="vertical" size={8} style={{ width: '100%', maxWidth: 480 }}>
            <Input.Password
              value={pwd}
              placeholder="输入登录口令确认注销"
              onChange={(e) => {
                setPwd(e.target.value);
                setErr('');
              }}
              onPressEnter={() => pwd && m.mutate()}
              data-testid="self-cancel-password"
            />
            {err ? (
              <Typography.Text type="danger" data-testid="self-cancel-error">
                {err}
              </Typography.Text>
            ) : null}
            <Space size={8}>
              <Button variant="danger" size="small" loading={m.isPending} disabled={!pwd} onClick={() => m.mutate()} data-testid="self-cancel-submit">
                确认注销
              </Button>
              <Button variant="secondary" size="small" onClick={() => { setConfirming(false); setPwd(''); setErr(''); }}>
                取消
              </Button>
            </Space>
          </Space>
        ) : (
          <Space size={8} align="center">
            <Button variant="danger" size="small" onClick={() => setConfirming(true)} data-testid="self-cancel-open">
              注销账号
            </Button>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              不可轻率操作——确认后进入冷静期
            </Typography.Text>
          </Space>
        )}
      </Flex>
    </Card>
  );
}
