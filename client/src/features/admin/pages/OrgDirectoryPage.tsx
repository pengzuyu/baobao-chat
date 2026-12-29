/**
 * 组织用户（通讯录合并页，2026-11-12 用户裁决：原「用户」+「组织」两页合一）：
 * - 左：组织树=通讯录骨架——裸容器与左侧管理菜单栏同款观感（无 Card 卡片：背景+
 *   右边框+定高内滚，可拖宽 220~480）；树与通讯录同构：部门节点（行尾快捷 ＋用户/
 *   ＋组织+人数计数；根节点亦有 FolderPlus=新建根组织）+ 部门下用户叶子（数据源
 *   共用通讯录 ['org','users','all'] 缓存，未挂主部门用户挂「全公司」根下）；
 *   分界线全高可拖（SplitHandle），其上叠窄竖条把手（箭头+竖排文字「收起/展开
 *   组织树」）点击折叠/拖动调宽（拖过最小继续左拖=折叠，展开回折叠前宽度）
 * - 右（三态，2026-12-29 交互重做）：选中「全公司」=全量用户表（搜索/状态过滤/禁用/启用）；
 *       选中部门=该部门成员表（工号/姓名/邮箱/主部门/状态/操作——添加成员弹窗/移出）；
 *       选中用户=用户详情与操作面板（基本资料/所属组织下拉/改名禁用删除）
 * - 拖拽调整所属组织（2026-12-29）：按住树里用户叶子拖到部门行松手=换主部门（拖到
 *   「全公司」根=移出全部组织）；指针事件实现（Tauri 窗口吞 HTML5 DnD），4px 阈值、
 *   跟手幽灵、目标行高亮、贴边自动滚动。服务端原子接口 POST /admin/org/users/{uid}/dept
 * - 创建用户弹窗：工号自动建议（姓名全拼+重名两位补零递增，可手改）/姓名/
 *   邮箱=前缀@统一后缀（前缀默认跟工号可改；2026-11-26 部署侧单源运行时取）/
 *   所属组织（默认=触发节点）/角色（默认不授权）——初始口令=工号+!BBC 首登强制改密
 * - 改名弹窗（2026-12-02）：只改姓名，工号/邮箱按注册同款规则自动重置（工号=新姓名
 *   全拼重名递增、邮箱=工号@后缀）——修复注册未用中文名的用户；工号即登录账号
 * - 批量导入弹窗（2026-11-18 收编，原独立 ImportPage 退役）：导入前选目标组织（可
 *   无组织）；文件只认姓名，工号/邮箱服务端按规范生成不支持自定义（邮箱=工号@部署后缀）
 * - 用户表角色列（2026-11-18）：服务端 ListUsers 聚合 roles 引用，点击角色 Tag 开
 *   右抽屉只读展示全量权限字典（勾上该角色已授权项；编辑仍走角色管理页）
 * D26-O2：Table/Modal/Select/Input/Segmented/Alert/Tag 化；补充轮：组织树→antd Tree
 * titleRender（双击改名/行内 ops，样板对齐 kb ArticleTree——org-node 自研样式退役）。
 * 交互打磨（2026-12-29）：右栏抬头改面包屑（全公司 / 部门链 / 用户）+ 主操作按钮；
 * 树节点操作钮 hover/选中才出；部门「输入用户 ID 挂靠」换成添加成员弹窗；操作反馈改
 * toast（原常驻 Alert 横幅）；表格点姓名进用户详情；切换组织保留当前选择不跳走。
 */

import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Alert, Breadcrumb, Button as AntdButton, Checkbox, Drawer, Flex, Input, Modal, Segmented, Select, Space, Table, Tag, Tree, Typography, message, theme } from 'antd';
import { useSurface } from '../../../shared/ui/themeConstants';
import type { ColumnsType } from 'antd/es/table';
import type { DataNode } from 'antd/es/tree';
import {
  Building2,
  FileUp,
  FolderPlus,
  FolderTree,
  RefreshCw,
  RotateCcw,
  Trash2,
  UserPlus,
  UserRound,
} from 'lucide-react';
import { ApiError, getErrorText, errText } from '../../../shared/api/http';
import { useMailDomain } from '../../../shared/publicConfig';
import { ReadingPicker, hasMultiReading, type CharReading } from '../../../shared/ui/ReadingPicker';
import { Button } from '../../../shared/ui/Button';
import { ImportUsersModal, flattenTree } from '../components/ImportUsersModal';
import { AddMemberModal } from '../components/AddMemberModal';
import { UserDetailPanel } from '../components/UserDetailPanel';
import { SplitCollapseTab, SplitHandle, useCollapsibleSplit } from '../../../shared/ui/Splitter';
import { fetchAllDirectoryUsers, type DirectoryUser } from '../../contacts/api/contacts';
import {
  createUser,
  deleteDept,
  fetchDeptMembers,
  fetchDeptTree,
  fetchPermPoints,
  fetchRoles,
  renameDept,
  createDept,
  detachDeptMember,
  moveUserDept,
  renameUser,
  suggestEmpno,
  type AdminRole,
  type DeptMemberRow,
  type DeptNode,
  type ImportResult,
  type PermPointsDoc,
} from '../api/admin';
import type { AdminUser } from '../model/types';
import { useUsers, useUserDelete, useUserRestore, useUserStatus } from '../api/hooks';

/** 用户叶子节点 key（`u-` 前缀与部门 id 区隔；onSelect/titleRender 按前缀分派） */
const userNodeKey = (uid: string) => `u-${uid}`;

/** 部门树 → antd Tree 节点（部门+部门下用户叶子——通讯录同构；key=部门 id，title 由 titleRender 接管） */
function toTreeData(nodes: DeptNode[], deptUsers: Map<string, DirectoryUser[]>): DataNode[] {
  return nodes.map((n) => ({
    key: n.id,
    title: n.name,
    children: [
      ...(n.children?.length ? toTreeData(n.children, deptUsers) : []),
      ...(deptUsers.get(n.id) ?? []).map((u) => ({ key: userNodeKey(u.uid), title: u.display_name, isLeaf: true })),
    ],
  }));
}

/** 部门 → 祖先链（含自身；面包屑与用户详情所属组织路径用） */
function deptChain(nodes: DeptNode[], id: string): DeptNode[] {
  for (const n of nodes) {
    if (n.id === id) return [n];
    const sub = deptChain(n.children ?? [], id);
    if (sub.length > 0) return [n, ...sub];
  }
  return [];
}

/* ── 创建用户弹窗 ── */

function CreateUserModal({
  open,
  deptId,
  tree,
  onClose,
  onCreated,
}: {
  open: boolean;
  /** 触发节点（'' = 不挂部门） */
  deptId: string;
  tree: DeptNode[];
  onClose: () => void;
  onCreated: (u: AdminUser) => void;
}) {
  const [name, setName] = useState('');
  const [empno, setEmpno] = useState('');
  const [empnoDirty, setEmpnoDirty] = useState(false);
  // 多音字读音（2026-12-24）：候选随工号建议一起回来；管理员选定后重取建议覆盖工号
  // （手改过工号则不动——手改仍兜底生僻字/非拼音场景）
  const [readings, setReadings] = useState<number[] | null>(null);
  const [readingChars, setReadingChars] = useState<CharReading[] | null>(null);
  // 邮箱前缀（统一后缀制：前缀@部署后缀；未手改时前缀跟随工号）
  const [emailPrefix, setEmailPrefix] = useState('');
  // 统一后缀（2026-11-26 部署侧单源）：运行时取；未取到时提交不发邮箱字段
  const mailDomain = useMailDomain();
  const [emailDirty, setEmailDirty] = useState(false);
  const [dept, setDept] = useState(deptId);
  const [roleId, setRoleId] = useState('0');
  const [roles, setRoles] = useState<AdminRole[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [err, setErr] = useState('');

  const flat = useMemo(() => flattenTree(tree), [tree]);

  useEffect(() => {
    if (!open) return;
    setDept(deptId);
    void fetchRoles().then(setRoles).catch(() => setRoles([]));
  }, [open, deptId]);

  // 工号建议：姓名变化且管理员未手改工号时跟随刷新（多音字读音选定同样触发）；
  // 生僻字/纯符号手改兜底。姓名变了读音选择作废回默认
  useEffect(() => {
    setReadings(null);
  }, [name]);
  useEffect(() => {
    if (!open || empnoDirty) return;
    const trimmed = name.trim();
    if (!trimmed) {
      setEmpno('');
      setReadingChars(null);
      return;
    }
    let alive = true;
    void suggestEmpno(trimmed, readings ?? undefined)
      .then((r) => {
        if (!alive) return;
        setEmpno(r.empno);
        setReadingChars(r.chars ?? null);
      })
      .catch(() => alive && setEmpno(''));
    return () => {
      alive = false;
    };
  }, [open, name, empnoDirty, readings]);

  // 邮箱前缀默认跟随工号（工号建议刷新/重新生成/手改均联动；手改过前缀则不再跟随）
  useEffect(() => {
    if (!emailDirty) setEmailPrefix(empno);
  }, [empno, emailDirty]);

  const regenerate = () => {
    setEmpnoDirty(false);
    setReadings(null);
    const trimmed = name.trim();
    if (trimmed) void suggestEmpno(trimmed).then((r) => setEmpno(r.empno)).catch(() => undefined);
  };

  const submit = async () => {
    setErr('');
    setSubmitting(true);
    try {
      const prefix = emailPrefix.trim();
      const u = await createUser({
        employee_no: empno.trim() || undefined,
        display_name: name.trim(),
        // 后缀未取到（公开配置请求失败，路径学场景）不发邮箱=不设邮箱（既有合法态）
        email: prefix && mailDomain ? `${prefix}@${mailDomain}` : undefined,
        dept_id: dept ? Number(dept) : undefined,
        role_id: roleId !== '0' ? Number(roleId) : undefined,
      });
      onCreated(u);
      // 复位（下次打开干净）
      setName('');
      setEmpno('');
      setEmpnoDirty(false);
      setEmailPrefix('');
      setEmailDirty(false);
      setRoleId('0');
    } catch (e) {
      setErr(errText(e, '创建失败，请稍后重试'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Modal
      open={open}
      title="新增用户"
      onCancel={onClose}
      destroyOnClose
      data-testid="create-user-modal"
      footer={[
        <Button key="cancel" variant="secondary" onClick={onClose}>
          取消
        </Button>,
        <Button key="ok" loading={submitting} disabled={!name.trim()} onClick={() => void submit()} data-testid="create-user-submit">
          创建
        </Button>,
      ]}
    >
      <Space direction="vertical" size={4} style={{ width: '100%', marginTop: 8 }}>
        <Typography.Text>姓名 *</Typography.Text>
        <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="真实姓名（≤50 字）" data-testid="create-user-name" />
        {/* 多音字读音候选（2026-12-24）：姓名含多音字才出行，每字一个下拉默认姓氏读音；
            管理员只选不改，选定即按所选拼回工号（手改过工号则不联动） */}
        {hasMultiReading(readingChars) ? (
          <ReadingPicker chars={readingChars} choices={readings} onChange={setReadings} />
        ) : null}
        <Flex align="center" gap={8}>
          <Typography.Text>工号 *（登录账号）</Typography.Text>
          <AntdButton type="text" size="small" onClick={regenerate} title="按姓名重新生成拼音建议">
            <RefreshCw size={11} /> 重新生成
          </AntdButton>
        </Flex>
        <Input
          value={empno}
          onChange={(e) => {
            setEmpno(e.target.value);
            setEmpnoDirty(true);
          }}
          placeholder="留空=按姓名全拼自动生成"
          data-testid="create-user-empno"
        />
        <Typography.Text type="secondary">建议值=姓名全拼，重名自动补零递增（zhangsan02）；多音字/生僻字可手改</Typography.Text>
        <Typography.Text>邮箱（前缀@统一后缀）</Typography.Text>
        <Input
          value={emailPrefix}
          onChange={(e) => {
            setEmailPrefix(e.target.value);
            setEmailDirty(true);
          }}
          addonAfter={`@${mailDomain || '…'}`}
          placeholder="默认=工号，留空=不设邮箱"
          data-testid="create-user-email"
        />
        <Typography.Text>所属组织</Typography.Text>
        <Select
          value={dept}
          onChange={setDept}
          data-testid="create-user-dept"
          options={[
            { value: '', label: '不挂部门' },
            ...flat.map((d) => ({ value: d.id, label: `${'　'.repeat(d.depth)}${d.name}` })),
          ]}
        />
        <Typography.Text>角色</Typography.Text>
        <Select
          value={roleId}
          onChange={setRoleId}
          data-testid="create-user-role"
          options={[
            { value: '0', label: '不授权（普通成员）' },
            ...roles.map((r) => ({ value: r.id, label: `${r.name}${r.is_builtin ? '（内置）' : ''}` })),
          ]}
        />
        <Typography.Text type="secondary">初始口令 = 工号 +“!BBC”，首次登录强制修改</Typography.Text>
        {err ? <Alert type="error" showIcon message={err} /> : null}
      </Space>
    </Modal>
  );
}

/* ── 新建组织弹窗（2026-11-18：原树内内联输入退役，统一弹窗） ── */

function CreateDeptModal({
  open,
  parentId,
  tree,
  onClose,
  onCreated,
}: {
  open: boolean;
  /** 触发节点（'' = 作为根部门） */
  parentId: string;
  tree: DeptNode[];
  onClose: () => void;
  onCreated: (node: DeptNode) => void;
}) {
  const [name, setName] = useState('');
  const [parent, setParent] = useState(parentId);
  const [submitting, setSubmitting] = useState(false);
  const [err, setErr] = useState('');

  const flat = useMemo(() => flattenTree(tree), [tree]);

  useEffect(() => {
    if (!open) return;
    setParent(parentId);
    setName('');
    setErr('');
  }, [open, parentId]);

  const submit = async () => {
    setErr('');
    setSubmitting(true);
    try {
      const node = await createDept(parent, name.trim());
      onCreated(node);
      setName('');
    } catch (e) {
      setErr(errText(e, '创建失败，请稍后重试'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Modal
      open={open}
      title="新建组织"
      onCancel={onClose}
      destroyOnClose
      data-testid="create-dept-modal"
      footer={[
        <Button key="cancel" variant="secondary" onClick={onClose}>
          取消
        </Button>,
        <Button key="ok" loading={submitting} disabled={!name.trim()} onClick={() => void submit()} data-testid="create-dept-submit">
          创建
        </Button>,
      ]}
    >
      <Space direction="vertical" size={4} style={{ width: '100%', marginTop: 8 }}>
        <Typography.Text>组织名称 *</Typography.Text>
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="部门名（≤50 字）"
          onPressEnter={() => name.trim() && void submit()}
          data-testid="create-dept-name"
        />
        <Typography.Text>上级组织</Typography.Text>
        <Select
          value={parent}
          onChange={setParent}
          data-testid="create-dept-parent"
          options={[
            { value: '', label: '作为根部门（不挂上级）' },
            ...flat.map((d) => ({ value: d.id, label: `${'　'.repeat(d.depth)}${d.name}` })),
          ]}
        />
        <Typography.Text type="secondary">有子部门或挂人时不可删除；名称支持双击树节点改名</Typography.Text>
        {err ? <Alert type="error" showIcon message={err} /> : null}
      </Space>
    </Modal>
  );
}

/* ── 改名弹窗（2026-12-02）：只改姓名，工号/邮箱按注册同款规则自动重置——
   修复注册时未用中文名导致工号/邮箱前缀不规范的用户 ── */

function RenameUserModal({
  open,
  user,
  onClose,
  onRenamed,
}: {
  open: boolean;
  user: AdminUser | null;
  onClose: () => void;
  onRenamed: (u: AdminUser) => void;
}) {
  const [name, setName] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [err, setErr] = useState('');
  // 新工号预览 + 多音字读音候选（2026-12-24）：姓名变化防抖取「将重置为」的工号，
  // 管理员在候选里选定读音即按所选拼回；保存时 readings 一并回传服务端
  const [readings, setReadings] = useState<number[] | null>(null);
  const [preview, setPreview] = useState<{ empno: string; chars?: CharReading[] } | null>(null);
  // 统一邮箱后缀（单建弹窗同源）：新邮箱前端拼 = 新工号@后缀，不另拉服务端
  const mailDomain = useMailDomain();
  useEffect(() => {
    setReadings(null);
  }, [name]);
  useEffect(() => {
    if (!open) return;
    const trimmed = name.trim();
    if (!trimmed) {
      setPreview(null);
      return;
    }
    let alive = true;
    const timer = setTimeout(() => {
      // exclude=本人 uid：查重排除本人旧工号——同名改名（pengzuyu→彭祖宇基名同串）
      // 预览即保号值，与服务端 RenameUser 落库一致（2026-12-24 用户报修）
      suggestEmpno(trimmed, readings ?? undefined, user?.id)
        .then((r) => alive && setPreview(r))
        .catch(() => alive && setPreview(null));
    }, 300);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [open, name, readings, user?.id]);

  useEffect(() => {
    if (!open) return;
    setName(user?.display_name ?? '');
    setErr('');
  }, [open, user]);

  const submit = async () => {
    if (!user) return;
    setErr('');
    setSubmitting(true);
    try {
      const u = await renameUser(user.id, name.trim(), readings ?? undefined);
      onRenamed(u);
    } catch (e) {
      setErr(errText(e, '改名失败，请稍后重试'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <Modal
      open={open}
      title="改名（自动重置工号/邮箱）"
      onCancel={onClose}
      destroyOnClose
      data-testid="rename-user-modal"
      footer={[
        <Button key="cancel" variant="secondary" onClick={onClose}>
          取消
        </Button>,
        <Button
          key="ok"
          loading={submitting}
          disabled={!name.trim() || name.trim() === (user?.display_name ?? '')}
          onClick={() => void submit()}
          data-testid="rename-user-submit"
        >
          保存
        </Button>,
      ]}
    >
      <Space direction="vertical" size={4} style={{ width: '100%', marginTop: 8 }}>
        <Typography.Text>姓名 *</Typography.Text>
        <Input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder="真实姓名（≤50 字）"
          onPressEnter={() => name.trim() && void submit()}
          data-testid="rename-user-name"
        />
        {/* 多音字读音候选（2026-12-24）：姓名含多音字才出行，每字一个下拉默认姓氏读音；
            管理员只选不改，选定即按所选拼回新工号 */}
        {hasMultiReading(preview?.chars) ? (
          <ReadingPicker chars={preview?.chars} choices={readings} onChange={setReadings} />
        ) : null}
        {/* 新工号/邮箱只读预览（与注册页同款）：工号随姓名+读音联动（服务端查重递增、
            本人旧工号不阻塞候选），邮箱=工号@统一后缀前端拼 */}
        <Typography.Text>新工号（登录账号，自动重置）</Typography.Text>
        <Input
          value={preview?.empno ?? ''}
          placeholder="输入姓名后自动生成"
          disabled
          data-testid="rename-user-empno-preview"
        />
        <Typography.Text>新邮箱（自动重置）</Typography.Text>
        <Input
          value={preview?.empno && mailDomain ? `${preview.empno}@${mailDomain}` : ''}
          placeholder="输入姓名后自动生成"
          disabled
          data-testid="rename-user-email-preview"
        />
        <Typography.Text type="secondary">
          工号=姓名全拼（重名两位补零递增）、邮箱=工号@统一后缀。工号即登录账号——改后需用新工号登录
          （已登录会话不受影响），旧工号将释放。
        </Typography.Text>
        {err ? <Alert type="error" showIcon message={err} /> : null}
      </Space>
    </Modal>
  );
}

/* ── 角色权限只读抽屉（用户表角色 Tag 点击；全量字典勾选态只读，编辑走角色管理页） ── */

function RolePermDrawer({ role, onClose }: { role: { id: string; name: string } | null; onClose: () => void }) {
  const [detail, setDetail] = useState<AdminRole | null>(null);
  const [permDoc, setPermDoc] = useState<PermPointsDoc | null>(null);
  const [err, setErr] = useState('');

  useEffect(() => {
    if (!role) return;
    setDetail(null);
    setPermDoc(null);
    setErr('');
    let alive = true;
    void Promise.all([
      fetchRoles()
        .then((rs) => rs.find((r) => r.id === role.id) ?? null)
        .catch(() => null),
      fetchPermPoints().catch(() => null),
    ]).then(([d, doc]) => {
      if (!alive) return;
      if (!d) setErr('角色信息加载失败——请稍后重试');
      if (!doc) setErr('权限点字典加载失败——请稍后重试');
      setDetail(d);
      setPermDoc(doc);
    });
    return () => {
      alive = false;
    };
  }, [role]);

  const owned = useMemo(() => new Set(detail?.permissions ?? []), [detail]);

  return (
    <Drawer
      open={!!role}
      title={role ? `${role.name} · 权限（只读）` : ''}
      placement="right"
      width={480}
      onClose={onClose}
      destroyOnClose
      data-testid="role-perm-drawer"
      footer={
        <Button variant="secondary" onClick={onClose} style={{ width: '100%' }}>
          关闭
        </Button>
      }
    >
      {detail ? (
        <Space direction="vertical" size={8} style={{ width: '100%' }}>
          <Typography.Text type="secondary">
            {detail.description || '（无描述）'}
            {detail.is_builtin ? ' · 内置角色' : ''}
          </Typography.Text>
          <Typography.Text type="secondary">
            已授权 {owned.size} / {permDoc?.total ?? '…'} 项权限点——只读视图，调整请前往「角色权限」页编辑
          </Typography.Text>
          {permDoc?.groups.map((g) => (
            <div key={g.domain}>
              <Typography.Text type="secondary">
                {g.label}（{g.points.length} 项）
              </Typography.Text>
              <div>
                {g.points.map((p) => (
                  <Checkbox key={p.code} checked={owned.has(p.code)} disabled>
                    <Typography.Text code>{p.code}</Typography.Text>{' '}
                    <Typography.Text type="secondary">{p.desc}</Typography.Text>
                  </Checkbox>
                ))}
              </div>
            </div>
          ))}
        </Space>
      ) : err ? (
        <Alert type="error" showIcon message={err} />
      ) : (
        <Typography.Text type="secondary">加载中…</Typography.Text>
      )}
    </Drawer>
  );
}

/* ── 主页面 ── */

/** 右栏选择：全公司 / 组织 / 单个用户（选中用户=详情+操作面板，选中组织=成员列表） */
type DirSel = { kind: 'all' } | { kind: 'dept'; id: string } | { kind: 'user'; uid: string; seed?: AdminUser };

/** 部门成员行 → AdminUser 形态（改名/详情等弹窗与面板共用；只带已字段） */
function adminFromMember(m: DeptMemberRow): AdminUser {
  return {
    id: m.user_id,
    employee_no: m.employee_no || m.user_id,
    display_name: m.name || m.user_id,
    email: m.email,
    status: m.status === 2 ? 2 : m.status === 3 ? 3 : 1,
    scopes: [],
  };
}

export function OrgDirectoryPage() {
  const { token } = theme.useToken();
  // 表面分层（2026-12-02）：部门树栏属「框架」层，比内容区浅一档
  const surface = useSurface();
  const queryClient = useQueryClient();
  // 左栏树
  const [tree, setTree] = useState<DeptNode[] | null>(null);
  const [treeError, setTreeError] = useState('');
  // 展开集（受控：树与用户两批数据先后回来，后出现的部门/用户叶子也能显形）
  const [expanded, setExpanded] = useState<Set<string>>(new Set(['all']));
  const seenDeptsRef = useRef<Set<string>>(new Set());
  // 当前选中（全公司 / 组织 / 用户）
  const [sel, setSel] = useState<DirSel>({ kind: 'all' });
  const selDept = sel.kind === 'dept' ? sel.id : '';
  // 左栏可拖宽 + 拖过头折叠（220~480；裸容器无头部按钮约束）
  const split = useCollapsibleSplit('org-tree', 300, 220, 480);
  // 树内联编辑态：renaming=节点 id（双击改名）
  const [renaming, setRenaming] = useState<string | null>(null);
  const [renameName, setRenameName] = useState('');
  // 树行 hover 键（行内操作钮仅 hover/选中时出，不再每行常驻三个小图标）
  const [hoverKey, setHoverKey] = useState<string | null>(null);
  // 弹窗：新建用户 / 新建组织
  const [modalOpen, setModalOpen] = useState(false);
  const [modalDept, setModalDept] = useState('');
  const [deptModalOpen, setDeptModalOpen] = useState(false);
  const [deptModalParent, setDeptModalParent] = useState('');
  // 弹窗：批量导入（2026-11-18 收编；默认挂当前选中部门）
  const [importOpen, setImportOpen] = useState(false);
  const [importDept, setImportDept] = useState('');
  // 弹窗：改名重置登录账号（全公司表/部门成员表/用户详情共用）
  const [renameTarget, setRenameTarget] = useState<AdminUser | null>(null);
  // 弹窗：添加成员到当前组织（替代原「输入用户 ID 回车」）
  const [addMemberOpen, setAddMemberOpen] = useState(false);
  // 角色权限只读抽屉（角色 Tag 点击打开）
  const [permRole, setPermRole] = useState<{ id: string; name: string } | null>(null);
  // 右栏（全公司=用户列表）
  const [keywordInput, setKeywordInput] = useState('');
  const [keyword, setKeyword] = useState('');
  const [status, setStatus] = useState<number>(0);
  // 右栏（部门=成员表）
  const [members, setMembers] = useState<DeptMemberRow[] | null>(null);
  // 换部门进行中的用户 uid（拖拽/详情下拉共用防连点；ref 做同步守卫，state 只驱动 UI 加载态）
  const [moveUid, setMoveUid] = useState<string | null>(null);
  const moveUidRef = useRef<string | null>(null);

  const query = useUsers(keyword, status);
  const statusMutation = useUserStatus();
  const deleteMutation = useUserDelete();
  const restoreMutation = useUserRestore();
  const items: AdminUser[] = query.data?.pages.flatMap((p) => p.items) ?? [];
  const lastPage = query.data?.pages[query.data.pages.length - 1];

  /** 树内用户叶子数据源：共用通讯录 ['org','users','all'] 缓存（通讯录已拉过则挂载零请求）；
   * 用户/挂靠/换部门变更后 invalidate 同键两页同步 */
  const usersQuery = useQuery({ queryKey: ['org', 'users', 'all'], queryFn: fetchAllDirectoryUsers });
  const users = usersQuery.data;
  const refreshDirectory = useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ['org', 'users', 'all'] });
  }, [queryClient]);
  /** deptId → 直接挂靠用户 + uid → 用户；未挂主部门（或指向已删部门——数据漂移防御）→ ungrouped 挂根下（通讯录同款口径） */
  const { deptUsers, ungrouped, userById } = useMemo(() => {
    const deptUsers = new Map<string, DirectoryUser[]>();
    const ungrouped: DirectoryUser[] = [];
    const userById = new Map<string, DirectoryUser>();
    const deptIds = new Set(flattenTree(tree ?? []).map((d) => d.id));
    for (const u of users ?? []) {
      userById.set(u.uid, u);
      if (u.dept_id && deptIds.has(u.dept_id)) {
        const list = deptUsers.get(u.dept_id);
        if (list) list.push(u);
        else deptUsers.set(u.dept_id, [u]);
      } else {
        ungrouped.push(u);
      }
    }
    return { deptUsers, ungrouped, userById };
  }, [users, tree]);
  const flat = useMemo(() => flattenTree(tree ?? []), [tree]);
  /** deptId → 子树用户总数（含递归子部门；部门行尾计数，通讯录 calc 同款） */
  const countOf = useMemo(() => {
    const childOf = new Map<string, string[]>();
    const walk = (nodes: DeptNode[], parent?: string) => {
      for (const n of nodes) {
        if (parent) childOf.set(parent, [...(childOf.get(parent) ?? []), n.id]);
        walk(n.children ?? [], n.id);
      }
    };
    walk(tree ?? []);
    const cache = new Map<string, number>();
    const calc = (id: string): number => {
      const hit = cache.get(id);
      if (hit !== undefined) return hit;
      const n = (deptUsers.get(id)?.length ?? 0) + (childOf.get(id) ?? []).reduce((sum, cid) => sum + calc(cid), 0);
      cache.set(id, n);
      return n;
    };
    return calc;
  }, [tree, deptUsers]);

  const reloadTree = useCallback(async () => {
    try {
      setTree(await fetchDeptTree());
      setTreeError('');
    } catch {
      setTreeError('组织树加载失败');
    }
  }, []);

  useEffect(() => {
    void reloadTree();
  }, [reloadTree]);

  // 树数据到达：新出现的部门统一展开（首载=全展开；新建部门也展开；用户手折叠的保持折叠）
  useEffect(() => {
    if (!tree) return;
    const fresh = flattenTree(tree)
      .map((d) => d.id)
      .filter((id) => !seenDeptsRef.current.has(id));
    if (fresh.length === 0) return;
    fresh.forEach((id) => seenDeptsRef.current.add(id));
    setExpanded((prev) => new Set([...prev, 'all', ...fresh]));
  }, [tree]);

  const reloadMembers = useCallback(async (deptId: string) => {
    try {
      setMembers(await fetchDeptMembers(deptId));
    } catch {
      setMembers([]);
    }
  }, []);

  // 切到组织：拉成员表；切走：清成员表
  useEffect(() => {
    if (!selDept) {
      setMembers(null);
      return;
    }
    setMembers(null);
    void reloadMembers(selDept);
  }, [selDept, reloadMembers]);

  const ok = useCallback((text: string) => {
    void message.success(text);
  }, []);
  const fail = useCallback((text: string) => {
    void message.error(text);
  }, []);

  const renameNode = async (id: string, newName: string) => {
    try {
      await renameDept(id, newName);
      await reloadTree();
    } catch (e) {
      fail(errText(e, '改名失败'));
    }
  };

  const deleteNode = (id: string, deptName: string) => {
    Modal.confirm({
      title: `删除部门「${deptName}」？`,
      content: '有子部门或挂人时服务端拒绝',
      okText: '删除',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: async () => {
        try {
          await deleteDept(id);
          if (sel.kind === 'dept' && sel.id === id) setSel({ kind: 'all' });
          await reloadTree();
        } catch (e) {
          fail(errText(e, '删除失败（有子部门或挂人）'));
        }
      },
    });
  };

  const openCreate = (deptId: string) => {
    setModalDept(deptId);
    setModalOpen(true);
  };

  const openDeptModal = (parentId: string) => {
    setDeptModalParent(parentId);
    setDeptModalOpen(true);
  };

  const onDeptCreated = (node: DeptNode) => {
    setDeptModalOpen(false);
    ok(`已创建组织「${node.name}」`);
    setSel({ kind: 'dept', id: node.id });
    void reloadTree();
  };

  const onCreated = (u: AdminUser) => {
    setModalOpen(false);
    ok(`已创建 ${u.display_name}（${u.employee_no}）——初始口令=工号+“!BBC”，首登强制改密`);
    void query.refetch();
    refreshDirectory(); // 树内用户叶子同步
    if (selDept) void reloadMembers(selDept);
    // 建完直接进该用户详情（接着可调组织/禁用）
    setSel({ kind: 'user', uid: u.id, seed: u });
  };

  // 改名重置登录账号回调：新工号/新邮箱要显式提示——登录账号已变更
  const onRenamed = (u: AdminUser) => {
    setRenameTarget(null);
    ok(`已改名 ${u.display_name}：新工号 ${u.employee_no} / 新邮箱 ${u.email || '—'}——下次登录请用新工号（已记审计）`);
    void query.refetch();
    refreshDirectory(); // 树内用户叶子姓名同步
    if (selDept) void reloadMembers(selDept);
    void queryClient.invalidateQueries({ queryKey: ['admin', 'user-detail'] });
  };

  // 批量导入提交回调（结果明细由弹窗自展示；此处刷新列表+汇总提示）
  const onImported = (r: ImportResult) => {
    ok(`批量导入完成：成功 ${r.created} · 失败 ${r.failed}——工号与邮箱已按规范生成，初始口令=工号+“!BBC”`);
    void query.refetch();
    refreshDirectory();
    if (selDept) void reloadMembers(selDept);
  };

  /** 禁用/启用（全公司表、部门成员表、用户详情共用） */
  const toggle = (userId: string, uname: string, currentStatus: number) => {
    statusMutation.mutate(
      { userId, action: currentStatus === 1 ? 'disable' : 'enable' },
      {
        onSuccess: (_d, vars) => {
          ok(vars.action === 'disable' ? `已禁用 ${uname}：全端下线并吊销刷新令牌（已记审计）` : `已启用 ${uname}（已记审计）`);
          if (selDept) void reloadMembers(selDept);
          refreshDirectory(); // 通讯录只含启用中账号：禁用后叶子从树里退场、启用后回来
          void queryClient.invalidateQueries({ queryKey: ['admin', 'user-detail'] });
        },
        onError: (err) => fail(errText(err, '操作失败，请稍后再试')),
      },
    );
  };

  /** 删除用户终态（2026-12-19：不可逆——确认弹框列后果+原因选填；2009 群清单就地展示） */
  const removeUser = (u: AdminUser) => {
    let reason = '';
    Modal.confirm({
      title: `删除用户「${u.display_name}（${u.employee_no}）」？`,
      width: 480,
      okText: '删除（不可逆）',
      okButtonProps: { danger: true },
      cancelText: '取消',
      content: (
        <Space direction="vertical" size={8} style={{ marginTop: 8 }} data-testid="user-delete-confirm">
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            终态操作：全端下线、全部令牌吊销、自动退出所有群、凭证与手机号擦除；工号释放可被新账号复用；聊天历史保留、他人看到「已注销」标识。禁用满
            7 天方可删除；删除后可在本页「恢复」回禁用态（口令需重置）。
          </Typography.Text>
          <Input.TextArea
            placeholder="删除原因（选填，记入审计）"
            rows={2}
            onChange={(e) => {
              reason = e.target.value;
            }}
          />
        </Space>
      ),
      onOk: async () => {
        try {
          await deleteMutation.mutateAsync({ userId: u.id, reason: reason.trim() || undefined });
          ok(`已删除 ${u.display_name}：全端下线并退群（已记审计 user.delete）`);
          if (selDept) void reloadMembers(selDept);
          refreshDirectory();
          void queryClient.invalidateQueries({ queryKey: ['admin', 'user-detail'] });
        } catch (e) {
          // 2009 前置不满足：details.owned_convs 群清单展开成可行动文案
          if (e instanceof ApiError && e.code === 2009 && e.details) {
            const convs = (e.details as { owned_convs?: string[] }).owned_convs;
            if (Array.isArray(convs) && convs.length > 0) {
              fail(`删除失败：${u.display_name} 仍为 ${convs.length} 个群的群主——请先转让或解散：${convs.join('、')}`);
              return;
            }
          }
          fail(errText(e, '删除失败'));
        }
      },
    });
  };

  /** 恢复已删除用户（回禁用态；工号被复用时服务端 400 带可行动文案） */
  const restore = (u: AdminUser) => {
    Modal.confirm({
      title: `恢复「${u.display_name}（${u.employee_no}）」？`,
      okText: '恢复',
      cancelText: '取消',
      content: (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          恢复到禁用态（登录口令已随删除擦除，须先重置口令才能登录）；工号若已被新账号占用将无法恢复。
        </Typography.Text>
      ),
      onOk: async () => {
        try {
          await restoreMutation.mutateAsync(u.id);
          ok(`已恢复 ${u.display_name} 到禁用态——重置口令并启用后可重新登录（已记审计 user.restore）`);
          if (selDept) void reloadMembers(selDept);
          refreshDirectory();
          void queryClient.invalidateQueries({ queryKey: ['admin', 'user-detail'] });
        } catch (e) {
          fail(errText(e, '恢复失败'));
        }
      },
    });
  };

  /** 删除按钮可用性：禁用满 7 天（disabled_at 由服务端透出；缺省不可删） */
  const HOLD_DAYS = 7;
  const deleteReady = (u: AdminUser): { ok: boolean; tip: string } => {
    if (u.status !== 2 || !u.disabled_at) return { ok: false, tip: '须先禁用' };
    const held = Date.now() - new Date(u.disabled_at).getTime();
    if (held < HOLD_DAYS * 24 * 3600 * 1000) {
      const left = Math.ceil(HOLD_DAYS - held / (24 * 3600 * 1000));
      return { ok: false, tip: `禁用满 ${HOLD_DAYS} 天方可删除（还需 ${left} 天）` };
    }
    return { ok: true, tip: '删除（不可逆终态）' };
  };

  /** 换部门（拖拽 / 用户详情下拉共用；targetDeptId='' 移出全部组织）：先乐观改通讯录缓存
   *  让树立刻动，再 invalidate 走服务端真值（服务端单事务：旧主部门移出、目标主部门、
   *  次部门保留；失败时重拉回真值） */
  const moveUser = async (u: { uid: string; display_name: string }, targetDeptId: string) => {
    if (moveUidRef.current) return;
    // 当前主部门直接读查询缓存（乐观写后即最新；不依赖渲染闭包快照）
    const curDept = queryClient.getQueryData<DirectoryUser[]>(['org', 'users', 'all'])?.find((x) => x.uid === u.uid)?.dept_id ?? '';
    if (curDept === targetDeptId) return; // 原位不提交
    moveUidRef.current = u.uid;
    setMoveUid(u.uid);
    queryClient.setQueryData<DirectoryUser[]>(['org', 'users', 'all'], (old) =>
      old?.map((x) => (x.uid === u.uid ? { ...x, dept_id: targetDeptId, org_path: targetDeptId ? x.org_path : '' } : x)),
    );
    try {
      await moveUserDept(u.uid, targetDeptId || null);
      const deptName = targetDeptId ? flat.find((d) => d.id === targetDeptId)?.name ?? '目标组织' : '未分组（移出组织）';
      ok(`已把 ${u.display_name} 调到「${deptName}」`);
    } catch (e) {
      fail(errText(e, '调整所属组织失败'));
    } finally {
      moveUidRef.current = null;
      setMoveUid(null);
      refreshDirectory();
      if (selDept) void reloadMembers(selDept);
      void queryClient.invalidateQueries({ queryKey: ['admin', 'user-detail'] });
    }
  };

  const detachMember = (deptId: string, userId: string, uname: string) => {
    if (!deptId) return;
    Modal.confirm({
      title: `将 ${uname || userId} 移出该组织？`,
      content: '移出主部门后，若其还挂有其他组织则按最小部门递补为主部门；都不挂=未分组',
      okText: '移出',
      okButtonProps: { danger: true },
      cancelText: '取消',
      onOk: async () => {
        try {
          await detachDeptMember(deptId, userId);
          ok(`已将 ${uname || userId} 移出该组织`);
          refreshDirectory();
          await reloadMembers(deptId);
        } catch (e) {
          fail(errText(e, '移出失败'));
        }
      },
    });
  };

  const onMemberAdded = (u: AdminUser) => {
    setAddMemberOpen(false);
    ok(`已把 ${u.display_name} 添加到该组织`);
    refreshDirectory();
    if (selDept) void reloadMembers(selDept);
  };

  /* ── 拖拽调整所属组织：指针事件而非 HTML5 DnD（Tauri 窗口缺省 dragDropEnabled=true
     会吞掉 dragover/drop——同 AgentSessionList 项目行拖动注释）。pointerdown 在用户
     叶子上按下、位移超 4px 才进拖动态（点击不误触=选人）；move 时按树行命中
     [data-org-drop]（部门 id；'all'=全公司=移出组织）；贴边自动滚动 ── */
  const treeScrollRef = useRef<HTMLDivElement | null>(null);
  const ghostRef = useRef<HTMLDivElement | null>(null);
  const dragRef = useRef<{
    u: DirectoryUser;
    startX: number;
    startY: number;
    lastX: number;
    lastY: number;
    active: boolean;
    pointerId: number;
    over: string | null;
  } | null>(null);
  const [dragging, setDragging] = useState<{ uid: string; name: string; empno: string; over: string | null } | null>(null);
  const suppressClickRef = useRef(false);

  const onUserPointerDown = (u: DirectoryUser) => (e: React.PointerEvent) => {
    suppressClickRef.current = false; // 新的按下作废上一次拖拽后的 click 抑制（防定时器延迟吞掉后续点击）
    if (e.button !== 0 || moveUidRef.current) return;
    // 捕获指针：移出组织树（如经过右侧内容区）仍能收到 move/up；合成事件（走查夹具）无活跃指针会抛，忽略
    try {
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    } catch {
      /* 非真实指针 */
    }
    dragRef.current = {
      u,
      startX: e.clientX,
      startY: e.clientY,
      lastX: e.clientX,
      lastY: e.clientY,
      active: false,
      pointerId: e.pointerId,
      over: null,
    };
  };

  const onTreePointerMove = (e: React.PointerEvent) => {
    const d = dragRef.current;
    if (!d || d.pointerId !== e.pointerId) return;
    d.lastX = e.clientX;
    d.lastY = e.clientY;
    if (!d.active) {
      if (Math.abs(e.clientX - d.startX) < 4 && Math.abs(e.clientY - d.startY) < 4) return; // 位移阈值
      d.active = true;
      setDragging({ uid: d.u.uid, name: d.u.display_name, empno: d.u.employee_no, over: null });
    }
    // 幽灵跟手：直写 transform（不 setState，避免每次 move 重渲整棵树）
    if (ghostRef.current) ghostRef.current.style.transform = `translate(${e.clientX + 12}px, ${e.clientY + 12}px)`;
    // 贴组织树上下边缘自动滚动（目标部门常在视口外）
    const el = treeScrollRef.current;
    if (el) {
      const r = el.getBoundingClientRect();
      const edge = 28;
      if (e.clientY < r.top + edge) el.scrollTop -= Math.ceil(((r.top + edge - e.clientY) / edge) * 12);
      else if (e.clientY > r.bottom - edge) el.scrollTop += Math.ceil(((e.clientY - (r.bottom - edge)) / edge) * 12);
    }
    // 落点：整行有效（data-org-drop 挂在行内容上；从命中元素往上找树行）
    const hit = (document.elementsFromPoint(e.clientX, e.clientY) as Element[]).find((x) => x.closest('.ant-tree-treenode'));
    const rowEl = hit?.closest('.ant-tree-treenode') ?? null;
    const drop = rowEl?.querySelector('[data-org-drop]') as HTMLElement | null;
    const over = drop?.dataset.orgDrop ?? null;
    if (over !== d.over) {
      d.over = over;
      setDragging((prev) => (prev ? { ...prev, over } : prev));
    }
  };

  const onTreePointerUp = (e: React.PointerEvent) => {
    const d = dragRef.current;
    dragRef.current = null;
    if (!d || d.pointerId !== e.pointerId) return;
    if (!d.active) return; // 未超阈值=点击（交给 Tree onSelect 选人）
    setDragging(null);
    // 拖动结束后浏览器可能补发一次 click（落在树行上会误选节点）：吃掉这一次
    suppressClickRef.current = true;
    window.setTimeout(() => {
      suppressClickRef.current = false;
    }, 80);
    if (!d.over) return;
    const target = d.over === 'all' ? '' : d.over;
    void moveUser(d.u, target);
  };

  const onTreePointerCancel = () => {
    dragRef.current = null;
    setDragging(null);
  };

  const onTreeClickCapture = (e: React.MouseEvent) => {
    if (suppressClickRef.current) {
      suppressClickRef.current = false;
      e.stopPropagation();
      e.preventDefault();
    }
  };

  const treeData: DataNode[] = useMemo(
    () => [
      {
        key: 'all',
        title: '全公司',
        children: [
          ...(tree ? toTreeData(tree, deptUsers) : []),
          // 未挂主部门用户直接挂「全公司」根下（叶子）
          ...ungrouped.map((u) => ({ key: userNodeKey(u.uid), title: u.display_name, isLeaf: true })),
        ],
      },
    ],
    [tree, deptUsers, ungrouped],
  );

  /** 拖拽落点高亮（部门行/全公司根可落） */
  const dropHighlight = (key: string): CSSProperties => {
    if (!dragging || dragging.over !== key) return {};
    return {
      background: token.colorPrimaryBg,
      boxShadow: `inset 0 0 0 1px ${token.colorPrimary}`,
      borderRadius: token.borderRadiusSM,
    };
  };

  /** titleRender：根=全公司（人数）+ 拖入=移出组织提示；部门=名称（双击改名）+子树人数
   *  +行内操作钮（hover/选中才出）；用户叶子=可点选（进右栏详情）、可拖到组织（改所属组织） */
  const titleRender = (node: DataNode) => {
    const key = String(node.key);
    const name = node.title as string;
    if (key.startsWith('u-')) {
      const uid = key.slice(2);
      const u = userById.get(uid);
      if (!u) return <span>{name}</span>;
      return (
        <span
          data-testid="dir-node-user"
          data-org-user={uid}
          title={`${u.display_name}（${u.employee_no}）· 按住拖到组织上可调整所属组织`}
          onPointerDown={onUserPointerDown(u)}
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 4,
            minWidth: 0,
            maxWidth: '100%',
            cursor: 'grab',
            userSelect: 'none',
            opacity: dragging?.uid === uid ? 0.4 : 1,
          }}
        >
          <UserRound size={13} style={{ flex: 'none' }} />
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{u.display_name}</span>
          <Typography.Text type="secondary" style={{ fontSize: 11, flex: 'none' }}>
            {u.employee_no}
          </Typography.Text>
        </span>
      );
    }
    const active = hoverKey === key || (sel.kind === 'dept' && sel.id === key) || (key === 'all' && sel.kind === 'all');
    const opsOn = active && !dragging;
    const rowStyle: CSSProperties = {
      display: 'inline-flex',
      alignItems: 'center',
      gap: 4,
      minWidth: 0,
      paddingInline: 2,
      ...dropHighlight(key),
    };
    if (key === 'all') {
      return (
        <div
          data-testid="dir-node-all"
          data-org-drop="all"
          onMouseEnter={() => setHoverKey(key)}
          onMouseLeave={() => setHoverKey((k) => (k === key ? null : k))}
          style={rowStyle}
        >
          <Building2 size={14} style={{ flex: 'none' }} />
          <span>全公司</span>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {users ? users.length : '…'}
          </Typography.Text>
          {dragging ? (
            <Tag color="orange" style={{ marginInlineEnd: 0 }}>
              松开=移出组织
            </Tag>
          ) : null}
          {opsOn ? (
            <>
              <AntdButton
                type="text"
                size="small"
                title="新建用户（不挂部门）"
                icon={<UserPlus size={12} />}
                onClick={(e) => {
                  e.stopPropagation();
                  openCreate('');
                }}
              />
              <AntdButton
                type="text"
                size="small"
                title="新建根组织"
                icon={<FolderPlus size={12} />}
                onClick={(e) => {
                  e.stopPropagation();
                  openDeptModal('');
                }}
              />
            </>
          ) : null}
        </div>
      );
    }
    if (renaming === key) {
      return (
        <Space size={4} onClick={(e) => e.stopPropagation()}>
          <Input
            size="small"
            style={{ width: 140 }}
            value={renameName}
            autoFocus
            onChange={(e) => setRenameName(e.target.value)}
            onPressEnter={() => {
              if (renameName.trim()) {
                void renameNode(key, renameName.trim());
                setRenaming(null);
              }
            }}
            onKeyDown={(e) => e.key === 'Escape' && setRenaming(null)}
          />
          <AntdButton
            size="small"
            type="primary"
            disabled={!renameName.trim()}
            onClick={() => {
              void renameNode(key, renameName.trim());
              setRenaming(null);
            }}
          >
            保存
          </AntdButton>
        </Space>
      );
    }
    return (
      <div
        data-org-drop={key}
        onMouseEnter={() => setHoverKey(key)}
        onMouseLeave={() => setHoverKey((k) => (k === key ? null : k))}
        style={rowStyle}
      >
        <FolderTree size={13} style={{ flex: 'none' }} />
        <span
          title="双击改名"
          onDoubleClick={() => {
            setRenaming(key);
            setRenameName(name);
          }}
          style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
        >
          {name}
        </span>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {countOf(key)}
        </Typography.Text>
        {opsOn ? (
          <>
            <AntdButton
              type="text"
              size="small"
              title="在此组织下新增用户"
              icon={<UserPlus size={12} />}
              onClick={(e) => {
                e.stopPropagation();
                openCreate(key);
              }}
            />
            <AntdButton
              type="text"
              size="small"
              title="新增子部门（弹窗）"
              icon={<FolderPlus size={12} />}
              onClick={(e) => {
                e.stopPropagation();
                openDeptModal(key);
              }}
            />
            <AntdButton
              type="text"
              size="small"
              danger
              title="删除（有子/挂人拒）"
              icon={<Trash2 size={12} />}
              onClick={(e) => {
                e.stopPropagation();
                deleteNode(key, name);
              }}
            />
          </>
        ) : null}
      </div>
    );
  };

  const userColumns: ColumnsType<AdminUser> = [
    { title: '工号', dataIndex: 'employee_no', width: 110, render: (v: string) => <Typography.Text code>{v}</Typography.Text> },
    {
      title: '姓名',
      dataIndex: 'display_name',
      width: 120,
      render: (v: string, u) => (
        <Typography.Link onClick={() => setSel({ kind: 'user', uid: u.id, seed: u })} data-testid="user-row-name">
          {v}
        </Typography.Link>
      ),
    },
    { title: '邮箱', dataIndex: 'email', render: (v: string) => (v ? <Typography.Text code>{v}</Typography.Text> : '—') },
    {
      // 角色列（2026-11-18：权限点直显改角色 Tag；点击开右抽屉只读看该角色权限集）
      title: '角色',
      key: 'roles',
      render: (_, u) => {
        const roles = u.roles ?? [];
        if (roles.length === 0) return '—';
        return (
          <Space size={4} wrap>
            {roles.map((r) => (
              <Tag
                key={r.role_id}
                color="geekblue"
                style={{ cursor: 'pointer', marginInlineEnd: 0 }}
                onClick={() => setPermRole({ id: r.role_id, name: r.role_name })}
                data-testid="user-role-tag"
              >
                {r.role_name}
              </Tag>
            ))}
          </Space>
        );
      },
    },
    {
      title: '状态',
      dataIndex: 'status',
      width: 80,
      render: (v: number) => (v === 3 ? <Tag data-testid="user-status-deleted">已注销</Tag> : <Tag color={v === 1 ? 'green' : 'red'}>{v === 1 ? '启用' : '禁用'}</Tag>),
    },
    {
      title: '操作',
      key: 'ops',
      width: 260,
      render: (_, u) => {
        // 已注销行：仅恢复（回禁用态，之后走启用链）
        if (u.status === 3) {
          return (
            <Space size={4}>
              <Button variant="secondary" size="small" icon={<RotateCcw size={12} />} onClick={() => restore(u)} data-testid="user-restore-btn">
                恢复
              </Button>
            </Space>
          );
        }
        const d = deleteReady(u);
        return (
          <Space size={4}>
            <Button variant="secondary" size="small" onClick={() => setRenameTarget(u)} data-testid="user-rename-btn">
              改名
            </Button>
            {u.status === 1 ? (
              <Button
                variant="danger"
                size="small"
                loading={statusMutation.isPending && statusMutation.variables?.userId === u.id}
                onClick={() => toggle(u.id, u.display_name, u.status)}
              >
                禁用
              </Button>
            ) : (
              <Button
                variant="secondary"
                size="small"
                loading={statusMutation.isPending && statusMutation.variables?.userId === u.id}
                onClick={() => toggle(u.id, u.display_name, u.status)}
              >
                启用
              </Button>
            )}
            <AntdButton
              type="text"
              size="small"
              danger
              title={d.tip}
              disabled={!d.ok}
              icon={<Trash2 size={12} />}
              onClick={() => removeUser(u)}
              data-testid="user-delete-btn"
            >
              删除
            </AntdButton>
          </Space>
        );
      },
    },
  ];

  const memberColumns: ColumnsType<DeptMemberRow> = [
    { title: '工号', key: 'empno', width: 110, render: (_, m) => <Typography.Text code>{m.employee_no || m.user_id}</Typography.Text> },
    {
      title: '姓名',
      key: 'name',
      width: 120,
      render: (_, m) => (
        <Typography.Link onClick={() => setSel({ kind: 'user', uid: m.user_id, seed: adminFromMember(m) })} data-testid="member-row-name">
          {m.name || m.user_id}
        </Typography.Link>
      ),
    },
    { title: '邮箱', key: 'email', render: (_, m) => (m.email ? <Typography.Text code>{m.email}</Typography.Text> : '—') },
    { title: '主部门', key: 'primary', width: 90, render: (_, m) => (m.is_primary ? <Tag color="geekblue">主部门</Tag> : <span title="兼属（次部门）">—</span>) },
    {
      title: '状态',
      dataIndex: 'status',
      width: 80,
      render: (v: number | null) => (v === 3 ? <Tag>已注销</Tag> : <Tag color={v === 1 ? 'green' : v === 2 ? 'red' : 'default'}>{v === 1 ? '启用' : v === 2 ? '禁用' : '—'}</Tag>),
    },
    {
      title: '操作',
      key: 'ops',
      width: 300,
      render: (_, m) => (
        <Space size={4}>
          <Button variant="secondary" size="small" onClick={() => setRenameTarget(adminFromMember(m))} data-testid="member-rename-btn">
            改名
          </Button>
          {m.status === 2 ? (
            <Button
              variant="secondary"
              size="small"
              loading={statusMutation.isPending && statusMutation.variables?.userId === m.user_id}
              onClick={() => toggle(m.user_id, m.name, m.status ?? 1)}
            >
              启用
            </Button>
          ) : (
            <Button
              variant="danger"
              size="small"
              loading={statusMutation.isPending && statusMutation.variables?.userId === m.user_id}
              onClick={() => toggle(m.user_id, m.name, m.status ?? 1)}
            >
              禁用
            </Button>
          )}
          <Button variant="secondary" size="small" onClick={() => detachMember(selDept, m.user_id, m.name)} data-testid="member-detach-btn">
            移出
          </Button>
        </Space>
      ),
    },
  ];

  /* ── 面包屑 + 各视图抬头信息 ── */
  const crumbs = useMemo(() => {
    const link = (label: string, target: DirSel) => (
      <a
        onClick={(e) => {
          e.preventDefault();
          setSel(target);
        }}
      >
        {label}
      </a>
    );
    const out: { key: string; title: ReactNode }[] = [];
    if (sel.kind === 'all') {
      out.push({ key: 'all', title: '全公司' });
      return out;
    }
    out.push({ key: 'all', title: link('全公司', { kind: 'all' }) });
    if (sel.kind === 'dept') {
      const chain = deptChain(tree ?? [], sel.id);
      chain.forEach((d, i) => {
        out.push({ key: d.id, title: i === chain.length - 1 ? d.name : link(d.name, { kind: 'dept', id: d.id }) });
      });
      if (chain.length === 0) out.push({ key: sel.id, title: sel.id });
      return out;
    }
    const dir = userById.get(sel.uid);
    const chain = dir?.dept_id ? deptChain(tree ?? [], dir.dept_id) : [];
    chain.forEach((d) => out.push({ key: d.id, title: link(d.name, { kind: 'dept', id: d.id }) }));
    out.push({ key: 'user', title: dir?.display_name ?? sel.seed?.display_name ?? '用户详情' });
    return out;
  }, [sel, tree, userById]);

  const selUserDir = sel.kind === 'user' ? (userById.get(sel.uid) ?? null) : null;
  const selUserChain = selUserDir?.dept_id ? deptChain(tree ?? [], selUserDir.dept_id) : [];
  const selUserOrgLabel = selUserChain.length > 0 ? selUserChain.map((d) => d.name).join(' / ') : selUserDir?.org_path ?? '';
  const selDeptName = selDept ? (flat.find((d) => d.id === selDept)?.name ?? '') : '';
  const dragOverLabel = dragging?.over
    ? dragging.over === 'all'
      ? '未分组（移出组织）'
      : (flat.find((d) => d.id === dragging.over)?.name ?? '目标组织')
    : '';

  return (
    <Flex gap={8} align="stretch" style={{ height: '100%', position: 'relative' }} data-testid="admin-directory">
      {/* 左栏 wrapper：宽度受控（paneRef 拖动直写；把手挂其内随右缘自动跟随，拖动零重渲也同步移动） */}
      <div ref={split.paneRef} style={{ position: 'relative', width: split.collapsed ? 0 : split.width, flex: 'none', height: '100%' }}>
        {!split.collapsed && (
          <div
            ref={treeScrollRef}
            onPointerMove={onTreePointerMove}
            onPointerUp={onTreePointerUp}
            onPointerCancel={onTreePointerCancel}
            onClickCapture={onTreeClickCapture}
            style={{
              width: '100%',
              height: '100%',
              overflowY: 'auto',
              background: surface.chrome,
              borderRight: `1px solid ${token.colorBorderSecondary}`,
              padding: '8px 0',
              cursor: dragging ? 'grabbing' : undefined,
            }}
            data-testid="org-tree-pane"
          >
            {treeError ? <Alert type="error" showIcon message={treeError} style={{ margin: '0 8px 8px' }} /> : null}
            {tree === null ? (
              <Typography.Text type="secondary" style={{ paddingInline: 8 }}>
                加载中…
              </Typography.Text>
            ) : (
              <Tree
                blockNode
                treeData={treeData}
                titleRender={titleRender}
                expandedKeys={Array.from(expanded)}
                onExpand={(keys) => setExpanded(new Set(keys.map(String)))}
                selectedKeys={[sel.kind === 'all' ? 'all' : sel.kind === 'dept' ? sel.id : userNodeKey(sel.uid)]}
                onSelect={(keys) => {
                  const k = keys[0] ? String(keys[0]) : null;
                  if (!k) return; // 点已选中节点=取消选中（antd 默认）——保持当前选择，不跳走
                  if (k === 'all') {
                    setSel({ kind: 'all' });
                    return;
                  }
                  if (k.startsWith('u-')) setSel({ kind: 'user', uid: k.slice(2) });
                  else setSel({ kind: 'dept', id: k });
                }}
              />
            )}
          </div>
        )}
        {/* 把手在边界线右侧垂直中央：left=calc(100%+1px) 随 wrapper 宽度由布局自动跟随（直写宽度无重渲也移动）；折叠态 wrapper 宽 0=贴页面左缘 */}
        <div
          style={{
            position: 'absolute',
            left: split.collapsed ? 0 : 'calc(100% + 1px)',
            top: '50%',
            transform: 'translateY(-50%)',
            zIndex: 13,
          }}
        >
          <SplitCollapseTab collapsed={split.collapsed} label="组织树" bind={split.bind} onToggle={split.collapsed ? split.expand : split.collapse} />
        </div>
      </div>
      {/* 分界线（全高拖拽热区）：marginLeft -13 = 抵根 gap 8 + 自身叠边框 5——hover 线与容器边界线重合为一条 */}
      {!split.collapsed ? <SplitHandle bind={split.bind} style={{ marginLeft: -13 }} /> : null}

      {/* 右栏：通讯录内容（定高内滚——不与左栏比高） */}
      <div style={{ flex: 1, minWidth: 0, height: '100%', overflowY: 'auto' }}>
        <Flex align="center" gap={8} wrap style={{ marginBottom: 12 }}>
          <Breadcrumb items={crumbs} data-testid="dir-breadcrumb" />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {sel.kind === 'all'
              ? '全量用户（跨部门检索）'
              : sel.kind === 'dept'
                ? `组织成员 · 共 ${countOf(sel.id)} 人（含子组织）`
                : '用户详情与操作'}
          </Typography.Text>
          <span style={{ flex: 1 }} />
          {sel.kind === 'dept' ? (
            <>
              <Button variant="secondary" size="small" onClick={() => openCreate(sel.id)} data-testid="dir-new-user">
                <UserPlus size={13} /> 新建用户
              </Button>
              <Button variant="secondary" size="small" onClick={() => openDeptModal(sel.id)} data-testid="dir-new-dept">
                <FolderPlus size={13} /> 新建子组织
              </Button>
            </>
          ) : null}
          {sel.kind === 'all' ? (
            <Button variant="secondary" size="small" onClick={() => openCreate('')} data-testid="dir-new-user">
              <UserPlus size={13} /> 新建用户
            </Button>
          ) : null}
          {/* 批量导入（2026-11-18 收编入口；默认挂当前选中部门，弹窗内可改/可无组织） */}
          <Button
            variant="secondary"
            size="small"
            onClick={() => {
              setImportDept(selDept);
              setImportOpen(true);
            }}
            data-testid="dir-import-users"
          >
            <FileUp size={13} /> 批量导入
          </Button>
        </Flex>

        {sel.kind === 'all' ? (
          /* 全公司：原用户页能力（搜索/状态过滤/无限加载/行操作；点姓名进用户详情） */
          <>
            <Space size={8} wrap style={{ marginBottom: 12 }}>
              <Input.Search
                allowClear
                placeholder="搜索工号 / 姓名 / 邮箱，回车检索"
                style={{ width: 280 }}
                value={keywordInput}
                onChange={(e) => setKeywordInput(e.target.value)}
                onSearch={(v) => setKeyword(v.trim())}
              />
              <Segmented
                value={status}
                onChange={(v) => setStatus(v as number)}
                options={[
                  { value: 0, label: '全部' },
                  { value: 1, label: '启用' },
                  { value: 2, label: '禁用' },
                  { value: 3, label: '已注销' },
                ]}
              />
            </Space>
            <Table<AdminUser>
              rowKey="id"
              columns={userColumns}
              dataSource={items}
              loading={query.isPending}
              data-testid="admin-users-table"
              locale={{ emptyText: query.isError ? ' ' : '无匹配用户' }}
              pagination={{ pageSize: 20, hideOnSinglePage: true }}
            />
            {query.isError ? (
              <Alert
                type="error"
                showIcon
                style={{ marginTop: 8 }}
                message={query.error instanceof ApiError ? getErrorText(query.error.code) : '加载失败'}
                action={
                  <Button variant="secondary" size="small" onClick={() => void query.refetch()}>
                    重试
                  </Button>
                }
              />
            ) : null}
            {lastPage?.has_more && lastPage.next_cursor ? (
              <Flex justify="center" style={{ marginTop: 8 }}>
                <Button variant="secondary" loading={query.isFetchingNextPage} onClick={() => void query.fetchNextPage()}>
                  加载更多
                </Button>
              </Flex>
            ) : null}
          </>
        ) : sel.kind === 'dept' ? (
          /* 组织：成员表（加成员走弹窗或左侧拖拽进组织，点姓名进用户详情） */
          <>
            <Flex align="center" gap={8} wrap style={{ marginBottom: 12 }}>
              <Button variant="secondary" size="small" onClick={() => setAddMemberOpen(true)} data-testid="dir-add-member">
                <UserPlus size={13} /> 添加成员
              </Button>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                也可在左侧把用户姓名直接拖到该组织上
              </Typography.Text>
            </Flex>
            <Table<DeptMemberRow>
              rowKey="user_id"
              columns={memberColumns}
              dataSource={members ?? []}
              loading={members === null}
              data-testid="dir-members-table"
              locale={{ emptyText: '该组织暂无成员——点上面「添加成员」，或从左侧把用户拖进来' }}
              pagination={{ pageSize: 20, hideOnSinglePage: true }}
            />
          </>
        ) : (
          /* 用户：详情 + 操作面板 */
          <UserDetailPanel
            key={sel.uid}
            uid={sel.uid}
            dir={selUserDir}
            seed={sel.seed ?? null}
            flat={flat}
            orgLabel={selUserOrgLabel}
            moveBusy={moveUid === sel.uid}
            onMove={(u, deptId) => void moveUser(u, deptId)}
            onRename={(u) => setRenameTarget(u)}
            onToggle={(u) => toggle(u.id, u.display_name, u.status)}
            onDelete={removeUser}
            onRestore={restore}
            deleteReady={deleteReady}
            onOpenRole={(r) => setPermRole(r)}
          />
        )}
      </div>

      {/* 拖拽幽灵（跟手直写 transform，不走 setState 重渲树） */}
      {dragging ? (
        <div
          ref={(el) => {
            ghostRef.current = el;
            const d = dragRef.current;
            if (el && d) el.style.transform = `translate(${d.lastX + 12}px, ${d.lastY + 12}px)`;
          }}
          data-testid="dir-drag-ghost"
          style={{
            position: 'fixed',
            left: 0,
            top: 0,
            zIndex: 1000,
            pointerEvents: 'none',
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            padding: '4px 8px',
            borderRadius: token.borderRadius,
            background: token.colorBgElevated,
            boxShadow: token.boxShadowSecondary,
            border: `1px solid ${token.colorBorder}`,
            fontSize: 12,
            whiteSpace: 'nowrap',
          }}
        >
          <UserRound size={13} />
          <span>
            {dragging.name}
            <Typography.Text type="secondary" style={{ fontSize: 11 }}>
              （{dragging.empno}）
            </Typography.Text>
          </span>
          <Typography.Text type="secondary" style={{ fontSize: 11 }}>
            {dragging.over ? `→ ${dragOverLabel}，松开生效` : '拖到组织上松手'}
          </Typography.Text>
        </div>
      ) : null}

      <CreateUserModal open={modalOpen} deptId={modalDept} tree={tree ?? []} onClose={() => setModalOpen(false)} onCreated={onCreated} />
      <CreateDeptModal open={deptModalOpen} parentId={deptModalParent} tree={tree ?? []} onClose={() => setDeptModalOpen(false)} onCreated={onDeptCreated} />
      <RenameUserModal open={renameTarget !== null} user={renameTarget} onClose={() => setRenameTarget(null)} onRenamed={onRenamed} />
      <ImportUsersModal open={importOpen} tree={tree ?? []} defaultDeptId={importDept} onClose={() => setImportOpen(false)} onImported={onImported} />
      <AddMemberModal open={addMemberOpen} deptId={selDept} deptName={selDeptName} onClose={() => setAddMemberOpen(false)} onAdded={onMemberAdded} />
      <RolePermDrawer role={permRole} onClose={() => setPermRole(null)} />
    </Flex>
  );
}
