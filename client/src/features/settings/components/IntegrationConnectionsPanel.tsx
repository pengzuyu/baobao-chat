/**
 * 外部系统管理面板（D54）：外部系统 → 平台按人投递的接入配置，住通知中心一级入口
 * （/notifications?kind=integrations；设置·通知只留指路，原 /settings/integrations、
 * ?kind=system&tab=connections|prefs 都重定向过来）。
 * 分享模型：连接人人可建，**能看见谁由创建者定的受众决定**（audience_mode=all|refs），
 * 改受众/轮换/启停/试推只限创建者或管理员（can_manage）。受众只是可见性，投递收件人
 * 仍由事件 actors 经身份映射得出（红线 1 不变）。
 * - 2026-12-17 用户拍板「直接是外部系统管理，每个连接按卡片呈现」：列表按关系分组
 *   （我订阅的 / 我创建的 / 分享给我·可订阅，组头带数）；2026-12-18 改横向一行卡片铺满内容区，
 *   名称在左、状态标与订阅钮在右，扫读一行一条；
 *   卡片只做入口——点开右侧抽屉里
 *   配这条连接：我收哪些事件（个人通知设置，按连接隔离 0018）/ 谁能访问（受众名单、
 *   待接受的邀请、已订阅的人）/ 接入信息 / 管理操作（开放订阅、启停、试推、统计、分享、轮换）
 * - 建连接与轮换 secret 后弹「只显示一次」的明文 + 该连接的 webhook 地址（GitLab 用内置连接器路由）
 * - 试推：服务端按连接造一条示例事件走同一管道，回显投递人数 / 幂等命中 / 类型门禁
 * - 统计：近 7 天事件数 / 投递 / 未绑定丢弃 + 最近事件
 * - 订阅（0017）：创建者开「开放订阅」→ 全公司可发现、自己订自己收；受众里被点名的部门
 *   要先在通知中心置顶的「待处理的邀请」里接受，接受前这条连接对部门成员不显也不投（uid 受众直接生效）
 * - 删除（2026-12-18）：创建者或管理员可删连接（级联清订阅/邀请/偏好/事件，保留身份绑定与历史通知）
 * 六态：loading 文本 / error 重试 / empty「还没有连接」
 */

import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Alert,
  Card,
  Descriptions,
  Drawer,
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
  Bell,
  ChevronRight,
  ClipboardList,
  Copy,
  GitMerge,
  Plus,
  RefreshCw,
  Send,
  Pencil,
  Share2,
  Trash2,
  Users,
  Webhook,
  Wrench,
} from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { fetchAllDirectoryUsers, fetchOrgTree } from '../../contacts/api/contacts';
import type { DeptNode } from '../../admin/api/admin';
import {
  createIntegrationSource,
  deleteIntegrationSource,
  renameIntegrationSource,
  fetchIntegrationSourceStats,
  setIntegrationAudience,
  setIntegrationSubscribable,
  subscribeIntegrationSource,
  unsubscribeIntegrationSource,
  fetchIntegrationSources,
  fetchIntegrationSystems,
  fetchIntegrationUnbound,
  ingressUrl,
  rotateIntegrationSecret,
  setIntegrationSourceEnabled,
  testIntegrationSource,
  type IntegrationAccessEntry,
  type IntegrationSource,
  type IntegrationSystemCaps,
  type SourceSecretResp,
} from '../api/integrations';
import { IntegrationAccountsCard, IntegrationPrefsPanel } from './IntegrationPrefsPanel';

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

/** 连接的展示名：服务端 name（0019；存量行已回填成 system · scope），兜底再拼一次防旧服务端 */
function labelOf(src: IntegrationSource): string {
  if (src.name) return src.name;
  return src.upstream_scope ? `${src.system} · ${src.upstream_scope}` : src.system;
}

/** 我能看见的连接（本面板与详情抽屉共用一份缓存） */
export function useIntegrationSources(enabled = true) {
  return useQuery({ queryKey: ['integration-sources'], queryFn: fetchIntegrationSources, enabled });
}

export function IntegrationConnectionsPanel() {
  const qc = useQueryClient();
  const list = useIntegrationSources();
  const [creating, setCreating] = useState(false);
  const [secretResp, setSecretResp] = useState<SourceSecretResp | null>(null);
  const [statsFor, setStatsFor] = useState<IntegrationSource | null>(null);
  const [shareFor, setShareFor] = useState<IntegrationSource | null>(null);
  const [detailFor, setDetailFor] = useState<IntegrationSource | null>(null);
  /** 删除确认中的连接 id（只对 can_manage 的连接出按钮） */
  const [deleteFor, setDeleteFor] = useState<IntegrationSource | null>(null);
  /** 改名弹层对应的连接（can_manage） */
  const [renameFor, setRenameFor] = useState<IntegrationSource | null>(null);
  const [accountsOpen, setAccountsOpen] = useState(false);
  const [busy, setBusy] = useState('');

  const invalidate = () => qc.invalidateQueries({ queryKey: ['integration-sources'] });

  const stats = useQuery({
    queryKey: ['integration-stats', statsFor?.id],
    queryFn: () => fetchIntegrationSourceStats(statsFor!.id),
    enabled: !!statsFor,
  });

  const sources = list.data ?? [];
  // 按关系分组：我建的又订了的归「我创建的」（卡上带「已订阅」标），不重复出现在两组
  const mine = sources.filter((s) => s.mine);
  const subscribed = sources.filter((s) => !s.mine && s.subscribed);
  const others = sources.filter((s) => !s.mine && !s.subscribed);
  // 抽屉里的「统计/分享」沿用面板级的两个弹层；打开哪条连接记在 detailFor
  const openDetail = (s: IntegrationSource) => {
    setDetailFor(s);
    setStatsFor(null);
    setShareFor(null);
  };
  const renderCard = (s: IntegrationSource) => (
    <SourceCard key={s.id} src={s} busy={busy} onOpen={() => openDetail(s)} onSubscribe={(on) => doSubscribe(s, on)} />
  );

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

  const doRename = (src: IntegrationSource, name: string) => {
    setBusy(`rename:${src.id}`);
    void renameIntegrationSource(src.id, name)
      .then(() => {
        message.success(`已改名为「${name.trim()}」`);
        setRenameFor(null);
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '改名失败')))
      .finally(() => setBusy(''));
  };

  const doDelete = (src: IntegrationSource) => {
    setBusy(`delete:${src.id}`);
    void deleteIntegrationSource(src.id)
      .then(() => {
        message.success(`已删除连接「${labelOf(src)}」`);
        setDeleteFor(null);
        if (detailFor?.id === src.id) setDetailFor(null);
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '删除失败')))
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
            `管道通了但没有收件人：${r.dropped_unbound} 个收件人未绑定平台账号（让对方在外部系统管理里绑定账号）`,
          );
        }
        return invalidate();
      })
      .catch((e) => message.error(errText(e, '试推失败')))
      .finally(() => setBusy(''));
  };

  return (
    <div data-testid="integration-sources">
      <Flex align="flex-start" justify="space-between" gap={16} style={{ marginBottom: 12 }}>
        <div style={{ flex: 1, minWidth: 0 }}>
          <Typography.Title level={5} style={{ margin: 0 }}>
            <Space size={6}>
              <Webhook size={16} aria-hidden />
              外部系统管理
            </Space>
          </Typography.Title>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            GitLab / Jenkins / 自研系统把事件推到这里，平台算出该谁收，投到通知中心「系统」。
            点开一条连接可以设自己收哪些事件、看谁能访问、管接入凭据。
          </Typography.Text>
        </div>
        <Button onClick={() => setCreating(true)} data-testid="integration-create-btn" style={{ flexShrink: 0 }}>
          <Plus size={15} />
          新建连接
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
            还没有连接。点「新建连接」生成一条接入凭据，再把它填进 GitLab / Jenkins 的 Webhook 设置；
            同事开放了订阅的连接也会出现在这里，自己订阅即可。
          </Typography.Text>
        </Card>
      ) : (
        <Space direction="vertical" size={4} style={{ width: '100%' }} styles={{ item: { width: '100%' } }}>
          <SourceGroup testid="subscribed" title="我订阅的" hint="事件会投到我的通知中心" count={subscribed.length}>
            {subscribed.map(renderCard)}
          </SourceGroup>
          <SourceGroup testid="mine" title="我创建的" hint="我建的连接，能管受众和接入凭据" count={mine.length}>
            {mine.map(renderCard)}
          </SourceGroup>
          {others.length > 0 ? (
            <SourceGroup testid="others" title="分享给我 / 可订阅" hint="受众里有我或开放了订阅——订阅后才会收到" count={others.length}>
              {others.map(renderCard)}
            </SourceGroup>
          ) : null}
        </Space>
      )}

      <SourceDetailDrawer
        src={list.data?.find((x) => x.id === detailFor?.id) ?? null}
        busy={busy}
        onClose={() => setDetailFor(null)}
        onRotate={() => detailFor && doRotate(detailFor)}
        onToggle={(v) => detailFor && doToggle(detailFor, v)}
        onTest={() => detailFor && doTest(detailFor)}
        onStats={() => detailFor && setStatsFor(detailFor)}
        onShare={() => detailFor && setShareFor(detailFor)}
        onSubscribe={(on) => detailFor && doSubscribe(detailFor, on)}
        onSubscribable={(open) => detailFor && doSubscribable(detailFor, open)}
        onShowAccounts={() => setAccountsOpen(true)}
        onDelete={() => detailFor && setDeleteFor(detailFor)}
        onRename={() => detailFor && setRenameFor(detailFor)}
      />
      <RenameSourceModal
        src={renameFor}
        busy={busy}
        onCancel={() => setRenameFor(null)}
        onSubmit={(name) => renameFor && doRename(renameFor, name)}
      />

      <Modal
        open={!!deleteFor}
        title="删除这条连接？"
        onCancel={() => setDeleteFor(null)}
        okText="删除"
        okButtonProps={{ danger: true, loading: busy === `delete:${deleteFor?.id}` }}
        onOk={() => deleteFor && doDelete(deleteFor)}
        data-testid="integration-delete-modal"
      >
        <Typography.Paragraph>
          将删除「{deleteFor ? labelOf(deleteFor) : ''}」及其订阅、邀请和事件偏好设置。外部系统用旧 Secret 推送将被拒绝，且不可恢复。
        </Typography.Paragraph>
        <Typography.Paragraph type="secondary" style={{ fontSize: 12, marginBottom: 0 }}>
          账号绑定与历史通知保留。如只是暂停推送，用「管理」里的启用开关即可。
        </Typography.Paragraph>
      </Modal>

      {/* 账号绑定弹层：外部系统点名到我（被加检视人/@我）要靠它把上游账号对到平台账号 */}
      <Modal
        open={accountsOpen}
        title="绑定外部系统账号"
        onCancel={() => setAccountsOpen(false)}
        footer={null}
        width={640}
        data-testid="integration-accounts-modal"
      >
        <IntegrationAccountsCard />
      </Modal>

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

/**
 * 连接分组头：标题 + 数量标 + 一句说明。空组显式写「暂无」——一进来就知道自己订阅了哪些、创建了哪些，
 * 不用翻卡片找「已订阅」小标。
 */
function SourceGroup(props: {
  testid: string;
  title: string;
  hint: string;
  count: number;
  children?: ReactNode;
}) {
  const color = props.testid === 'subscribed' ? 'green' : props.testid === 'mine' ? 'blue' : 'default';
  return (
    <div data-testid={`integration-group-${props.testid}`}>
      <Flex align="baseline" gap={8} style={{ padding: '10px 0 6px' }}>
        <Typography.Text strong>{props.title}</Typography.Text>
        <Tag color={color} style={{ marginInlineEnd: 0 }}>
          {props.count}
        </Tag>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {props.hint}
        </Typography.Text>
      </Flex>
      {props.count > 0 ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>{props.children}</div>
      ) : (
        <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', padding: '2px 0 6px' }}>
          暂无
        </Typography.Text>
      )}
    </div>
  );
}

/** 连接卡片（入口，横向一行）：图标 + 名称/实例 | 状态标 | 可见范围 · 订阅钮；点开抽屉配置 */
function SourceCard(props: { src: IntegrationSource; busy: string; onOpen: () => void; onSubscribe: (on: boolean) => void }) {
  const { src, busy } = props;
  const fallback = SYSTEM_ICONS.gitlab;
  const Icon = (SYSTEM_ICONS[src.system] ?? fallback).icon;
  const tint = (SYSTEM_ICONS[src.system] ?? fallback).tint;
  return (
    <Card
      size="small"
      hoverable
      onClick={props.onOpen}
      data-testid="integration-source-card"
      data-source-id={src.id}
      styles={{ body: { padding: '10px 14px' } }}
    >
      <Flex align="center" gap={12}>
        <span
          aria-hidden
          style={{
            width: 36,
            height: 36,
            borderRadius: 8,
            flexShrink: 0,
            display: 'inline-flex',
            alignItems: 'center',
            justifyContent: 'center',
            color: tint,
            background: `color-mix(in srgb, ${tint} 12%, transparent)`,
          }}
        >
          <Icon size={19} />
        </span>
        <div style={{ flex: 1, minWidth: 0 }}>
          <Typography.Text strong ellipsis style={{ display: 'block', fontSize: 14 }}>
            {labelOf(src)}
          </Typography.Text>
          <Typography.Text type="secondary" ellipsis style={{ display: 'block', fontSize: 12 }}>
            {src.instance || '未填实例地址'} · {src.audience_mode === 'refs' ? `仅指定 ${src.audience_refs.length} 个受众可见` : '全公司可见'}
          </Typography.Text>
        </div>
        <Space size={4} wrap style={{ flexShrink: 0 }}>
          <Tag color={src.enabled ? 'green' : 'default'} style={{ marginInlineEnd: 0 }}>
            {src.enabled ? '启用中' : '已停用'}
          </Tag>
          {src.mine ? (
            <Tag color="blue" style={{ marginInlineEnd: 0 }}>
              我创建的
            </Tag>
          ) : src.creator_uid ? (
            <Tag style={{ marginInlineEnd: 0 }}>他人分享</Tag>
          ) : (
            <Tag color="purple" style={{ marginInlineEnd: 0 }}>
              平台级
            </Tag>
          )}
          {src.subscribed ? (
            <Tag color="green" style={{ marginInlineEnd: 0 }}>
              已订阅
            </Tag>
          ) : src.subscribable ? (
            <Tag color="cyan" style={{ marginInlineEnd: 0 }}>
              可订阅
            </Tag>
          ) : null}
          {src.invite_pending ? (
            <Tag color="orange" style={{ marginInlineEnd: 0 }}>
              待接受
            </Tag>
          ) : null}
        </Space>
        {src.subscribable || src.subscribed ? (
          <Button
            size="small"
            variant={src.subscribed ? 'text' : 'secondary'}
            loading={busy === `sub:${src.id}`}
            onClick={(e) => {
              // 卡片整体可点开详情；订阅钮自己消化点击，不冒泡成「打开抽屉」
              e.stopPropagation();
              props.onSubscribe(!src.subscribed);
            }}
            data-testid="integration-subscribe-btn"
            style={{ flexShrink: 0 }}
          >
            {src.subscribed ? '退订' : '订阅'}
          </Button>
        ) : null}
        <ChevronRight size={16} aria-hidden style={{ color: 'var(--bbc-text-tertiary)', flexShrink: 0 }} />
      </Flex>
    </Card>
  );
}

/** 抽屉里的一节：标题行（图标 + 文字 + 右侧补充）+ 正文 */
function DetailSection(props: { icon: ReactNode; title: string; extra?: ReactNode; children: ReactNode }) {
  return (
    <div style={{ marginTop: 18 }}>
      <Flex align="center" gap={6} style={{ marginBottom: 8 }}>
        {props.icon}
        <Typography.Text strong>{props.title}</Typography.Text>
        <span style={{ flex: 1 }} />
        {props.extra}
      </Flex>
      {props.children}
    </div>
  );
}

/** 访问名单里的一行：姓名（或 uid 前 8 位）/ 部门名 + 状态标 */
function AccessRow(props: { entry: IntegrationAccessEntry; kind: 'member' | 'pending' | 'subscriber' }) {
  const { entry, kind } = props;
  const who = entry.dept_id
    ? entry.dept || `部门 ${entry.dept_id}`
    : entry.name || (entry.uid ? entry.uid.slice(0, 8) : '未知');
  return (
    <Flex align="center" justify="space-between" gap={8} style={{ padding: '4px 0' }}>
      <Space size={6}>
        {entry.dept_id ? <Users size={13} aria-hidden /> : null}
        <Typography.Text style={{ fontSize: 13 }}>{who}</Typography.Text>
        {entry.invited ? <Typography.Text type="secondary" style={{ fontSize: 12 }}>· 由 {entry.invited.slice(0, 8)} 邀请</Typography.Text> : null}
      </Space>
      {kind === 'pending' ? (
        <Tag color="orange" style={{ marginInlineEnd: 0 }}>
          待接受
        </Tag>
      ) : kind === 'subscriber' ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          在收推送类事件
        </Typography.Text>
      ) : null}
    </Flex>
  );
}

/** 改名弹层：回车提交；空名=回落 system · scope（服务端口径），>60 字前端就拦 */
function RenameSourceModal(props: { src: IntegrationSource | null; busy: string; onCancel: () => void; onSubmit: (name: string) => void }) {
  const { src, busy } = props;
  const [name, setName] = useState('');
  // 打开时按当前连接回填（src 切换即重置）
  useEffect(() => {
    if (src) setName(src.name || '');
  }, [src]);
  const trimmed = name.trim();
  const tooLong = [...trimmed].length > 60;
  return (
    <Modal
      open={!!src}
      title="改连接名称"
      onCancel={props.onCancel}
      okText="保存"
      okButtonProps={{
        disabled: tooLong,
        loading: busy === `rename:${src?.id}`,
      }}
      onOk={() => trimmed !== '' && props.onSubmit(trimmed)}
      data-testid="integration-rename-modal"
    >
      <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginBottom: 8 }}>
        名字是你区分连接用的（比如「xx 项目 GitLab」），同一系统下不能重名；留空保存则回落为「系统 · 上游范围」。
      </Typography.Text>
      <Input
        value={name}
        onChange={(e) => setName(e.target.value)}
        onPressEnter={() => !tooLong && trimmed !== '' && props.onSubmit(trimmed)}
        maxLength={80}
        placeholder={src ? `${src.system} · ${src.upstream_scope || '范围'}` : ''}
        status={tooLong ? 'error' : undefined}
        data-testid="integration-rename-input"
        autoFocus
      />
      {tooLong ? (
        <Typography.Text type="danger" style={{ fontSize: 12 }}>
          最多 60 个字符
        </Typography.Text>
      ) : null}
    </Modal>
  );
}

/**
 * 连接详情抽屉：这条连接的全部配置都在这里（用户拍板「点开卡片去配置和呈现」）。
 * 顺序按「我 → 我们 → 接入」：① 我收哪些事件（个人，按连接隔离）② 谁能访问（创建者/管理员）
 * ③ 接入信息 ④ 管理操作（创建者/管理员）。
 */
function SourceDetailDrawer(props: {
  src: IntegrationSource | null;
  busy: string;
  onClose: () => void;
  onRotate: () => void;
  onToggle: (enabled: boolean) => void;
  onTest: () => void;
  onStats: () => void;
  onShare: () => void;
  onSubscribe: (on: boolean) => void;
  onSubscribable: (open: boolean) => void;
  onShowAccounts: () => void;
  onDelete: () => void;
  onRename: () => void;
}) {
  const { src, busy } = props;
  const url = src ? ingressUrl(src.system) : '';
  return (
    <Drawer
      open={!!src}
      onClose={props.onClose}
      width={560}
      title={
        src ? (
          <Space size={8} wrap>
            <span>{labelOf(src)}</span>
            {src.can_manage ? (
              <Button
                size="small"
                variant="text"
                onClick={props.onRename}
                aria-label="改连接名称"
                title="改连接名称"
                data-testid="integration-rename-btn"
                style={{ padding: 0, width: 22, height: 22 }}
              >
                <Pencil size={13} />
              </Button>
            ) : null}
            <Tag color={src.enabled ? 'green' : 'default'}>{src.enabled ? '启用中' : '已停用'}</Tag>
            {src.mine ? <Tag color="blue">我创建的</Tag> : null}
            {src.subscribed ? <Tag color="green">已订阅</Tag> : null}
          </Space>
        ) : null
      }
      data-testid="integration-source-drawer"
    >
      {src ? (
        <>
          {/* ① 我收哪些事件：个人通知设置，只影响自己在这条连接的通知 */}
          <DetailSection
            icon={<Bell size={15} aria-hidden />}
            title="我收哪些事件"
            extra={
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                只影响你，不影响别人
              </Typography.Text>
            }
          >
            {/* 订阅类事件（push/tag…）要有订阅记录才有收件人：没订时先给订阅入口 */}
            {src.subscribable && !src.subscribed ? (
              <Alert
                type="info"
                showIcon
                style={{ marginBottom: 8 }}
                message="你还没订阅这条连接"
                description="「有新提交 / 新标签 / 发布 / 部署」这类事件只投给订阅者；被 @、被加为检视人这类点名事件不受订阅影响。"
                action={
                  <Button
                    size="small"
                    variant="primary"
                    loading={busy === `sub:${src.id}`}
                    onClick={() => props.onSubscribe(true)}
                    data-testid="integration-subscribe-btn"
                  >
                    订阅
                  </Button>
                }
              />
            ) : null}
            <IntegrationPrefsPanel src={src} />
            <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 6 }}>
              上游账号没绑定的话，点名到你的事件找不到人
              {' — '}
              <Button size="small" variant="text" style={{ padding: 0, height: 'auto' }} onClick={props.onShowAccounts} data-testid="integration-show-accounts">
                绑定账号
              </Button>
            </Typography.Text>
          </DetailSection>

          {/* ② 谁能访问：可见受众 + 待接受邀请 + 订阅者（仅创建者/管理员能看，服务端只对他们下发） */}
          {src.can_manage ? (
            <DetailSection
              icon={<Users size={15} aria-hidden />}
              title="谁能访问"
              extra={
                <Button size="small" variant="text" onClick={props.onShare} data-testid="integration-share-btn">
                  <Share2 size={13} />
                  邀请 / 改可见范围
                </Button>
              }
            >
              <AccessList src={src} />
            </DetailSection>
          ) : null}

          {/* ③ 接入信息 */}
          <DetailSection icon={<Webhook size={15} aria-hidden />} title="接入信息">
            <Descriptions size="small" column={1} styles={{ label: { width: 110 } }}>
              <Descriptions.Item label="验签方式">{VERIFY_LABEL[src.verify] ?? src.verify}</Descriptions.Item>
              <Descriptions.Item label="Webhook 地址">
                <Flex align="center" gap={6} style={{ minWidth: 0 }}>
                  <Typography.Text style={{ fontSize: 12, flex: 1, minWidth: 0 }} ellipsis={{ tooltip: url }}>
                    {url}
                  </Typography.Text>
                  <Button
                    size="small"
                    variant="text"
                    onClick={() => copyText(url, '地址已复制')}
                    aria-label="复制地址"
                    style={{ flexShrink: 0 }}
                  >
                    <Copy size={13} />
                  </Button>
                </Flex>
              </Descriptions.Item>
              <Descriptions.Item label="Secret">
                <Space size={6}>
                  <Typography.Text style={{ fontSize: 12 }}>{src.secret_mask}</Typography.Text>
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    （{src.rotated_at ? `最近轮换 ${new Date(src.rotated_at).toLocaleString()}` : '从未轮换'}）
                  </Typography.Text>
                </Space>
              </Descriptions.Item>
              <Descriptions.Item label="限流">{src.rate_limit ? `${src.rate_limit} 次/分` : '默认 600 次/分'}</Descriptions.Item>
            </Descriptions>
          </DetailSection>

          {/* ④ 管理操作：创建者/管理员 */}
          {src.can_manage ? (
            <DetailSection icon={<Wrench size={15} aria-hidden />} title="管理">
              <Space direction="vertical" size={10} style={{ width: '100%' }}>
                <Flex align="center" justify="space-between" gap={12}>
                  <div>
                    <Typography.Text>启用这条连接</Typography.Text>
                    <br />
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {src.enabled ? '外部系统可以推送' : '推送会被拒（9050）'}
                    </Typography.Text>
                  </div>
                  <Switch
                    checked={src.enabled}
                    loading={busy === `toggle:${src.id}`}
                    onChange={props.onToggle}
                    data-testid="integration-source-switch"
                  />
                </Flex>
                <Flex align="center" justify="space-between" gap={12}>
                  <div>
                    <Typography.Text>开放订阅</Typography.Text>
                    <br />
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      {src.subscribable ? '全公司都能发现并自己订阅' : '只有受众能看到；推送类事件需订阅才有收件人'}
                    </Typography.Text>
                  </div>
                  <Space size={6} data-testid="integration-subscribable-ctl">
                    <Switch
                      checked={src.subscribable}
                      loading={busy === `subable:${src.id}`}
                      onChange={props.onSubscribable}
                    />
                  </Space>
                </Flex>
                <Space wrap>
                  <Button size="small" loading={busy === `test:${src.id}`} onClick={props.onTest}>
                    <Send size={14} />
                    试推
                  </Button>
                  <Button size="small" onClick={props.onStats}>
                    近 7 天统计
                  </Button>
                  <Button
                    size="small"
                    loading={busy === `rotate:${src.id}`}
                    onClick={props.onRotate}
                    data-testid="integration-rotate-btn"
                  >
                    <RefreshCw size={14} />
                    轮换 Secret
                  </Button>
                  {src.subscribed ? (
                    <Button size="small" variant="text" loading={busy === `sub:${src.id}`} onClick={() => props.onSubscribe(false)}>
                      退订
                    </Button>
                  ) : null}
                  <Button size="small" danger variant="text" onClick={props.onDelete} data-testid="integration-delete-btn">
                    <Trash2 size={14} />
                    删除连接
                  </Button>
                </Space>
              </Space>
            </DetailSection>
          ) : (
            <DetailSection icon={<Wrench size={15} aria-hidden />} title="管理">
              <Space wrap>
                <Button size="small" onClick={props.onStats}>
                  近 7 天统计
                </Button>
                {src.subscribed ? (
                  <Button size="small" variant="text" loading={busy === `sub:${src.id}`} onClick={() => props.onSubscribe(false)}>
                    退订
                  </Button>
                ) : null}
              </Space>
              <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 6 }}>
                受众、凭据、启停由创建者或管理员管理
              </Typography.Text>
            </DetailSection>
          )}
        </>
      ) : null}
    </Drawer>
  );
}

/** 「谁能访问」名单：可见受众 / 待接受邀请 / 已订阅的人；空名单写清「空」的含义 */
function AccessList({ src }: { src: IntegrationSource }) {
  const a = src.access;
  const none = (
    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
      暂无
    </Typography.Text>
  );
  const sub = (label: string, body: ReactNode) => (
    <div style={{ marginBottom: 8 }}>
      <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginBottom: 2 }}>
        {label}
      </Typography.Text>
      {body}
    </div>
  );
  return (
    <div data-testid="integration-access-list">
      {sub(
        `可见的受众${src.audience_mode === 'refs' ? '' : '（全公司可见）'}`,
        src.audience_mode !== 'refs' ? (
          <Typography.Text style={{ fontSize: 13 }}>全公司的人都能在列表里看到这条连接</Typography.Text>
        ) : a?.members.length ? (
          a.members.map((m) => <AccessRow key={`${m.uid ?? ''}${m.dept_id ?? ''}`} entry={m} kind="member" />)
        ) : (
          none
        ),
      )}
      {sub(
        '待接受的邀请',
        a?.pending.length ? (
          a.pending.map((m) => <AccessRow key={`p${m.dept_id ?? ''}${m.uid ?? ''}`} entry={m} kind="pending" />)
        ) : (
          none
        ),
      )}
      {sub(
        '已订阅的人',
        a?.subscribers.length ? (
          a.subscribers.map((m) => <AccessRow key={`s${m.uid ?? ''}`} entry={m} kind="subscriber" />)
        ) : (
          none
        ),
      )}
      <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginTop: 4 }}>
        可见 ≠ 会收到：被 @、被加为检视人这类点名事件投给当事人；推送类事件只投给订阅者。
      </Typography.Text>
    </div>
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
            让对方在 通知中心 → 系统 → 偏好 填这些 ID 绑定，绑好自动从清单消失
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
  const systemsQuery = useQuery({ queryKey: ['integration-systems'], queryFn: fetchIntegrationSystems });
  const [preset, setPreset] = useState<IntegrationSystemCaps | null>(null);
  const [system, setSystem] = useState('');
  const [name, setName] = useState('');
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
    setName('');
    setVerify(p.verify[0] ?? 'hmac-sha256');
    setInstance('');
    setScope('');
    setRateLimit(600);
    setSubscribable(false);
    setError('');
  };

  const submit = () => {
    const name_ = (preset?.system || system).trim().toLowerCase();
    if (!name_) {
      setError('请填系统标识（如 jira / sonarqube）');
      return;
    }
    if ([...name.trim()].length > 60) {
      setError('连接名称最多 60 个字符');
      return;
    }
    setBusy(true);
    setError('');
    void createIntegrationSource({
      system: name_,
      name: name.trim(),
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

        <div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            连接名称（给你和同事区分用，比如「xx 项目 GitLab」；同系统下不能重名。留空=系统标识 · 上游范围）
          </Typography.Text>
          <Input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder={preset ? `${(preset.name || preset.system)} 连接` : 'xx 项目 GitLab'}
            maxLength={80}
            data-testid="integration-create-name"
          />
        </div>

        {preset.upstream_label ? (
          <div>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {preset.upstream_label}（纯备注：标这条连接对应哪个上游组织；事件按 Secret 定位到这条连接，不按它过滤）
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
