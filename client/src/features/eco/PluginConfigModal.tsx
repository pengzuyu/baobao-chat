/**
 * 插件通用配置页（弹窗，2026-12-27 重构）：MCP 服务 / 环境变量 / 其他配置项
 * 三区按需展示。
 *
 * 认证模型收敛：HTTP MCP 的认证只有「用什么值传 token」这一件事——按 server
 * 逐个显式选择 ①使用 BaobaoChat 身份（注入平台票据）②自定义请求头（头名可改，
 * 值取已有配置项或直接填，统一落 secrets.env）③不需要认证。作者在清单里的
 * 声明（x-bbc-auth / headers 里的 ${BBC_USER_TOKEN}）只作默认值，用户选择优先
 * （装配期在壳侧按 plugin-state.json 的 mcpAuth 覆盖作者写的凭据类 header）。
 *
 * 必填计数只针对环境变量/声明配置项（bbc.config[].required）；MCP 认证是枚举
 * 选择，不选/不完整则拒绝保存，不进计数。
 */
import { useEffect, useMemo, useState } from 'react';
import { Alert, AutoComplete, Input, message, Modal, Radio, Space, Tag, theme, Typography } from 'antd';
import { Button } from '../../shared/ui/Button';
import {
  fetchLocalState, writePluginConfig,
  type McpAuthMode, type PluginConfigDecl, type PluginLocalState, type PluginMcpAuth, type PluginMcpServer,
} from './api/plugins';

const AUTH_KEY_RE = /token|secret|key|auth|credential/i;

/** 「直接填写」的值落到 secrets.env 的键名（插件 + server 级，避开别处契约键） */
function autoKeyOf(pluginId: string, server: string): string {
  return `MCP_${pluginId}_${server}`.toUpperCase().replace(/[^A-Z0-9_]/g, '_');
}

interface Props {
  open: boolean;
  pluginId: string;
  pluginName?: string;
  manifest?: { configKeys?: string[]; configSecrets?: string[]; configDecls?: PluginConfigDecl[] } | null;
  onClose: () => void;
  /** 保存成功后父组件刷新本机态（卡片配置状态/抽屉随之） */
  onSaved?: () => void;
}

export function PluginConfigModal({ open, pluginId, pluginName, manifest, onClose, onSaved }: Props) {
  const { token } = theme.useToken();
  const [local, setLocal] = useState<PluginLocalState | null>(null);
  const [draft, setDraft] = useState<Record<string, string>>({});
  /** 每个 HTTP server 的认证选择（保存时整体提交） */
  const [auth, setAuth] = useState<Record<string, PluginMcpAuth>>({});
  /** 「直接填写」的明文（保存时写入自动键；已存的值从 config 回填） */
  const [literal, setLiteral] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!open || !pluginId) return;
    setLocal(null);
    setAuth({});
    setLiteral({});
    fetchLocalState(pluginId)
      .then((s) => {
        setLocal(s);
        // 无条件回填全量配置（含不在表单上渲染的键——保存要带上）
        setDraft(s?.config ?? {});
        const nextAuth: Record<string, PluginMcpAuth> = {};
        const nextLiteral: Record<string, string> = {};
        for (const sv of s?.mcpServers ?? []) {
          if (sv.kind !== 'http') continue;
          const a = sv.auth ?? { mode: 'none' as McpAuthMode };
          nextAuth[sv.name] = { ...a, headerName: a.headerName || 'Authorization' };
          if (a.mode === 'header' && a.valueFrom === 'literal' && a.envKey) {
            nextLiteral[sv.name] = s?.config?.[a.envKey] ?? '';
          }
        }
        setAuth(nextAuth);
        setLiteral(nextLiteral);
      })
      .catch(() => setLocal(null));
  }, [open, pluginId]);

  const servers = useMemo(() => local?.mcpServers ?? [], [local]);
  const httpServers = useMemo(() => servers.filter((sv) => sv.kind === 'http'), [servers]);
  const stdioServers = useMemo(() => servers.filter((sv) => sv.kind === 'stdio'), [servers]);

  // D53 声明索引：本机态（壳读盘）优先于父组件传的清单，两者同源
  const declByKey = useMemo(() => {
    const m = new Map<string, PluginConfigDecl>();
    for (const d of manifest?.configDecls ?? []) m.set(d.key, d);
    for (const d of local?.configDecls ?? []) m.set(d.key, d);
    return m;
  }, [manifest, local]);
  const labelOf = (key: string) => declByKey.get(key)?.label?.trim() || key;
  const requiredMissing = local?.configMissing ?? [];

  // 环境变量区（stdio env 引用的键）
  const envGroups = useMemo(
    () =>
      stdioServers
        .map((sv) => ({ server: sv.name, keys: sv.configEnv ?? [] }))
        .filter((g) => g.keys.length > 0),
    [stdioServers],
  );
  const envKeySet = useMemo(() => new Set(envGroups.flatMap((g) => g.keys)), [envGroups]);

  // 其他配置项：清单声明 + 自动发现 + 命令行参数引用（环境变量区之外的）
  const basicKeys = useMemo(() => {
    const set = new Set<string>();
    for (const k of manifest?.configKeys ?? []) set.add(k);
    for (const d of local?.discoveredConfigKeys ?? []) set.add(d.key);
    for (const sv of servers) for (const k of sv.configOther ?? []) set.add(k);
    return [...set].filter((k) => !envKeySet.has(k));
  }, [manifest, local, servers, envKeySet]);

  // 「自定义请求头 → 用已有配置项」的候选（本插件声明的/引用的键）
  const configOptions = useMemo(() => {
    const keys = new Set<string>(basicKeys);
    for (const g of envGroups) for (const k of g.keys) keys.add(k);
    return [...keys].map((k) => ({ value: k, label: `${labelOf(k)}（${k}）` }));
  }, [basicKeys, envGroups, declByKey]);

  const patchAuth = (server: string, patch: Partial<PluginMcpAuth>) =>
    setAuth((prev) => ({
      ...prev,
      [server]: { ...(prev[server] ?? { mode: 'none' }), ...patch },
    }));

  const save = () => {
    // 必填只算声明配置项（环境变量/其他配置项）；留空的可选项照旧可存
    const missing = (local?.configRequired ?? []).filter((k) => !(draft[k] ?? '').trim());
    if (missing.length > 0) {
      message.error(`必填项未填写：${missing.map(labelOf).join('、')}`);
      return;
    }
    // MCP 认证是枚举选择：缺项不许保存（不参与上面的计数）
    for (const sv of httpServers) {
      const a = auth[sv.name];
      if (!a?.mode) {
        message.error(`MCP「${sv.name}」还没选择认证方式`);
        return;
      }
      if (a.mode !== 'header') continue;
      if (!(a.headerName ?? '').trim()) {
        message.error(`MCP「${sv.name}」的请求头名称不能为空`);
        return;
      }
      if (a.valueFrom === 'literal') {
        if (!(literal[sv.name] ?? '').trim()) {
          message.error(`MCP「${sv.name}」还没填凭据值`);
          return;
        }
      } else if (!(a.envKey ?? '').trim()) {
        message.error(`MCP「${sv.name}」还没选凭据来源`);
        return;
      }
    }
    const values: Record<string, string> = { ...draft };
    const authPayload: Record<string, PluginMcpAuth> = {};
    for (const sv of httpServers) {
      const a = auth[sv.name];
      if (a.mode !== 'header') {
        authPayload[sv.name] = { mode: a.mode };
        continue;
      }
      if (a.valueFrom === 'literal') {
        const key = autoKeyOf(pluginId, sv.name);
        values[key] = literal[sv.name] ?? '';
        authPayload[sv.name] = { mode: 'header', headerName: a.headerName?.trim() || 'Authorization', envKey: key, valueFrom: 'literal' };
      } else {
        authPayload[sv.name] = { mode: 'header', headerName: a.headerName?.trim() || 'Authorization', envKey: a.envKey ?? '', valueFrom: 'config' };
      }
    }
    setBusy(true);
    writePluginConfig(pluginId, values, Object.keys(authPayload).length > 0 ? authPayload : undefined)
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
    !editable ||
    (httpServers.length === 0 && stdioServers.length === 0 && envGroups.length === 0 && basicKeys.length === 0);

  const card = (children: React.ReactNode) => (
    <div
      style={{
        marginTop: 10,
        padding: '10px 12px',
        border: `1px solid ${token.colorBorderSecondary}`,
        borderRadius: token.borderRadius,
      }}
    >
      {children}
    </div>
  );

  const serverHead = (sv: PluginMcpServer) => (
    <div style={{ display: 'flex', alignItems: 'baseline', gap: 6, flexWrap: 'wrap' }}>
      <Typography.Text strong style={{ fontSize: 13 }}>
        {sv.name}
      </Typography.Text>
      <Tag style={{ marginInlineEnd: 0 }}>{sv.kind === 'http' ? 'HTTP' : 'stdio'}</Tag>
      {sv.url ? (
        <Typography.Text type="secondary" style={{ fontSize: 11, wordBreak: 'break-all' }}>
          {sv.url}
        </Typography.Text>
      ) : null}
    </div>
  );

  const renderHttpServer = (sv: PluginMcpServer) => {
    const a = auth[sv.name] ?? { mode: 'none' as McpAuthMode };
    const valueFrom = a.valueFrom ?? 'config';
    return (
      <div key={sv.name} data-testid={`bbc-plugin-mcp-${sv.name}`}>
        {card(
          <>
            {serverHead(sv)}
            <Radio.Group
              style={{ marginTop: 8, display: 'flex', flexDirection: 'column', gap: 4 }}
              value={a.mode}
              onChange={(ev) => patchAuth(sv.name, { mode: ev.target.value as McpAuthMode })}
            >
              <Radio value="identity" style={{ fontSize: 13 }}>
                使用 BaobaoChat 身份
                <Typography.Text type="secondary" style={{ fontSize: 12, marginInlineStart: 6 }}>
                  自动注入平台票据（以你的登录身份调用，当前用户全量权限）
                </Typography.Text>
              </Radio>
              <Radio value="header" style={{ fontSize: 13 }}>
                自定义请求头
                <Typography.Text type="secondary" style={{ fontSize: 12, marginInlineStart: 6 }}>
                  传第三方系统签发的 token（值取自配置项或直接填）
                </Typography.Text>
              </Radio>
              <Radio value="none" style={{ fontSize: 13 }}>
                不需要认证
                <Typography.Text type="secondary" style={{ fontSize: 12, marginInlineStart: 6 }}>
                  匿名调用，不带任何凭据
                </Typography.Text>
              </Radio>
            </Radio.Group>
            {a.mode === 'header' ? (
              <div style={{ marginTop: 8, paddingInlineStart: 24 }}>
                <Space size={8} wrap>
                  <Input
                    style={{ width: 190 }}
                    value={a.headerName ?? ''}
                    placeholder="请求头名（如 Authorization、X-Api-Key）"
                    onChange={(ev) => patchAuth(sv.name, { headerName: ev.target.value })}
                    data-testid={`bbc-plugin-mcp-header-name-${sv.name}`}
                  />
                  <Radio.Group
                    value={valueFrom}
                    onChange={(ev) => patchAuth(sv.name, { valueFrom: ev.target.value as 'config' | 'literal' })}
                  >
                    <Radio value="config">用已有配置项</Radio>
                    <Radio value="literal">直接填写</Radio>
                  </Radio.Group>
                </Space>
                <div style={{ marginTop: 6 }}>
                  {valueFrom === 'config' ? (
                    <AutoComplete
                      style={{ width: '100%' }}
                      value={a.envKey ?? ''}
                      options={configOptions}
                      optionFilterProp="label"
                      placeholder="选一个配置项——它的值作为请求头值"
                      onChange={(v) => patchAuth(sv.name, { envKey: v })}
                      data-testid={`bbc-plugin-mcp-env-${sv.name}`}
                    />
                  ) : (
                    <Input.Password
                      value={literal[sv.name] ?? ''}
                      placeholder="敏感值，保存后存入本机 secrets.env"
                      onChange={(ev) => setLiteral((prev) => ({ ...prev, [sv.name]: ev.target.value }))}
                      data-testid={`bbc-plugin-mcp-literal-${sv.name}`}
                    />
                  )}
                </div>
                <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
                  值只存本机 secrets.env（用户级凭据文件，skill 脚本与命令环境可见）；每次调用现读，改完保存即时生效
                </Typography.Text>
              </div>
            ) : null}
          </>,
        )}
      </div>
    );
  };

  const renderStdioServer = (sv: PluginMcpServer) =>
    card(
      <>
        {serverHead(sv)}
        <Typography.Text
          code
          style={{ fontSize: 11, display: 'block', marginTop: 4, wordBreak: 'break-all' }}
        >
          {[sv.command ?? '', ...(sv.args ?? [])].join(' ')}
        </Typography.Text>
        <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
          本机子进程（当前系统用户权限），不走网络认证——凭据经下方配置项注入
        </Typography.Text>
      </>,
    );

  const renderKey = (key: string, authLike: boolean, serverCaption?: string) => {
    const decl = declByKey.get(key);
    const required = !!decl?.required;
    // 印章口径：声明 type 优先；未声明则凭据类键名走掩码、其余明文
    const secret = (decl?.type ?? (authLike ? 'secret' : 'string')) === 'secret';
    const Field = (secret ? Input.Password : Input) as typeof Input;
    const empty = required && !(draft[key] ?? '').trim();
    // 说明文案：作者写的 description 优先；没写就给按用途的兜底句
    const hint =
      decl?.description?.trim() ||
      (serverCaption
        ? '插件子进程的环境变量，启动时注入（以当前系统用户权限运行）'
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
        />
        <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
          {hint}
        </Typography.Text>
        {empty ? (
          <Typography.Text type="danger" style={{ fontSize: 12 }}>
            必填项：未填写不能启用插件
          </Typography.Text>
        ) : null}
      </div>
    );
  };

  const sectionTitle = (t: string, hint?: string) => (
    <div style={{ marginTop: t === 'MCP 服务' ? 0 : 18 }}>
      <Typography.Text strong style={{ display: 'block' }}>
        {t}
      </Typography.Text>
      {hint ? (
        <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 2 }}>
          {hint}
        </Typography.Text>
      ) : null}
    </div>
  );

  return (
    <Modal
      open={open}
      onCancel={onClose}
      title={pluginName ? `插件配置 — ${pluginName}` : '插件配置'}
      width={620}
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

          {servers.length > 0 ? (
            <div data-testid="bbc-plugin-config-mcp">
              {sectionTitle(
                'MCP 服务',
                '认证只有「用什么值传 token」这一件事：平台身份票据、你自己的凭据、或不认证——按 server 逐个选。',
              )}
              {httpServers.map(renderHttpServer)}
              {stdioServers.map(renderStdioServer)}
            </div>
          ) : null}

          {envGroups.map((g) => (
            <div key={g.server}>
              {sectionTitle('环境变量', `注入 ${g.server} 子进程的变量（启动时生效）`)}
              {g.keys.map((k) => renderKey(k, AUTH_KEY_RE.test(k), g.server))}
            </div>
          ))}

          {basicKeys.length > 0 ? (
            <div>
              {sectionTitle('其他配置项', '插件声明的配置项与命令行参数引用的值（统一存本机 secrets.env）')}
              {basicKeys.map((k) => renderKey(k, AUTH_KEY_RE.test(k)))}
            </div>
          ) : null}
        </div>
      )}
    </Modal>
  );
}
