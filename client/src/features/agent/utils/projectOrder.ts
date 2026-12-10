/**
 * 工作台左栏项目区排序（2026-12-22 用户报修「项目列表不该跟随会话时序」）：
 * 口径=登记表加入顺序（agent_workspace.created_at 升序=先加入在前），用户拖动
 * 换位后以 localStorage 记录的显式序覆盖；未登记的兜底项目（会话带路径、登记表
 * 查不到——只在「移除登记」后残留或早期老数据时出现）固定沉底、按路径名排，
 * 不参与拖动排序（用户拍板：临时态不该占用户可调的位置）。
 *
 * 为什么不沿用 workspace.list 的 last_opened_at 倒序：那是「最近使用」口径，
 * 每打开一次项目就换位，与「加入顺序」相悖；store 的 registerProject 同样按
 * lastOpenedAt 排，一并退役。
 */

/** 拖动序持久化 key（值为项目路径数组，只含登记项目；越靠前越靠上） */
export const PROJECT_ORDER_KEY = 'bbc:agent-project-order';

export interface ProjectOrderItem {
  id?: string;
  path: string;
  name: string;
}

export function readProjectOrder(): string[] {
  try {
    const raw = localStorage.getItem(PROJECT_ORDER_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    return Array.isArray(parsed) ? parsed.filter((p): p is string => typeof p === 'string') : [];
  } catch {
    return [];
  }
}

export function persistProjectOrder(paths: string[]): void {
  try {
    localStorage.setItem(PROJECT_ORDER_KEY, JSON.stringify(paths));
  } catch {
    /* localStorage 不可用静默——仅本次会话生效 */
  }
}

/**
 * 排登记项目：显式序（拖动记录）优先，未记录的按加入时间插入。
 * - 记录里的路径按记录序排；记录外的登记项目按 createdAt 升序接在后面
 * - 记录里已不存在的路径（项目移除登记后）忽略
 * 记录与 createdAt 都缺失（如老壳）时保持传入顺序（=workspace.list 原序）
 */
export function sortProjects<T extends ProjectOrderItem>(
  items: T[],
  order: string[],
  createdAtOf: (item: T) => number | undefined,
): T[] {
  const rank = new Map<string, number>();
  order.forEach((p, i) => rank.set(p, i));
  const recorded = items.filter((it) => rank.has(it.path));
  const unrecorded = items.filter((it) => !rank.has(it.path));
  recorded.sort((a, b) => (rank.get(a.path) ?? 0) - (rank.get(b.path) ?? 0));
  unrecorded.sort((a, b) => (createdAtOf(a) ?? 0) - (createdAtOf(b) ?? 0));
  return [...recorded, ...unrecorded];
}

/**
 * 拖动换位：把索引 from 的项移到索引 to（目标位=松手时鼠标所在行的位）。
 * from<to 时目标位实际要 -1（移除自身后后续索引整体前移一位）
 */
export function moveProject(paths: string[], from: number, to: number): string[] {
  if (from === to || from < 0 || to < 0 || from >= paths.length || to >= paths.length) return paths;
  const next = paths.slice();
  const [moved] = next.splice(from, 1);
  next.splice(to, 0, moved);
  return next;
}
