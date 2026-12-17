/**
 * 外部系统通知偏好面板（D54 §6.3 / P1）：住通知中心「系统 → 偏好」页签（2026-12-17 从设置·通知搬来，
 * 外部系统通知的配置——连接/订阅/偏好——全部收口在通知中心；设置页只留一行指路）。
 * 两张卡上下排：
 * - 「外部系统账号」：把「我的 GitLab 账号」绑到平台账号——收 actor 类通知的前提
 * - 「系统通知偏好」：按**系统**配（不是按连接）——系统总开关 / 逐类型三态开关 / scope 静音，
 *   对同系统的所有连接生效；只给「绑了账号 or 订阅了连接」的系统出配置行（没这两样谈不上收不收）。
 * 订阅（0017）是另一层、按连接：决定「谁有资格收这条连接的事件」；偏好在收件人确定后再过滤。
 */

import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Card, Input, List, Space, Switch, Typography } from 'antd';
import { Bell, Webhook } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import {
  bindIntegrationIdentity,
  fetchIntegrationIdentities,
  fetchIntegrationPrefs,
  fetchIntegrationSystems,
  saveIntegrationPref,
  unbindIntegrationIdentity,
  type IntegrationPref,
} from '../api/integrations';
import { useIntegrationSources } from './IntegrationConnectionsPanel';

export function IntegrationPrefsPanel() {
  return (
    <div data-testid="integration-prefs-panel">
      <IntegrationAccountsCard />
      <IntegrationPrefsCard />
    </div>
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

/**
 * 系统通知偏好卡：按系统分开配——系统总开关 / 逐类型三态开关（缺键回落到目录 default_push）/
 * scope 前缀静音。改一下就落库。配置行的系统 = 绑了账号的系统 ∪ 订阅了连接的系统。
 */
function IntegrationPrefsCard() {
  const qc = useQueryClient();
  const idsQuery = useQuery({ queryKey: ['integration-identities'], queryFn: fetchIntegrationIdentities });
  const sourcesQuery = useIntegrationSources();
  const prefsQuery = useQuery({ queryKey: ['integration-prefs'], queryFn: fetchIntegrationPrefs });
  const [scopesDraft, setScopesDraft] = useState<Record<string, string>>({});
  const [error, setError] = useState('');
  const [busy, setBusy] = useState('');

  // 类型清单与 scope 文案由服务端「系统能力描述」驱动：加系统不改这里
  const capsQuery = useQuery({ queryKey: ['integration-systems'], queryFn: fetchIntegrationSystems });
  const capsOf = (system: string) => (capsQuery.data ?? []).find((c) => c.system === system);

  const sources = sourcesQuery.data ?? [];
  const systems = Array.from(
    new Set([
      ...(idsQuery.data ?? []).map((r) => r.system),
      ...sources.filter((s) => s.subscribed).map((s) => s.system),
    ]),
  ).sort();
  const prefOf = (system: string): IntegrationPref =>
    prefsQuery.data?.find((p) => p.system === system) ?? {
      system,
      enabled: true,
      muted_types: [],
      muted_scopes: [],
      type_states: {},
    };

  const save = (
    system: string,
    next: { enabled: boolean; muted_types: string[]; muted_scopes: string[]; type_states: Record<string, boolean> },
  ) => {
    setBusy(system);
    setError('');
    void saveIntegrationPref(system, next)
      .then(() => qc.invalidateQueries({ queryKey: ['integration-prefs'] }))
      .catch((e) => setError(errText(e, '保存失败')))
      .finally(() => setBusy(''));
  };

  return (
    <Card
      size="small"
      style={{ marginTop: 16 }}
      data-testid="integration-prefs-card"
      title={
        <Space size={6}>
          <Bell size={15} aria-hidden />
          系统通知偏好
        </Space>
      }
    >
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        偏好按<strong>系统</strong>生效（GitLab 的所有连接共用这一份，不区分事件来自哪条连接）。开关只是「别投给我」——
        事件照常进系统，别人的通知不受影响。每个类型默认按系统推荐，自己点一下就是你的选择；点「恢复系统默认」清空自定义。
      </Typography.Text>
      {error ? (
        <Alert type="error" showIcon message={error} data-testid="integration-pref-error" style={{ margin: '8px 0' }} />
      ) : null}
      {idsQuery.isPending || prefsQuery.isPending || sourcesQuery.isPending ? (
        <Typography.Text type="secondary" style={{ display: 'block', marginTop: 8 }}>
          加载中…
        </Typography.Text>
      ) : systems.length === 0 ? (
        <Typography.Text type="secondary" style={{ display: 'block', marginTop: 8 }}>
          绑定外部账号或订阅一条连接后，这里才会出现可配的系统。
        </Typography.Text>
      ) : (
        <List
          size="small"
          split
          dataSource={systems}
          renderItem={(system) => {
            const pref = prefOf(system);
            const caps = capsOf(system);
            const draft = scopesDraft[system] ?? (pref.muted_scopes ?? []).join(', ');
            const states = pref.type_states ?? {};
            const customized = Object.keys(states).length > 0;
            const scopeKind = caps?.scope_kinds?.[0];
            const scopeLabel = scopeKind?.label ?? '范围';
            const scopePlaceholder = scopeKind?.placeholder
              ? `静音的${scopeLabel}（逗号分隔，前缀匹配）如 ${scopeKind.placeholder}`
              : `静音的${scopeLabel}（逗号分隔，前缀匹配）`;
            return (
              <List.Item key={system} data-testid={`integration-pref-${system}`}>
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8, width: '100%' }}>
                  <Space size={10} wrap>
                    <Typography.Text style={{ width: 90 }}>{caps?.name ?? system}</Typography.Text>
                    <Switch
                      size="small"
                      checked={pref.enabled}
                      loading={busy === system}
                      onChange={(v) =>
                        save(system, {
                          enabled: v,
                          muted_types: pref.muted_types,
                          muted_scopes: pref.muted_scopes,
                          type_states: states,
                        })
                      }
                      data-testid="integration-pref-enabled"
                    />
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {pref.enabled ? '接收此系统的通知' : '此系统全部静音'}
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
                        onClick={() =>
                          save(system, {
                            enabled: pref.enabled,
                            muted_types: pref.muted_types,
                            muted_scopes: pref.muted_scopes,
                            type_states: {},
                          })
                        }
                        data-testid={`integration-pref-types-reset-${system}`}
                      >
                        恢复系统默认
                      </Button>
                    ) : null}
                  </Space>
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: '6px 16px' }}>
                    {(caps?.types ?? []).map((t) => {
                      // 订阅类（push/tag/…）payload 里没有「该通知谁」，订阅了开放订阅的连接才有收件人；
                      // 开关照常生效（wantsType 对所有事件都判）
                      const sub = t.delivery === 'subscription';
                      const on = states[t.type] ?? t.default_push;
                      const hint = [t.desc, sub ? '订阅类：订阅了开放订阅的连接后才会收到' : '']
                        .filter(Boolean)
                        .join('｜');
                      return (
                        <span
                          key={t.type}
                          title={hint || undefined}
                          style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}
                        >
                          <Switch
                            size="small"
                            checked={on}
                            disabled={busy === system}
                            onChange={(v) =>
                              save(system, {
                                enabled: pref.enabled,
                                muted_types: pref.muted_types,
                                muted_scopes: pref.muted_scopes,
                                type_states: { ...states, [t.type]: v },
                              })
                            }
                            data-testid={`integration-pref-type-${t.type}`}
                          />
                          <Typography.Text style={{ fontSize: 12 }}>{t.label}</Typography.Text>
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
                      onChange={(e) => setScopesDraft((prev) => ({ ...prev, [system]: e.target.value }))}
                      onBlur={() => {
                        const scopes = draft
                          .split(',')
                          .map((x) => x.trim())
                          .filter(Boolean);
                        if (scopes.join(',') === (pref.muted_scopes ?? []).join(',')) return;
                        save(system, {
                          enabled: pref.enabled,
                          muted_types: pref.muted_types,
                          muted_scopes: scopes,
                          type_states: states,
                        });
                      }}
                      data-testid="integration-pref-scopes"
                    />
                  </Space>
                </div>
              </List.Item>
            );
          }}
        />
      )}
    </Card>
  );
}
