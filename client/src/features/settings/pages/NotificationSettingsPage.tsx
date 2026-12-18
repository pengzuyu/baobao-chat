/**
 * 设置 · 通知（D01 §4.2 / D12）：服务端驱动存储（user_notify_pref 0030）。
 * 三项：会话消息通知/@我强提醒/免打扰时段；dnd 即刻生效于 agent 完成系统
 * 通知（notify.ts 静默），红点保留；IM 桌面通知触发点随通知中心深度接（登记）。
 * 六态：loading / error 重试 / ok 服务端态即时保存（乐观更新+失败回滚）。
 * D26-O3：卡片壳→Card、行→List.Item、错误条→Alert（settings-* 退役）。
 * 2026-12-24 加「语音提醒」卡：设备级偏好（localStorage，shared/voice/voicePref），
 * 不走服务端——开关/语音包下拉/逐事件试听。
 * 外部系统连接与订阅在通知中心「外部系统管理」配置，这里只留指路卡。
 */

import { useEffect, useState, type ReactNode } from 'react';
import { useNavigate } from 'react-router-dom';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Card, InputNumber, List, Select, Space, Switch, Typography } from 'antd';
import { Bot, Volume2, Webhook } from 'lucide-react';
import { ApiError, getErrorText, errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { fetchNotifyPref, patchNotifyPref, type NotifyPref } from '../api/notifyPref';
import { useNotifAutomation, type AutomationSettings } from '../../agent/bridge/notificationAutomation';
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

      <AutomationCard />

      <IntegrationPointerCard />
    </div>
  );
}

/** 分析会话档位（无人值守下三档只剩「自动放行范围」的含义：要审批的一律自动拒绝） */
const AUTOMATION_MODES: Array<{ value: AutomationSettings['mode']; label: string; desc: string }> = [
  { value: 'ask', label: '只读分析（推荐）', desc: '只读取信息、给出结论，不改动任何东西（写入/命令类操作无人值守即拒绝）' },
  { value: 'auto-edit', label: '自主', desc: '读写文件、执行命令自动放行；危险命令、触人操作需审批——无人值守下审批即拒绝' },
  { value: 'full-auto', label: '完全控制', desc: '自主档基础上，项目与工作空间之外的读取也放行；危险命令与触人操作仍需审批——无人值守下审批即拒绝' },
];

/** 通知自动分析卡（D55，设备级 localStorage）：档位 / 同时分析上限 / 每日上限 */
function AutomationCard() {
  const { mode, maxConcurrent, dailyLimit, update } = useNotifAutomation();
  const modeDesc = AUTOMATION_MODES.find((m) => m.value === mode)?.desc ?? '';
  const rows: Array<{ key: string; name: string; desc: string; control: ReactNode }> = [
    {
      key: 'mode',
      name: '分析会话模式',
      desc: `${modeDesc}。档位随会话走：之后在该会话里人工续聊同样生效`,
      control: (
        <Select
          size="small"
          style={{ width: 200 }}
          value={mode}
          data-testid="notif-automation-mode"
          onChange={(v) => update({ mode: v })}
          options={AUTOMATION_MODES.map(({ value, label }) => ({ value, label }))}
        />
      ),
    },
    {
      key: 'concurrency',
      name: '同时分析上限',
      desc: '超出的通知排队，等某个分析会话结束再开始',
      control: (
        <InputNumber
          size="small"
          min={1}
          max={5}
          value={maxConcurrent}
          data-testid="notif-automation-concurrency"
          onChange={(v) => update({ maxConcurrent: Number(v) })}
        />
      ),
    },
    {
      key: 'daily',
      name: '每日自动分析上限',
      desc: '只计自动触发（起会话即计）；通知卡上手动「让 Agent 分析」不受限',
      control: (
        <InputNumber
          size="small"
          min={1}
          max={500}
          value={dailyLimit}
          data-testid="notif-automation-daily"
          onChange={(v) => update({ dailyLimit: Number(v) })}
        />
      ),
    },
  ];
  return (
    <Card
      size="small"
      style={{ marginTop: 16 }}
      data-testid="notif-automation-card"
      title={
        <Space size={6}>
          <Bot size={15} aria-hidden />
          通知自动分析
        </Space>
      }
    >
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        把某类系统通知配成「自动分析」后（外部系统管理 → 连接 → 我收哪些事件），通知到达即在本机起一个
        Agent 会话分析，会消耗模型额度；未配置的类型不会有任何自动行为。
      </Typography.Text>
      <List
        style={{ marginTop: 8 }}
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
  );
}

/** 外部系统通知指路卡：配置在通知中心「外部系统管理」 */
function IntegrationPointerCard() {
  const navigate = useNavigate();
  return (
    <Card
      size="small"
      style={{ marginTop: 16 }}
      data-testid="settings-integration-pointer"
      title={
        <Space size={6}>
          <Webhook size={15} aria-hidden />
          外部系统通知
        </Space>
      }
    >
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        请前往通知中心的「外部系统管理」，管理 GitLab、Jenkins 等系统的连接和订阅。
      </Typography.Text>
      <div style={{ marginTop: 8 }}>
        <Button size="small" onClick={() => navigate('/notifications?kind=integrations')} data-testid="settings-integration-go">
          去外部系统管理
        </Button>
      </div>
    </Card>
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
