/**
 * 工具家族分类（D33 §3.5）：classifyTool 按内置 snake_case 工具名映射到
 * 渲染家族；家族决定头部动作词/图标/关键参数提取与展开体形态（编辑=红绿
 * diff、终端=$命令+输出块、MCP=server 徽标拆解……）。未识别落 generic 兜底。
 * 本产品无删除文件工具（安全设计）。
 */

import {
  Brain,
  Eye,
  FilePen,
  FilePlus,
  FileSearch,
  FileText,
  Globe,
  HelpCircle,
  ListChecks,
  Plug,
  Radar,
  Search,
  Terminal,
  Wrench,
  type LucideIcon,
} from 'lucide-react';

export type ToolFamily =
  | 'fileRead'
  | 'fileWrite'
  | 'fileEdit'
  | 'search'
  | 'terminal'
  | 'web'
  | 'memory'
  | 'ask'
  | 'plan'
  | 'mcp'
  | 'internal'
  | 'generic';

export interface ToolFamilyMeta {
  family: ToolFamily;
  /** 头部动作词（中文；memory 按具体工具细分） */
  label: string;
  icon: LucideIcon;
}

/** MCP 工具名拆解：`mcp.{server}.{tool}` */
export function splitMcpName(tool: string): { server: string; rest: string } | null {
  if (tool.startsWith('mcp.')) {
    const parts = tool.split('.');
    if (parts.length >= 3) return { server: parts[1], rest: parts.slice(2).join('.') };
    return { server: parts[1] ?? '', rest: parts.slice(2).join('.') };
  }
  return null;
}

const MEMORY_LABELS: Record<string, string> = {
  memory_save: '记忆保存',
  memory_forget: '记忆移除',
  memory_read: '记忆读取',
  progress_update: '进度更新',
};

const INTERNAL_TOOLS = new Set(['subagent.adjust', 'subagent.cancel']);

/** 工具名 → 家族元信息 */
export function classifyTool(tool: string): ToolFamilyMeta {
  if (tool === 'skill') return { family: 'generic', label: '技能', icon: Wrench }; // 实际渲染走 SkillCard，此分支不达
  if (splitMcpName(tool)) return { family: 'mcp', label: 'MCP', icon: Plug };
  if (INTERNAL_TOOLS.has(tool)) return { family: 'internal', label: '内部', icon: Radar };
  switch (tool) {
    case 'read_file':
      return { family: 'fileRead', label: '读取', icon: FileText };
    case 'list_dir':
      return { family: 'fileRead', label: '列目录', icon: FileText };
    case 'write_file':
      return { family: 'fileWrite', label: '写入', icon: FilePlus };
    case 'edit_file':
      return { family: 'fileEdit', label: '编辑', icon: FilePen };
    case 'glob_files':
      return { family: 'search', label: '找文件', icon: FileSearch };
    case 'grep_files':
      return { family: 'search', label: '搜内容', icon: Search };
    case 'run_command':
      return { family: 'terminal', label: '终端', icon: Terminal };
    case 'http_fetch':
      return { family: 'web', label: '网络', icon: Globe };
    case 'ask_user':
      return { family: 'ask', label: '提问', icon: HelpCircle };
    case 'todo':
      // 会话级计划清单（D42 §4.8）：运行中由会话动态入口（D43，头部右上角）展示、收口后
      // 留回合内计划块（PlanBlock）记录，不逐张出卡；右栏子 agent 流里没有这个工具
      return { family: 'plan', label: '计划', icon: ListChecks };
    case 'spawn_subagents':
      // 子 agent 通用派发入口（2026-11-26 起由主 Agent 显式工具调用发起）。成功不出卡
      // （2026-12-26 用户口径「调到哪个子 agent 就展示那个子 agent」：TurnBlock 与 IM
      // stagesFromStream 剔除，子任务行各自代表）；这里只服务派发失败（参数错/未知
      // 类型）的卡——动作词「派发子 agent」，头部关键参数=任务条数
      return { family: 'generic', label: '派发子 agent', icon: Radar };
    case 'vision_analyze':
      // 图片识别（2026-12-02 转述路径）：结果=图片的文字描述，走 generic 展开
      // （参数行 + 描述正文）；头部关键参数=图片路径（generic 首个字符串值）
      return { family: 'generic', label: '看图', icon: Eye };
    default:
      break;
  }
  if (MEMORY_LABELS[tool]) return { family: 'memory', label: MEMORY_LABELS[tool], icon: Brain };
  return { family: 'generic', label: tool, icon: Wrench };
}

/** args 取首个字符串值（按候选键序） */
function pickStr(args: Record<string, unknown>, keys: string[]): string | undefined {
  for (const k of keys) {
    const v = args[k];
    if (typeof v === 'string' && v) return v;
    if (Array.isArray(v) && v.length > 0 && typeof v[0] === 'string') return v.join(' ');
  }
  return undefined;
}

/** progress_update 头行：五段按非空段计数 */
function progressHead(args: Record<string, unknown>): string | undefined {
  const LABELS: Array<[string, string]> = [
    ['done', '已做'],
    ['todo', '待办'],
    ['blockers', '阻塞'],
    ['decisions', '决策'],
    ['pitfalls', '坑'],
  ];
  const parts = LABELS.flatMap(([k, label]) => {
    const n = Array.isArray(args[k]) ? (args[k] as unknown[]).length : 0;
    return n > 0 ? [`${label} ${n}`] : [];
  });
  return parts.length > 0 ? parts.join(' · ') : undefined;
}

/** todo 头行：条数与完成数 */
function planHead(args: Record<string, unknown>): string | undefined {
  const items = Array.isArray(args.items) ? (args.items as Array<{ status?: unknown }>) : [];
  if (items.length === 0) return '清空计划';
  const done = items.filter((it) => it?.status === 'completed').length;
  return `${items.length} 项 · 已完成 ${done}`;
}

/** 头部行内关键参数（单行截断展示）：路径/查询/命令/URL…… */
export function toolHeadParam(tool: string, args: Record<string, unknown>): string | undefined {
  // 派发子 agent：关键参数=任务条数（tasks 是对象数组，generic 分支按「首个字符串值」取不到）
  if (tool === 'spawn_subagents') {
    const n = Array.isArray(args.tasks) ? args.tasks.length : 0;
    return n > 0 ? `${n} 个子任务` : undefined;
  }
  const meta = classifyTool(tool);
  switch (meta.family) {
    case 'fileRead':
    case 'fileWrite':
    case 'fileEdit':
      return pickStr(args, ['path', 'file_path', 'absolute_path']);
    case 'search':
      return pickStr(args, ['query', 'pattern', 'q', 'path']);
    case 'terminal':
      return pickStr(args, ['command', 'cmd']);
    case 'web':
      return pickStr(args, ['url', 'input', 'query']);
    case 'memory':
    case 'ask':
      if (tool === 'progress_update') {
        // 台账增量（D42 §4.3）：五段数组按非空段计数（「已做 2 · 待办 1」）——
        // pickStr 对数组只会拼接首段全文
        return progressHead(args);
      }
      // 记忆保存/移除：头行带条目标题（title / contains）——此前只取 name、
      // memory_type 等 memory_save 都不传的字段，头行只有动作词看不出存了什么
      return pickStr(args, ['title', 'contains', 'name', 'memory_type', 'question']);
    case 'plan':
      return planHead(args);
    case 'mcp': {
      const m = splitMcpName(tool);
      return m?.rest || tool;
    }
    case 'internal':
    case 'generic':
    default: {
      // 现口径（toolCallCommand 同语义）：首个字符串参数
      const v = Object.values(args).find((x): x is string => typeof x === 'string' && !!x);
      return v || undefined;
    }
  }
}

/** 写入类内容规模（头部 `· N 行`）：args.content 行数 */
export function contentScale(args: Record<string, unknown>): { lines: number; chars: number } | null {
  const c = args.content ?? args.contents;
  if (typeof c !== 'string' || !c) return null;
  const lines = c.split('\n').length;
  return { lines, chars: [...c].length };
}

/** 编辑类 diff 取参 */
export function editDiffArgs(args: Record<string, unknown>): { oldText?: string; newText?: string } {
  const oldText = pickStr(args, ['old', 'oldStr']);
  const newText = pickStr(args, ['new', 'newStr']);
  return { oldText, newText };
}
