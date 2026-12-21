/**
 * 管理端·插件治理（D22 §3.2 管理面 / 方案 A 审核台）：
 * - 列表全量（公共 + 个人提交——owner 列透出）
 * - 上传公共插件（multipart zip + 三档策略；与插件页个人上传通道分离）——
 *   上传成功即弹「立即发布」引导（draft→published 一步上架，不用管理员找入口）
 * - 操作列按状态给显式动作：draft=「发布/删除」、delisted=「重新上架/删除」、
 *   published=「下架」；行首 + 展开版本线做逐版本发布/回滚（2026-11-26 交互
 *   收口：发布动作不再藏在版本线折叠行里）
 * - 删除=完全清除（不可恢复）：插件+版本线+安装记录一并删；published 须先下架
 * - 下架语义=仅市场不可见不可装；已装用户本地副本保留可用（仅无法更新/重装）；
 *   下架期间可直接上传新版本（先重新上架再发布新版本）
 * - policy 调整（force=全员推发免确认、recommend 置顶、optional）
 * D26-O2：Upload/Select/Tag/Alert/Modal.confirm 化。
 * 2026-12-21：Table（9 列 + 横向滚动）改横向卡片列表——每插件一张通栏卡：头部
 *   名称/状态/来源/身份 + 行尾操作钮，正文元信息行 + 描述（两行）+ 组件徽标 +
 *   策略/导航下拉，版本线在卡内展开；顶部状态 Segmented 带计数、草稿待审排最前，
 *   不再埋在已上架里逐行扫
 */

import { useCallback, useEffect, useMemo, useState } from 'react';
import { Alert, Card, Flex, Input, Modal, Segmented, Select, Space, Tag, Typography, Upload, theme } from 'antd';
import type { UploadFile } from 'antd';
import {
  Bot,
  ChevronDown,
  ChevronUp,
  LayoutGrid,
  Package,
  Plus,
  Puzzle,
  ShieldAlert,
  Sparkles,
  Terminal,
  Upload as UploadIcon,
  Users,
  Volume2,
  Wrench,
} from 'lucide-react';
import { errText, http, postMultipart } from '../../../shared/api/http';
import { pathsToFiles } from '../../../shared/attachments';
import { useFileDrop } from '../../../shared/attachments/hooks';
import { Button } from '../../../shared/ui/Button';
import { updatePluginNavPolicy, type PluginComponents } from '../../eco/api/plugins';

interface PluginRow {
  id: string;
  plugin_id: string;
  name: string;
  description: string;
  category: string;
  policy: number;
  /** 导航策略（D45 §5.2）：0 随清单 / 1 强制显示 / 2 禁止进导航 */
  nav_policy?: number;
  status: string;
  current_version: string;
  /** D39：当前装机人数（治理信号——哪些插件没人用） */
  installs: number;
  owner_user_id?: number;
  manifest?: {
    components: PluginComponents;
    usesIdentity?: boolean;
    /** 客户端扩展块（bbc.ext 透传）：识别的 kind 出徽标 */
    ext?: Record<string, unknown>;
  };
}

interface VersionRow {
  id: string;
  version: string;
  notes?: string;
  created_at: number;
}

const POLICY_LABEL: Record<number, string> = { 1: '强制（force）', 2: '推荐（recommend）', 3: '可选（optional）' };

/** 导航策略（D45 §5.2）：只对带左栏视图的插件有意义，按插件生效 */
const NAV_POLICY_OPTIONS = [
  { value: 0, label: '随清单' },
  { value: 1, label: '强制显示' },
  { value: 2, label: '禁止进导航' },
];

const POLICY_OPTIONS = [
  { value: 1, label: POLICY_LABEL[1] },
  { value: 2, label: POLICY_LABEL[2] },
  { value: 3, label: POLICY_LABEL[3] },
];

/** 状态元信息：label 进筛选与卡片标签；order=列表排序（待审草稿排最前——管理端先看要处理的） */
const STATUS_META: { [k: string]: { label: string; color: string; order: number } } = {
  draft: { label: '待审草稿', color: 'default', order: 0 },
  published: { label: '已上架', color: 'geekblue', order: 1 },
  delisted: { label: '已下架', color: 'red', order: 2 },
};

type StatusFilter = 'all' | 'draft' | 'published' | 'delisted';

/** 组件徽标（只列非零项，与用户端插件页同口径；hooks 单独出标——管理端要看包里带了什么） */
function componentBadges(c?: PluginComponents, ext?: Record<string, unknown>) {
  const out: { label: string; icon: typeof Wrench }[] = [];
  if (!c) return out;
  if (c.mcpServers > 0) out.push({ label: `工具×${c.mcpServers}`, icon: Wrench });
  if (c.skills > 0) out.push({ label: `技能×${c.skills}`, icon: Sparkles });
  if (c.commands > 0) out.push({ label: `命令×${c.commands}`, icon: Terminal });
  if (c.agents > 0) out.push({ label: `专家×${c.agents}`, icon: Bot });
  if (c.ui) out.push({ label: `界面×${c.ui}`, icon: LayoutGrid });
  if (ext?.voice) out.push({ label: '语音包', icon: Volume2 });
  if (c.hooks) out.push({ label: 'hooks', icon: Puzzle });
  return out;
}

export function PluginGovernancePage() {
  const { token } = theme.useToken();
  const [plugins, setPlugins] = useState<PluginRow[] | null>(null);
  // 状态筛选：待审草稿一眼可见
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  // 上传公共插件
  const [pubOpen, setPubOpen] = useState(false);
  const [pubFile, setPubFile] = useState<File | null>(null);
  const [pubNotes, setPubNotes] = useState('');
  const [pubPolicy, setPubPolicy] = useState(3);
  const [uploading, setUploading] = useState(false);
  // 桌面端整窗拖拽（公共插件面板展开期间生效）：拖入路径读回 File（.zip 守卫，
  // 反馈走页面 notice/error 与本页其它操作同径）
  const dragOver = useFileDrop(pubOpen, (paths) => {
    void pathsToFiles(paths)
      .then((files) => {
        const zip = files.find((f) => /\.zip$/i.test(f.name));
        if (zip) setPubFile(zip);
        else setError('插件包须为 .zip 文件');
      })
      .catch((e) => setError(`读取拖入文件失败：${e instanceof Error ? e.message : String(e)}`));
  });
  // 版本线展开行（Table expandable）
  const [verRow, setVerRow] = useState<string | null>(null);
  const [versions, setVersions] = useState<VersionRow[]>([]);

  const reload = useCallback(() => {
    setError('');
    http
      .get<{ items: PluginRow[] }>('/admin/eco/plugins')
      .then((d) => setPlugins(d.items ?? []))
      .catch((e) => {
        setPlugins([]);
        setError(errText(e, '加载失败'));
      });
  }, []);
  useEffect(reload, [reload]);

  const counts = useMemo(() => {
    const c = { all: plugins?.length ?? 0, draft: 0, published: 0, delisted: 0 };
    for (const p of plugins ?? []) {
      if (p.status === 'draft' || p.status === 'published' || p.status === 'delisted') c[p.status] += 1;
    }
    return c;
  }, [plugins]);
  // 筛选后的列表按状态排序（草稿→已上架→已下架），同组保持服务端顺序
  const visible = useMemo(
    () =>
      (plugins ?? [])
        .filter((p) => statusFilter === 'all' || p.status === statusFilter)
        .sort((a, b) => (STATUS_META[a.status]?.order ?? 9) - (STATUS_META[b.status]?.order ?? 9)),
    [plugins, statusFilter],
  );

  const uploadPublic = () => {
    if (!pubFile) return;
    setUploading(true);
    const fname = pubFile.name;
    const fd = new FormData();
    fd.append('package', pubFile);
    if (pubNotes.trim()) fd.append('notes', pubNotes.trim());
    fd.append('policy', String(pubPolicy));
    void postMultipart<{ plugin_id: string; name: string }>('/admin/eco/plugins', fd)
      .then((dto) => {
        setNotice(`已上传 ${fname}（草稿）`);
        setPubOpen(false);
        setPubFile(null);
        setPubNotes('');
        reload();
        // 上传成功即引导发布（版本=刚上传的最新版；拉不到版本线则静默——列表行「发布」仍可用）
        fetchVersions(dto.plugin_id)
          .then((items) => {
            if (items[0]) confirmPublish(dto, items[0].version, false);
          })
          .catch(() => {});
      })
      .catch((e) => setError(`上传失败：${errText(e, '未知错误')}`))
      .finally(() => setUploading(false));
  };

  const fetchVersions = (pluginId: string) =>
    http
      .get<{ items: VersionRow[] }>(`/admin/eco/plugins/${encodeURIComponent(pluginId)}/versions`)
      .then((d) => d.items ?? []);

  const openVersions = (p: PluginRow) => {
    setVerRow(p.plugin_id);
    setVersions([]);
    fetchVersions(p.plugin_id)
      .then(setVersions)
      .catch((e) => setError(errText(e, '版本线加载失败')));
  };

  // 发布确认+执行（行内「发布/重新上架」、版本线逐版本、上传后引导三处共用）——
  // 服务端 publish=draft→published + current 切换（重发旧版本即回滚）
  const confirmPublish = (p: { plugin_id: string; name: string }, version: string, republish: boolean, note?: string) => {
    Modal.confirm({
      title: republish ? `重新上架「${p.name}」（v${version}）？` : `发布 ${p.plugin_id} v${version} 进公共市场？`,
      content: (
        <div>
          {republish ? '所有用户重新可见可装' : '所有用户将可见可装'}
          {note ? <div style={{ marginTop: 4 }}>{note}</div> : null}
        </div>
      ),
      okText: republish ? '重新上架' : '发布',
      cancelText: '取消',
      onOk: () =>
        http
          .post(`/admin/eco/plugins/${encodeURIComponent(p.plugin_id)}/versions/${encodeURIComponent(version)}/publish`, {})
          .then(() => {
            setNotice(`${p.name} v${version} 已${republish ? '重新上架' : '发布'}进公共市场`);
            reload();
          })
          .catch((e) => {
            setError(`发布失败：${errText(e, '未知错误')}`);
            throw e;
          }),
    });
  };

  // 行内一键发布：draft=审批进市场（发最新版）；delisted=重新上架（优先原 current，
  // 无则最新——恢复下架前状态）；逐版本选择走行首 + 展开的版本线
  const publishRow = (p: PluginRow) => {
    fetchVersions(p.plugin_id)
      .then((items) => {
        const cur = items.find((v) => v.version === p.current_version);
        const latest = items[0]?.version;
        const v = p.status === 'delisted' && cur ? cur.version : latest;
        if (!v) {
          setError(`${p.name} 无版本行（包体缺失？），无法发布`);
          return;
        }
        // 下架期间传过新版本：重新上架先恢复旧版，提示新版本走版本线发布
        const note =
          p.status === 'delisted' && latest && latest !== v
            ? `检测到未发布的新版本 v${latest}——重新上架后展开版本线发布新版本`
            : undefined;
        confirmPublish(p, v, p.status === 'delisted', note);
      })
      .catch((e) => setError(errText(e, '版本线加载失败')));
  };

  // 彻底删除（不可恢复）：版本线+安装记录一并清；published 须先下架
  const deletePlugin = (p: PluginRow) => {
    Modal.confirm({
      title: `完全删除「${p.name}」？`,
      content: '不可恢复：插件、版本线与安装记录一并清除；已装用户本地副本保留可用，但服务端不再提供下载',
      okText: '永久删除',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: () =>
        http
          .delete(`/admin/eco/plugins/${encodeURIComponent(p.plugin_id)}`)
          .then(() => {
            setNotice(`${p.name} 已彻底删除`);
            reload();
          })
          .catch((e) => {
            setError(`删除失败：${errText(e, '未知错误')}`);
            throw e;
          }),
    });
  };

  const delist = (p: PluginRow) => {
    Modal.confirm({
      title: `下架「${p.name}」？`,
      content: '新用户不再可见可装；已装用户本地副本保留可用，仅无法从市场更新/重装',
      okText: '下架',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: () =>
        http
          .post(`/admin/eco/plugins/${encodeURIComponent(p.plugin_id)}/delist`, {})
          .then(() => {
            setNotice(`${p.name} 已下架（可在「重新上架」一键恢复）`);
            reload();
          })
          .catch((e) => {
            setError(`下架失败：${errText(e, '未知错误')}`);
            throw e;
          }),
    });
  };

  const setPolicy = (pluginId: string, policy: number) => {
    setBusy(true);
    void http
      .patch(`/admin/eco/plugins/${encodeURIComponent(pluginId)}`, { policy })
      .then(reload)
      .catch((e) => setError(`策略调整失败：${errText(e, '未知错误')}`))
      .finally(() => setBusy(false));
  };

  // 导航策略（D45 §7.6）：改了之后用户端在下次取策略时生效（视图注册表随壳事件与定期重取）
  const setNavPolicy = (pluginId: string, policy: number) => {
    setBusy(true);
    void updatePluginNavPolicy(pluginId, policy)
      .then(reload)
      .catch((e) => setError(`导航显示调整失败：${errText(e, '未知错误')}`))
      .finally(() => setBusy(false));
  };

  const statusTag = (status: string) => {
    const m = STATUS_META[status];
    return <Tag color={m?.color ?? 'default'}>{m?.label ?? status}</Tag>;
  };

  // 卡片头部行尾动作：draft=「发布/删除」、delisted=「重新上架/删除」、published=「下架」
  const actionsOf = (p: PluginRow) => (
    <Space size={4}>
      {p.status === 'draft' ? (
        <>
          <Button size="small" disabled={busy} onClick={() => publishRow(p)} data-testid={`plugin-publish-${p.plugin_id}`}>
            发布
          </Button>
          <Button variant="danger" size="small" disabled={busy} onClick={() => deletePlugin(p)} data-testid={`plugin-delete-${p.plugin_id}`}>
            删除
          </Button>
        </>
      ) : null}
      {p.status === 'delisted' ? (
        <>
          <Button size="small" disabled={busy} onClick={() => publishRow(p)} data-testid={`plugin-republish-${p.plugin_id}`}>
            重新上架
          </Button>
          <Button variant="danger" size="small" disabled={busy} onClick={() => deletePlugin(p)} data-testid={`plugin-delete-${p.plugin_id}`}>
            删除
          </Button>
        </>
      ) : null}
      {p.status === 'published' ? (
        <Button variant="danger" size="small" disabled={busy} onClick={() => delist(p)}>
          下架
        </Button>
      ) : null}
    </Space>
  );

  const filterOptions: { value: StatusFilter; label: string }[] = [
    { value: 'all', label: `全部 ${counts.all}` },
    { value: 'draft', label: `待审草稿 ${counts.draft}` },
    { value: 'published', label: `已上架 ${counts.published}` },
    { value: 'delisted', label: `已下架 ${counts.delisted}` },
  ];

  return (
    <div data-testid="admin-plugins">
      <Flex align="center" gap={12} wrap style={{ marginBottom: 16 }}>
        <Typography.Title level={5} style={{ margin: 0 }}>
          插件
        </Typography.Title>
        <Segmented value={statusFilter} onChange={(v) => setStatusFilter(v as StatusFilter)} options={filterOptions} />
        <span style={{ flex: 1 }} />
        <Button onClick={() => setPubOpen((v) => !v)} data-testid="plugin-pub-btn">
          <Plus size={14} /> 上传公共插件
        </Button>
      </Flex>
      {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 8 }} /> : null}
      {notice ? <Alert type="success" showIcon message={notice} style={{ marginBottom: 8 }} /> : null}

      {pubOpen ? (
        <Space direction="vertical" size={8} style={{ marginBottom: 12 }}>
          <Typography.Text type="secondary">
            公共插件（全员可见；policy=force 时用户端免确认自动推装）。个人插件请走插件页「上传插件」。
            已下架插件可直接上传新版本（先「重新上架」，再展开版本线发布新版本）（支持整窗拖入 .zip）
          </Typography.Text>
          {dragOver ? <Typography.Text type="warning">松开鼠标，自动填入 .zip 包</Typography.Text> : null}
          <Upload
            accept=".zip"
            maxCount={1}
            beforeUpload={(file) => {
              setPubFile(file);
              return false;
            }}
            onRemove={() => setPubFile(null)}
            fileList={pubFile ? ([{ uid: '-1', name: pubFile.name, status: 'done' }] as UploadFile[]) : []}
          >
            <Button variant="secondary">选择插件 zip 包</Button>
          </Upload>
          <Space size={8} wrap>
            <Input style={{ width: 220 }} placeholder="备注（可选）" value={pubNotes} onChange={(e) => setPubNotes(e.target.value)} />
            <Select
              style={{ width: 180 }}
              value={pubPolicy}
              onChange={setPubPolicy}
              title="三档策略"
              options={POLICY_OPTIONS}
            />
          </Space>
          <Button loading={uploading} disabled={!pubFile} onClick={uploadPublic} data-testid="plugin-pub-submit">
            <UploadIcon size={12} /> 上传（draft）
          </Button>
        </Space>
      ) : null}

      {plugins === null ? (
        <Typography.Text type="secondary">加载中…</Typography.Text>
      ) : plugins.length === 0 ? (
        <Typography.Text type="secondary">暂无插件（用户个人上传也会出现在这里待审核）</Typography.Text>
      ) : visible.length === 0 ? (
        <Typography.Text type="secondary">没有{STATUS_META[statusFilter]?.label}的插件</Typography.Text>
      ) : (
        <Flex vertical gap={10} data-testid="admin-plugins-list">
          {visible.map((p) => {
            const personal = !!p.owner_user_id;
            const open = verRow === p.plugin_id;
            const badges = componentBadges(p.manifest?.components, p.manifest?.ext);
            return (
              <Card
                key={p.id}
                size="small"
                data-testid={`admin-plugin-card-${p.plugin_id}`}
                styles={{ body: { display: 'flex', flexDirection: 'column', gap: 8 } }}
              >
                {/* 头部：名称吸收剩余宽度（ellipsis），标签与操作钮 flexShrink 0 不被挤 */}
                <Flex align="center" gap={6} wrap={false}>
                  <Puzzle size={15} aria-hidden style={{ flexShrink: 0 }} />
                  <Typography.Text strong ellipsis title={p.name} style={{ flex: '0 1 auto', minWidth: 0 }}>
                    {p.name}
                  </Typography.Text>
                  {statusTag(p.status)}
                  {personal ? (
                    <Tag color="gold" style={{ marginInlineEnd: 0 }}>
                      个人 · uid {p.owner_user_id}
                    </Tag>
                  ) : (
                    <Tag color="geekblue" style={{ marginInlineEnd: 0 }}>
                      公共
                    </Tag>
                  )}
                  {p.manifest?.usesIdentity ? (
                    <Tag color="gold" icon={<ShieldAlert size={11} aria-hidden />} style={{ marginInlineEnd: 0 }} title="将以用户身份调用系统">
                      身份
                    </Tag>
                  ) : null}
                  <span style={{ flex: 1 }} />
                  {actionsOf(p)}
                </Flex>
                {/* 元信息一行：plugin_id · 在售版本 · 装机数 */}
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  <Typography.Text code style={{ fontSize: 12 }}>
                    {p.plugin_id}
                  </Typography.Text>
                  {` · ${p.current_version ? `v${p.current_version}` : '无版本'} · `}
                  <Users size={11} aria-hidden /> {p.installs ?? 0} 人安装
                </Typography.Text>
                {p.description ? (
                  /* 用 Paragraph 而不是 Text：多行 ellipsis（rows）只对 Paragraph 开放 */
                  <Typography.Paragraph
                    type="secondary"
                    ellipsis={{ rows: 2, tooltip: p.description }}
                    style={{ fontSize: 12, margin: 0 }}
                  >
                    {p.description}
                  </Typography.Paragraph>
                ) : null}
                {/* 底部：组件徽标 … 策略 / 导航显示 / 版本线（窄窗口整体换行） */}
                <Flex align="center" gap={8} wrap justify="space-between">
                  <Space size={4} wrap>
                    {badges.map((b) => (
                      <Tag key={b.label} icon={<b.icon size={11} aria-hidden />}>
                        {b.label}
                      </Tag>
                    ))}
                    {!p.manifest ? (
                      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                        无清单快照
                      </Typography.Text>
                    ) : null}
                  </Space>
                  <Space size={6} wrap>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      策略
                    </Typography.Text>
                    <Select
                      size="small"
                      style={{ width: 140 }}
                      value={p.policy}
                      disabled={busy || personal}
                      onChange={(v) => setPolicy(p.plugin_id, v)}
                      options={POLICY_OPTIONS}
                      title={personal ? '个人插件恒 optional' : undefined}
                    />
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      导航
                    </Typography.Text>
                    <Select
                      size="small"
                      style={{ width: 120 }}
                      value={p.nav_policy ?? 0}
                      disabled={busy}
                      onChange={(v) => setNavPolicy(p.plugin_id, v)}
                      options={NAV_POLICY_OPTIONS}
                      title={
                        p.manifest?.components.ui ? '对该插件的左栏视图生效' : '该插件没有界面视图，策略暂不生效'
                      }
                    />
                    <Button
                      size="small"
                      variant="secondary"
                      onClick={() => (open ? setVerRow(null) : openVersions(p))}
                      data-testid={`plugin-versions-${p.plugin_id}`}
                    >
                      版本线 {open ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                    </Button>
                  </Space>
                </Flex>
                {open ? (
                  /* 版本线：逐版本发布/回滚（重发旧版本即回滚）；当前在售版不出钮 */
                  <div
                    style={{
                      background: token.colorFillTertiary,
                      borderRadius: token.borderRadius,
                      padding: '8px 12px',
                    }}
                  >
                    {versions.length === 0 ? (
                      <Typography.Text type="secondary">无版本行（包体缺失？）</Typography.Text>
                    ) : (
                      <Flex vertical gap={4}>
                        {versions.map((v) => (
                          <Flex key={v.id} align="center" gap={8} wrap>
                            <span>
                              v{v.version}
                              {v.version === p.current_version ? '（当前）' : ''}
                            </span>
                            <Typography.Text
                              type="secondary"
                              ellipsis
                              title={v.notes}
                              style={{ flex: '1 1 200px', minWidth: 0 }}
                            >
                              {v.notes || '—'}
                            </Typography.Text>
                            {v.version !== p.current_version || p.status !== 'published' ? (
                              <Button
                                disabled={busy}
                                onClick={() => confirmPublish(p, v.version, false)}
                                data-testid={`plugin-pubver-${p.plugin_id}-${v.version}`}
                              >
                                <Package size={12} /> 发布进公共市场
                              </Button>
                            ) : null}
                          </Flex>
                        ))}
                      </Flex>
                    )}
                  </div>
                ) : null}
              </Card>
            );
          })}
        </Flex>
      )}
    </div>
  );
}
