/**
 * 系统通知源（/admin/integrations，D54）：外部系统 → 平台按人投递的接入配置。
 * - 每源一卡：系统 / 实例 / 验签方式 / 限流 / secret 掩码 / 启停开关
 * - 建源与轮换 secret 后弹「只显示一次」的明文 + 该源的 webhook 地址（GitLab 用内置连接器路由）
 * - 试推：服务端按源造一条示例事件走同一管道，回显投递人数 / 幂等命中 / 类型门禁——用来确认管子通了
 * - 统计：近 7 天事件数 / 投递 / 未绑定丢弃 + 最近事件
 * 六态：loading 文本 / error 重试 / empty「还没有配置任何外部系统」
 */

import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Alert,
  Card,
  Descriptions,
  Flex,
  Input,
  InputNumber,
  Modal,
  Select,
  Space,
  Switch,
  Table,
  Tag,
  Typography,
  message,
} from 'antd';
import { ArrowLeft, ClipboardList, Copy, GitMerge, Plus, RefreshCw, Send, Webhook, Wrench } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import {
  createIntegrationSource,
  fetchIntegrationSourceStats,
  fetchIntegrationSources,
  fetchIntegrationUnbound,
  ingressUrl,
  rotateIntegrationSecret,
  setIntegrationSourceEnabled,
  testIntegrationSource,
  type IntegrationSource,
  type SourceSecretResp,
} from '../api/integrations';

const VERIFY_OPTIONS = [
  { value: 'token', label: '头令牌（GitLab：X-Gitlab-Token）' },
  { value: 'hmac-sha256', label: 'HMAC-SHA256 签名（自研系统）' },
];

const VERIFY_LABEL: Record<string, string> = {
  token: '头令牌',
  'hmac-sha256': 'HMAC 签名',
};

/** 复制到剪贴板（失败静默：用户可手动选中） */
function copyText(text: string, tip = '已复制') {
  void navigator.clipboard
    ?.writeText(text)
    .then(() => message.success(tip))
    .catch(() => message.warning('复制失败，请手动选中复制'));
}

export function IntegrationSourcesPage() {
  const qc = useQueryClient();
  const list = useQuery({ queryKey: ['admin', 'integration-sources'], queryFn: fetchIntegrationSources });
  const [creating, setCreating] = useState(false);
  const [secretResp, setSecretResp] = useState<SourceSecretResp | null>(null);
  const [statsFor, setStatsFor] = useState('');
  const [busy, setBusy] = useState('');

  const invalidate = () => qc.invalidateQueries({ queryKey: ['admin', 'integration-sources'] });

  const stats = useQuery({
    queryKey: ['admin', 'integration-stats', statsFor],
    queryFn: () => fetchIntegrationSourceStats(statsFor),
    enabled: !!statsFor,
  });

  const sources = list.data ?? [];

  const doRotate = (system: string) => {
    setBusy(`rotate:${system}`);
    void rotateIntegrationSecret(system)
      .then((r) => {
        setSecretResp(r);
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '轮换失败')))
      .finally(() => setBusy(''));
  };

  const doToggle = (system: string, enabled: boolean) => {
    setBusy(`toggle:${system}`);
    void setIntegrationSourceEnabled(system, enabled)
      .then(() => {
        message.success(enabled ? '已启用，外部系统可推送了' : '已停用，推送会被 9050 拒掉');
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '操作失败')))
      .finally(() => setBusy(''));
  };

  const doTest = (system: string) => {
    setBusy(`test:${system}`);
    void testIntegrationSource(system)
      .then((r) => {
        if (r.duplicate) {
          message.info('示例事件命中了幂等窗口（同一秒内重复试推），没有重复投递');
        } else if (r.type_unknown) {
          message.warning('示例事件类型不在目录内（不投递）——检查连接器与目录口径');
        } else if (r.delivered > 0) {
          message.success(`试推成功：投递 ${r.delivered} 人，未绑定丢弃 ${r.dropped_unbound} 人`);
        } else {
          message.warning(
            `管道通了但没有收件人：${r.dropped_unbound} 个收件人未绑定平台账号（让对方在 设置·通知 → 外部系统账号 绑定）`,
          );
        }
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '试推失败')))
      .finally(() => setBusy(''));
  };

  return (
    <div data-testid="admin-integrations">
      <Flex align="center" justify="space-between" style={{ marginBottom: 12 }}>
        <div>
          <Typography.Title level={5} style={{ margin: 0 }}>
            <Space size={6}>
              <Webhook size={16} aria-hidden />
              系统通知源
            </Space>
          </Typography.Title>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            外部系统（GitLab / Jenkins / 自研）把事件推到这里，平台按 actors 算出该谁收，投到各自的通知中心。
            一个人配置一次，全公司按人收——不需要给任何人项目 Maintainer 权限。
          </Typography.Text>
        </div>
        <Button onClick={() => setCreating(true)} data-testid="integration-create-btn">
          <Plus size={15} />
          新建源
        </Button>
      </Flex>

      {list.isPending ? (
        <Typography.Text type="secondary">加载中…</Typography.Text>
      ) : list.isError ? (
        <Alert
          type="error"
          showIcon
          message={errText(list.error, '加载失败')}
          action={
            <Button size="small" onClick={() => void list.refetch()}>
              重试
            </Button>
          }
        />
      ) : sources.length === 0 ? (
        <Card size="small">
          <Typography.Text type="secondary">
            还没有配置任何外部系统。点「新建源」生成一条接入凭据，再把它填进 GitLab 的 Webhook 设置。
          </Typography.Text>
        </Card>
      ) : (
        <Space direction="vertical" size={12} style={{ width: '100%' }}>
          {sources.map((s) => (
            <SourceCard
              key={s.system}
              src={s}
              busy={busy}
              onRotate={() => doRotate(s.system)}
              onToggle={(v) => doToggle(s.system, v)}
              onTest={() => doTest(s.system)}
              onStats={() => setStatsFor(s.system)}
            />
          ))}
        </Space>
      )}

      <CreateSourceFlow
        open={creating}
        existing={sources.map((x) => x.system)}
        onClose={() => setCreating(false)}
        onCreated={(r) => {
          setCreating(false);
          setSecretResp(r);
          void invalidate();
        }}
      />

      <Modal
        open={!!secretResp}
        title={`${secretResp?.source.system ?? ''} 的接入凭据`}
        onCancel={() => setSecretResp(null)}
        footer={
          <Button onClick={() => setSecretResp(null)}>我已保存</Button>
        }
        data-testid="integration-secret-modal"
      >
        {secretResp ? <SecretBody resp={secretResp} /> : null}
      </Modal>

      <Modal
        open={!!statsFor}
        title={`${statsFor} · 近 7 天投递`}
        onCancel={() => setStatsFor('')}
        footer={<Button onClick={() => setStatsFor('')}>关闭</Button>}
        width={720}
        data-testid="integration-stats-modal"
      >
        {stats.isPending ? (
          <Typography.Text type="secondary">加载中…</Typography.Text>
        ) : stats.isError ? (
          <Alert type="error" showIcon message={errText(stats.error, '统计加载失败')} />
        ) : stats.data ? (
          <>
            <Space size={16} style={{ marginBottom: 12 }} wrap>
              <Stat label="事件" value={stats.data.events} />
              <Stat label="投递人次" value={stats.data.delivered} />
              <Stat label="未绑定丢弃" value={stats.data.dropped_unbound} />
              <Stat label="订阅过滤" value={stats.data.dropped_muted} />
            </Space>
            <UnboundSection system={statsFor} />
            <Table
              size="small"
              rowKey="event_id"
              pagination={false}
              dataSource={stats.data.recent}
              locale={{ emptyText: '近 7 天没有事件' }}
              columns={[
                { title: '类型', dataIndex: 'type', width: 150 },
                {
                  title: '事件 ID',
                  dataIndex: 'event_id',
                  ellipsis: true,
                  render: (v: string) => <Typography.Text style={{ fontSize: 12 }}>{v}</Typography.Text>,
                },
                { title: '投递', dataIndex: 'delivered', width: 70 },
                { title: '未绑定', dataIndex: 'dropped_unbound', width: 80 },
                {
                  title: '收到时间',
                  dataIndex: 'received_at',
                  width: 180,
                  render: (v: string) => new Date(v).toLocaleString(),
                },
              ]}
            />
          </>
        ) : null}
      </Modal>
    </div>
  );
}

/** 单源卡片 */
function SourceCard(props: {
  src: IntegrationSource;
  busy: string;
  onRotate: () => void;
  onToggle: (enabled: boolean) => void;
  onTest: () => void;
  onStats: () => void;
}) {
  const { src, busy } = props;
  const url = ingressUrl(src.system);
  return (
    <Card
      size="small"
      data-testid="integration-source-card"
      title={
        <Space size={8}>
          <span>{src.system}</span>
          <Tag color={src.enabled ? 'green' : 'default'}>{src.enabled ? '启用中' : '已停用'}</Tag>
          <Tag>{VERIFY_LABEL[src.verify] ?? src.verify}</Tag>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {src.instance || '未填实例地址'}
          </Typography.Text>
        </Space>
      }
      extra={
        <Space size={6}>
          <Switch
            size="small"
            checked={src.enabled}
            loading={busy === `toggle:${src.system}`}
            onChange={props.onToggle}
            data-testid="integration-source-switch"
          />
          <Button size="small" variant="text" loading={busy === `test:${src.system}`} onClick={props.onTest}>
            <Send size={14} />
            试推
          </Button>
          <Button size="small" variant="text" onClick={props.onStats}>
            统计
          </Button>
          <Button
            size="small"
            variant="text"
            loading={busy === `rotate:${src.system}`}
            onClick={props.onRotate}
            data-testid="integration-rotate-btn"
          >
            <RefreshCw size={14} />
            轮换 Secret
          </Button>
        </Space>
      }
    >
      <Descriptions size="small" column={2} styles={{ label: { width: 96 } }}>
        <Descriptions.Item label="Webhook 地址">
          <Space size={6}>
            <Typography.Text style={{ fontSize: 12 }} ellipsis>
              {url}
            </Typography.Text>
            <Button size="small" variant="text" onClick={() => copyText(url, '地址已复制')} aria-label="复制地址">
              <Copy size={13} />
            </Button>
          </Space>
        </Descriptions.Item>
        <Descriptions.Item label="Secret">
          <Typography.Text style={{ fontSize: 12 }}>{src.secret_mask}</Typography.Text>
        </Descriptions.Item>
        <Descriptions.Item label="限流">{src.rate_limit ? `${src.rate_limit} 次/分` : '默认 600 次/分'}</Descriptions.Item>
        <Descriptions.Item label="最近轮换">
          {src.rotated_at ? new Date(src.rotated_at).toLocaleString() : '从未轮换'}
        </Descriptions.Item>
      </Descriptions>
    </Card>
  );
}

/** secret 一次性展示体（建源与轮换共用） */
function SecretBody({ resp }: { resp: SourceSecretResp }) {
  const url = ingressUrl(resp.source.system);
  const headerName = resp.source.verify === 'hmac-sha256' ? 'X-BBC-Signature' : resp.source.system === 'gitlab' ? 'X-Gitlab-Token' : 'X-Bbc-Token';
  return (
    <Space direction="vertical" size={10} style={{ width: '100%' }}>
      <Alert
        type="warning"
        showIcon
        message="Secret 只在这里显示一次"
        description="关掉这个弹层就再也看不到了（服务端只存哈希）。丢了就再轮换一次，旧 secret 有短暂双窗口后失效。"
      />
      <Input
        readOnly
        value={resp.secret}
        data-testid="integration-secret-value"
        addonAfter={
          <Button size="small" variant="text" onClick={() => copyText(resp.secret, 'Secret 已复制')} aria-label="复制 Secret">
            <Copy size={13} />
          </Button>
        }
      />
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        填到 {resp.source.system} 的 Webhook 设置里：URL = <Typography.Text code>{url}</Typography.Text>，
        认证头 <Typography.Text code>{headerName}</Typography.Text> = 上面的 Secret。
      </Typography.Text>
      {resp.source.system !== 'gitlab' ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          通用源还需带来源头 <Typography.Text code>X-Bbc-Source: {resp.source.system}</Typography.Text>；请求体是 D54 统一信封（actors 决定谁收）。
        </Typography.Text>
      ) : null}
      <Button
        size="small"
        variant="text"
        onClick={() => copyText(`URL: ${url}\n${headerName}: ${resp.secret}`, '地址与 Secret 已复制')}
      >
        <Copy size={13} />
        复制地址 + Secret
      </Button>
    </Space>
  );
}

/** 未绑定账号（管理端唯一抓手：少了的那条是谁的） */
function UnboundSection({ system }: { system: string }) {
  const q = useQuery({
    queryKey: ['admin', 'integration-unbound', system],
    queryFn: () => fetchIntegrationUnbound(system),
    enabled: !!system,
  });
  const rows = q.data ?? [];
  return (
    <div style={{ marginBottom: 16 }} data-testid="integration-unbound">
      <Typography.Text strong style={{ fontSize: 13 }}>
        未绑定账号
      </Typography.Text>
      {q.isPending ? (
        <Typography.Text type="secondary" style={{ marginLeft: 8, fontSize: 12 }}>
          加载中…
        </Typography.Text>
      ) : rows.length === 0 ? (
        <Typography.Text type="secondary" style={{ marginLeft: 8, fontSize: 12 }}>
          没有人未绑定——事件里点到的人都能收到
        </Typography.Text>
      ) : (
        <Space size={8} wrap style={{ marginTop: 6 }}>
          {rows.map((r) => (
            <Tag key={r.external_id} color="orange">
              {r.external_id}
              {r.username ? `（${r.username}）` : ''} ×{r.hits}
            </Tag>
          ))}
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            让对方在 设置·通知 → 外部系统账号 填这些 ID 绑定，绑好自动从清单消失
          </Typography.Text>
        </Space>
      )}
    </div>
  );
}

function Stat({ label, value }: { label: string; value: number }) {
  return (
    <span>
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        {label}
      </Typography.Text>
      <Typography.Title level={4} style={{ margin: 0 }}>
        {value}
      </Typography.Title>
    </span>
  );
}

/** 事件源预设：定制化系统单独出卡（图标 + 品牌色 + 专属说明），其余走通用信封 */
interface SourcePreset {
  key: string;
  name: string;
  desc: string;
  icon: typeof Webhook;
  tint: string;
  /** 内置连接器：系统标识固定、验签方式固定（GitLab 只发裸令牌头） */
  builtin?: boolean;
  /** 固定系统标识（自定义为空=用户填） */
  system: string;
  verify: string;
  events?: string[];
}

const SOURCE_PRESETS: SourcePreset[] = [
  {
    key: 'gitlab',
    name: 'GitLab',
    desc: '内置连接器：直接认 GitLab 原生 payload，不用自己拼信封',
    icon: GitMerge,
    tint: '#FC6D26',
    builtin: true,
    system: 'gitlab',
    verify: 'token',
    events: ['Merge request events', 'Comments', 'Pipeline events'],
  },
  {
    key: 'jenkins',
    name: 'Jenkins',
    desc: '走通用信封（暂无专用连接器，按 D54 信封格式推送）',
    icon: Wrench,
    tint: '#D33833',
    system: 'jenkins',
    verify: 'hmac-sha256',
  },
  {
    key: 'tapd',
    name: 'TAPD',
    desc: '走通用信封（暂无专用连接器，按 D54 信封格式推送）',
    icon: ClipboardList,
    tint: '#0052D9',
    system: 'tapd',
    verify: 'hmac-sha256',
  },
  {
    key: 'custom',
    name: '其他系统',
    desc: '自研 / 监控 / 任意能发 HTTP 的系统，走统一信封',
    icon: Webhook,
    tint: '',
    system: '',
    verify: 'hmac-sha256',
  },
];

/** 通用信封最小示例（自定义/Jenkins/TAPD 用户拿去改字段即可） */
const ENVELOPE_SAMPLE = `{
  "v": 1,
  "id": "jenkins:build:42:failed",
  "type": "failed",
  "subject": "构建 #42 失败",
  "summary": "release/1.2 分支构建失败",
  "actors": [{"system": "jenkins", "external_id": "42"}],
  "links": [{"label": "#42", "url": "http://jenkins.corp/job/42"}],
  "dedup_group": "jenkins:build:42"
}`;

/**
 * 新建事件源：先选「哪个系统」（卡片，和新建供应商同款交互），再填该系统专属表单。
 * 定制化系统（GitLab 内置连接器）只在卡上暴露它真正需要填的东西——系统标识与验签方式
 * 由连接器决定，不让用户选（选错就是一辈子 401）。
 */
function CreateSourceFlow(props: {
  open: boolean;
  existing: string[];
  onClose: () => void;
  onCreated: (r: SourceSecretResp) => void;
}) {
  const [preset, setPreset] = useState<SourcePreset | null>(null);
  const [system, setSystem] = useState('');
  const [instance, setInstance] = useState('');
  const [verify, setVerify] = useState('hmac-sha256');
  const [rateLimit, setRateLimit] = useState<number | null>(600);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const close = () => {
    setPreset(null);
    setError('');
    props.onClose();
  };

  const pick = (p: SourcePreset) => {
    setPreset(p);
    setSystem(p.system);
    setVerify(p.verify);
    setInstance('');
    setRateLimit(600);
    setError('');
  };

  const submit = () => {
    const name = (preset?.system || system).trim().toLowerCase();
    if (!name) {
      setError('请填系统标识（如 jenkins / jira）');
      return;
    }
    setBusy(true);
    setError('');
    void createIntegrationSource({ system: name, instance: instance.trim(), verify, rate_limit: rateLimit ?? 600 })
      .then((r) => {
        message.success('事件源已创建，记得保存下面的 Secret');
        setPreset(null);
        props.onCreated(r);
      })
      .catch((e) => setError(errText(e, '创建失败')))
      .finally(() => setBusy(false));
  };

  // ── 第一步：选系统 ──
  if (!preset) {
    return (
      <Modal open={props.open} title="新建事件源" onCancel={close} footer={null} width={720} data-testid="integration-create-modal">
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          选一个系统——不同系统的接入方式不同：能用内置连接器的，payload 原样推过来就行；
          其余系统按统一信封推送（一段 JSON）。
        </Typography.Text>
        <div
          style={{
            display: 'grid',
            gridTemplateColumns: 'repeat(auto-fill, minmax(200px, 1fr))',
            gap: 12,
            marginTop: 12,
          }}
        >
          {SOURCE_PRESETS.map((p) => {
            const Icon = p.icon;
            const taken = !!p.system && props.existing.includes(p.system);
            return (
              <Card
                key={p.key}
                size="small"
                hoverable={!taken}
                data-testid={`source-preset-${p.key}`}
                onClick={() => {
                  if (!taken) pick(p);
                }}
                style={{ cursor: taken ? 'not-allowed' : 'pointer', opacity: taken ? 0.55 : 1 }}
              >
                <Space direction="vertical" size={6} style={{ width: '100%' }}>
                  <span
                    style={{
                      width: 34,
                      height: 34,
                      borderRadius: 8,
                      display: 'inline-flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      background: p.tint ? `${p.tint}1a` : undefined,
                      color: p.tint || undefined,
                    }}
                  >
                    <Icon size={20} strokeWidth={1.8} />
                  </span>
                  <Space size={6}>
                    <Typography.Text strong>{p.name}</Typography.Text>
                    {p.builtin ? <Tag color="processing">内置连接器</Tag> : null}
                    {taken ? <Tag>已配置</Tag> : null}
                  </Space>
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {p.desc}
                  </Typography.Text>
                </Space>
              </Card>
            );
          })}
        </div>
      </Modal>
    );
  }

  // ── 第二步：该系统专属表单 ──
  const Icon = preset.icon;
  return (
    <Modal
      open={props.open}
      title={
        <Space size={8}>
          <Button variant="text" size="small" icon={<ArrowLeft size={15} />} onClick={() => setPreset(null)} aria-label="返回选择" />
          <span
            style={{
              width: 22,
              height: 22,
              borderRadius: 6,
              display: 'inline-flex',
              alignItems: 'center',
              justifyContent: 'center',
              background: preset.tint ? `${preset.tint}1a` : undefined,
              color: preset.tint || undefined,
            }}
          >
            <Icon size={14} strokeWidth={1.8} />
          </span>
          {preset.name} · 接入配置
        </Space>
      }
      onCancel={close}
      onOk={submit}
      okText="创建"
      confirmLoading={busy}
      width={640}
      data-testid="integration-create-form"
    >
      <Space direction="vertical" size={12} style={{ width: '100%' }}>
        {error ? <Alert type="error" showIcon message={error} data-testid="integration-create-error" /> : null}

        {!preset.system ? (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              系统标识（小写英文，事件里 actors.system 要和它一致）
            </Typography.Text>
            <Input
              value={system}
              onChange={(e) => setSystem(e.target.value)}
              placeholder="jira / sonarqube / monitor"
              data-testid="integration-create-system"
            />
          </div>
        ) : (
          <Descriptions size="small" column={1} data-testid="integration-create-fixed">
            <Descriptions.Item label="系统标识">
              <Typography.Text code>{preset.system}</Typography.Text>
            </Descriptions.Item>
            <Descriptions.Item label="验签方式">
              {preset.verify === 'token' ? (
                <Typography.Text>
                  头令牌 <Typography.Text code>{preset.system === 'gitlab' ? 'X-Gitlab-Token' : 'X-BBC-Token'}</Typography.Text>
                  （由连接器决定，不可改）
                </Typography.Text>
              ) : (
                <Typography.Text>
                  HMAC-SHA256 签名，头 <Typography.Text code>X-BBC-Signature: sha256=&lt;hex&gt;</Typography.Text>
                </Typography.Text>
              )}
            </Descriptions.Item>
          </Descriptions>
        )}

        <div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            实例地址（可选，卡片上标注用）
          </Typography.Text>
          <Input
            value={instance}
            onChange={(e) => setInstance(e.target.value)}
            placeholder={preset.system === 'gitlab' ? 'http://gitlab.corp' : 'http://jenkins.corp'}
            data-testid="integration-create-instance"
          />
        </div>

        {!preset.system ? (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              验签方式
            </Typography.Text>
            <Select
              style={{ width: '100%' }}
              value={verify}
              onChange={setVerify}
              options={VERIFY_OPTIONS}
              data-testid="integration-create-verify"
            />
          </div>
        ) : null}

        <div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            限流（每分钟事件数）
          </Typography.Text>
          <InputNumber
            style={{ width: '100%' }}
            min={1}
            max={6000}
            value={rateLimit}
            onChange={setRateLimit}
            data-testid="integration-create-ratelimit"
          />
        </div>

        {preset.system === 'gitlab' ? (
          <Alert
            type="info"
            showIcon
            data-testid="integration-gitlab-hint"
            message="GitLab 侧要做的两件事"
            description={
              <div style={{ fontSize: 12 }}>
                <div>
                  ① Group → Settings → Webhooks 填本源的 Webhook 地址 + Secret token，勾选{' '}
                  {preset.events?.join(' / ')}
                </div>
                <div>
                  ② 目标地址是内网时，需实例管理员打开 Admin Area → Settings → Network →{' '}
                  <Typography.Text code>Allow requests to the local network from webhooks and integrations</Typography.Text>
                </div>
              </div>
            }
          />
        ) : (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              推送格式（统一信封，actors 决定谁收）
            </Typography.Text>
            <Input.TextArea
              readOnly
              value={ENVELOPE_SAMPLE.replace('jenkins', preset.system || 'monitor')}
              autoSize={{ minRows: 6, maxRows: 10 }}
              style={{ fontFamily: 'monospace', fontSize: 12 }}
              data-testid="integration-envelope-sample"
            />
            <Button size="small" variant="text" onClick={() => copyText(ENVELOPE_SAMPLE.replace('jenkins', preset.system || 'monitor'), '示例已复制')}>
              <Copy size={13} />
              复制示例
            </Button>
          </div>
        )}
      </Space>
    </Modal>
  );
}
