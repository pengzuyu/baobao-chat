/**
 * 工作台左栏：项目/日常对话/任务三分区（2026-11-11 在 D19 两分区上增任务区，ZCode 同款形态）：
 * - 项目区：登记表（workspace.list）∪ 会话中出现的目录兜底；项目行（仅名称，
 *   不带会话数——2026-11-20 用户口径；路径不占行内位、hover title 查看全路径）
 *   可折叠内嵌该项目会话；行内动作=新会话/移除登记
 * - 日常对话区：workspace='' 且 IM 来源（embeddedIds 命中，💬 徽标，标题=「与xxx的对话」/
 *   「xxx · 群聊」）的会话平铺；2026-11-17 收窄——工作台建的空目录会话改落任务区
 * - 任务区：任务会话（workspace='' 非 IM 来源——含任务区「+」新建与历史数据）平铺
 *   （2026-11-19：**run 记录整块移出左栏**——子 agent 过程归右栏内容坞，按主会话
 *   归属/隔离；左栏只留会话本身）
 * - 顶部双入口：[+ 新建任务会话（任务区头）] [打开项目目录（项目区头，plugin-dialog 目录选择）]
 * - 会话项（2026-11-24 单行化）：状态点 + 跑马灯标题（超宽悬停滚动——同日二修「不是
 *   超宽就滚，鼠标放上去才滚」）+ 状态 chip + 行末相对时间——悬停时时间位切换为
 *   重命名/删除 动作（行内编辑改名、删除弹危险确认）
 * - 六态由父层推导后传入（loading/empty/error/offline 走 StateView）
 * D26-O4：列表体→antd Menu（分组标签=分区头、SubMenu=项目分组、选中态=活跃会话），
 * 状态点→Badge、chip→Tag、失败条→Alert、底部链接内联化（agent-session-item/agent-proj-*
 * /agent-task-item/agent-sublink 等自研样式退役）。
 * 行高（2026-11-24 单行化改版）：此前双行 label（标题+时间上下两行）撑高整列表
 * （用户报修「列表高度太大」）——时间挪行末、悬停让位动作钮后单行化；同日二修
 * 「40px 还是太高」：Menu token 会话项/加载更多/提示行收 28 定高 + 行距
 * itemMarginBlock 2（antd 默认 4，40+4×2 实际行距 48）；项目行（SubMenu 标题）
 * 单独 32（global.css .bbc-agent-menu 差分——600 字重项目名+行内双钮略高留呼吸）；
 * 各 label 统一 inline-flex + verticalAlign:middle + lineHeight 1.4 自管行高。
 * 会话折叠（2026-11-19 用户口径，历史会话长期占位）：项目分组/任务区默认只列最近
 * INITIAL_SESSION_LIMIT(5) 条，其余收成「加载更多（还有 N 条）」，每次点击再放
 * LOAD_MORE_STEP(10) 条；项目分组收起→展开重置回 5 条，左栏整体收起会卸载本组件、
 * 重新展开同样回到初始态（日常对话区不在本次折叠口径内）。
 * 项目分组展开/收起态持久化（2026-11-25 用户口径「重开工作台不应默认全展开」）：
 * localStorage bbc:agent-sessions:collapsed-groups（key=项目路径，未记录=默认展开），
 * 重开/重启恢复上次状态。
 */

import { memo, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Alert, Badge, ConfigProvider, Flex, Input, Menu, Tag, Typography, theme } from 'antd';
import type { MenuProps } from 'antd';
import { Bot, ChevronDown, FolderOpen, ListTodo, MessageSquare, PanelLeftClose, Pencil, Plus, Trash2 } from 'lucide-react';
import type { AgentSessionMeta, AgentWorkspaceInfo } from '../bridge/types';
import { SESSION_STATUS_LABELS } from '../bridge/types';
import { Button } from '../../../shared/ui/Button';
import { formatListTime } from '../../../shared/utils/time';
import { displayPath } from '../utils/displayPath';
import { embeddedSessionIds } from '../../im/agent/embedded';
import { useAgentStore } from '../store/agent';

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

/** 会话行 label（2026-11-24 单行化）：状态点 + 💬来源标 + 跑马灯标题 + 状态 chip +
 *  行末时间（悬停切换为 重命名/删除 动作位——WeChat 同款位复用，不额外占宽）。
 *  重命名=行内编辑（Enter 提交/Esc 取消/失焦提交，限长 60 对齐 RT rename 截断）；
 *  删除只触发回调，危险确认弹窗在页面层。origin=无 workspace 时的来源文案。
 *  2026-11-27 用户拍板：空闲不显状态（点/chip/悬停提示都不出「空闲」字样，行归纯标题+时间），
 *  其余状态（运行/等待/暂停/错误/已结束）照常显示。
 *  2026-12-02 用户口径：运行/子任务并行只留呼吸点（主色，随主题色变）、不出「运行中」文字；
 *  回合在没在看的会话里收口（unread）→ idle 态换成主题内第二强调色点（--bbc-secondary，
 *  同样随主题色变），悬停提示带「有新回复」；需要审批/等你回答才出文字 chip */
function SessionRowLabel({
  s,
  embedded,
  unread,
  origin,
  onRename,
  onDelete,
}: {
  s: AgentSessionMeta;
  embedded: boolean;
  /** 回合已收口但用户未打开过（store unreadBySession；打开即清） */
  unread: boolean;
  origin: string;
  onRename: (id: string, title: string) => void;
  onDelete: (id: string) => void;
}) {
  const { token } = theme.useToken();
  const [hover, setHover] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState('');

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
        style={{ display: 'inline-flex', verticalAlign: 'middle', alignItems: 'center', width: '100%', lineHeight: 1.4 }}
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
      style={{ display: 'inline-flex', verticalAlign: 'middle', alignItems: 'center', gap: 8, minWidth: 0, width: '100%', lineHeight: 1.4 }}
      title={`${s.title}${statusText ? ` · ${statusText}` : ''}${showUnread ? ' · 有新回复' : ''} · ${s.workspace ? displayPath(s.workspace) : origin}`}
      onMouseEnter={() => setHover(true)}
      onMouseLeave={() => setHover(false)}
    >
      {/* 未读点走 --bbc-secondary（随 accent 注入，Badge 非预设色→内联 background）；
          其余态走 antd 预设 status（processing=colorInfo=主色呼吸，同样随 accent） */}
      {showDot ? (
        showUnread ? <Badge color="var(--bbc-secondary)" /> : <Badge status={statusBadge(s.status)} />
      ) : null}
      {embedded ? (
        <span title="来自聊天会话（IM @Agent）" style={{ color: token.colorPrimary, display: 'inline-flex', flexShrink: 0 }}>
          <Bot size={11} aria-hidden />
        </span>
      ) : null}
      <MarqueeTitle text={s.title} />
      {statusText ? (
        <Tag color={statusTagColor(s.status)} style={{ marginInlineEnd: 0, fontSize: 10, lineHeight: '16px', paddingInline: 4, flexShrink: 0 }}>
          {statusText}
        </Tag>
      ) : null}
      {hover ? (
        <span style={{ display: 'inline-flex', gap: 2, flexShrink: 0 }} onClick={(e) => e.stopPropagation()}>
          <Button
            variant="text"
            size="small"
            icon={<Pencil size={12} aria-hidden />}
            title="重命名"
            onClick={() => {
              setDraft(s.title);
              setEditing(true);
            }}
          />
          <Button variant="text" size="small" danger icon={<Trash2 size={12} aria-hidden />} title="删除会话（不可恢复）" onClick={() => onDelete(s.id)} />
        </span>
      ) : (
        <Typography.Text type="secondary" style={{ fontSize: 11, flexShrink: 0, whiteSpace: 'nowrap' }}>
          {formatListTime(s.updatedAt)}
        </Typography.Text>
      )}
    </span>
  );
}

/** 项目展示行（登记表行 ∪ 会话路径兜底行的统一形状） */
interface ProjectGroup {
  /** 登记表 id（有则可移除；兜底行 undefined） */
  id?: string;
  name: string;
  path: string;
  sessions: AgentSessionMeta[];
}

/** 会话折叠口径（2026-11-19）：默认只显示最近 5 条，点「加载更多」每次再放 10 条 */
const INITIAL_SESSION_LIMIT = 5;
const LOAD_MORE_STEP = 10;
/** 任务区折叠计数的 storage key（项目分组用 proj:<path>） */
const TASKS_GROUP_KEY = 'tasks';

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
  /** 打开项目目录（项目区 + 按钮；页面层弹系统目录选择框，选完登记+建会话） */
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

  // 项目分组：登记表 ∪ 会话出现的路径（登记表顺序优先=最近打开在前）
  const { projectGroups, dailySessions } = useMemo(() => {
    const daily: AgentSessionMeta[] = [];
    const byPath = new Map<string, ProjectGroup>();
    for (const w of workspaces) {
      byPath.set(w.path, { id: w.id, name: w.name, path: w.path, sessions: [] });
    }
    for (const s of sessions) {
      if (!s.workspace) {
        daily.push(s);
        continue;
      }
      // 兜底组名按 / 与 \ 双切（Windows 反斜杠路径 split('/') 切不开，
      // 整条绝对路径会被当组名显示——2026-11-23 用户报修「同项目出现两个」的伴生症状）
      const group = byPath.get(s.workspace) ?? { name: s.workspace.split(/[\\/]/).filter(Boolean).pop() ?? '项目', path: s.workspace, sessions: [] };
      group.sessions.push(s);
      byPath.set(s.workspace, group);
    }
    const groups = [...byPath.values()].sort((a, b) => {
      const at = a.sessions[0]?.updatedAt ?? 0;
      const bt = b.sessions[0]?.updatedAt ?? 0;
      return bt - at;
    });
    return { projectGroups: groups, dailySessions: daily };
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
  const activeIn = (g: ProjectGroup) => g.sessions.some((s) => s.id === activeId);
  const isOpen = (g: ProjectGroup) => (collapsed[g.path] === undefined ? true : !collapsed[g.path]);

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

  /** 分区空态提示行（disabled 项承载次要文字） */
  const hintItem = (key: string, text: string): NonNullable<MenuProps['items']>[number] => ({
    key,
    disabled: true,
    label: (
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
          onRename={onRenameSession}
          onDelete={onDeleteSession}
        />
      ),
    }));
    const remaining = list.length - shown.length;
    if (remaining > 0) children.push(moreItem(groupKey, remaining));
    return children;
  };

  const items: MenuProps['items'] = [
    {
      key: 'grp:projects',
      type: 'group',
      label: sectionHead(<FolderOpen size={12} aria-hidden />, '项目', headAct('打开项目目录（选择工作目录做代码开发）', onOpenProject)),
      children:
        projectGroups.length === 0
          ? [hintItem('hint:no-proj', '还没有项目——点「打开项目」选一个代码目录')]
          : projectGroups.map((g) => ({
              key: projKey(g.path),
              title: g.path,
              label: (
                // 路径不占行内位（hover title 查看全路径）；paddingInlineEnd 让出
                // antd 折叠箭头占位（绝对定位 insetInlineEnd 16px + 宽 10px），防与行尾动作钮重叠
                <span
                  style={{ display: 'inline-flex', verticalAlign: 'middle', alignItems: 'center', gap: 6, minWidth: 0, width: '100%', paddingInlineEnd: 30, lineHeight: 1.4 }}
                  title={displayPath(g.path)}
                >
                  <span
                    style={{
                      fontWeight: 600,
                      flex: '0 1 auto',
                      minWidth: 0,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                      color: activeIn(g) ? token.colorPrimary : undefined,
                    }}
                  >
                    {g.name}
                  </span>
                  <span style={{ flex: 1 }} />
                  {/* 行内动作：新会话/移除登记（原 hover 显隐，改常显小图标钮）；
                      会话数不显示在项目行（2026-11-20 用户口径） */}
                  <span style={{ display: 'inline-flex', gap: 2, flexShrink: 0 }} onClick={(e) => e.stopPropagation()}>
                    <Button
                      variant="text"
                      size="small"
                      icon={<Plus size={12} aria-hidden />}
                      title="在本项目新建会话"
                      onClick={(e) => {
                        e.stopPropagation();
                        onNewProjectSession(g.path);
                      }}
                    />
                    {g.id ? (
                      <Button
                        variant="text"
                        size="small"
                        danger
                        icon={<Trash2 size={12} aria-hidden />}
                        title="移除项目登记（不影响会话与记忆）"
                        onClick={(e) => {
                          e.stopPropagation();
                          onForgetProject(g.id as string);
                        }}
                      />
                    ) : null}
                  </span>
                </span>
              ),
              children:
                g.sessions.length === 0
                  ? [hintItem(`hint:${g.path}`, '暂无会话——点项目行上的 + 新建')]
                  : foldedSessionItems(projKey(g.path), g.sessions),
            })),
    },
    {
      key: 'grp:daily',
      type: 'group',
      label: sectionHead(<MessageSquare size={12} aria-hidden />, '日常对话'),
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
                  onRename={onRenameSession}
                  onDelete={onDeleteSession}
                />
              ),
            })),
    },
    {
      key: 'grp:tasks',
      type: 'group',
      label: sectionHead(<ListTodo size={12} aria-hidden />, '任务', headAct('新建任务会话', onNewTask)),
      // 任务会话（+ 新建即落此区）；子 agent run 记录不在左栏（右栏内容坞按会话归属展示）
      // 2026-11-19：超过 5 条折叠，点「加载更多」逐次展开
      children:
        taskSessions.length === 0
          ? [hintItem('hint:no-task', '点右上 + 新建任务会话；子任务过程点子任务卡「查看过程」在右栏查看')]
          : foldedSessionItems(TASKS_GROUP_KEY, taskSessions, '任务会话 · 无工作目录'),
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
        <Typography.Text strong style={{ fontSize: 13 }}>
          会话
        </Typography.Text>
        {onCollapse ? (
          <Button variant="text" size="small" icon={<PanelLeftClose size={15} aria-hidden />} onClick={onCollapse} title="折叠会话列表" />
        ) : null}
      </Flex>
      {createError ? <Alert type="error" showIcon message={createError} style={{ margin: '8px 12px 0' }} /> : null}
      <div style={{ flex: 1, overflowY: 'auto', minHeight: 0, padding: '4px 0' }}>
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
            inlineIndent={12}
            items={items}
            selectedKeys={activeId ? [sessionKey(activeId)] : []}
            openKeys={openKeys}
            onOpenChange={onOpenChange}
            onClick={onMenuClick}
          />
        </ConfigProvider>
      </div>
      {/* 底部横条整条退役（2026-11-25 用户口径：宿主桥徽标与「Agent 设置」按钮均不展示——设置入口在域二级导航 /agent/settings */}
    </>
  );
});
