/**
 * 插件通用配置页（弹窗，2026-12-26）：认证 / 环境变量 / 基础 三分区**按需展示**，
 * 替代详情抽屉底部那张混排表单。分组依据=mcp 定义里 ${CONFIG:key} 的目的地——
 * headers 引用→认证（密码框+平台凭证快捷填充）、env 引用→环境变量（按 server 分组）、
 * 其余（清单声明/args）→基础。2026-12-27 收敛：声明键值统一合并写用户级
 * secrets.env（CONFIG/SECRET 同池，skill 脚本与命令环境可读）；HTTP url 恒取
 * 清单值（MCP 包定死，服务地址覆盖废止）。
 */
import { useEffect, useMemo, useState } from 'react';
import { Alert, Input, message, Modal, Space, Switch, Tag, Typography } from 'antd';
import { KeyRound } from 'lucide-react';
import { Button } from '../../shared/ui/Button';
import {
  fetchLocalState, setPluginUseIdentity, writePluginConfig,
  type PluginConfigDecl, type PluginLocalState,
} from './api/plugins';

const PLATFORM_TOKEN = '${BBC_USER_TOKEN}';
const AUTH_KEY_RE = /token|secret|key|auth|credential/i;

interface Props {
  open: boolean;
  pluginId: string;
  pluginName?: string;
  manifest?: { configKeys?: string[]; configSecrets?: string[]; configDecls?: PluginConfigDecl[] } | null;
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

  // D53 声明索引：本机态（壳读盘）优先于父组件传的清单，两者同源
  const declByKey = useMemo(() => {
    const m = new Map<string, PluginConfigDecl>();
    for (const d of manifest?.configDecls ?? []) m.set(d.key, d);
    for (const d of local?.configDecls ?? []) m.set(d.key, d);
    return m;
  }, [manifest, local]);
  const labelOf = (key: string) => declByKey.get(key)?.label?.trim() || key;
  const requiredMissing = local?.configMissing ?? [];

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
  // 作者声明统一身份（x-bbc-auth / headers 占位）→ 恒注入，无需用户开关
  const identityDeclaredFinal = (local?.mcpServers ?? []).some((sv) => sv.authDeclared);
  // 身份目的地恒=清单 url（2026-12-27：url 包定死，无用户覆盖）
  const identityTargets = httpServers.map((sv) => sv.url || '').filter(Boolean);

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
          {identityTargets.length ? <div style={{ marginTop: 4 }}>目的地：{identityTargets.join('、')}</div> : null}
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
    // D53 必填校验：留空也能存（可选项场景），但必填项缺就不提交——
    // 后端在启用时会再拦一道，这里先把错误指到字段上
    const missing = (local?.configRequired ?? []).filter((k) => !(draft[k] ?? '').trim());
    if (missing.length > 0) {
      message.error(`必填项未填写：${missing.map(labelOf).join('、')}`);
      return;
    }
    setBusy(true);
    writePluginConfig(draft)
      .then((r) => {
        const auto = r?.autoEnabled ?? [];
        message.success(
          auto.length > 0 ? '配置已保存，插件已启用（工具面即时刷新）' : '配置已保存（工具面即时刷新）',
        );
        onSaved?.();
      })
      .catch((err) => message.error(`保存失败：${err instanceof Error ? err.message : '未知错误'}`))
      .finally(() => setBusy(false));
  };

  const editable = !!local;
  const nothing =
    !editable || (authKeys.length === 0 && envGroups.length === 0 && basicKeys.length === 0 && httpServers.length === 0);

  const renderKey = (key: string, authLike: boolean, serverCaption?: string) => {
    const quickFill = hasHttpServer && authLike;
    const decl = declByKey.get(key);
    const required = !!decl?.required;
    // 印章口径：声明 type 优先；未声明则认证类走掩码、其余明文
    const secret = (decl?.type ?? (authLike ? 'secret' : 'string')) === 'secret';
    const Field = (secret ? Input.Password : Input) as typeof Input;
    const empty = required && !(draft[key] ?? '').trim();
    // 说明文案：作者写的 description 优先；没写就给按目的地的兜底句，
    // 至少让人知道这一行是干什么的（D53）
    const hint =
      decl?.description?.trim() ||
      (serverCaption
        ? '插件子进程的环境变量，启动时注入（以当前系统用户权限运行）'
        : authLike
          ? '随每次调用发往该服务的请求头，值是凭据，保存在本机 secrets.env'
          : '插件声明的配置项（作者未写用途说明）');
    return (
      <div key={key + (serverCaption ?? '')} style={{ marginTop: 12 }}>
        <div style={{ display: 'flex', alignItems: 'baseline', gap: 6, flexWrap: 'wrap' }}>
          <Typography.Text style={{ fontSize: 13 }}>
            {decl?.label?.trim() || key}
            {required ? (
              <Typography.Text type="danger" style={{ fontSize: 13 }}>
                {' '}*
              </Typography.Text>
            ) : null}
          </Typography.Text>
          <Typography.Text type="secondary" style={{ fontSize: 11 }}>
            <code>{key}</code>
          </Typography.Text>
          {serverCaption ? (
            <Typography.Text type="secondary" style={{ fontSize: 11 }}>
              {serverCaption}
            </Typography.Text>
          ) : null}
        </div>
        <Field
          style={{ marginTop: 4 }}
          value={draft[key] ?? ''}
          status={empty ? 'error' : undefined}
          placeholder={decl?.placeholder || (authLike ? '敏感值，保存后存入本机 secrets.env' : '')}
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
        <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
          {hint}
        </Typography.Text>
        {empty ? (
          <Typography.Text type="danger" style={{ fontSize: 12 }}>
            必填项：未填写不能启用插件
          </Typography.Text>
        ) : null}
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
          <Button loading={busy} disabled={!editable} onClick={save} data-testid="bbc-plugin-config-save">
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
          {requiredMissing.length > 0 ? (
            <Alert
              type="warning"
              showIcon
              style={{ marginBottom: 12 }}
              message={`必填配置未填写：${requiredMissing.map(labelOf).join('、')}`}
              description="填完并保存后，插件会自动启用（未填齐前不会进 agent 工具面）。"
              data-testid="bbc-plugin-config-required"
            />
          ) : null}
          {authKeys.length > 0 || hasHttpServer ? (
            <>
              {sectionTitle('认证（MCP）')}
              <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
                敏感值存本地 secrets.env（用户级凭据文件，skill 脚本与命令环境可见）；「平台凭证」=调用时自动注入平台签发的身份票据（仅平台生态内服务可验证；第三方系统请粘贴其签发的 token）
              </Typography.Text>
              {authKeys.map((k) => renderKey(k, true))}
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
              {g.keys.map((k) => renderKey(k, AUTH_KEY_RE.test(k), g.server))}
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
