/**
 * 设置 · 通知（D01 §4.2 / D12）：服务端驱动存储（user_notify_pref 0030）。
 * 三项：会话消息通知/@我强提醒/免打扰时段；dnd 即刻生效于 agent 完成系统
 * 通知（notify.ts 静默），红点保留；IM 桌面通知触发点随通知中心深度接（登记）。
 * 六态：loading / error 重试 / ok 服务端态即时保存（乐观更新+失败回滚）。
 * D26-O3：卡片壳→Card、行→List.Item、错误条→Alert（settings-* 退役）。
 * 2026-12-24 加「语音提醒」卡：设备级偏好（localStorage，shared/voice/voicePref），
 * 不走服务端——开关/语音包下拉/逐事件试听。
 */

import { useEffect, useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Card, Input, List, Select, Space, Switch, Typography } from 'antd';
import { Volume2, Webhook } from 'lucide-react';
import { ApiError, getErrorText, errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { fetchNotifyPref, patchNotifyPref, type NotifyPref } from '../api/notifyPref';
import { bindIntegrationIdentity, fetchIntegrationIdentities, unbindIntegrationIdentity } from '../api/integrations';
import { useVoicePref } from '../../../shared/voice/voicePref';
import { useVoicePacksSync, playVoice } from '../../../shared/voice/playVoice';
import { VOICE_EVENTS, VOICE_EVENT_LABELS, voiceDeclOf } from '../../../shared/voice/voicePack';

const DEFAULT_PREF: NotifyPref = { msg_notify: true, mention_notify: true, dnd_range: 'off' };

export function NotificationSettingsPage() {
  const qc = useQueryClient();
  const query = useQuery({ queryKey: ['settings', 'notify-pref'], queryFn: fetchNotifyPref });
  // 本地乐观态（服务端值到达后对齐）
  const [local, setLocal] = useState<NotifyPref>(DEFAULT_PREF);
  const [error, setError] = useState('');

  useEffect(() => {
    if (query.data) setLocal(query.data);
  }, [query.data]);

  /** 即时保存：乐观更新 → PATCH → 失败回滚+错误提示 */
  const save = (next: NotifyPref) => {
    const prev = local;
    setLocal(next);
    setError('');
    void patchNotifyPref(next)
      .then((saved) => {
        setLocal(saved);
        void qc.invalidateQueries({ queryKey: ['settings', 'notify-pref'] });
      })
      .catch((e) => {
        setLocal(prev);
        setError(errText(e, '保存失败'));
      });
  };

  if (query.isPending) {
    return (
      <div>
        <Typography.Title level={5} style={{ margin: 0, marginBottom: 16 }}>
          通知
        </Typography.Title>
        <Typography.Text type="secondary">加载中…</Typography.Text>
      </div>
    );
  }
  if (query.isError) {
    return (
      <div>
        <Typography.Title level={5} style={{ margin: 0, marginBottom: 16 }}>
          通知
        </Typography.Title>
        <Space size={8} wrap>
          <Typography.Text type="secondary">
            {query.error instanceof ApiError ? getErrorText(query.error.code) : '加载失败'}
          </Typography.Text>
          <Button variant="secondary" size="small" onClick={() => void query.refetch()}>
            重试
          </Button>
        </Space>
      </div>
    );
  }

  const rows: Array<{ key: string; name: string; desc: string; control: ReactNode }> = [
    {
      key: 'msg',
      name: '会话消息通知',
      desc: '新消息桌面通知与红点提醒',
      control: (
        <Switch
          checked={local.msg_notify}
          size="small"
          data-testid="notify-msg-switch"
          onChange={(v) => save({ ...local, msg_notify: v })}
        />
      ),
    },
    {
      key: 'mention',
      name: '@我特别提醒',
      desc: '被提及（含 @所有人）时强提醒',
      control: (
        <Switch
          checked={local.mention_notify}
          size="small"
          data-testid="notify-mention-switch"
          onChange={(v) => save({ ...local, mention_notify: v })}
        />
      ),
    },
    {
      key: 'dnd',
      name: '免打扰时段',
      desc: '时段内系统通知静默，红点保留（即刻生效于 Agent 完成通知）',
      control: (
        <Select
          size="small"
          style={{ width: 200 }}
          value={local.dnd_range}
          data-testid="notify-dnd-select"
          onChange={(v) => save({ ...local, dnd_range: v })}
          options={[
            { value: 'off', label: '关闭' },
            { value: 'work-night', label: '每天 22:00 - 次日 08:00' },
            { value: 'all-day', label: '全天免打扰' },
          ]}
        />
      ),
    },
  ];

  return (
    <div data-testid="settings-notification">
      <Typography.Title level={5} style={{ margin: 0, marginBottom: 16 }}>
        通知
      </Typography.Title>
      {error ? (
        <Alert type="error" showIcon message={error} data-testid="notify-pref-error" style={{ marginBottom: 16 }} />
      ) : null}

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

      <VoiceCard />

      <IntegrationAccountsCard />
    </div>
  );
}

/** 语音提醒卡（设备级，localStorage）：开关 + 语音包下拉 + 逐事件试听 */
function VoiceCard() {
  const { enabled, pack, setEnabled, setPack } = useVoicePref();
  const packs = useVoicePacksSync();

  const options = [
    { value: 'default', label: '默认提示音' },
    ...packs.map((p) => ({
      value: p.pluginId,
      label: voiceDeclOf(p.manifest)?.title ?? p.manifest.displayName ?? p.pluginId,
    })),
  ];
  const selected = packs.find((p) => p.pluginId === pack);
  const missing = pack !== 'default' && !selected;

  return (
    <Card size="small" style={{ marginTop: 16 }} data-testid="voice-card">
      <List
        size="small"
        split
        dataSource={[
          {
            key: 'voice-enabled',
            name: '语音提醒',
            desc: '新消息 / 需要审批 / Agent 提问 / 会话完成时播放提示音',
            control: <Switch checked={enabled} size="small" onChange={setEnabled} data-testid="voice-enabled" />,
          },
          {
            key: 'voice-pack',
            name: '语音包',
            desc: missing
              ? '所选语音包已卸载，播放时回落默认提示音'
              : '插件市场「语音包」分类可安装更多；包缺某事件的音时回落默认',
            control: (
              <Select
                size="small"
                style={{ width: 200 }}
                value={missing ? 'default' : pack}
                onChange={setPack}
                options={options}
                disabled={!enabled}
                data-testid="voice-pack-select"
              />
            ),
          },
        ]}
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
      <Space size={4} wrap style={{ marginTop: 8 }}>
        {VOICE_EVENTS.map((ev) => (
          <Button
            key={ev}
            variant="secondary"
            size="small"
            disabled={!enabled}
            onClick={() => playVoice(ev)}
            icon={<Volume2 size={13} aria-hidden />}
            data-testid={`voice-preview-${ev}`}
          >
            {VOICE_EVENT_LABELS[ev]}
          </Button>
        ))}
      </Space>
    </Card>
  );
}

/**
 * 外部系统账号卡（D54 跨系统通知平台）：把「我的 GitLab 账号」绑到平台账号。
 * 绑定是收通知的前提——平台只按 actors（被加检视人/被指派/@到的人）→ uid 映射投递，
 * 不看项目权限（红线 3：这里不做权限控制）。P0 由用户填数字 id；配置上游只读账号后
 * 可改为「填用户名自动解析」（LookupExternal 未接）。
 */
function IntegrationAccountsCard() {
  const qc = useQueryClient();
  const query = useQuery({ queryKey: ['settings', 'integration-identities'], queryFn: fetchIntegrationIdentities });
  const [extId, setExtId] = useState('');
  const [extName, setExtName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const rows = query.data ?? [];

  const invalidate = () => qc.invalidateQueries({ queryKey: ['settings', 'integration-identities'] });

  const doBind = () => {
    const id = extId.trim();
    if (!id) {
      setError('请填 GitLab 数字 user id');
      return;
    }
    setBusy(true);
    setError('');
    void bindIntegrationIdentity({ system: 'gitlab', external_id: id, external_name: extName.trim() || undefined })
      .then(() => {
        setExtId('');
        setExtName('');
        return invalidate();
      })
      .catch((e) => setError(errText(e, '绑定失败')))
      .finally(() => setBusy(false));
  };

  const doUnbind = (system: string) => {
    setBusy(true);
    setError('');
    void unbindIntegrationIdentity(system)
      .then(() => invalidate())
      .catch((e) => setError(errText(e, '解绑失败')))
      .finally(() => setBusy(false));
  };

  return (
    <Card
      size="small"
      style={{ marginTop: 16 }}
      data-testid="integration-accounts-card"
      title={
        <Space size={6}>
          <Webhook size={15} aria-hidden />
          外部系统账号
        </Space>
      }
    >
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        绑定后，GitLab 上与你相关的事件（被加为检视人、被指派、评论 @你、流水线失败）会直接进通知中心——
        不需要任何项目权限，也不会打扰别人。
      </Typography.Text>
      {error ? (
        <Alert type="error" showIcon message={error} data-testid="integration-bind-error" style={{ margin: '8px 0' }} />
      ) : null}
      <List
        size="small"
        split
        dataSource={rows}
        locale={{ emptyText: '尚未绑定外部账号' }}
        renderItem={(row) => (
          <List.Item
            key={`${row.system}:${row.external_id}`}
            actions={[
              <Button
                key="unbind"
                size="small"
                variant="text"
                disabled={busy}
                onClick={() => doUnbind(row.system)}
                data-testid="integration-unbind-btn"
              >
                解绑
              </Button>,
            ]}
          >
            <Space size={8}>
              <Typography.Text>{row.system}</Typography.Text>
              <Typography.Text type="secondary">#{row.external_id}</Typography.Text>
              {row.external_name ? <Typography.Text type="secondary">{row.external_name}</Typography.Text> : null}
            </Space>
          </List.Item>
        )}
      />
      <Space size={8} wrap style={{ marginTop: 12 }}>
        <Input
          size="small"
          style={{ width: 160 }}
          placeholder="GitLab 数字 user id"
          value={extId}
          onChange={(e) => setExtId(e.target.value)}
          data-testid="integration-ext-id"
        />
        <Input
          size="small"
          style={{ width: 190 }}
          placeholder="GitLab 用户名（可选，@提及用）"
          value={extName}
          onChange={(e) => setExtName(e.target.value)}
          data-testid="integration-ext-name"
        />
        <Button size="small" loading={busy} onClick={doBind} data-testid="integration-bind-btn">
          绑定 GitLab 账号
        </Button>
      </Space>
      <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 8 }}>
        数字 id 在 GitLab 个人页用户名旁（管理端 users API 的 id 字段）；填用户名后评论里 @你 也能解析到。
      </Typography.Text>
    </Card>
  );
}
