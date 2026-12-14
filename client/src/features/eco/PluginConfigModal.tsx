/**
 * 插件通用配置页（弹窗，2026-12-26）：认证 / 环境变量 / 基础 三分区**按需展示**，
 * 替代详情抽屉底部那张混排表单。分组依据=mcp 定义里 ${CONFIG:key} 的目的地——
 * headers 引用→认证（密码框+平台凭证快捷填充）、env 引用→环境变量（按 server 分组）、
 * 其余（清单声明/args）→基础。HTTP server 附「服务地址」覆盖（bbc.urlOverride.<server>，
 * 清单 url 保持 D38 禁变量写死——覆盖是用户显式行为，身份票据受众随之）。
 * 保存经 plugin_write_config 合并写（secret 键入钥匙串）。
 */
import { useEffect, useMemo, useState } from 'react';
import { Alert, Input, message, Modal, Space, Switch, Tag, Typography } from 'antd';
import { KeyRound } from 'lucide-react';
import { Button } from '../../shared/ui/Button';
import {
  fetchLocalState, setPluginUseIdentity, writePluginConfig,
  type PluginLocalState,
} from './api/plugins';

const PLATFORM_TOKEN = '${BBC_USER_TOKEN}';
const AUTH_KEY_RE = /token|secret|key|auth|credential/i;
const URL_OVERRIDE_PREFIX = 'bbc.urlOverride.';

interface Props {
  open: boolean;
  pluginId: string;
  pluginName?: string;
  manifest?: { configKeys?: string[]; configSecrets?: string[] } | null;
  onClose: () => void;
  /** 保存成功后父组件刷新本机态（抽屉配置摘要/身份目的地随之） */
  onSaved?: () => void;
}

export function PluginConfigModal({ open, pluginId, pluginName, manifest, onClose, onSaved }: Props) {
  const [local, setLocal] = useState<PluginLocalState | null>(null);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!open || !pluginId) return;
    setLocal(null);
    fetchLocalState(pluginId)
      .then((s) => {
        setLocal(s);
        // 无条件回填全量配置（含 urlOverride 键——普通表单不渲染但保存要带上）
        setDraft(s?.config ?? {});
      })
      .catch(() => setLocal(null));
  }, [open, pluginId]);

  const httpServers = useMemo(() => (local?.mcpServers ?? []).filter((sv) => sv.kind === 'http'), [local]);
  const hasHttpServer = httpServers.length > 0;

  // 分区键集合（按目的地）
  const envGroups = useMemo(
    () =>
      (local?.mcpServers ?? [])
        .filter((sv) => sv.kind === 'stdio')
        .map((sv) => ({ server: sv.name, keys: sv.configEnv ?? [] }))
        .filter((g) => g.keys.length > 0),
    [local],
  );
  const envKeySet = useMemo(() => new Set(envGroups.flatMap((g) => g.keys)), [envGroups]);
  const authKeys = useMemo(() => {
    const set = new Set<string>();
    for (const sv of local?.mcpServers ?? []) for (const k of sv.configHeaders ?? []) set.add(k);
    for (const k of manifest?.configSecrets ?? []) set.add(k);
    for (const d of local?.discoveredConfigKeys ?? []) {
      if (d.secret && !envKeySet.has(d.key)) set.add(d.key);
    }
    return [...set];
  }, [local, manifest, envKeySet]);
  const basicKeys = useMemo(() => {
    const set = new Set<string>();
    for (const k of manifest?.configKeys ?? []) set.add(k);
    for (const d of local?.discoveredConfigKeys ?? []) set.add(d.key);
    for (const sv of local?.mcpServers ?? []) for (const k of sv.configOther ?? []) set.add(k);
    return [...set].filter((k) => !authKeys.includes(k) && !envKeySet.has(k));
  }, [manifest, local, authKeys, envKeySet]);
  const secretKeys = useMemo(() => {
    const set = new Set(authKeys);
    // 基础区里 auth 形态的键也走钥匙串（与抽屉旧口径一致）
    for (const k of basicKeys) if (AUTH_KEY_RE.test(k)) set.add(k);
    return [...set];
  }, [authKeys, basicKeys]);

  // 服务地址覆盖（http server）：生效值=覆盖键 || 清单 url
  const urlOverrides = useMemo(
    () =>
      httpServers.map((sv) => ({
        name: sv.name,
        declared: sv.url ?? '',
        value: draft[`${URL_OVERRIDE_PREFIX}${sv.name}`] ?? '',
      })),
    [httpServers, draft],
  );
  const overridesChanged = useMemo(
    () => urlOverrides.some((o) => o.value !== (local?.config?.[`${URL_OVERRIDE_PREFIX}${o.name}`] ?? '')),
    [urlOverrides, local],
  );
  // 作者声明统一身份（x-bbc-auth / headers 占位）→ 恒注入，无需用户开关
  const identityDeclaredFinal = (local?.mcpServers ?? []).some((sv) => sv.authDeclared);
  const effectiveUrls = urlOverrides.map((o) => o.value || o.declared).filter(Boolean);

  const toggleIdentity = (enabled: boolean) => {
    if (!enabled) {
      setBusy(true);
      setPluginUseIdentity(pluginId, false)
        .then(() => {
          setLocal((prev) => (prev ? { ...prev, useIdentity: false } : prev));
          onSaved?.();
        })
        .finally(() => setBusy(false));
      return;
    }
    Modal.confirm({
      title: '以你的身份调用？',
      content: (
        <div>
          <div>⚠️ 该插件的 HTTP MCP 将以你的身份调用系统（自动注入登录凭证，签发全量权限票据）</div>
          {effectiveUrls.length ? <div style={{ marginTop: 4 }}>目的地：{effectiveUrls.join('、')}</div> : null}
        </div>
      ),
      onOk: () =>
        setPluginUseIdentity(pluginId, true).then(() => {
          setLocal((prev) => (prev ? { ...prev, useIdentity: true } : prev));
          onSaved?.();
        }),
    });
  };

  const save = () => {
    setBusy(true);
    writePluginConfig(pluginId, draft, secretKeys)
      .then(() => {
        message.success('配置已保存（工具面即时刷新）');
        onSaved?.();
      })
      .catch((err) => message.error(`保存失败：${err instanceof Error ? err.message : '未知错误'}`))
      .finally(() => setBusy(false));
  };

  // 保存（含服务地址变更确认：覆盖是显式行为——身份票据受众/插件调用目的地随之）
  const saveWithConfirm = () => {
    if (overridesChanged) {
      Modal.confirm({
        title: '确认变更服务地址？',
        content: (
          <div>
            {urlOverrides
              .filter((o) => o.value !== (local?.config?.[`${URL_OVERRIDE_PREFIX}${o.name}`] ?? ''))
              .map((o) => (
                <div key={o.name}>
                  {o.name}：{o.declared || '（清单值）'} → <Typography.Text code>{o.value || o.declared}</Typography.Text>
                </div>
              ))}
            <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
              {local?.useIdentity
                ? '「以我的身份调用」开启时，平台签发的身份票据将发往新地址——确认新地址可信。'
                : '插件将调用新地址——确认其可信。'}
            </Typography.Text>
          </div>
        ),
        onOk: save,
      });
      return;
    }
    save();
  };

  const editable = !!local;
  const nothing =
    !editable || (authKeys.length === 0 && envGroups.length === 0 && basicKeys.length === 0 && httpServers.length === 0);

  const renderKey = (key: string, authLike: boolean, serverCaption?: string) => {
    const quickFill = hasHttpServer && authLike;
    return (
      <div key={key + (serverCaption ?? '')} style={{ marginTop: 8 }}>
        {serverCaption ? (
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {serverCaption}
          </Typography.Text>
        ) : null}
        <Input.Password
          value={draft[key] ?? ''}
          placeholder={authLike ? '敏感值，保存后存入系统钥匙串' : ''}
          onChange={(ev) => setDraft((prev) => ({ ...prev, [key]: ev.target.value }))}
          addonAfter={
            quickFill ? (
              <Button
                variant="text"
                size="small"
                icon={<KeyRound size={12} aria-hidden />}
                title="填入平台凭证——调用时自动注入平台签发的身份票据（仅平台生态内服务可验证）"
                onClick={() => setDraft((prev) => ({ ...prev, [key]: PLATFORM_TOKEN }))}
              >
                平台凭证
              </Button>
            ) : undefined
          }
        />
        {draft[key] === PLATFORM_TOKEN ? (
          <Tag
            icon={<KeyRound size={11} aria-hidden />}
            closable
            onClose={() => setDraft((prev) => ({ ...prev, [key]: '' }))}
            style={{ marginTop: 4 }}
          >
            平台凭证 · 调用时自动注入
          </Tag>
        ) : null}
      </div>
    );
  };

  const sectionTitle = (t: string) => (
    <Typography.Text strong style={{ display: 'block', marginTop: t === '认证' ? 0 : 16 }}>
      {t}
    </Typography.Text>
  );

  return (
    <Modal
      open={open}
      onCancel={onClose}
      title={pluginName ? `插件配置 — ${pluginName}` : '插件配置'}
      width={560}
      footer={
        <Space size={8}>
          <Button variant="secondary" onClick={onClose}>
            关闭
          </Button>
          <Button loading={busy} disabled={!editable} onClick={saveWithConfirm} data-testid="bbc-plugin-config-save">
            保存配置
          </Button>
        </Space>
      }
    >
      {nothing ? (
        <Typography.Text type="secondary">
          该插件无需配置——装好即用（所有工具调用与内置工具同一审批门控）。
        </Typography.Text>
      ) : (
        <div data-testid="bbc-plugin-config-body">
          {authKeys.length > 0 || hasHttpServer ? (
            <>
              {sectionTitle('认证（MCP）')}
              <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
                敏感值存系统钥匙串；「平台凭证」=调用时自动注入平台签发的身份票据（仅平台生态内服务可验证；第三方系统请粘贴其签发的 token）
              </Typography.Text>
              {authKeys.map((k) => renderKey(k, true))}
              {hasHttpServer ? (
                <div style={{ marginTop: 12 }}>
                  <Typography.Text style={{ fontSize: 13 }}>服务地址</Typography.Text>
                  {urlOverrides.map((o) => (
                    <div key={o.name} style={{ marginTop: 6 }}>
                      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                        {o.name}（清单：{o.declared || '—'}）
                      </Typography.Text>
                      <Input
                        value={o.value}
                        placeholder="留空=用清单地址"
                        onChange={(ev) =>
                          setDraft((prev) => ({ ...prev, [`${URL_OVERRIDE_PREFIX}${o.name}`]: ev.target.value }))
                        }
                      />
                    </div>
                  ))}
                </div>
              ) : null}
              {hasHttpServer && !identityDeclaredFinal ? (
                <div style={{ marginTop: 12 }}>
                  <Space size={8}>
                    <Switch checked={!!local?.useIdentity} onChange={toggleIdentity} disabled={busy} />
                    <Typography.Text style={{ fontSize: 13 }}>以我的身份调用</Typography.Text>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      HTTP MCP 自动注入登录凭证
                    </Typography.Text>
                  </Space>
                </div>
              ) : null}
              {hasHttpServer && identityDeclaredFinal ? (
                <Alert
                  type="info"
                  showIcon
                  style={{ marginTop: 12 }}
                  message="作者声明统一身份——HTTP MCP 恒以你的身份调用（禁用/卸载插件即停止）"
                />
              ) : null}
            </>
          ) : null}

          {envGroups.map((g) => (
            <div key={g.server}>
              {sectionTitle('环境变量')}
              {g.keys.map((k) => renderKey(k, AUTH_KEY_RE.test(k), `${g.server} · ${k}`))}
            </div>
          ))}

          {basicKeys.length > 0 ? (
            <div>
              {sectionTitle('基础')}
              {basicKeys.map((k) => renderKey(k, AUTH_KEY_RE.test(k)))}
            </div>
          ) : null}
        </div>
      )}
    </Modal>
  );
}
