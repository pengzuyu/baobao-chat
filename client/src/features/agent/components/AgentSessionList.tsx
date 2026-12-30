/**
 * 工作台左栏：项目/日常对话/任务三分区（2026-11-11 在 D19 两分区上增任务区，ZCode 同款形态）：
 * - 项目区：登记表（workspace.list）∪ 会话中出现的目录兜底；项目行（仅名称，
 *   不带会话数——2026-11-20 用户口径；路径不占行内位、hover title 查看全路径）
 *   可折叠内嵌该项目会话
 * - 日常对话区：workspace='' 且 IM 来源（embeddedIds 命中，💬 徽标，标题=「与xxx的对话」/
 *   「xxx · 群聊」）的会话平铺；2026-11-17 收窄——工作台建的空目录会话改落任务区
 * - 任务区：任务会话（workspace='' 非 IM 来源——含任务区「+」新建与历史数据）平铺
 *   （2026-11-19：**run 记录整块移出左栏**——子 agent 过程归右栏内容坞，按主会话
 *   归属/隔离；左栏只留会话本身）
 * - 顶部双入口：[+ 新建任务会话（任务区头）] [+ 添加项目（项目区头，弹窗二选一：本地目录 / Git 仓库克隆）]
 * - 会话项：状态点 + 跑马灯标题（超宽悬停滚动）+ 状态 chip + 行末相对时间
 * - 六态由父层推导后传入（loading/empty/error/offline 走 StateView）
 * D26-O4：列表体→antd Menu（分组标签=分区头、SubMenu=项目分组、选中态=活跃会话），
 * 状态点→Badge、chip→Tag、失败条→Alert、底部链接内联化。
 * 行高（2026-11-24 单行化改版）：此前双行 label 撑高整列表——时间挪行末、悬停让位
 * 动作钮后单行化；「40px 还是太高」：Menu token 会话项/加载更多/提示行收 28 定高 +
 * 行距 itemMarginBlock 2；项目行（SubMenu 标题）单独 32（global.css .bbc-agent-menu
 * 差分）；各 label 统一 inline-flex + verticalAlign:middle + lineHeight 1.4 自管行高。
 * 会话折叠（2026-11-19 用户口径，历史会话长期占位）：项目分组/任务区默认只列最近
 * INITIAL_SESSION_LIMIT(5) 条，其余收成「加载更多（还有 N 条）」，每次点击再放
 * LOAD_MORE_STEP(10) 条；项目分组收起→展开重置回 5 条，左栏整体收起会卸载本组件、
 * 重新展开同样回到初始态（日常对话区不在本次折叠口径内）。
 * 项目分组展开/收起态持久化（2026-11-25 用户口径「重开工作台不应默认全展开」）：
 * localStorage bbc:agent-sessions:collapsed-groups（key=项目路径，未记录=默认展开），
 * 重开/重启恢复上次状态。
 * D44（2026-12-03）项目层级与右键菜单重设计（设计稿 docs/detail/D44）：
 * - 三层视觉分层（「项目与会话一眼分不清」报修）：分区头 11px tertiary 不变；项目行=
 *   13px/600 项目名 + 行右常驻动作（2026-12-03 用户走查拍板：字母块不显示、「+」回
 *   名称右侧——顺序 名称→+→⋯→折叠/展开箭头；原「+ 在行左」与 monogram 字母块退役）；
 *   会话行=12px 次级色阶（选中 colorPrimary）+ 树形引导线（global.css 对
 *   .bbc-agent-session-row 挂 ::before，段间空隙 ±2px 外延桥接 itemMarginBlock）
 * - 动作菜单化：右键行 / 常驻 ⋯ 打开同一份菜单（RowContextMenu——骨架提炼自 IM
 *   MsgContextMenu：portal+翻转+Esc/空白/滚动关闭）；会话菜单=打开/重命名/复制会话 ID/
 *   在访达·资源管理器中显示工作目录（无目录 disabled）/会话详情/删除（danger）；
 *   项目菜单=访达打开/在本项目新建会话/复制项目路径/项目详情/移除登记（danger，仅
 *   登记行）。删除/移除登记只存在于菜单（危险确认仍在页面层）；原项目行常显
 *   「打开目录/删除登记」钮与会话行悬停「重命名/删除」双钮退役；重命名经
 *   renameRequest {id,nonce} 信号拉起行内编辑（Enter 提交/Esc 取消/失焦提交不变）
 * - 详情弹窗（Modal+Descriptions，零协议新增）：会话=ID/标题/状态/场景/工作目录/
 *   权限档位/模型/创建·最近活动·结束/摘要；项目=名称/路径/登记状态/Git 仓库/信任/
 *   会话数（信息弹窗允许，项目行仍不出）/登记时间/最近打开
 */

import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Alert, Badge, ConfigProvider, Descriptions, Flex, Input, Menu, message, Modal, Tag, Typography, theme } from 'antd';
import type { MenuProps } from 'antd';
import { Bot, ChevronDown, Copy, ExternalLink, Folder, FolderOpen, GripVertical, Info, ListTodo, MessageSquare, MoreHorizontal, PanelLeftClose, Pencil, Plus, ShieldAlert, Trash2, Zap } from 'lucide-react';
import type { AgentSessionMeta, AgentWorkspaceInfo } from '../bridge/types';
import { AGENT_MODE_OPTIONS, SESSION_STATUS_LABELS, blockedStatusText, isBlockedStatus, isRunningStatus } from '../bridge/types';
import { Button } from '../../../shared/ui/Button';
import { revealPath } from '../../../shared/attachments';
import { formatFullTime, formatListTime } from '../../../shared/utils/time';
import { displayPath } from '../utils/displayPath';
import { moveProject, persistProjectOrder, readProjectOrder, sortProjects } from '../utils/projectOrder';
import { embeddedSessionIds } from '../../im/agent/embedded';
import { useAgentStore } from '../store/agent';
import { RowContextMenu, type RowMenuAnchor } from '../../../shared/components/RowContextMenu';

/** 项目分组折叠态持久化（2026-11-25 用户报修：重开工作台/重启应用全量重置为展开）。
 *  值=折叠表 {项目路径: 是否收起}（与组件 collapsed state 同构），未记录=默认展开——
 *  新登记项目首次出现保持展开，不受老记录影响。localStorage 不可用静默降级为仅本次会话
 *  （同 bbc:agent-dock:collapsed 口径）。任务/日常两分区不在此口径（本来无折叠态）。 */
const PROJECT_FOLD_KEY = 'bbc:agent-project-fold';

/** IM 来源判定（💬 徽标与日常/任务二分共用）：会话行 form=embedded 为权威
 *  （2026-12-01 贯通 session.list）；IndexedDB 映射命中=老壳/老协议行兜底——
 *  映射登出即清，不可再作唯一依据 */
function isEmbeddedSession(s: AgentSessionMeta, embeddedIds: Set<string>): boolean {
  return s.form === 'embedded' || embeddedIds.has(s.id);
}

function readProjectFolds(): Record<string, boolean> {
  try {
    const raw = localStorage.getItem(PROJECT_FOLD_KEY);
    return raw ? (JSON.parse(raw) as Record<string, boolean>) : {};
  } catch {
    return {};
  }
}

function persistProjectFolds(collapsed: Record<string, boolean>): void {
  try {
    localStorage.setItem(PROJECT_FOLD_KEY, JSON.stringify(collapsed));
  } catch {
    /* localStorage 不可用静默——仅本次会话生效 */
  }
}

/** 状态点形态（D08 §3.1：●运行 / ◐等待审批 / ○暂停 / ✕错误 / ▪已结束）→ antd Badge 状态。
 *  纯协议态映射；「回答完毕未读」不是协议态，由 SessionRowLabel 单独以 --bbc-secondary 渲染 */
function statusBadge(status: AgentSessionMeta['status']): 'processing' | 'error' | 'warning' | 'default' {
  switch (status) {
    case 'running':
    case 'subagent_fanout':
      return 'processing';
    case 'waiting_permission':
    case 'waiting_clarify':
      return 'warning';
    case 'error':
      return 'error';
    default:
      return 'default'; // paused/ended/idle/未知态
  }
}

/** 状态 chip 色（原 agent-status-chip--* 口径；只对出文字的态调用） */
function statusTagColor(status: AgentSessionMeta['status']): string | undefined {
  switch (status) {
    case 'waiting_permission':
    case 'waiting_clarify':
      return 'warning';
    case 'error':
      return 'error';
    default:
      return undefined; // paused/ended 默认灰
  }
}

/** 状态 chip 文案；空串=不出 chip。2026-12-02 用户口径：运行/子任务并行不出文字
 *  （呼吸点已代表正在运行），需要用户介入的态（需要审批/等你回答）才在原位出文字提醒 */
function statusTagText(status: AgentSessionMeta['status']): string {
  switch (status) {
    case 'running':
    case 'subagent_fanout':
      return '';
    default:
      return SESSION_STATUS_LABELS[status];
  }
}

/** 剪贴板复制（D44 菜单/详情弹窗共用）：成功 toast 可定制，失败如实报因 */
function copyToClipboard(text: string, okTip: string): void {
  navigator.clipboard
    .writeText(text)
    .then(() => message.success(okTip))
    .catch((err: unknown) => message.error(`复制失败：${err instanceof Error ? err.message : String(err)}`));
}

/** 菜单/弹窗通用小复制钮 */
function CopyButton({ text, okTip }: { text: string; okTip: string }) {
  return (
    <Button
      variant="text"
      size="small"
      icon={<Copy size={12} aria-hidden />}
      title="复制"
      style={{ width: 18, height: 18, minWidth: 18, padding: 0, marginInlineStart: 4 }}
      onClick={() => copyToClipboard(text, okTip)}
    />
  );
}

/** 菜单项 label（图标 + 文案；data-action 锚点随 label 走，走查/真机回归用） */
function MenuLabel({ icon, label, action }: { icon: ReactNode; label: string; action: string }) {
  return (
    <span data-testid="row-context-menu-item" data-action={action} style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
      {icon}
      {label}
    </span>
  );
}

/** 「N 待处理」汇总徽标（2026-12-10 用户报修「某个会话进入需要审批/需要选择没在
 *  会话列表展示」）：挂在项目行/分区头/列表头——项目行计数=该项目下全部阻塞会话
 *  （2026-12-31 起折叠/展开同一口径；此前展开态只数「加载更多」收起的，与运行
 *  徽标同款可见性兜底），分区头/列表头=该区全部。warning 色
 *  实底（与行内状态 chip 同色系，但实底更醒目——折叠态下它是唯一信号）；
 *  count=0 不渲染；onClick 缺省=纯展示（列表头的计数与分区头重复时无动作） */
function BlockedBadge({ count, onClick, title }: { count: number; onClick?: () => void; title?: string }) {
  const { token } = theme.useToken();
  if (count <= 0) return null;
  const body = (
    <span
      data-testid="agent-blocked-badge"
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        gap: 3,
        flexShrink: 0,
        padding: '0 6px',
        borderRadius: 9,
        lineHeight: '16px',
        fontSize: 11,
        fontWeight: 500,
        color: '#fff',
        background: token.colorWarning,
        whiteSpace: 'nowrap',
        cursor: onClick ? 'pointer' : 'default',
      }}
      title={title ?? `${count} 个会话等你处理（审批/选择）`}
    >
      <ShieldAlert size={11} aria-hidden />
      {count} 待处理
    </span>
  );
  return onClick ? (
    <span
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
    >
      {body}
    </span>
  ) : (
    body
  );
}

/** 「N 运行中」项目活动徽标（2026-12-19 用户报修「折叠了不知道哪个项目中有运行的
 *  会话」）：与 BlockedBadge 同一套折叠兜底口径，覆盖 running/subagent_fanout——
 *  阻塞（待审批/待选择）之外的另一半活跃态。主色实底（与行内呼吸点同色系；
 *  warning 实底留给阻塞徽标，两徽标同行时可辨）。count=0 不渲染；onClick 缺省=
 *  纯展示 */
function RunBadge({ count, onClick, title }: { count: number; onClick?: () => void; title?: string }) {
  const { token } = theme.useToken();
  if (count <= 0) return null;
  const body = (
    <span
      data-testid="agent-run-badge"
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        gap: 3,
        flexShrink: 0,
        padding: '0 6px',
        borderRadius: 9,
        lineHeight: '16px',
        fontSize: 11,
        fontWeight: 500,
        color: '#fff',
        background: token.colorPrimary,
        whiteSpace: 'nowrap',
        cursor: onClick ? 'pointer' : 'default',
      }}
      title={title ?? `${count} 个会话运行中`}
    >
      <Zap size={11} aria-hidden />
      {count} 运行中
    </span>
  );
  return onClick ? (
    <span
      onClick={(e) => {
        e.stopPropagation();
        onClick();
      }}
    >
      {body}
    </span>
  ) : (
    body
  );
}

/** 行内动作钮统一几何（常驻：+ 18×18 / ⋯ 18×18——18px 令字母块中心收敛在 42px，
 *  与引导线/缩进的 global.css 常量配套；改按钮尺寸须同步 CSS 两处常量） */
const ROW_BTN_STYLE: React.CSSProperties = { width: 18, height: 18, minWidth: 18, padding: 0 };

/** 超宽标题悬停滚动（2026-11-24 用户口径二修「不是超宽就滚，鼠标放上去才滚」）：
 *  悬停且溢出才滚动——WAAPI transform（GPU 合成零重排），移出即 cancel 回起点；
 *  两端各驻留 12%；左栏拖宽经 ResizeObserver 重测（悬停中拖宽也复测）。
 *  未悬停/未溢出=纯静态零开销。标题长度另有派生上限（store SESSION_TITLE_MAX），
 *  跑马灯兜展示而非无限长文。
 *  三修（窗口平移 bug）：此前 transform 直接加在外层——外层自身是 overflow:hidden
 *  裁剪窗，位移会把整个窗口（含裁剪框）平移过去（左侧盖住状态点、右侧露空白），
 *  文字并未在固定窗口内滚。现外层只做裁剪，内层 inline-block 承载文字做位移 */
function MarqueeTitle({ text }: { text: string }) {
  const ref = useRef<HTMLSpanElement>(null);
  const innerRef = useRef<HTMLSpanElement>(null);
  const animRef = useRef<Animation | null>(null);
  const hoverRef = useRef(false);

  /** 停动画并回起点（cancel 即移除 transform 效果） */
  const stop = () => {
    animRef.current?.cancel();
    animRef.current = null;
  };

  /** 复测：仅「悬停中且溢出」起动画（鼠标进出与左栏拖宽都走这里） */
  const setup = () => {
    stop();
    const el = ref.current;
    if (!el || !hoverRef.current) return;
    const inner = innerRef.current;
    if (!inner) return;
    const overflow = el.scrollWidth - el.clientWidth;
    if (overflow <= 2) return; // 未溢出：静态展示
    // ~28px/s，钳 2.6~12s（超长标题滚得完，短溢出不闪卷）
    const duration = Math.min(12_000, Math.max(2_600, (overflow / 28) * 1000));
    // 位移只加在内层文字（外层是裁剪窗，位移外层=整个窗口平移=本次 bug）
    animRef.current = inner.animate(
      [
        { transform: 'translateX(0)', offset: 0 },
        { transform: 'translateX(0)', offset: 0.12 }, // 起点驻留
        { transform: `translateX(-${overflow}px)`, offset: 0.88 },
        { transform: `translateX(-${overflow}px)`, offset: 1 }, // 终点驻留后回卷
      ],
      { duration, iterations: Infinity, easing: 'linear' },
    );
  };

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    let disposed = false;
    const ro = new ResizeObserver(() => {
      if (!disposed) setup();
    });
    ro.observe(el);
    return () => {
      disposed = true;
      ro.disconnect();
      stop();
    };
  }, [text]);

  return (
    <span
      ref={ref}
      onMouseEnter={() => {
        hoverRef.current = true;
        setup();
      }}
      onMouseLeave={() => {
        hoverRef.current = false;
        stop();
      }}
      style={{ flex: '1 1 auto', minWidth: 0, overflow: 'hidden', whiteSpace: 'nowrap' }}
    >
      <span ref={innerRef} style={{ display: 'inline-block', whiteSpace: 'nowrap', willChange: 'transform' }}>
        {text}
      </span>
    </span>
  );
}

/** 重命名请求信号（D44：菜单「重命名」拉起行内编辑）：{id, nonce}——nonce 递增
 *  保证同一会话连改两次也能再触发 effect；目标行监听本信号开编辑态 */
interface RenameRequest {
  id: string;
  nonce: number;
}

/** 会话行 label（D44 改版）：状态点 + 💬来源标 + 跑马灯标题 + 状态 chip + 行末时间 +
 *  常驻 ⋯（右键/⋯ 同一份菜单）。12px 次级色阶（选中 colorPrimary）——项目/会话三层
 *  分层的会话档；挂 .bbc-agent-session-row 类=global.css 树形引导线的挂点。
 *  重命名=行内编辑（Enter 提交/Esc 取消/失焦提交，限长 60 对齐 RT rename 截断），
 *  经 renameRequest 信号拉起；删除/复制/详情等全在右键菜单。
 *  origin=无 workspace 时的来源文案。
 *  2026-11-27 用户拍板：空闲不显状态（点/chip/悬停提示都不出「空闲」字样，行归纯标题+时间），
 *  其余状态（运行/等待/暂停/错误/已结束）照常显示。
 *  2026-12-02 用户口径：运行/子任务并行只留呼吸点（主色，随主题色变）、不出「运行中」文字；
 *  回合在没在看的会话里收口（unread）→ idle 态换成主题内第二强调色点（--bbc-secondary，
 *  同样随主题色变），悬停提示带「有新回复」；需要审批/等你回答才出文字 chip；
 *  原悬停「重命名/删除」双钮退役（2026-12-03 D44：进菜单，行归纯展示+常驻 ⋯） */
function SessionRowLabel({
  s,
  embedded,
  unread,
  origin,
  active,
  renameRequest,
  onRename,
  onOpenMenu,
}: {
  s: AgentSessionMeta;
  embedded: boolean;
  /** 回合已收口但用户未打开过（store unreadBySession；打开即清） */
  unread: boolean;
  origin: string;
  /** 是否当前打开的会话（inline 色阶需自判选中态——label 根 span 的 inline color
   *  会盖过 antd 选中色） */
  active: boolean;
  renameRequest: RenameRequest | null;
  onRename: (id: string, title: string) => void;
  onOpenMenu: (anchor: RowMenuAnchor) => void;
}) {
  const { token } = theme.useToken();
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState('');

  // 菜单「重命名」→ 拉起本行编辑态（deps 只挂信号对象——s.title 入 deps 会在
  // 改名落库后误再拉开一次）
  useEffect(() => {
    if (renameRequest && renameRequest.id === s.id) {
      setDraft(s.title);
      setEditing(true);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [renameRequest]);

  const commit = () => {
    const t = draft.trim();
    setEditing(false);
    if (t && t !== s.title) onRename(s.id, t);
  };

  // 空闲=无状态展示（2026-11-27 拍板）：点/chip/悬停提示里的「空闲」全部不出
  const hasStatus = s.status !== 'idle';
  // 未读是 idle 的子态：出第二强调色点不出 chip；非 idle 时以状态为准（unread 不参与）
  const showUnread = !hasStatus && unread;
  const showDot = hasStatus || showUnread;
  // 运行/子任务并行=空串（呼吸点已代表正在运行，不出文字）
  const statusText = hasStatus ? statusTagText(s.status) : '';

  if (editing) {
    return (
      <span
        onClick={(e) => e.stopPropagation()}
        style={{ display: 'flex', alignItems: 'center', width: '100%', lineHeight: 1.4 }}
      >
        <Input
          size="small"
          autoFocus
          value={draft}
          maxLength={60}
          onChange={(e) => setDraft(e.target.value)}
          onFocus={(e) => e.target.select()}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              commit();
            }
            if (e.key === 'Escape') {
              e.preventDefault();
              setEditing(false);
            }
          }}
          onBlur={commit}
          aria-label="重命名会话"
        />
      </span>
    );
  }
  return (
    <span
      className="bbc-agent-session-row"
      style={{
        // 块级 flex（同项目行 2026-12-26 修复）：idle→running/未读时状态点作为首子后插，
        // inline-flex 在 antd 省略容器的行盒里会撞同一 WebKit 不重排问题（标题压在点下面）
        display: 'flex',
        alignItems: 'center',
        gap: 8,
        minWidth: 0,
        width: '100%',
        lineHeight: 1.4,
        fontSize: 12,
        color: active ? token.colorPrimary : token.colorTextSecondary,
      }}
      title={`${s.title}${statusText ? ` · ${statusText}` : ''}${showUnread ? ' · 有新回复' : ''} · ${(s.parentWorkspace || s.workspace) ? displayPath(s.parentWorkspace || s.workspace) : origin}`}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        onOpenMenu({ x: e.clientX, y: e.clientY });
      }}
    >
      {/* 未读点走 --bbc-secondary（随 accent 注入，Badge 非预设色→内联 background）；
          其余态走 antd 预设 status（processing=colorInfo=主色呼吸，同样随 accent）。
          恒渲染占位（2026-12-26）：idle→running/未读时 Badge 曾作为首子后插——已布局
          flex 容器首部插入 WKWebView 不重排（标题压在点下面，项目行把手同款）；
          idle 时 visibility:hidden 占位，状态迁移只切可见性不动 DOM 结构 */}
      <span style={{ display: 'inline-flex', visibility: showDot ? 'visible' : 'hidden' }}>
        {showUnread ? <Badge color="var(--bbc-secondary)" /> : <Badge status={statusBadge(s.status)} />}
      </span>
      {embedded ? (
        <span title="来自聊天会话（IM @Agent）" style={{ color: token.colorPrimary, display: 'inline-flex', flexShrink: 0 }}>
          <Bot size={11} aria-hidden />
        </span>
      ) : null}
      {/* 事项会话（D57）：归在所属项目下，打一个「事项 I-001」小标——点开就是该事项的对话 */}
      {s.origin === 'project-issue' ? (
        <Tag
          color="purple"
          style={{ marginInlineEnd: 0, fontSize: 10, lineHeight: '16px', paddingInline: 4, flexShrink: 0 }}
          title="赛博包工头 · 事项对话（该事项唯一的会话）"
          data-testid={`session-issue-tag-${s.id}`}
        >
          事项{s.issueId ? ` ${s.issueId}` : ''}
        </Tag>
      ) : null}
      <MarqueeTitle text={s.title} />
      {statusText ? (
        <Tag color={statusTagColor(s.status)} style={{ marginInlineEnd: 0, fontSize: 10, lineHeight: '16px', paddingInline: 4, flexShrink: 0 }}>
          {statusText}
        </Tag>
      ) : null}
      <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0, whiteSpace: 'nowrap' }}>
        {formatListTime(s.updatedAt)}
      </Typography.Text>
      {/* 常驻 ⋯（D44 用户拍板不走 hover 显隐）：与右键同一份菜单 */}
      <Button
        variant="text"
        size="small"
        icon={<MoreHorizontal size={12} aria-hidden />}
        title="会话操作（右键同款菜单）"
        style={{ ...ROW_BTN_STYLE, flexShrink: 0, color: token.colorTextTertiary }}
        onClick={(e) => {
          e.stopPropagation();
          const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
          onOpenMenu({ x: r.left, y: r.bottom + 2 });
        }}
      />
    </span>
  );
}

/** 项目展示行（登记表行 ∪ 会话路径兜底行的统一形状） */
interface ProjectGroup {
  /** 登记表 id（有则可移除；兜底行 undefined） */
  id?: string;
  name: string;
  path: string;
  /** 加入时间（登记行 created_at；兜底行 undefined） */
  createdAt?: number;
  sessions: AgentSessionMeta[];
}

/** 会话折叠口径（2026-11-19）：默认只显示最近 5 条，点「加载更多」每次再放 10 条 */
const INITIAL_SESSION_LIMIT = 5;
const LOAD_MORE_STEP = 10;
/** 任务区折叠计数的 storage key（项目分组用 proj:<path>） */
const TASKS_GROUP_KEY = 'tasks';

/** 右键/⋯ 菜单目标（D44）：行级二选一，锚点=光标或按钮视口坐标 */
type CtxTarget =
  | { kind: 'session'; s: AgentSessionMeta; scene: string; anchor: RowMenuAnchor }
  | { kind: 'project'; g: ProjectGroup; anchor: RowMenuAnchor };

/** 详情弹窗目标：会话详情带场景文案（开菜单时由分区推导），项目详情随组 */
type InfoTarget = { kind: 'session'; s: AgentSessionMeta; scene: string } | { kind: 'project'; g: ProjectGroup } | null;

/** 会话详情弹窗（D44 §6.1）：字段全部来自 AgentSessionMeta，零协议新增 */
function SessionInfoModal({ target, onClose }: { target: InfoTarget; onClose: () => void }) {
  const s = target?.kind === 'session' ? target.s : null;
  const scene = target?.kind === 'session' ? target.scene : '';
  return (
    <Modal open={!!s} title="会话详情" onCancel={onClose} footer={null} width={520} destroyOnClose>
      {s ? (
        <Descriptions column={1} size="small" style={{ marginBlockStart: 8 }} items={[
          {
            key: 'id',
            label: '会话 ID',
            children: (
              <span style={{ wordBreak: 'break-all' }}>
                {s.id}
                <CopyButton text={s.id} okTip="已复制会话 ID" />
              </span>
            ),
          },
          { key: 'title', label: '标题', children: s.title },
          { key: 'status', label: '状态', children: SESSION_STATUS_LABELS[s.status] },
          { key: 'scene', label: '场景', children: scene },
          {
            key: 'ws',
            label: '工作目录',
            children: s.workspace ? (
              <span title={s.workspace}>
                {displayPath(s.workspace)}
                <CopyButton text={s.workspace} okTip="已复制工作目录路径" />
              </span>
            ) : (
              '无'
            ),
          },
          { key: 'mode', label: '权限档位', children: AGENT_MODE_OPTIONS.find((o) => o.value === s.mode)?.label ?? s.mode },
          { key: 'model', label: '模型', children: s.modelOverride || '默认档' },
          { key: 'created', label: '创建时间', children: formatFullTime(s.createdAt) },
          { key: 'updated', label: '最近活动', children: formatFullTime(s.updatedAt) },
          { key: 'ended', label: '结束时间', children: s.endedAt ? formatFullTime(s.endedAt) : '—' },
          ...(s.summary ? [{ key: 'summary', label: '摘要', children: s.summary }] : []),
        ]} />
      ) : null}
    </Modal>
  );
}

/** 项目详情弹窗（D44 §6.2）：登记表行带 isRepo/trusted/时间；兜底行如实标「未知」 */
function ProjectInfoModal({ target, workspaces, onClose }: { target: InfoTarget; workspaces: AgentWorkspaceInfo[]; onClose: () => void }) {
  const g = target?.kind === 'project' ? target.g : null;
  const ws = g ? workspaces.find((w) => w.path === g.path) : undefined;
  return (
    <Modal open={!!g} title="项目详情" onCancel={onClose} footer={null} width={520} destroyOnClose>
      {g ? (
        <Descriptions column={1} size="small" style={{ marginBlockStart: 8 }} items={[
          { key: 'name', label: '名称', children: g.name },
          {
            key: 'path',
            label: '路径',
            children: (
              <span title={g.path} style={{ wordBreak: 'break-all' }}>
                {displayPath(g.path)}
                <CopyButton text={g.path} okTip="已复制项目路径" />
              </span>
            ),
          },
          { key: 'reg', label: '登记状态', children: g.id ? '已登记' : '未登记（来自会话目录兜底）' },
          { key: 'repo', label: 'Git 仓库', children: ws ? (ws.isRepo ? '是' : '否') : '未知' },
          { key: 'trust', label: '已信任', children: ws ? (ws.trusted ? '是' : '否') : '未知' },
          { key: 'count', label: '会话数', children: `${g.sessions.length} 条` },
          { key: 'created', label: '登记时间', children: ws ? formatFullTime(ws.createdAt) : '未知' },
          { key: 'opened', label: '最近打开', children: ws ? formatFullTime(ws.lastOpenedAt) : '未知' },
        ]} />
      ) : null}
    </Modal>
  );
}

interface AgentSessionListProps {
  sessions: AgentSessionMeta[];
  workspaces: AgentWorkspaceInfo[];
  activeId: string | null;
  /** 新建会话失败提示（bbrt 缺失/超时/超限；成功后清除） */
  createError?: string | null;
  onSelect: (id: string) => void;
  /** 新建任务会话（2026-11-11：任务区 + 按钮——不绑定目录的独立任务对话） */
  onNewTask: () => void;
  /** 会话重命名（2026-11-24 行内编辑提交；store 落库+列表同步） */
  onRenameSession: (id: string, title: string) => void;
  /** 会话删除（2026-11-24；危险确认弹窗在页面层） */
  onDeleteSession: (id: string) => void;
  /** 添加项目（项目区 + 按钮；页面层弹「本地目录 / Git 仓库」弹窗，选完登记+建会话） */
  onOpenProject?: () => void;
  /** 在既有项目里新建会话 */
  onNewProjectSession: (path: string) => void;
  /** 移除项目登记（只删登记，不动会话/记忆） */
  onForgetProject: (id: string) => void;
  /** 折叠整个左栏（2026-11-11：会话多时让宽给中栏；展开按钮在折叠细条上） */
  onCollapse?: () => void;
}

/** memo（2026-11-11 卡顿修复）：流式期间工作台页每 delta 重渲——本组件 props
 * （列表数据 + useCallback 回调）引用稳定时可整体跳过，左栏几百会话行不再陪跑 */
export const AgentSessionList = memo(function AgentSessionList({
  sessions,
  workspaces,
  activeId,
  createError,
  onSelect,
  onNewTask,
  onRenameSession,
  onDeleteSession,
  onOpenProject,
  onNewProjectSession,
  onForgetProject,
  onCollapse,
}: AgentSessionListProps) {
  const { token } = theme.useToken();

  // 未读表（2026-12-02）：store 会话级映射，整表订阅（引用稳定——只在收口登记/打开清除/
  // 删除时换引用，不会随 delta 抖动；memo 跳过重渲的前提不受影响）
  const unreadBySession = useAgentStore((s) => s.unreadBySession);

  // embedded 会话集合（💬 来源徽标的映射兜底；挂载时读一次——映射只在 IM 侧写入。
  // 权威判定已改会话行 form（2026-12-01），此集合仅兜老壳/老协议行）
  const [embeddedIds, setEmbeddedIds] = useState<Set<string>>(new Set());
  useEffect(() => {
    let cancelled = false;
    void embeddedSessionIds().then((ids) => {
      if (!cancelled) setEmbeddedIds(ids);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  // D44：右键/⋯ 菜单与详情弹窗的局部态（低频用户动作，置列表层——触发时整列表
  // 重渲一次可接受，memo 前提=props 引用稳定不受影响）
  const [ctx, setCtx] = useState<CtxTarget | null>(null);
  const [info, setInfo] = useState<InfoTarget>(null);
  const [renameRequest, setRenameRequest] = useState<RenameRequest | null>(null);

  // 项目分组：登记表 ∪ 会话出现的路径。排序（2026-12-22 用户报修「项目列表不该
  // 跟随会话时序」）=加入顺序（created_at 升序）+ 用户拖动序覆盖；兜底项目（未登记）
  // 沉底按路径名排、不参与拖动。此前两层时序排序退役：workspace.list 的
  // last_opened_at 倒序（最近打开在前）+ 组内会话 updatedAt 倒序
  const { projectGroups, dailySessions } = useMemo(() => {
    const daily: AgentSessionMeta[] = [];
    const byPath = new Map<string, ProjectGroup>();
    const registered = new Set(workspaces.map((w) => w.path));
    for (const w of workspaces) {
      byPath.set(w.path, { id: w.id, name: w.name, path: w.path, createdAt: w.createdAt, sessions: [] });
    }
    for (const s of sessions) {
      // 隐形会话（D57 项目进化负责人会话）：不进工作台列表——由 /agent/evolution 页展示。
      //
      // 事项会话（origin=project-issue）**要**进列表（2026-12-31 用户要求：单个事项就
      // 是该事项的会话，在工作台展示）：它跑在隔离 worktree（…/evolution/wt/<issueId>），
      // 靠壳 session_list 富化的 parentWorkspace 归到所属项目下面 + 打「事项 I-xxx」徽标。
      // 老壳没有这两个字段时保持隐形（否则会凭空冒出一个以 issueId 命名的项目）。
      const origin = s.origin ?? '';
      const isIssueSession = origin === 'project-issue';
      if (origin.startsWith('project-') && !isIssueSession) continue;
      if (isIssueSession && !s.parentWorkspace) continue;
      if (!s.workspace && !s.parentWorkspace) {
        daily.push(s);
        continue;
      }
      // 事项会话归组路径 = 所属项目目录；其余 = 会话自己的工作目录
      const groupPath = (isIssueSession ? s.parentWorkspace : undefined) || s.workspace;
      // 兜底组名按 / 与 \ 双切（Windows 反斜杠路径 split('/') 切不开，
      // 整条绝对路径会被当组名显示——2026-11-23 用户报修「同项目出现两个」的伴生症状）
      const group = byPath.get(groupPath) ?? { name: groupPath.split(/[\\/]/).filter(Boolean).pop() ?? '项目', path: groupPath, sessions: [] };
      group.sessions.push(s);
      byPath.set(groupPath, group);
    }
    const order = readProjectOrder();
    const regGroups = sortProjects(
      workspaces.map((w) => byPath.get(w.path)!),
      order,
      (g) => g.createdAt,
    );
    const fallbackGroups = [...byPath.values()]
      .filter((g) => !registered.has(g.path))
      .sort((a, b) => a.path.localeCompare(b.path));
    return { projectGroups: [...regGroups, ...fallbackGroups], dailySessions: daily };
  }, [sessions, workspaces]);

  // 空 workspace 会话二分（2026-11-17 用户报修：任务区「+」新建的会话发送消息后落进
  // 了日常区——2026-11-12 曾把全部 workspace='' 平铺进日常区兜底「新建不落左栏」，
  // 副作用即本Bug）。按来源分区：IM 来源（💬）→「日常对话」；其余（工作台建的
  // 空目录会话，含历史未标记数据）→「任务」区。
  // 权威源=会话行 form（2026-12-01 用户报修「重登后日常会话全落任务区」：此前唯一
  // 依据是 IndexedDB embedded 映射，而登出 localClearAll 清库后映射恒空——壳侧
  // agent_session.form 随 u-{uid} 目录存活登出无损，经 session.list 贯通）；
  // 映射命中降级为老壳/老协议行（form 缺省）的兜底
  const { chatSessions, taskSessions } = useMemo(() => {
    const chats: AgentSessionMeta[] = [];
    const tasks: AgentSessionMeta[] = [];
    for (const s of dailySessions) (isEmbeddedSession(s, embeddedIds) ? chats : tasks).push(s);
    return { chatSessions: chats, taskSessions: tasks };
  }, [dailySessions, embeddedIds]);

  // 折叠态：默认展开含活跃会话的项目；切项目即用。
  // 持久化（2026-11-25 用户报修）：重开工作台/重启应用应回到用户上次设置的展开/收起，
  // 不再「未记录=全部展开」重置——初始态懒读 bbc:agent-project-fold，切换时整表落盘；
  // 未记录的分组（新登记项目）仍默认展开
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>(readProjectFolds);
  // 「加载更多」展开量（key=proj:<path> / tasks）：未记录=初始 5 条；
  // 项目分组收起时清回初始态（重新展开回到最近 5 条，用户口径 2026-11-19）
  const [sessionLimits, setSessionLimits] = useState<Record<string, number>>({});
  // 项目行拖动换位（2026-12-22）：只登记项目可拖（兜底沉底不参与）；dragIdx=正在拖的
  // 项目行索引，overIdx=悬停目标行索引（出落点指示线）；松手落 localStorage 显式序
  const [dragState, setDragState] = useState<{ dragIdx: number; overIdx: number } | null>(null);
  /** 当前有效项目序（登记行）——拖动落点的计算基准 */
  const registeredPaths = useMemo(() => projectGroups.filter((g) => g.id).map((g) => g.path), [projectGroups]);
  const activeIn = (g: ProjectGroup) => g.sessions.some((s) => s.id === activeId);
  const isOpen = (g: ProjectGroup) => (collapsed[g.path] === undefined ? true : !collapsed[g.path]);

  // ---- 阻塞会话汇总（2026-12-10）----
  // 阻塞=waiting_permission/waiting_clarify（等用户介入）；running/子任务并行不算。
  // 项目行：仅折叠时出计数（展开时会话行自带 chip，重复即噪音）；
  // 日常/任务分区头 + 列表头：恒出计数（会话常被「加载更多」收起）。
  // 直达=选中该组第一个阻塞会话，并把该组展开量放到能看见它（点击后用户能立刻
  // 定位到行，而不是被选中却藏在「加载更多」后面）。组内顺序=各自原序（最近活动在前）
  const blockedOf = (list: AgentSessionMeta[]) => list.filter((s) => isBlockedStatus(s.status));
  const blockedTotal = sessions.filter((s) => isBlockedStatus(s.status)).length;
  /** 运行中会话（2026-12-19）：项目行徽标口径——只兜折叠/「加载更多」收起的可见性缺口 */
  const runningOf = (list: AgentSessionMeta[]) => list.filter((s) => isRunningStatus(s.status));
  /** 项目行拖动换位（2026-12-22 用户口径「支持用户自己拖动来排序」；2026-12-23 真机
   *  报修「拖拽无用」改指针事件：Tauri 窗口缺省 dragDropEnabled=true 吞掉 HTML5
   *  dragover/drop——夹具是 headless Chrome 没这层拦截所以假绿，见
   *  shared/attachments/hooks.ts 同族注释）：登记行可拖，兜底行沉底不参与。
   *  pointerdown 在把手上按下、位移超 4px 才进入拖动态（点击不误触）；move 时按指针
   *  位置命中的项目行算 overIdx（不依赖 dragover 事件）；up 换位并落 localStorage
   *  显式序（覆盖加入顺序） */
  const dragRef = useRef<{ idx: number; startY: number; active: boolean; pointerId: number; over: number } | null>(null);
  /** 列表滚动容器（拖动中自动滚动用） */
  const scrollRef = useRef<HTMLDivElement>(null);
  /** 拖动中指针贴容器上/下边缘时按贴近程度比例滚动（项目多时目标行常在视口外，
   *  HTML5 DnD 自带这行为，指针自实现得补上） */
  const autoScroll = (clientY: number) => {
    const el = scrollRef.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const edge = 28;
    let dy = 0;
    if (clientY < r.top + edge) dy = -Math.ceil(((r.top + edge - clientY) / edge) * 12);
    else if (clientY > r.bottom - edge) dy = Math.ceil(((clientY - (r.bottom - edge)) / edge) * 12);
    if (dy !== 0) el.scrollTop += dy;
  };
  const onGripPointerDown = (idx: number) => (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    // 捕获指针：移出把手/窗口也能收到 move/up。合成事件（走查夹具）的 pointerId 无
    // 对应活跃指针会抛 NotFoundError——捕获失败不影响拖拽逻辑（handler 挂在把手上，
    // 夹具直接往把手派发），吞掉即可
    try {
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    } catch {
      /* 非真实指针 */
    }
    dragRef.current = { idx, startY: e.clientY, active: false, pointerId: e.pointerId, over: idx };
  };
  const onGripPointerMove = (e: React.PointerEvent) => {
    const d = dragRef.current;
    if (!d || d.pointerId !== e.pointerId) return;
    if (!d.active) {
      if (Math.abs(e.clientY - d.startY) < 4) return; // 位移阈值：未超不进拖动态
      d.active = true;
      setDragState({ dragIdx: d.idx, overIdx: d.idx });
    }
    autoScroll(e.clientY);
    // 按指针位置命中的项目行算目标（行 rect 含折叠会话区，用行头 span 命中更准）
    const hit = (document.elementsFromPoint(e.clientX, e.clientY).find((el) => el.classList?.contains('bbc-agent-project-row')) as HTMLElement | undefined)
      ?.dataset.projectIdx;
    const over = hit === undefined ? -1 : Number(hit);
    if (over >= 0 && over !== d.over) {
      d.over = over;
      setDragState({ dragIdx: d.idx, overIdx: over });
    }
  };
  const onGripPointerUp = (e: React.PointerEvent) => {
    const d = dragRef.current;
    dragRef.current = null;
    if (!d || d.pointerId !== e.pointerId) return;
    if (!d.active) return; // 没进拖动态=点击，什么都不做
    setDragState(null);
    if (d.over === d.idx) return;
    const next = moveProject(registeredPaths, d.idx, d.over);
    persistProjectOrder(next);
    useAgentStore.setState({ workspaces: next.map((p) => workspaces.find((w) => w.path === p)!) });
  };
  /** 项目行活动徽标直达（与阻塞同款动作）：展开组、放开「加载更多」到目标行、选中 */
  const goActiveInProject = (g: ProjectGroup, target: AgentSessionMeta) => {
    setCollapsed((prev) => ({ ...prev, [g.path]: false }));
    persistProjectFolds({ ...collapsed, [g.path]: false });
    const idx = g.sessions.indexOf(target);
    if (idx >= 0) setSessionLimits((prev) => ({ ...prev, [projKey(g.path)]: Math.max(prev[projKey(g.path)] ?? INITIAL_SESSION_LIMIT, idx + 1) }));
    onSelect(target.id);
  };
  const goBlocked = (groupKey: string | null, list: AgentSessionMeta[], target?: AgentSessionMeta) => {
    const hit = target ?? blockedOf(list)[0];
    if (!hit) return;
    if (groupKey) {
      const idx = list.indexOf(hit);
      setSessionLimits((prev) => ({ ...prev, [groupKey]: Math.max(prev[groupKey] ?? INITIAL_SESSION_LIMIT, idx + 1) }));
    }
    onSelect(hit.id);
  };
  const openBlockedInProject = (g: ProjectGroup, target?: AgentSessionMeta) => {
    setCollapsed((prev) => ({ ...prev, [g.path]: false }));
    persistProjectFolds({ ...collapsed, [g.path]: false });
    goBlocked(projKey(g.path), g.sessions, target);
  };
  /** 列表头总数直达：取列表里最近活动的阻塞会话，按所属区（项目/日常/任务）
   *  放开折叠与「加载更多」后选中——与分区头直达同一套动作 */
  const goFirstBlocked = () => {
    const hit = blockedOf(sessions)[0];
    if (!hit) return;
    const g = hit.workspace ? projectGroups.find((x) => x.path === hit.workspace) : undefined;
    if (g) {
      openBlockedInProject(g, hit);
    } else if (isEmbeddedSession(hit, embeddedIds)) {
      goBlocked(null, chatSessions, hit);
    } else {
      goBlocked(TASKS_GROUP_KEY, taskSessions, hit);
    }
  };

  /** 详情弹窗的场景文案（D44 §6.1）：有工作目录=项目；否则按 IM 来源二分 */
  const sceneOf = (s: AgentSessionMeta) => (s.workspace ? '项目会话' : isEmbeddedSession(s, embeddedIds) ? 'IM 日常对话' : '任务会话');

  /** 分区头（Menu group 标签）：图标 + 标题 + 尾部动作（inline-flex 自管行高——
   *  24px 动作钮须脱离 group 标题 22px 行高，见文件头「行高」注） */
  const sectionHead = (icon: ReactNode, title: string, extra?: ReactNode, after?: ReactNode) => (
    <span
      style={{
        display: 'inline-flex',
        verticalAlign: 'middle',
        alignItems: 'center',
        gap: 4,
        width: '100%',
        fontSize: 11,
        lineHeight: 1.4,
        color: token.colorTextTertiary,
        userSelect: 'none',
      }}
    >
      {icon}
      {title}
      {after}
      <span style={{ flex: 1 }} />
      {extra}
    </span>
  );

  /** 头部小动作钮（打开项目/新建任务） */
  const headAct = (title: string, onClick: (() => void) | undefined) =>
    onClick ? (
      <Button variant="text" size="small" icon={<Plus size={12} aria-hidden />} title={title} onClick={onClick} />
    ) : null;

  /** 分区头「N 待处理」（日常/任务区：阻塞会话常被「加载更多」收起，计数恒出；
   *  groupKey=null 表示该区不折叠（日常区全量平铺），直达只选中不调展开量） */
  const headBlocked = (groupKey: string | null, list: AgentSessionMeta[]) => {
    const n = blockedOf(list).length;
    return n > 0 ? <BlockedBadge count={n} onClick={() => goBlocked(groupKey, list)} /> : null;
  };

  /** 分区空态提示行（2026-12-03 用户口径：不用 disabled 承载——悬停不出禁用光标；
   *  窄栏单行省略改折行，提示读全。点击无动作（onMenuClick default 忽略） */
  const hintItem = (key: string, text: string): NonNullable<MenuProps['items']>[number] => ({
    key,
    label: (
      <Typography.Text
        type="secondary"
        style={{ fontSize: 12, display: 'block', whiteSpace: 'normal', wordBreak: 'break-word', lineHeight: 1.5 }}
      >
        {text}
      </Typography.Text>
    ),
  });

  const projKey = (path: string) => `proj:${path}`;
  const sessionKey = (id: string) => `session:${id}`;
  const limitOf = (groupKey: string) => sessionLimits[groupKey] ?? INITIAL_SESSION_LIMIT;

  /** 「加载更多」行（折叠后剩余条数提示；点击在 onMenuClick 按 more:<组key> 展开） */
  const moreItem = (groupKey: string, remaining: number): NonNullable<MenuProps['items']>[number] => ({
    key: `more:${groupKey}`,
    label: (
      <span style={{ display: 'inline-flex', verticalAlign: 'middle', alignItems: 'center', gap: 4, lineHeight: 1.4, fontSize: 12, color: token.colorPrimary }}>
        <ChevronDown size={12} aria-hidden />
        加载更多
        <span style={{ fontSize: 11, color: token.colorTextTertiary }}>（还有 {remaining} 条）</span>
      </span>
    ),
  });

  /** 会话子项折叠：只列前 N 条（初始 5 / 点过「加载更多」逐次 +10），其余收进「加载更多」 */
  const foldedSessionItems = (groupKey: string, list: AgentSessionMeta[], origin?: string): NonNullable<MenuProps['items']> => {
    const shown = list.slice(0, limitOf(groupKey));
    const children: NonNullable<MenuProps['items']> = shown.map((s) => ({
      key: sessionKey(s.id),
      title: s.title,
      label: (
        <SessionRowLabel
          s={s}
          embedded={isEmbeddedSession(s, embeddedIds)}
          unread={unreadBySession[s.id] !== undefined}
          origin={origin ?? '日常对话（无工作目录）'}
          active={s.id === activeId}
          renameRequest={renameRequest}
          onRename={onRenameSession}
          onOpenMenu={(anchor) => setCtx({ kind: 'session', s, scene: sceneOf(s), anchor })}
        />
      ),
    }));
    const remaining = list.length - shown.length;
    if (remaining > 0) children.push(moreItem(groupKey, remaining));
    return children;
  };

  /** 右键菜单 label（图标 + 文案 + data-action 锚点） */
  const menuLabel = (icon: ReactNode, label: string, action: string) => <MenuLabel icon={icon} label={label} action={action} />;

  /** 会话右键/⋯ 菜单（项目组/日常/任务三处通用；D44 §5.1） */
  const sessionMenuItems = (s: AgentSessionMeta): MenuProps['items'] => [
    { key: 'sm:open', label: menuLabel(<ExternalLink size={13} aria-hidden />, '打开会话', 'open') },
    { key: 'sm:rename', label: menuLabel(<Pencil size={13} aria-hidden />, '重命名', 'rename') },
    { key: 'sm:copyid', label: menuLabel(<Copy size={13} aria-hidden />, '复制会话 ID', 'copy-id') },
    {
      key: 'sm:reveal',
      disabled: !s.workspace,
      label: menuLabel(<FolderOpen size={13} aria-hidden />, s.workspace ? '在访达/资源管理器中显示工作目录' : '无工作目录', 'reveal'),
    },
    { key: 'sm:info', label: menuLabel(<Info size={13} aria-hidden />, '会话详情', 'info') },
    { type: 'divider' as const },
    { key: 'sm:delete', danger: true, label: menuLabel(<Trash2 size={13} aria-hidden />, '删除会话', 'delete') },
  ];

  /** 项目右键/⋯ 菜单（D44 §5.2）：移除登记仅登记行渲染（兜底行无 id 无从移除） */
  const projectMenuItems = (g: ProjectGroup): MenuProps['items'] => [
    { key: 'pm:reveal', label: menuLabel(<Folder size={13} aria-hidden />, '在访达/资源管理器中打开', 'reveal') },
    { key: 'pm:new', label: menuLabel(<Plus size={13} aria-hidden />, '在本项目新建会话', 'new-session') },
    { key: 'pm:copypath', label: menuLabel(<Copy size={13} aria-hidden />, '复制项目路径', 'copy-path') },
    { key: 'pm:info', label: menuLabel(<Info size={13} aria-hidden />, '项目详情', 'info') },
    { type: 'divider' as const },
    ...(g.id ? [{ key: 'pm:forget', danger: true as const, label: menuLabel(<Trash2 size={13} aria-hidden />, '移除项目登记', 'forget') }] : []),
  ];

  /** 菜单动作分派（D44 §4 INT-44-4..14）：先关菜单再执行（RowContextMenu 关闭语义
   *  独立，此处主动收起）；删除/移除登记只调页面层回调（危险确认在页面层） */
  const onCtxMenuClick: MenuProps['onClick'] = ({ key }) => {
    const t = ctx;
    setCtx(null);
    if (!t) return;
    if (t.kind === 'session') {
      const s = t.s;
      switch (key) {
        case 'sm:open':
          onSelect(s.id);
          break;
        case 'sm:rename':
          setRenameRequest((prev) => ({ id: s.id, nonce: (prev?.nonce ?? 0) + 1 }));
          break;
        case 'sm:copyid':
          copyToClipboard(s.id, '已复制会话 ID');
          break;
        case 'sm:reveal':
          void revealPath(s.workspace).catch((err: unknown) =>
            message.error(`打开工作目录失败（目录可能已被移动或删除）：${err instanceof Error ? err.message : String(err)}`),
          );
          break;
        case 'sm:info':
          setInfo({ kind: 'session', s, scene: t.scene });
          break;
        case 'sm:delete':
          onDeleteSession(s.id);
          break;
        default:
          break;
      }
      return;
    }
    const g = t.g;
    switch (key) {
      case 'pm:reveal':
        void revealPath(g.path).catch((err: unknown) =>
          message.error(`打开项目目录失败（目录可能已被移动或删除）：${err instanceof Error ? err.message : String(err)}`),
        );
        break;
      case 'pm:new':
        onNewProjectSession(g.path);
        break;
      case 'pm:copypath':
        copyToClipboard(g.path, '已复制项目路径');
        break;
      case 'pm:info':
        setInfo({ kind: 'project', g });
        break;
      case 'pm:forget':
        if (g.id) onForgetProject(g.id);
        break;
      default:
        break;
    }
  };

  const items: MenuProps['items'] = [
    {
      key: 'grp:projects',
      type: 'group',
      label: sectionHead(<FolderOpen size={12} aria-hidden />, '项目', headAct('添加项目（本地目录或 Git 仓库）', onOpenProject)),
      children:
        projectGroups.length === 0
          ? [hintItem('hint:no-proj', '还没有项目——点「+」添加（本地目录或 Git 仓库）')]
          : projectGroups.map((g, idx) => {
              return {
                key: projKey(g.path),
                title: g.path,
                label: (
                  // 块级 flex（2026-12-26 真机报修「首次加载项目名躲到把手下面，调一次栏宽
                  // 才恢复」）：此前是 inline-flex——原子行内盒落在 antd .ant-menu-title-content
                  // （overflow hidden + text-overflow ellipsis）的行盒里；init() 先落 sessions
                  // 再异步 loadWorkspaces()，项目行先按兜底行渲染（无把手），workspaces 到
                  // 后把手作为首子插入，WebKit 在这层「行盒+省略截断」结构下不重排兄弟位置
                  // （名称仍停在 x=0 被把手盖住），栏宽一变才整树重排。改块级 flex 后行直接
                  // 由父块排、子插入即触发自身 flex 重排，不再经过行盒/截断层。
                  // 路径不占行内位（hover title 查看全路径）；paddingInlineEnd 让出
                  // antd 折叠箭头占位（绝对定位 insetInlineEnd 16px + 宽 10px），16=⋯右缘
                  // 距箭头盒左缘 ~6px 视觉缝，+ ⋯ 箭头三图标收成一簇（2026-12-03 用户走查「分太开」）。
                  // 行右动作顺序（2026-12-03 用户拍板，回退 D44「+ 在行左」与字母块）：
                  // 名称 → + → ⋯ → 折叠/展开箭头（antd 箭头恒最右）
                  <span
                    className="bbc-agent-project-row"
                    data-project-idx={idx}
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      gap: 2,
                      minWidth: 0,
                      width: '100%',
                      paddingInlineEnd: 16,
                      lineHeight: 1.4,
                      // 拖动反馈（2026-12-22）：源行半透明；悬停目标行淡主色底=「松手换到
                      // 这个位置」（不画前/后插入线——moveProject 是换位语义，画线会误导）
                      ...(dragState && dragState.dragIdx !== idx && dragState.overIdx === idx
                        ? { background: token.colorPrimaryBg }
                        : {}),
                      ...(dragState?.dragIdx === idx ? { opacity: 0.4 } : {}),
                    }}
                    title={displayPath(g.path)}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      setCtx({ kind: 'project', g, anchor: { x: e.clientX, y: e.clientY } });
                    }}
                  >
                    {/* 拖动把手（2026-12-22）：登记行可拖换位；兜底行无把手。指针事件
                        自实现拖拽（2026-12-23 真机报修「拖拽无用」：Tauri 窗口缺省
                        dragDropEnabled 吞 HTML5 dragover/drop）；touch-action none 防触控
                        滚动抢事件，user-select none 防拖动中选中文字。
                        2026-12-26 真机再报修（0.1.48 装机首载仍遮挡）：02fdba6 的「块级
                        flex 子插入即重排」假设被 WKWebView 证伪——已布局 flex 容器首部
                        插入子节点同样不重排（名称停在 x=0 与把手重叠）。根治=结构不变性：
                        把手恒渲染（首载兜底行 visibility:hidden 占位），workspaces 回填
                        只切可见性——DOM 子树形状从首载起恒定，不存在「后插子节点」，
                        WebKit 无需重排；visibility:hidden 天然不吃指针，兜底行拖拽不可触发 */}
                    <span
                      data-testid="agent-project-grip"
                      title={g.id ? '拖动调整项目顺序' : undefined}
                      style={{
                        display: 'inline-flex',
                        color: token.colorTextQuaternary,
                        flexShrink: 0,
                        cursor: g.id ? 'grab' : 'default',
                        marginInlineEnd: 2,
                        touchAction: 'none',
                        userSelect: 'none',
                        visibility: g.id ? 'visible' : 'hidden',
                      }}
                      onPointerDown={onGripPointerDown(idx)}
                      onPointerMove={onGripPointerMove}
                      onPointerUp={onGripPointerUp}
                      onPointerCancel={onGripPointerUp}
                    >
                      <GripVertical size={13} aria-hidden />
                    </span>
                    <span
                      style={{
                        fontWeight: 600,
                        fontSize: 13,
                        flex: 1,
                        minWidth: 0,
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                        color: activeIn(g) ? token.colorPrimary : token.colorText,
                      }}
                    >
                      {g.name}
                    </span>
                    {/* 项目行活动徽标（2026-12-19 起）：阻塞=「N 待处理」warning，运行=
                        「N 运行中」主色，计数=该项目下全部活跃会话（折叠/展开同一口径）。
                        此前展开态只数「加载更多」收起的那部分——2026-12-31 用户报修
                        「6 个会话在跑、展开后只显 1 运行中」：5 行呼吸点 + 「1 运行中」
                        读起来像只跑了 1 个。点击直达优先不可见的那条（全可见则选第一条） */}
                    {(() => {
                      const blocked = blockedOf(g.sessions);
                      const running = runningOf(g.sessions);
                      const cut = isOpen(g) ? limitOf(projKey(g.path)) : 0;
                      const firstHidden = (list: AgentSessionMeta[]) => list.find((s) => g.sessions.indexOf(s) >= cut) ?? list[0];
                      return (
                        <>
                          {blocked.length > 0 ? (
                            <BlockedBadge
                              count={blocked.length}
                              onClick={() => openBlockedInProject(g, firstHidden(blocked))}
                              title={`${blocked.map((s) => `${s.title}（${blockedStatusText(s.status)}）`).join('\n')}`}
                            />
                          ) : null}
                          {running.length > 0 ? (
                            <RunBadge
                              count={running.length}
                              onClick={() => goActiveInProject(g, firstHidden(running))}
                              title={`${running.map((s) => `${s.title}（运行中）`).join('\n')}`}
                            />
                          ) : null}
                        </>
                      );
                    })()}
                    <Button
                      variant="text"
                      size="small"
                      icon={<Plus size={12} aria-hidden />}
                      title="在本项目新建会话"
                      style={{ ...ROW_BTN_STYLE, flexShrink: 0 }}
                      onClick={(e) => {
                        e.stopPropagation();
                        onNewProjectSession(g.path);
                      }}
                    />
                    {/* 行右常驻 ⋯：与右键同一份菜单（发现性通道） */}
                    <Button
                      variant="text"
                      size="small"
                      icon={<MoreHorizontal size={12} aria-hidden />}
                      title="项目操作（右键同款菜单）"
                      style={{ ...ROW_BTN_STYLE, flexShrink: 0, color: token.colorTextTertiary }}
                      onClick={(e) => {
                        e.stopPropagation();
                        const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
                        setCtx({ kind: 'project', g, anchor: { x: r.left, y: r.bottom + 2 } });
                      }}
                    />
                  </span>
                ),
                children:
                  g.sessions.length === 0
                    ? [hintItem(`hint:${g.path}`, '暂无会话——点项目行上的 + 新建')]
                    : foldedSessionItems(projKey(g.path), g.sessions),
              };
            }),
    },
    {
      key: 'grp:daily',
      type: 'group',
      label: sectionHead(
        <MessageSquare size={12} aria-hidden />,
        '日常对话',
        headBlocked(null, chatSessions),
      ),
      children:
        chatSessions.length === 0
          ? [hintItem('hint:no-daily', '在私聊/群聊里 @Agent 或点聊天头 🤖 即产生对应会话')]
          : chatSessions.map((s) => ({
              key: sessionKey(s.id),
              title: s.title,
              label: (
                <SessionRowLabel
                  s={s}
                  embedded={isEmbeddedSession(s, embeddedIds)}
                  unread={unreadBySession[s.id] !== undefined}
                  origin="IM 来源 · 无工作目录"
                  active={s.id === activeId}
                  renameRequest={renameRequest}
                  onRename={onRenameSession}
                  onOpenMenu={(anchor) => setCtx({ kind: 'session', s, scene: sceneOf(s), anchor })}
                />
              ),
            })),
    },
    {
      key: 'grp:tasks',
      type: 'group',
      label: sectionHead(
        <ListTodo size={12} aria-hidden />,
        '任务',
        // 与项目区头同款：+ 新建在分区头最右（extra），阻塞徽标贴标题（after）——
        // 059cae6 加徽标时把 + 挤到标题旁，2026-12-18 用户报修换回
        headAct('新建任务会话', onNewTask),
        headBlocked(TASKS_GROUP_KEY, taskSessions),
      ),
      // 任务会话（+ 新建即落此区）；子 agent run 记录不在左栏（右栏内容坞按会话归属展示）
      // 2026-11-19：超过 5 条折叠，点「加载更多」逐次展开
      // 空态无提示行（2026-12-03 用户拍板去掉「点右上 + 新建…子任务过程…」提示——
      // 组头「任务」与 + 新建入口自解释，空谈子任务查看方式反而是噪音）
      children: taskSessions.length === 0 ? [] : foldedSessionItems(TASKS_GROUP_KEY, taskSessions, '任务会话 · 无工作目录'),
    },
  ];

  const openKeys = projectGroups.filter(isOpen).map((g) => projKey(g.path));
  const onOpenChange = (keys: string[]) => {
    // 项目分组展开态收敛回 collapsed 记录（默认展开=未记录）
    const open = new Set(keys);
    // 收起的分组重置「加载更多」——重新展开回到最近 5 条（用户口径 2026-11-19）
    const wasOpen = new Set(openKeys);
    setSessionLimits((prev) => {
      const next = { ...prev };
      let changed = false;
      for (const g of projectGroups) {
        const k = projKey(g.path);
        if (wasOpen.has(k) && !open.has(k) && next[k] !== undefined) {
          delete next[k];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
    const next: Record<string, boolean> = Object.fromEntries(projectGroups.map((g) => [g.path, !open.has(projKey(g.path))]));
    setCollapsed(next);
    persistProjectFolds(next);
  };

  const onMenuClick: MenuProps['onClick'] = ({ key }) => {
    if (key.startsWith('session:')) {
      onSelect(key.slice('session:'.length));
      return;
    }
    if (key.startsWith('more:')) {
      // 加载更多：该分组（proj:<path> / tasks）展开量 +10
      const groupKey = key.slice('more:'.length);
      setSessionLimits((prev) => ({ ...prev, [groupKey]: (prev[groupKey] ?? INITIAL_SESSION_LIMIT) + LOAD_MORE_STEP }));
      return;
    }
    // 分组标签/提示行不响应
  };

  return (
    <>
      <Flex align="center" justify="space-between" style={{ padding: '8px 12px', borderBottom: `1px solid ${token.colorBorderSecondary}` }}>
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
          <Typography.Text strong style={{ fontSize: 13 }}>
            会话
          </Typography.Text>
          {/* 全局阻塞计数：哪个会话正等你处理一眼可见（2026-12-10）——点开直达第一个 */}
          <BlockedBadge count={blockedTotal} onClick={goFirstBlocked} />
        </span>
        {onCollapse ? (
          <Button variant="text" size="small" icon={<PanelLeftClose size={15} aria-hidden />} onClick={onCollapse} title="折叠会话列表" />
        ) : null}
      </Flex>
      {createError ? <Alert type="error" showIcon message={createError} style={{ margin: '8px 12px 0' }} /> : null}
      <div ref={scrollRef} style={{ flex: 1, overflowY: 'auto', minHeight: 0, padding: '4px 0' }}>
        <ConfigProvider
          theme={{
            components: {
              Menu: {
                // 行高（2026-11-24 用户口径「40px 太高」）：会话项/加载更多/提示行收
                // 28 定高、行距 2（antd 默认 4——此前实际行距 40+4×2=48）；项目行
                // （SubMenu 标题）共用此 token，global.css .bbc-agent-menu 单独差分 32
                itemHeight: 28,
                itemMarginBlock: 2,
              },
            },
          }}
        >
          <Menu
            mode="inline"
            className="bbc-agent-menu"
            style={{ borderInlineEnd: 'none' }}
            // 子项缩进（2026-11-20 用户口径「项目里的会话离左边太远」）：rc-menu inline 模式
            // 每层缩进 = level × inlineIndent，默认 24——项目分组下的会话是二级（level 1）
            // 即 24px，观感离左缘过远；一级项恒为 0 不受影响，收 12 对齐 zcode 树形缩进
            // （D44 后项目子菜单行另有引导线对齐缩进，见 global.css：48px !important 覆盖）
            inlineIndent={12}
            items={items}
            selectedKeys={activeId ? [sessionKey(activeId)] : []}
            openKeys={openKeys}
            onOpenChange={onOpenChange}
            onClick={onMenuClick}
          />
        </ConfigProvider>
      </div>
      {/* D44：右键/⋯ 菜单（portal）+ 会话/项目详情弹窗（组件内自治，非页面层） */}
      <RowContextMenu
        anchor={ctx?.anchor ?? null}
        items={ctx ? (ctx.kind === 'session' ? sessionMenuItems(ctx.s) : projectMenuItems(ctx.g)) : []}
        onMenuClick={onCtxMenuClick}
        onClose={() => setCtx(null)}
      />
      <SessionInfoModal target={info} onClose={() => setInfo(null)} />
      <ProjectInfoModal target={info} workspaces={workspaces} onClose={() => setInfo(null)} />
      {/* 底部横条整条退役（2026-11-25 用户口径：宿主桥徽标与「Agent 设置」按钮均不展示——设置入口在域二级导航 /agent/settings */}
    </>
  );
});
