/**
 * 事件中心（D48 §4）：事件源管理（secret 轮换 / 测试 / 启停）+ 规则档位配置 +
 * 事件收件箱。数据面 per-user（壳侧按当前登录用户取 eco/event-sources.json 与
 * secrets.env）。P0：raw 归一化（type 固定 raw），精细适配器随插件（P1）。
 */

import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  Alert,
  Button,
  Card,
  Empty,
  Form,
  Input,
  Modal,
  Popconfirm,
  Select,
  Space,
  Switch,
  Table,
  Tag,
  Tooltip,
  Typography,
  App as AntApp,
} from 'antd';
import { Bell, Copy, Plus, RefreshCw, Trash2, Zap } from 'lucide-react';
import { AgentSubNav } from '../agent/components/AgentSubNav';

interface SourceConfig {
  id: string;
  verify: string;
  verifyHeader?: string;
  identityPath?: string;
  identityValue?: string;
  /** 注册来源插件（bbc.ext.events 导入）——卸载/禁用该插件时源被停用、规则保留 */
  fromPlugin?: string | null;
  enabled: boolean;
}

interface EventRule {
  id: string;
  source?: string;
  type?: string;
  path?: string;
  op?: string;
  value?: string;
  action: string;
  skill?: string;
  mode?: string;
}

interface EventConfig {
  listen: string;
  sources: SourceConfig[];
  rules: EventRule[];
}

/** 壳侧 event_host_addrs：本机网卡地址候选（unix getifaddrs / Windows GetAdaptersAddresses，不开 socket） */
interface HostAddr {
  ip: string;
  /** 网卡名（unix en0/en16；Windows FriendlyName——虚拟网卡多靠它区分） */
  name?: string | null;
  /** 发往 BBC 服务端的路由出口网卡（服务端不在本机网段、经路由器转发时也判得出） */
  route: boolean;
  /** 与服务端同网段（按真实掩码） */
  sameSubnet: boolean;
  loopback: boolean;
}
interface HostInfo { listen: string; port: string; gatewayHost?: string | null; addrs: HostAddr[] }

/** 监听模式：回环（只本机可达）/ 全部网卡 / 绑定单个 IP（只有该地址可达） */
type ListenMode = 'loopback' | 'all' | 'pinned';

const listenModeOf = (listen: string): ListenMode => {
  const host = listen.split(':')[0] ?? '';
  if (/^(127\.|localhost$|::1$)/.test(host)) return 'loopback';
  if (host === '' || host === '0.0.0.0' || host === '::') return 'all';
  return 'pinned';
};

/** 默认展示的地址：监听绑定的那个 IP（它是唯一可达的）> 发往服务端的出口网卡 > 与服务端同网段 > 首个非回环 > 127.0.0.1 */
const pickDefaultIp = (hi: HostInfo): string => {
  const listenHost = hi.listen.split(':')[0] ?? '';
  return hi.addrs.find((a) => a.ip === listenHost)?.ip
    ?? hi.addrs.find((a) => a.route)?.ip
    ?? hi.addrs.find((a) => a.sameSubnet)?.ip
    ?? hi.addrs.find((a) => !a.loopback)?.ip
    ?? hi.addrs[hi.addrs.length - 1]?.ip
    ?? '127.0.0.1';
};

const addrLabel = (a: HostAddr) =>
  [a.ip, a.name ? `· ${a.name}` : '', a.route ? '· 发往服务端走此网卡' : '', a.sameSubnet ? '· 与服务端同网段' : '', a.loopback ? '· 仅本机' : '']
    .filter(Boolean)
    .join(' ');

interface InboxItem {
  envelope: { id: string; source: string; type: string; subject: string; summary: string; receivedAt: number };
  action: string;
  sessionId?: string;
  note?: string;
}

const ACTION_LABEL: Record<string, { label: string; color: string }> = {
  archive: { label: 'L0 归档', color: 'default' },
  notify: { label: 'L1 通知', color: 'blue' },
  summarize: { label: 'L2 摘要', color: 'cyan' },
  prepare: { label: 'L3 预处理', color: 'orange' },
  auto: { label: 'L4 自主', color: 'red' },
};

const DEFAULT_CONFIG: EventConfig = { listen: '127.0.0.1:8791', sources: [], rules: [] };

export function EventCenterPage() {
  const { message } = AntApp.useApp();
  const [config, setConfig] = useState<EventConfig>(DEFAULT_CONFIG);
  const [inbox, setInbox] = useState<InboxItem[]>([]);
  const [listenAddr, setListenAddr] = useState('');
  const [hostInfo, setHostInfo] = useState<HostInfo | null>(null);
  const [selIp, setSelIp] = useState('');
  const [newListen, setNewListen] = useState('');
  const [sourceModal, setSourceModal] = useState<SourceConfig | null>(null);
  const [ruleModal, setRuleModal] = useState<EventRule | null>(null);
  const [secretShown, setSecretShown] = useState<{ source: string; secret: string; envKey: string } | null>(null);

  const load = useCallback(async () => {
    try {
      const cfg = await invoke<EventConfig>('event_config_get');
      setConfig({ ...DEFAULT_CONFIG, ...cfg });
      const addr = await invoke<string>('event_listen_addr');
      setListenAddr(addr);
      const hi = await invoke<HostInfo>('event_host_addrs');
      setHostInfo(hi);
      setSelIp((prev) => prev || pickDefaultIp(hi));
      const inboxRep = await invoke<{ items: InboxItem[] }>('event_inbox_list', { limit: 100 });
      setInbox(inboxRep.items ?? []);
    } catch (e) {
      message.error(`加载失败：${e}`);
    }
  }, [message]);

  useEffect(() => { void load(); }, [load]);

  const save = useCallback(async (next: EventConfig) => {
    try {
      await invoke('event_config_set', { config: next });
      setConfig(next);
      message.success('已保存');
    } catch (e) {
      message.error(`保存失败：${e}`);
    }
  }, [message]);

  // 改监听地址：壳侧监听线程 5s 内自动重绑，无需重启应用
  const saveListen = async () => {
    const v = newListen.trim();
    if (!/^\S+:\d{1,5}$/.test(v)) {
      message.warning('格式应为 地址:端口，例如 0.0.0.0:8791');
      return;
    }
    await save({ ...config, listen: v });
    setNewListen('');
    setSelIp(''); // 监听模式变了，默认地址按新口径重算（绑定单 IP 时只有它可达）
    void load();
  };

  const rotateSecret = async (source: string) => {
    try {
      const rep = await invoke<{ secret: string; envKey: string }>('event_secret_rotate', { source });
      setSecretShown({ source, secret: rep.secret, envKey: rep.envKey });
    } catch (e) {
      message.error(`轮换失败：${e}`);
    }
  };

  const fireTest = async (source: string) => {
    try {
      await invoke('event_fire_test', { source });
      message.success('测试事件已注入管道（见收件箱）');
      void load();
    } catch (e) {
      message.warning(`${e}`);
    }
  };

  const upsertSource = (s: SourceConfig) => {
    const others = config.sources.filter((x) => x.id !== s.id);
    void save({ ...config, sources: [...others, s].sort((a, b) => a.id.localeCompare(b.id)) });
    setSourceModal(null);
  };

  const upsertRule = (r: EventRule) => {
    const others = config.rules.filter((x) => x.id !== r.id);
    void save({ ...config, rules: [...others, r] });
    setRuleModal(null);
  };

  // 展示/复制的 webhook 前缀：本机候选地址自动拼接（不再让人自己找 IP）
  const listenMode = listenModeOf(listenAddr);
  const listenHost = listenAddr.split(':')[0] ?? '';
  const lanAddrs = (hostInfo?.addrs ?? []).filter((a) => !a.loopback);
  // 服务端不在本机任何网段（经路由器转发，如本机无 172.16 地址却要到 172.16 段）——
  // 与服务端同内网的推送方只能走这张出口网卡，明说免得用户找 172.16 的地址找不到
  const routeAddr = hostInfo?.addrs.find((a) => a.route && !a.loopback);
  const routeHint = routeAddr && !routeAddr.sameSubnet && hostInfo?.gatewayHost && (
    <>服务端 <code>{hostInfo.gatewayHost}</code> 不在本机任何网段，经 <code>{routeAddr.ip}</code>
      {routeAddr.name ? `（${routeAddr.name}）` : ''} 的路由可达——与服务器同内网的 GitLab/Jenkins 请用该地址（中间路由器需放通）。
      <br /></>
  );
  const port = hostInfo?.port ?? listenAddr.split(':')[1] ?? '?';
  const urlPrefix = `http://${selIp || hostInfo?.addrs[0]?.ip || '127.0.0.1'}:${port}`;
  // 绑定了单 IP 但该 IP 已不是本机地址（DHCP 换了/IP 填错）→ 监听根本起不来
  const pinnedStale = listenMode === 'pinned' && !hostInfo?.addrs.some((a) => a.ip === listenHost);
  const needListenFix = listenMode === 'loopback' ? lanAddrs.length > 0 : pinnedStale;
  const listenFix = (
    <Space wrap size={4}>
      <Input
        size="small"
        style={{ width: 190 }}
        value={newListen}
        placeholder={`${lanAddrs[0]?.ip ?? '0.0.0.0'}:${port}`}
        onChange={(e) => setNewListen(e.target.value)}
      />
      <Button size="small" type="primary" onClick={() => void saveListen()}>保存</Button>
      <Button size="small" onClick={() => setNewListen(`0.0.0.0:${port}`)}>监听全部网卡</Button>
    </Space>
  );

  const copy = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      message.success('已复制');
    } catch {
      message.warning('复制失败，请手动选择');
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minWidth: 0 }}>
      <AgentSubNav />
      <div style={{ flex: 1, overflow: 'auto', padding: 20 }} data-testid="event-center">
      <Typography.Title level={4} style={{ marginTop: 0 }}>
        <Bell size={18} style={{ verticalAlign: '-3px', marginRight: 6 }} />
        事件中心
      </Typography.Title>
      <Typography.Paragraph type="secondary" style={{ marginBottom: 16 }}>
        外部系统（GitLab / Jenkins / 自定义）经 Webhook 推送事件；规则决定处理深度——通知、摘要，
        或唤醒 agent 按流程处理（写操作需你确认）。
      </Typography.Paragraph>

      <Alert
        type={needListenFix ? 'warning' : 'info'}
        showIcon
        style={{ marginBottom: 16 }}
        message={
          <Space wrap size={4}>
            <span>Webhook 地址前缀：</span>
            {hostInfo && hostInfo.addrs.length > 1 ? (
              <Select
                size="small"
                value={selIp || hostInfo.addrs[0]?.ip}
                onChange={setSelIp}
                options={hostInfo.addrs.map((a) => ({ value: a.ip, label: addrLabel(a) }))}
                style={{ minWidth: 220 }}
              />
            ) : (
              <code>{hostInfo?.addrs[0]?.ip ?? '127.0.0.1'}</code>
            )}
            <code>:{port}/webhook/&lt;事件源&gt;</code>
            <Button type="text" size="small" icon={<Copy size={12} />} onClick={() => void copy(`${urlPrefix}/webhook/<事件源>`)} />
          </Space>
        }
        description={
          <>
            监听 {listenAddr}（保存后数秒内自动生效，无需重启应用）。
            {listenMode === 'loopback' && needListenFix && (
              <>当前只监听本机回环，其它机器上的 GitLab/Jenkins 推不进来——改成内网地址或监听全部网卡：
                <br />
                {listenFix}
                <br />
                首次监听内网地址时系统防火墙可能弹授权（Windows「允许访问」/ macOS「允许」），请放行，否则推送仍被拦。
              </>
            )}
            {listenMode === 'all' && <>监听全部网卡，下方任一地址均可推送。</>}
            {listenMode === 'pinned' && !pinnedStale && (
              <>监听绑定在 <code>{listenHost}</code>，只有该地址可达；要用其它网卡地址请改为 <code>0.0.0.0:{port}</code>。</>
            )}
            {pinnedStale && (
              <>监听地址 <code>{listenHost}</code> 不是本机当前网卡地址（IP 可能变了），监听起不来——改成当前地址或监听全部网卡：
                <br />
                {listenFix}
              </>
            )}
            {routeHint}
            {'　'}每个事件源一个独立 Secret：下方「轮换」生成后，粘到对应系统 Webhook 配置的 Secret 栏。
          </>
        }
      />

      <Card
        title="事件源"
        extra={
          <Button
            size="small"
            icon={<Plus size={13} />}
            onClick={() =>
              setSourceModal({ id: '', verify: 'header-token', verifyHeader: 'X-Gitlab-Token', enabled: true })
            }
          >
            新增事件源
          </Button>
        }
        style={{ marginBottom: 16 }}
      >
        {config.sources.length === 0 ? (
          <Empty description="尚无事件源——装带事件适配器的插件（bbc.ext.events）自动出现并生成 Secret，或手动新增（保存即出 Secret）" />
        ) : (
          <Space direction="vertical" style={{ width: '100%' }}>
            {config.sources.map((s) => (
              <Card
                key={s.id}
                size="small"
                title={
                  <Space>
                    <span style={{ fontFamily: 'monospace' }}>{s.id}</span>
                    <Tag>{s.verify === 'bearer' ? 'Bearer' : s.verifyHeader ?? 'X-Gitlab-Token'}</Tag>
                    {s.enabled ? <Tag color="green">已启用</Tag> : <Tag>已停用</Tag>}
                    {s.fromPlugin && <Tag color="purple">来自插件 {s.fromPlugin}</Tag>}
                  </Space>
                }
                extra={
                  <Space>
                    <Tooltip title="生成/轮换 Secret（明文仅显示一次）">
                      <Button size="small" onClick={() => void rotateSecret(s.id)}>Secret</Button>
                    </Tooltip>
                    <Tooltip title="注入测试事件（走完整管道）">
                      <Button size="small" icon={<Zap size={13} />} onClick={() => void fireTest(s.id)}>测试</Button>
                    </Tooltip>
                    <Button size="small" onClick={() => setSourceModal({ ...s })}>编辑</Button>
                    <Popconfirm
                      title="删除该事件源？"
                      onConfirm={() =>
                        void save({ ...config, sources: config.sources.filter((x) => x.id !== s.id) })
                      }
                    >
                      <Button size="small" danger icon={<Trash2 size={13} />} />
                    </Popconfirm>
                    <Switch
                      size="small"
                      checked={s.enabled}
                      onChange={(v) => upsertSource({ ...s, enabled: v })}
                    />
                  </Space>
                }
              >
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  Webhook URL：<code>{urlPrefix}/webhook/{s.id}</code>
                  <Button type="text" size="small" icon={<Copy size={12} />} onClick={() => void copy(`${urlPrefix}/webhook/${s.id}`)} />
                  {'　'}Secret 键：<code>{s.id.toUpperCase().replace(/-/g, '_')}_WEBHOOK_SECRET</code>
                  {s.identityPath && (
                    <>　身份过滤：<code>{s.identityPath}</code> = <code>{s.identityValue}</code></>
                  )}
                </Typography.Text>
              </Card>
            ))}
          </Space>
        )}
      </Card>

      <Card
        title="处理规则（首匹配）"
        extra={
          <Button
            size="small"
            icon={<Plus size={13} />}
            onClick={() =>
              setRuleModal({ id: `r-${Date.now()}`, source: config.sources[0]?.id, action: 'notify' })
            }
          >
            新增规则
          </Button>
        }
        style={{ marginBottom: 16 }}
      >
        <Table
          size="small"
          rowKey="id"
          dataSource={config.rules}
          pagination={false}
          locale={{ emptyText: '尚无规则——未匹配规则的事件默认 L1 通知' }}
          columns={[
            { title: '事件源', dataIndex: 'source', width: 100, render: (v) => v ?? '任意' },
            { title: '类型', dataIndex: 'type', width: 100, render: (v) => v ?? '任意' },
            { title: 'Payload 条件', width: 180, render: (_: unknown, r: EventRule) => (r.path ? <code>{r.path} {r.op} {r.value}</code> : '—') },
            {
              title: '处理档位',
              dataIndex: 'action',
              width: 150,
              render: (_: unknown, r: EventRule) => {
                const meta = ACTION_LABEL[r.action] ?? { label: r.action, color: 'default' };
                return (
                  <Space>
                    <Tag color={meta.color}>{meta.label}</Tag>
                    {(r.action === 'prepare' || r.action === 'auto') && r.skill && <Tag>skill: {r.skill}</Tag>}
                    {r.action === 'auto' && <Tag>mode: {r.mode ?? 'full-auto'}</Tag>}
                  </Space>
                );
              },
            },
            {
              title: '',
              width: 110,
              render: (_: unknown, r: EventRule) => (
                <Space>
                  <Button size="small" onClick={() => setRuleModal({ ...r })}>编辑</Button>
                  <Popconfirm
                    title="删除该规则？"
                    onConfirm={() => void save({ ...config, rules: config.rules.filter((x) => x.id !== r.id) })}
                  >
                    <Button size="small" danger icon={<Trash2 size={12} />} />
                  </Popconfirm>
                </Space>
              ),
            },
          ]}
        />
      </Card>

      <Card
        title="事件收件箱"
        extra={
          <Button size="small" icon={<RefreshCw size={13} />} onClick={() => void load()}>刷新</Button>
        }
      >
        <Table
          size="small"
          rowKey={(r) => r.envelope.id}
          dataSource={inbox}
          pagination={{ pageSize: 10 }}
          locale={{ emptyText: '尚无事件' }}
          columns={[
            {
              title: '时间',
              width: 150,
              render: (_: unknown, r: InboxItem) =>
                new Date(r.envelope.receivedAt * 1000).toLocaleString(),
            },
            { title: '来源', dataIndex: ['envelope', 'source'], width: 90 },
            { title: '主题', dataIndex: ['envelope', 'subject'], ellipsis: true },
            {
              title: '处理',
              width: 120,
              render: (_: unknown, r: InboxItem) => {
                const meta = ACTION_LABEL[r.action] ?? { label: r.action, color: 'default' };
                return <Tag color={meta.color}>{meta.label}</Tag>;
              },
            },
            {
              title: '结果',
              render: (_: unknown, r: InboxItem) =>
                r.sessionId ? (
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    会话 {r.sessionId.slice(0, 12)}…（工作台可追问）
                  </Typography.Text>
                ) : (
                  r.note ?? '—'
                ),
            },
          ]}
        />
      </Card>

      {/* 事件源编辑 */}
      <Modal
        title={config.sources.some((x) => x.id === sourceModal?.id) ? '编辑事件源' : '新增事件源'}
        open={sourceModal !== null}
        onCancel={() => setSourceModal(null)}
        onOk={async () => {
          if (!sourceModal?.id.trim()) {
            message.warning('事件源 id 不能为空');
            return;
          }
          const isNew = !config.sources.some((x) => x.id === sourceModal.id);
          upsertSource(sourceModal);
          if (isNew) {
            try {
              const sec = await invoke<{ secret: string | null; envKey: string; created: boolean }>(
                'event_source_secret_ensure', { source: sourceModal.id },
              );
              if (sec.created && sec.secret) {
                setSecretShown({ source: sourceModal.id, secret: sec.secret, envKey: sec.envKey });
              }
            } catch {
              // secret 生成失败不阻断源创建（事件中心「Secret」按钮可补）
            }
          }
        }}
      >
        <Form layout="vertical">
          <Form.Item label="事件源 id（Webhook URL 段与 Secret 键名前缀，小写字母数字与 -）">
            <Input
              value={sourceModal?.id}
              disabled={config.sources.some((x) => x.id === sourceModal?.id)}
              onChange={(e) => sourceModal && setSourceModal({ ...sourceModal, id: e.target.value })}
              placeholder="gitlab"
            />
          </Form.Item>
          <Form.Item label="鉴权方式">
            <Select
              value={sourceModal?.verify}
              onChange={(v) => sourceModal && setSourceModal({ ...sourceModal, verify: v })}
              options={[
                { value: 'header-token', label: 'Header Token（GitLab 惯例）' },
                { value: 'bearer', label: 'Bearer Token' },
              ]}
            />
          </Form.Item>
          {sourceModal?.verify === 'header-token' && (
            <Form.Item label="鉴权头名">
              <Input
                value={sourceModal.verifyHeader}
                onChange={(e) => setSourceModal({ ...sourceModal, verifyHeader: e.target.value })}
                placeholder="X-Gitlab-Token"
              />
            </Form.Item>
          )}
          <Form.Item label="身份过滤（可选）——payload 字段值与期望值相等才处理，否则归档">
            <Space.Compact style={{ width: '100%' }}>
              <Input
                value={sourceModal?.identityPath}
                onChange={(e) => sourceModal && setSourceModal({ ...sourceModal, identityPath: e.target.value })}
                placeholder="$.user.username"
              />
              <Input
                value={sourceModal?.identityValue}
                onChange={(e) => sourceModal && setSourceModal({ ...sourceModal, identityValue: e.target.value })}
                placeholder="pengzuyu"
              />
            </Space.Compact>
          </Form.Item>
        </Form>
      </Modal>

      {/* 规则编辑 */}
      <Modal
        title={config.rules.some((x) => x.id === ruleModal?.id) ? '编辑规则' : '新增规则'}
        open={ruleModal !== null}
        onCancel={() => setRuleModal(null)}
        onOk={() => {
          if (!ruleModal) return;
          upsertRule(ruleModal);
        }}
      >
        <Form layout="vertical">
          <Form.Item label="事件源">
            <Select
              value={ruleModal?.source}
              onChange={(v) => ruleModal && setRuleModal({ ...ruleModal, source: v })}
              options={config.sources.map((s) => ({ value: s.id, label: s.id }))}
              allowClear
              placeholder="留空=任意"
            />
          </Form.Item>
          <Form.Item label="Payload 条件（可选）">
            <Space.Compact style={{ width: '100%' }}>
              <Input
                value={ruleModal?.path}
                onChange={(e) => ruleModal && setRuleModal({ ...ruleModal, path: e.target.value })}
                placeholder="$.object_attributes.status"
              />
              <Select
                style={{ width: 110 }}
                value={ruleModal?.op ?? 'equals'}
                onChange={(v) => ruleModal && setRuleModal({ ...ruleModal, op: v })}
                options={[
                  { value: 'equals', label: '等于' },
                  { value: 'contains', label: '包含' },
                ]}
              />
              <Input
                value={ruleModal?.value}
                onChange={(e) => ruleModal && setRuleModal({ ...ruleModal, value: e.target.value })}
                placeholder="failed"
              />
            </Space.Compact>
          </Form.Item>
          <Form.Item label="处理档位">
            <Select
              value={ruleModal?.action}
              onChange={(v) => ruleModal && setRuleModal({ ...ruleModal, action: v })}
              options={Object.entries(ACTION_LABEL).map(([value, m]) => ({ value, label: m.label }))}
            />
          </Form.Item>
          {(ruleModal?.action === 'prepare' || ruleModal?.action === 'auto') && (
            <>
              <Form.Item label="Skill（唤醒会话按此流程执行）">
                <Input
                  value={ruleModal?.skill}
                  onChange={(e) => setRuleModal({ ...ruleModal!, skill: e.target.value })}
                  placeholder="mr-review"
                />
              </Form.Item>
              <Form.Item label="会话权限档位（L3 建议 ask=写操作需确认；L4 full-auto=自主执行）">
                <Select
                  value={ruleModal?.mode ?? (ruleModal.action === 'auto' ? 'full-auto' : 'ask')}
                  onChange={(v) => setRuleModal({ ...ruleModal!, mode: v })}
                  options={[
                    { value: 'ask', label: 'ask——写操作弹审批卡' },
                    { value: 'full-auto', label: 'full-auto——agent 自主完成' },
                  ]}
                />
              </Form.Item>
            </>
          )}
        </Form>
      </Modal>

      {/* Secret 展示（仅一次） */}
      <Modal
        title="Secret 已生成（明文仅显示这一次）"
        open={secretShown !== null}
        onCancel={() => setSecretShown(null)}
        footer={<Button type="primary" onClick={() => setSecretShown(null)}>我已保存</Button>}
      >
        <Alert
          type="warning"
          showIcon
          message={`把以下 Secret 粘到 ${secretShown?.source} 的 Webhook 配置 Secret 栏（Secret token）`}
          style={{ marginBottom: 12 }}
        />
        <Space.Compact style={{ width: '100%' }}>
          <Input value={secretShown?.secret} readOnly style={{ fontFamily: 'monospace' }} />
          <Button icon={<Copy size={13} />} onClick={() => secretShown && void copy(secretShown.secret)}>复制</Button>
        </Space.Compact>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          存储键：<code>{secretShown?.envKey}</code>（eco/secrets.env）。重新生成会使旧值失效。
        </Typography.Text>
      </Modal>
    </div>
    </div>
  );
}
