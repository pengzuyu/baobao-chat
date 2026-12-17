/**
 * 系统通知源（/settings/integrations，D54）：外部系统 → 平台按人投递的接入配置。
 * 2026-12-27 分享模型：连接人人可建，**能看见谁由创建者定的受众决定**（audience_mode=all|refs），
 * 改受众/轮换/启停/试推/统计只限创建者或管理员（can_manage）。受众只是可见性，投递收件人
 * 仍由事件 actors 经身份映射得出（红线 1 不变）。
 * - 每连接一卡：系统/上游组织 / 验签方式 / 限流 / secret 掩码 / 启停开关 / 创建者 / 受众
 * - 建连接与轮换 secret 后弹「只显示一次」的明文 + 该连接的 webhook 地址（GitLab 用内置连接器路由）
 * - 试推：服务端按连接造一条示例事件走同一管道，回显投递人数 / 幂等命中 / 类型门禁
 * - 统计：近 7 天事件数 / 投递 / 未绑定丢弃 + 最近事件
 * - 订阅（0017）：创建者开「开放订阅」→ 全公司可发现、自己订自己收；受众里被点名的部门
 *   要先在「待处理邀请」里接受，接受前这条连接对部门成员不显也不投（uid 受众直接生效）
 * 六态：loading 文本 / error 重试 / empty「还没有配置任何外部系统」
 */

import { useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Alert,
  Card,
  Descriptions,
  Flex,
  Input,
  InputNumber,
  Modal,
  Radio,
  Select,
  Space,
  Switch,
  Table,
  Tag,
  Typography,
  message,
} from 'antd';
import {
  ArrowLeft,
  BellRing,
  Check,
  ClipboardList,
  Copy,
  GitMerge,
  Plus,
  RefreshCw,
  Send,
  Share2,
  Webhook,
  Wrench,
} from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { fetchAllDirectoryUsers, fetchOrgTree } from '../../contacts/api/contacts';
import type { DeptNode } from '../../admin/api/admin';
import {
  createIntegrationSource,
  fetchIntegrationInvites,
  fetchIntegrationSourceStats,
  respondIntegrationInvite,
  setIntegrationAudience,
  setIntegrationSubscribable,
  subscribeIntegrationSource,
  unsubscribeIntegrationSource,
  type IntegrationInvite,
  fetchIntegrationSources,
  fetchIntegrationSystems,
  fetchIntegrationUnbound,
  ingressUrl,
  rotateIntegrationSecret,
  setIntegrationSourceEnabled,
  testIntegrationSource,
  type IntegrationSource,
  type IntegrationSystemCaps,
  type SourceSecretResp,
} from '../api/integrations';

/** 图标键 → lucide 图标 + 品牌色（认不出的键用通用 Webhook 图标，跟随主题色） */
const SYSTEM_ICONS: Record<string, { icon: typeof Webhook; tint: string }> = {
  gitlab: { icon: GitMerge, tint: '#FC6D26' },
  jenkins: { icon: Wrench, tint: '#D33833' },
  tapd: { icon: ClipboardList, tint: '#0052D9' },
};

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

/** 连接的展示名：系统 + 上游组织（同系统多条时区分） */
function labelOf(src: IntegrationSource): string {
  return src.upstream_scope ? `${src.system} · ${src.upstream_scope}` : src.system;
}

/** 受众文案：谁能在这个页面看到这条连接（不是谁能收到通知——那由 payload 的 actors 决定） */
function audienceText(src: IntegrationSource): string {
  if (src.audience_mode !== 'refs') return '全公司可见';
  if (!src.audience_refs.length) return '仅自己可见';
  return `仅指定 ${src.audience_refs.length} 个受众可见`;
}

export function IntegrationSourcesPage() {
  const qc = useQueryClient();
  const list = useQuery({ queryKey: ['integration-sources'], queryFn: fetchIntegrationSources });
  const [creating, setCreating] = useState(false);
  const [secretResp, setSecretResp] = useState<SourceSecretResp | null>(null);
  const [statsFor, setStatsFor] = useState<IntegrationSource | null>(null);
  const [shareFor, setShareFor] = useState<IntegrationSource | null>(null);
  const [busy, setBusy] = useState('');

  const invites = useQuery({ queryKey: ['integration-invites'], queryFn: fetchIntegrationInvites });

  const invalidate = () => {
    void qc.invalidateQueries({ queryKey: ['integration-sources'] });
    void qc.invalidateQueries({ queryKey: ['integration-invites'] });
  };

  const stats = useQuery({
    queryKey: ['integration-stats', statsFor?.id],
    queryFn: () => fetchIntegrationSourceStats(statsFor!.id),
    enabled: !!statsFor,
  });

  const sources = list.data ?? [];

  const doRotate = (src: IntegrationSource) => {
    setBusy(`rotate:${src.id}`);
    void rotateIntegrationSecret(src.id)
      .then((r) => {
        setSecretResp(r);
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '轮换失败')))
      .finally(() => setBusy(''));
  };

  const doToggle = (src: IntegrationSource, enabled: boolean) => {
    setBusy(`toggle:${src.id}`);
    void setIntegrationSourceEnabled(src.id, enabled)
      .then(() => {
        message.success(enabled ? '已启用，外部系统可推送了' : '已停用，推送会被 9050 拒掉');
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '操作失败')))
      .finally(() => setBusy(''));
  };

  const doSubscribe = (src: IntegrationSource, on: boolean) => {
    setBusy(`sub:${src.id}`);
    void (on ? subscribeIntegrationSource(src.id) : unsubscribeIntegrationSource(src.id))
      .then(() => {
        message.success(
          on ? '已订阅：这条连接的通知会投到你的通知中心' : '已退订：不再收这条连接的通知',
        );
        return invalidate();
      })
      .catch((e) => message.error(errText(e, on ? '订阅失败' : '退订失败')))
      .finally(() => setBusy(''));
  };

  const doSubscribable = (src: IntegrationSource, open: boolean) => {
    setBusy(`subable:${src.id}`);
    void setIntegrationSubscribable(src.id, open)
      .then(() => {
        message.success(open ? '已开放订阅：全公司都能发现并自己订阅' : '已关闭订阅：只有受众能看到');
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '操作失败')))
      .finally(() => setBusy(''));
  };

  const inviteRows = invites.data ?? [];

  const doRespond = (inv: IntegrationInvite, accept: boolean) => {
    setBusy(`invite:${inv.id}`);
    void respondIntegrationInvite(inv.id, accept)
      .then(() => {
        message.success(accept ? `已接受：${inv.label} 的通知会投给本部门成员` : '已拒绝：这条连接对你不生效');
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '处理失败')))
      .finally(() => setBusy(''));
  };

  const doTest = (src: IntegrationSource) => {
    setBusy(`test:${src.id}`);
    void testIntegrationSource(src.id)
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
    <div data-testid="integration-sources">
      <Flex align="center" justify="space-between" style={{ marginBottom: 12 }}>
        <div>
          <Typography.Title level={5} style={{ margin: 0 }}>
            <Space size={6}>
              <Webhook size={16} aria-hidden />
              外部系统连接
            </Space>
          </Typography.Title>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            外部系统（GitLab / Jenkins / 自研）把事件推到这里，平台按 actors 算出该谁收，投到各自的通知中心。
            谁都能建连接；「分享给谁」只决定这条连接在别人的列表里看不看得见——收不收得到，仍由事件里点到的人决定。
          </Typography.Text>
        </div>
        <Button onClick={() => setCreating(true)} data-testid="integration-create-btn">
          <Plus size={15} />
          新建连接
        </Button>
      </Flex>

      {inviteRows.length ? (
        <Card
          size="small"
          style={{ marginBottom: 12 }}
          data-testid="integration-invites"
          title={
            <Space size={6}>
              <BellRing size={15} aria-hidden />
              待处理的邀请（{inviteRows.length}）
            </Space>
          }
        >
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            有人把下面这些连接分享给了你所在的部门。接受之后，这条连接才会出现在列表里、通知才会投到本部门成员；
            不接受就当作没这回事。
          </Typography.Text>
          <Space direction="vertical" size={8} style={{ marginTop: 10, width: '100%' }}>
            {inviteRows.map((inv) => (
              <Flex key={inv.id} align="center" justify="space-between" gap={8} wrap>
                <Typography.Text style={{ fontSize: 13 }}>
                  {inv.label}
                  <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 8 }}>
                    {inv.invited_by ? `${inv.invited_by} 邀请` : ''}
                    {inv.created_at ? ` · ${new Date(inv.created_at).toLocaleDateString()}` : ''}
                  </Typography.Text>
                </Typography.Text>
                <Space size={6}>
                  <Button
                    size="small"
                    variant="primary"
                    loading={busy === `invite:${inv.id}`}
                    onClick={() => doRespond(inv, true)}
                    data-testid="integration-invite-accept"
                  >
                    <Check size={14} />
                    接受
                  </Button>
                  <Button size="small" variant="text" onClick={() => doRespond(inv, false)}>
                    拒绝
                  </Button>
                </Space>
              </Flex>
            ))}
          </Space>
        </Card>
      ) : null}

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
            还没有配置任何外部系统。点「新建连接」生成一条接入凭据，再把它填进 GitLab 的 Webhook 设置。
          </Typography.Text>
        </Card>
      ) : (
        <Space direction="vertical" size={12} style={{ width: '100%' }}>
          {sources.map((s) => (
            <SourceCard
              key={s.id}
              src={s}
              busy={busy}
              onRotate={() => doRotate(s)}
              onToggle={(v) => doToggle(s, v)}
              onTest={() => doTest(s)}
              onStats={() => setStatsFor(s)}
              onShare={() => setShareFor(s)}
              onSubscribe={(on) => doSubscribe(s, on)}
              onSubscribable={(open) => doSubscribable(s, open)}
            />
          ))}
        </Space>
      )}

      <CreateSourceFlow
        open={creating}
        onClose={() => setCreating(false)}
        onCreated={(r) => {
          setCreating(false);
          setSecretResp(r);
          void invalidate();
        }}
      />

      <AudienceModal
        src={shareFor}
        onClose={() => setShareFor(null)}
        onSaved={() => {
          setShareFor(null);
          void invalidate();
        }}
      />

      <Modal
        open={!!secretResp}
        title={`${secretResp ? labelOf(secretResp.source) : ''} 的接入凭据`}
        onCancel={() => setSecretResp(null)}
        footer={<Button onClick={() => setSecretResp(null)}>我已保存</Button>}
        data-testid="integration-secret-modal"
      >
        {secretResp ? <SecretBody resp={secretResp} /> : null}
      </Modal>

      <Modal
        open={!!statsFor}
        title={`${statsFor ? labelOf(statsFor) : ''} · 近 7 天投递`}
        onCancel={() => setStatsFor(null)}
        footer={<Button onClick={() => setStatsFor(null)}>关闭</Button>}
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
            <UnboundSection sourceID={statsFor?.id ?? 0} />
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

/** 单连接卡片 */
function SourceCard(props: {
  src: IntegrationSource;
  busy: string;
  onRotate: () => void;
  onToggle: (enabled: boolean) => void;
  onTest: () => void;
  onStats: () => void;
  onShare: () => void;
  onSubscribe: (on: boolean) => void;
  onSubscribable: (open: boolean) => void;
}) {
  const { src, busy } = props;
  const url = ingressUrl(src.system);
  return (
    <Card
      size="small"
      data-testid="integration-source-card"
      title={
        <Space size={8} wrap>
          <span>{labelOf(src)}</span>
          <Tag color={src.enabled ? 'green' : 'default'}>{src.enabled ? '启用中' : '已停用'}</Tag>
          <Tag>{VERIFY_LABEL[src.verify] ?? src.verify}</Tag>
          {src.mine ? (
            <Tag color="blue">我创建的</Tag>
          ) : src.creator_uid ? (
            <Tag>他人分享</Tag>
          ) : (
            <Tag color="purple">平台级</Tag>
          )}
          {src.subscribed ? <Tag color="green">已订阅</Tag> : null}
          {src.invite_pending ? <Tag color="orange">待接受</Tag> : null}
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {src.instance || '未填实例地址'}
          </Typography.Text>
        </Space>
      }
      extra={
        src.can_manage ? (
          <Space size={6}>
            <Space size={4} data-testid="integration-subscribable-ctl">
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                开放订阅
              </Typography.Text>
              <Switch
                size="small"
                checked={src.subscribable}
                loading={busy === `subable:${src.id}`}
                onChange={props.onSubscribable}
              />
            </Space>
            <Switch
              size="small"
              checked={src.enabled}
              loading={busy === `toggle:${src.id}`}
              onChange={props.onToggle}
              data-testid="integration-source-switch"
            />
            <Button size="small" variant="text" loading={busy === `test:${src.id}`} onClick={props.onTest}>
              <Send size={14} />
              试推
            </Button>
            <Button size="small" variant="text" onClick={props.onStats}>
              统计
            </Button>
            {src.subscribable || src.subscribed ? (
              <Button
                size="small"
                variant="text"
                loading={busy === `sub:${src.id}`}
                onClick={() => props.onSubscribe(!src.subscribed)}
                data-testid="integration-subscribe-btn"
              >
                {src.subscribed ? '退订' : '订阅'}
              </Button>
            ) : null}
            <Button size="small" variant="text" onClick={props.onShare} data-testid="integration-share-btn">
              <Share2 size={14} />
              分享
            </Button>
            <Button
              size="small"
              variant="text"
              loading={busy === `rotate:${src.id}`}
              onClick={props.onRotate}
              data-testid="integration-rotate-btn"
            >
              <RefreshCw size={14} />
              轮换 Secret
            </Button>
          </Space>
        ) : (
          <Space size={6}>
            <Button size="small" variant="text" onClick={props.onStats}>
              统计
            </Button>
            {src.subscribable || src.subscribed ? (
              <Button
                size="small"
                variant={src.subscribed ? 'text' : 'secondary'}
                loading={busy === `sub:${src.id}`}
                onClick={() => props.onSubscribe(!src.subscribed)}
                data-testid="integration-subscribe-btn"
              >
                {src.subscribed ? '退订' : '订阅'}
              </Button>
            ) : (
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                创建者或管理员才能操作
              </Typography.Text>
            )}
          </Space>
        )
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
        <Descriptions.Item label="可见范围">
          <Space size={6} wrap>
            <Tag color={src.audience_mode === 'refs' ? 'orange' : 'default'}>{audienceText(src)}</Tag>
            {src.audience_mode === 'refs' && src.audience_refs.length
              ? src.audience_refs.slice(0, 4).map((ref) => (
                  <Tag key={ref}>{ref.startsWith('dept:') ? `部门 ${ref.slice(5)}` : '指定成员'}</Tag>
                ))
              : null}
          </Space>
        </Descriptions.Item>
        <Descriptions.Item label="订阅">
          <Space size={6} wrap>
            <Tag color={src.subscribable ? 'cyan' : 'default'}>{src.subscribable ? '开放订阅' : '不开放订阅'}</Tag>
            {src.subscribed ? <Tag color="green">我已订阅</Tag> : null}
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {src.subscribable
                ? '全公司可发现，订阅后收 push/tag/release/deploy 这类「按项目推送」的事件'
                : '只有受众能看到；推送类事件需订阅才有收件人'}
            </Typography.Text>
          </Space>
        </Descriptions.Item>
        <Descriptions.Item label="限流">{src.rate_limit ? `${src.rate_limit} 次/分` : '默认 600 次/分'}</Descriptions.Item>
        <Descriptions.Item label="最近轮换">
          {src.rotated_at ? new Date(src.rotated_at).toLocaleString() : '从未轮换'}
        </Descriptions.Item>
      </Descriptions>
    </Card>
  );
}

/**
 * 受众编辑（分享）：决定「这条连接在谁的列表里出现」。
 * 受众不是收件人——事件投给谁由 payload 的 actors 决定（红线 1），这里只控制可见性。
 * 选人 → uid:<uuid>，选部门 → dept:<id>（部门命中按成员归属判定，服务端注入 MyDeptIDs）。
 */
function AudienceModal(props: {
  src: IntegrationSource | null;
  onClose: () => void;
  onSaved: () => void;
}) {
  const { src } = props;
  const users = useQuery({
    queryKey: ['org', 'users', 'all'],
    queryFn: fetchAllDirectoryUsers,
    enabled: !!src,
  });
  const tree = useQuery({ queryKey: ['org', 'tree'], queryFn: fetchOrgTree, enabled: !!src });
  const [mode, setMode] = useState('all');
  const [refs, setRefs] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [loadedFor, setLoadedFor] = useState<number | null>(null);

  // 打开时用该连接的现态回填（同一弹层复用，切连接要重填）
  if (src && loadedFor !== src.id) {
    setLoadedFor(src.id);
    setMode(src.audience_mode || 'all');
    setRefs(src.audience_refs ?? []);
    setError('');
  }

  const options = useMemo(() => {
    const depts: { label: string; options: { label: string; value: string }[] }[] = [];
    const flat: { label: string; value: string }[] = [];
    const walk = (nodes: DeptNode[], depth: number) => {
      nodes.forEach((n) => {
        flat.push({ label: `${'　'.repeat(depth)}${n.name}`, value: `dept:${n.id}` });
        if (n.children?.length) walk(n.children, depth + 1);
      });
    };
    walk(tree.data ?? [], 0);
    if (flat.length) depts.push({ label: '部门（整个部门可见）', options: flat });
    const people = (users.data ?? []).map((u) => ({
      label: `${u.display_name}（${u.org_path || u.employee_no}）`,
      value: `uid:${u.uid}`,
    }));
    return [...depts, ...(people.length ? [{ label: '成员', options: people }] : [])];
  }, [tree.data, users.data]);

  const save = () => {
    if (!src) return;
    setBusy(true);
    setError('');
    void setIntegrationAudience(src.id, { mode, refs: mode === 'refs' ? refs : [] })
      .then(() => {
        message.success('已更新可见范围');
        props.onSaved();
      })
      .catch((e) => setError(errText(e, '保存失败')))
      .finally(() => setBusy(false));
  };

  return (
    <Modal
      open={!!src}
      title={`${src ? labelOf(src) : ''} · 分享给谁可见`}
      onCancel={props.onClose}
      onOk={save}
      okText="保存"
      confirmLoading={busy}
      width={620}
      data-testid="integration-audience-modal"
    >
      <Space direction="vertical" size={12} style={{ width: '100%' }}>
        {error ? <Alert type="error" showIcon message={error} /> : null}
        <Alert
          type="info"
          showIcon
          message="这里只管「谁能在列表里看到这条连接」"
          description="事件投给谁由事件里点到的人决定（谁被 @、谁被加为检视人），和这里的可见范围无关。"
        />
        <Radio.Group value={mode} onChange={(e) => setMode(e.target.value)} data-testid="integration-audience-mode">
          <Radio value="all">全公司可见（谁都能看到这条连接）</Radio>
          <Radio value="refs">仅指定部门/成员可见</Radio>
        </Radio.Group>
        {mode === 'refs' ? (
          <>
            <Select
              mode="multiple"
              style={{ width: '100%' }}
              placeholder="选部门或成员"
              value={refs}
              onChange={setRefs}
              options={options}
              loading={users.isPending || tree.isPending}
              showSearch
              optionFilterProp="label"
              data-testid="integration-audience-picker"
            />
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              已选 {refs.length} 项{refs.length > 200 ? '（超过 200 会被服务端拒掉）' : ''}；创建者与管理员始终能看到。
            </Typography.Text>
          </>
        ) : null}
      </Space>
    </Modal>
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
function UnboundSection({ sourceID }: { sourceID: number }) {
  const q = useQuery({
    queryKey: ['integration-unbound', sourceID],
    queryFn: () => fetchIntegrationUnbound(sourceID),
    enabled: sourceID > 0,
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

/** 通用信封最小示例（自定义/Jenkins/TAPD 用户拿去改字段即可） */
const ENVELOPE_SAMPLE = `{
  "v": 1,
  "id": "SYSTEM:build:42:failed",
  "type": "failed",
  "subject": "构建 #42 失败",
  "summary": "release/1.2 分支构建失败",
  "actors": [{"system": "SYSTEM", "external_id": "42"}],
  "links": [{"label": "#42", "url": "http://jenkins.corp/job/42"}],
  "dedup_group": "SYSTEM:build:42"
}`;

/**
 * 新建事件源：先选「哪个系统」（卡片，和新建供应商同款交互），再填该系统专属表单。
 * 系统清单、能发哪些类型、scope 叫什么、验签方式、注意事项——全部来自服务端的
 * 「系统能力描述」（GET /integrations/systems）。加系统只加连接器，客户端不发版。
 */
function CreateSourceFlow(props: {
  open: boolean;
  onClose: () => void;
  onCreated: (r: SourceSecretResp) => void;
}) {
  const systemsQuery = useQuery({ queryKey: ['admin', 'integration-systems'], queryFn: fetchIntegrationSystems });
  const [preset, setPreset] = useState<IntegrationSystemCaps | null>(null);
  const [system, setSystem] = useState('');
  const [instance, setInstance] = useState('');
  const [scope, setScope] = useState('');
  const [verify, setVerify] = useState('hmac-sha256');
  const [rateLimit, setRateLimit] = useState<number | null>(600);
  const [subscribable, setSubscribable] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const close = () => {
    setPreset(null);
    setError('');
    props.onClose();
  };

  const pick = (p: IntegrationSystemCaps) => {
    setPreset(p);
    setSystem(p.system);
    setVerify(p.verify[0] ?? 'hmac-sha256');
    setInstance('');
    setScope('');
    setRateLimit(600);
    setSubscribable(false);
    setError('');
  };

  const submit = () => {
    const name = (preset?.system || system).trim().toLowerCase();
    if (!name) {
      setError('请填系统标识（如 jira / sonarqube）');
      return;
    }
    setBusy(true);
    setError('');
    void createIntegrationSource({
      system: name,
      instance: instance.trim(),
      upstream_scope: scope.trim(),
      verify,
      rate_limit: rateLimit ?? 600,
      subscribable,
    })
      .then((r) => {
        message.success('事件源已创建，记得保存下面的 Secret');
        setPreset(null);
        props.onCreated(r);
      })
      .catch((e) => setError(errText(e, '创建失败')))
      .finally(() => setBusy(false));
  };

  const systems = systemsQuery.data ?? [];

  // ── 第一步：选系统 ──
  if (!preset) {
    return (
      <Modal open={props.open} title="新建连接" onCancel={close} footer={null} width={760} data-testid="integration-create-modal">
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          选一个系统——能用内置连接器的，payload 原样推过来就行；其余系统按统一信封推送。
        </Typography.Text>
        {systemsQuery.isPending ? (
          <Typography.Text type="secondary" style={{ display: 'block', marginTop: 12 }}>
            加载系统能力…
          </Typography.Text>
        ) : systemsQuery.isError ? (
          <Alert type="error" showIcon message={errText(systemsQuery.error, '系统能力加载失败')} style={{ marginTop: 12 }} />
        ) : (
          <div
            style={{
              display: 'grid',
              gridTemplateColumns: 'repeat(auto-fill, minmax(210px, 1fr))',
              gap: 12,
              marginTop: 12,
            }}
          >
            {systems.map((p) => {
              const meta = SYSTEM_ICONS[p.icon ?? ''] ?? { icon: Webhook, tint: '' };
              const Icon = meta.icon;
              return (
                <Card
                  key={p.system || '_custom'}
                  size="small"
                  hoverable
                  data-testid={`source-preset-${p.system || 'custom'}`}
                  onClick={() => pick(p)}
                  style={{ cursor: 'pointer' }}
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
                        background: meta.tint ? `${meta.tint}1a` : undefined,
                        color: meta.tint || undefined,
                      }}
                    >
                      <Icon size={20} strokeWidth={1.8} />
                    </span>
                    <Space size={6}>
                      <Typography.Text strong>{p.name}</Typography.Text>
                      {p.kind === 'builtin' ? <Tag color="processing">内置连接器</Tag> : null}
                    </Space>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {p.kind === 'builtin'
                        ? `内置连接器：能发 ${p.types.filter((t) => t.default_push).map((t) => t.label).join('、')}`
                        : `走通用信封：可选 ${p.types.length} 种语义类型`}
                    </Typography.Text>
                  </Space>
                </Card>
              );
            })}
          </div>
        )}
      </Modal>
    );
  }

  // ── 第二步：该系统专属表单 ──
  const meta = SYSTEM_ICONS[preset.icon ?? ''] ?? { icon: Webhook, tint: '' };
  const Icon = meta.icon;
  const fixedVerify = preset.verify.length <= 1;
  const sample = ENVELOPE_SAMPLE.replaceAll('SYSTEM', preset.system || 'monitor');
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
              background: meta.tint ? `${meta.tint}1a` : undefined,
              color: meta.tint || undefined,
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
              系统标识（小写英文；事件里 actors.system 要与它一致）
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
          </Descriptions>
        )}

        {preset.upstream_label ? (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {preset.upstream_label}（一个上游组织一条连接，各自持自己的 Secret；事件按 Secret 定位到这条连接）
            </Typography.Text>
            <Input
              value={scope}
              onChange={(e) => setScope(e.target.value)}
              placeholder={preset.upstream_placeholder || '留空=不分'}
              data-testid="integration-create-scope"
            />
          </div>
        ) : null}

        <div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            实例地址{preset.needs_instance ? '（GitLab 这类内置连接器建议填，链接跳转会用到）' : '（可选，卡片上标注用）'}
          </Typography.Text>
          <Input
            value={instance}
            onChange={(e) => setInstance(e.target.value)}
            placeholder={preset.system === 'gitlab' ? 'http://gitlab.corp' : 'http://your-system.corp'}
            data-testid="integration-create-instance"
          />
        </div>

        {fixedVerify ? (
          <Descriptions size="small" column={1}>
            <Descriptions.Item label="验签方式">
              <Typography.Text>
                {verify === 'token' ? '头令牌' : 'HMAC-SHA256 签名'}
                {verify === 'token' ? (
                  <>
                    {' '}
                    <Typography.Text code>{preset.system === 'gitlab' ? 'X-Gitlab-Token' : 'X-BBC-Token'}</Typography.Text>
                  </>
                ) : (
                  <>
                    {' '}
                    <Typography.Text code>X-BBC-Signature: sha256=&lt;hex&gt;</Typography.Text>
                  </>
                )}
                （由{preset.kind === 'builtin' ? '连接器' : '系统'}决定，不可改）
              </Typography.Text>
            </Descriptions.Item>
          </Descriptions>
        ) : (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              验签方式
            </Typography.Text>
            <Select
              style={{ width: '100%' }}
              value={verify}
              onChange={setVerify}
              options={VERIFY_OPTIONS.filter((o) => preset.verify.includes(o.value))}
              data-testid="integration-create-verify"
            />
          </div>
        )}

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

        <Flex align="center" justify="space-between" gap={8} data-testid="integration-create-subscribable">
          <div>
            <Typography.Text style={{ fontSize: 13 }}>开放订阅</Typography.Text>
            <div>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                打开后全公司都能发现这条连接、自己订阅；「push / tag / release / deploy」这类按项目推送的事件
                只有订阅者会收到（创建者也是订阅了才收）。
              </Typography.Text>
            </div>
          </div>
          <Switch checked={subscribable} onChange={setSubscribable} />
        </Flex>

        {preset.notes?.length ? (
          <Alert
            type="info"
            showIcon
            data-testid="integration-create-notes"
            message={preset.kind === 'builtin' ? `${preset.name} 侧要做的事` : '推送约定'}
            description={
              <ol style={{ margin: 0, paddingLeft: 18, fontSize: 12 }}>
                {preset.notes.map((n) => (
                  <li key={n}>{n}</li>
                ))}
              </ol>
            }
          />
        ) : null}

        {preset.kind !== 'builtin' ? (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              推送示例（统一信封，actors 决定谁收；可用类型见下方）
            </Typography.Text>
            <Input.TextArea
              readOnly
              value={sample}
              autoSize={{ minRows: 6, maxRows: 10 }}
              style={{ fontFamily: 'monospace', fontSize: 12 }}
              data-testid="integration-envelope-sample"
            />
            <Button size="small" variant="text" onClick={() => copyText(sample, '示例已复制')}>
              <Copy size={13} />
              复制示例
            </Button>
            <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 6 }}>
              可用类型：{preset.types.map((t) => `${t.label}(${t.type})`).join('、')}
            </Typography.Text>
          </div>
        ) : null}
      </Space>
    </Modal>
  );
}
