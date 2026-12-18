/**
 * 外部系统的两块个人配置（D54 §6.3）：
 * - IntegrationPrefsPanel({ src })：**这条连接**我收哪些事件——住在连接详情抽屉「我收哪些事件」节。
 *   偏好按连接隔离（0018 主键加 source_id）：没在这条连接上设过时，展示并沿用同系统的旧设置
 *   （设置页时代按系统配的那份），一动就落成本连接自己的行，其他连接不受影响。
 *   订阅（0017）是另一层、也按连接：决定「谁有资格收推送类事件」；偏好在收件人确定后再过滤。
 * - IntegrationAccountsCard()：把「我的 GitLab 账号」绑到平台账号——点名类事件靠它找收件人。
 */

import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Card, Input, List, Segmented, Space, Switch, Typography } from 'antd';
import { Webhook } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import {
  bindIntegrationIdentity,
  fetchIntegrationIdentities,
  fetchIntegrationPrefs,
  fetchIntegrationSystems,
  normalizeTypeState,
  normalizeTypeStates,
  saveIntegrationPref,
  unbindIntegrationIdentity,
  type IntegrationPref,
  type IntegrationSource,
  type IntegrationTypeState,
} from '../api/integrations';

/** 类型三态选项（D55）：「自动分析」项 title 点明代价 */
const TYPE_STATE_OPTIONS: Array<{ value: IntegrationTypeState; label: string; title?: string }> = [
  { value: 'ignore', label: '不通知' },
  { value: 'notify', label: '仅通知' },
  { value: 'analyze', label: '自动分析', title: '到达后在本机自动起一个 Agent 会话分析，会消耗模型额度' },
];

export function IntegrationPrefsPanel({ src }: { src: IntegrationSource }) {
  return (
    <div data-testid="integration-prefs-panel">
      <IntegrationPrefsCard key={src.id} src={src} />
    </div>
  );
}

/**
 * 外部系统账号卡（D54 跨系统通知平台）：把「我的 GitLab 账号」绑到平台账号。
 * 绑定是收通知的前提——平台只按 actors（被加检视人/被指派/@到的人）→ uid 映射投递，
 * 不看项目权限（红线 3：这里不做权限控制）。P0 由用户填数字 id；配置上游只读账号后
 * 可改为「填用户名自动解析」（LookupExternal 未接）。
 */
export function IntegrationAccountsCard() {
  const qc = useQueryClient();
  const query = useQuery({ queryKey: ['integration-identities'], queryFn: fetchIntegrationIdentities });
  const [extId, setExtId] = useState('');
  const [extName, setExtName] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const rows = query.data ?? [];

  const invalidate = () => qc.invalidateQueries({ queryKey: ['integration-identities'] });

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

function IntegrationPrefsCard({ src }: { src: IntegrationSource }) {
  const { system } = src;
  const qc = useQueryClient();
  const prefsQuery = useQuery({ queryKey: ['integration-prefs'], queryFn: fetchIntegrationPrefs });
  const capsQuery = useQuery({ queryKey: ['integration-systems'], queryFn: fetchIntegrationSystems });
  const [scopesDraft, setScopesDraft] = useState<string>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  if (prefsQuery.isError || capsQuery.isError) {
    return <Alert type="error" showIcon message={errText(prefsQuery.error ?? capsQuery.error, '加载通知偏好失败')} />;
  }
  if (prefsQuery.isPending || capsQuery.isPending) return <Typography.Text>加载中…</Typography.Text>;

  const rows = prefsQuery.data.filter((p) => p.system === system);
  const own = rows.find((p) => p.source_id === src.id);
  // 早先设置页时代按系统配的那份（source_id 缺省或 0）——没设过本连接时沿用
  const inheritedRow = rows.find((p) => p.source_id === undefined || p.source_id === 0);
  const pref = own ?? inheritedRow;
  const inherited = !own && !!inheritedRow;
  const caps = capsQuery.data.find((c) => c.system === system);
  const enabled = pref?.enabled ?? true;
  const scopes = pref?.muted_scopes ?? [];
  const draft = scopesDraft ?? scopes.join(', ');
  const states = pref?.type_states ?? {};
  const customized = Object.keys(states).length > 0;
  const scopeKind = caps?.scope_kinds?.[0];
  const scopeLabel = scopeKind?.label ?? '范围';
  const scopePlaceholder = scopeKind?.placeholder
    ? `静音的${scopeLabel}（逗号分隔，前缀匹配）如 ${scopeKind.placeholder}`
    : `静音的${scopeLabel}（逗号分隔，前缀匹配）`;

  const save = (patch: Partial<Pick<IntegrationPref, 'enabled' | 'muted_scopes' | 'type_states'>>) => {
    setBusy(true);
    setError('');
    void saveIntegrationPref(system, {
      source_id: src.id,
      enabled,
      muted_types: pref?.muted_types ?? [],
      muted_scopes: scopes,
      type_states: normalizeTypeStates(states),
      ...patch,
    })
      .then(() => qc.invalidateQueries({ queryKey: ['integration-prefs'] }))
      .catch((e) => setError(errText(e, '保存失败')))
      .finally(() => setBusy(false));
  };

  return (
    <div data-testid="integration-prefs-card">
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        {pref && pref.source_id === src.id
          ? '这是你在这条连接上的设置，不影响其他连接。'
          : inherited
            ? `沿用了你早先对${caps?.name ?? system}的设置；改一下就只作用于这条连接。`
            : '未自定义的事件类型按系统推荐设置。'}
      </Typography.Text>
      {error ? (
        <Alert type="error" showIcon message={error} data-testid="integration-pref-error" style={{ margin: '8px 0' }} />
      ) : null}
      <div data-testid={`integration-pref-${system}`} style={{ display: 'flex', flexDirection: 'column', gap: 8, marginTop: 8 }}>
        <Space size={10} wrap>
          <Switch
            size="small"
            checked={enabled}
            loading={busy}
            onChange={(v) => save({ enabled: v })}
            data-testid="integration-pref-enabled"
          />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {enabled ? '接收这条连接的通知' : '这条连接全部静音'}
          </Typography.Text>
        </Space>
        <Space size={8} wrap align="center">
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            收哪些事件
          </Typography.Text>
          {customized ? (
            <Button
              variant="text"
              size="small"
              disabled={busy}
              onClick={() => save({ type_states: {} })}
              data-testid={`integration-pref-types-reset-${system}`}
            >
              恢复系统默认
            </Button>
          ) : null}
        </Space>
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: '6px 16px' }}>
          {(caps?.types ?? []).map((t) => {
            // 订阅类（push/tag/…）payload 里没有「该通知谁」，订阅了开放订阅的连接才有收件人；
            // 三态照常生效（wantsType 对所有事件都判）
            const sub = t.delivery === 'subscription';
            const on = normalizeTypeState(states[t.type]) ?? (t.default_push ? 'notify' : 'ignore');
            const hint = [t.desc, sub ? '订阅类：订阅了开放订阅的连接后才会收到' : '']
              .filter(Boolean)
              .join('｜');
            return (
              <span
                key={t.type}
                title={hint || undefined}
                style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}
              >
                <Typography.Text style={{ fontSize: 12 }}>{t.label}</Typography.Text>
                {/* 三态（D55）：总开关关闭时禁用并保留原值，重开即恢复 */}
                <Segmented
                  size="small"
                  value={on}
                  disabled={busy || !enabled}
                  onChange={(v) => save({ type_states: { ...states, [t.type]: v as IntegrationTypeState } })}
                  options={TYPE_STATE_OPTIONS}
                  data-testid={`integration-pref-type-${t.type}`}
                />
              </span>
            );
          })}
        </div>
        <Space size={8} wrap>
          <Input
            size="small"
            style={{ width: 300 }}
            placeholder={scopePlaceholder}
            value={draft}
            disabled={busy}
            onChange={(e) => setScopesDraft(e.target.value)}
            onBlur={() => {
              const next = draft.split(',').map((x) => x.trim()).filter(Boolean);
              if (next.join(',') !== scopes.join(',')) save({ muted_scopes: next });
            }}
            data-testid="integration-pref-scopes"
          />
        </Space>
      </div>
    </div>
  );
}
