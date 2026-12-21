/**
 * 完成通知双档（D16 P1-6 + 14 篇 §3.3 OQ-C32）：
 * - 本地档：工作台不可见（非 /agent 路由或窗口最小化）弹系统通知；
 * - 跨端档：run 终态上报服务端 notify 域（POST /notify/agent-tasks）→
 *   agent.task.completed 推其它在线设备 + 通知中心落卡（kind=agent_done）。
 * 降级：非 Tauri 宿主/权限拒绝/插件缺失/上报失败一律静默（通知是增益不是依赖）。
 * D12：弹通知前查服务端通知偏好（/me/notify-pref，60s 内存缓存）——免打扰
 * 时段（all-day 恒静默 / work-night 22:00-08:00）与 msg_notify 总开关静默
 * 系统通知（红点/通知中心照常）；取偏好失败按默认放行（增益不阻断）。
 */

import { isPermissionGranted, onAction, requestPermission, sendNotification } from '@tauri-apps/plugin-notification';
import { http } from '../../../shared/api/http';
import { isTauriAvailable } from './tauri';

/** 工作台是否可见（路由在 agent 域且页面未隐藏） */
export function workbenchVisible(): boolean {
  if (typeof document !== 'undefined' && document.hidden) return false;
  return typeof window !== 'undefined' && window.location.pathname.startsWith('/agent');
}

/**
 * 用户是否正对着应用（窗口有焦点且页面未被隐藏）。
 * info 类桌面通知此时静默——应用内红点/角标/语音已足够，弹窗只增打扰；
 * 窗口在后台/最小化才是「角标看不见」的真实场景（2026-12-28 用户报修口径）。
 */
export function foregroundActive(): boolean {
  if (typeof document === 'undefined') return false;
  return !document.hidden && document.hasFocus();
}

// ── 通知偏好（D12：60s 内存缓存；失败按默认双开+off 放行）──

interface LightNotifyPref {
  msg_notify: boolean;
  mention_notify: boolean;
  dnd_range: 'off' | 'work-night' | 'all-day';
}

let prefCache: { at: number; pref: LightNotifyPref } | null = null;
const PREF_TTL_MS = 60_000;

/** 用户当前偏好（缓存兜底；离线/失败回落默认） */
async function currentPref(): Promise<LightNotifyPref> {
  const def: LightNotifyPref = { msg_notify: true, mention_notify: true, dnd_range: 'off' };
  if (prefCache && Date.now() - prefCache.at < PREF_TTL_MS) return prefCache.pref;
  try {
    const p = await http.get<LightNotifyPref>('/me/notify-pref');
    prefCache = {
      at: Date.now(),
      pref: { msg_notify: p.msg_notify, mention_notify: p.mention_notify, dnd_range: p.dnd_range },
    };
    return prefCache.pref;
  } catch {
    return def;
  }
}

/** 偏好缓存失效（设置页保存后 invalidate 由查询失效触发；此处 60s 自然过期兜底） */
export function invalidateNotifyPrefCache(): void {
  prefCache = null;
}

/** dnd 判定（本地时区；all-day 恒真 / work-night 22:00-08:00 跨夜） */
function dndActive(range: LightNotifyPref['dnd_range']): boolean {
  if (range === 'all-day') return true;
  if (range === 'work-night') {
    const h = new Date().getHours();
    return h >= 22 || h < 8;
  }
  return false;
}

/** 通用系统通知（懒申请权限；任何失败静默——通知是增益不是依赖；E7 多屏提示复用） */
export async function sendSystemNotification(title: string, body: string): Promise<void> {
  if (!isTauriAvailable()) return;
  try {
    let granted = await isPermissionGranted();
    if (!granted) {
      granted = (await requestPermission()) === 'granted';
    }
    if (granted) sendNotification({ title, body });
  } catch {
    // 插件缺失/权限拒绝：静默
  }
}

/** 弹系统通知（偏好闸门版——Agent 完成专用，D12；2026-12-28 走统一事件出口） */
export async function notifyAgentDone(title: string, body: string): Promise<void> {
  await sendEventNotification({ title, body, key: `agent:${title}` });
}

/**
 * 定时任务等待审批（D35）：审批是需要用户动作的时效事件，**不受免打扰静默**
 * （夜里等待审批被吞会导致任务超时被拒）；仅 Tauri 宿主弹系统通知。
 */
export async function notifyScheduleApproval(title: string, body: string): Promise<void> {
  await sendSystemNotification(title, body);
}

// ── 跨端档：run 终态上报（14 篇 §3.3；服务端幂等键 run_id+status，重试安全）──

/** 上报体（snake，对齐服务端 AgentTaskReportPayload / D16 agent_run 终态快照） */
export interface AgentTaskReport {
  run_id: string;
  kind: 'probe' | 'expert';
  status: 'done' | 'failed' | 'cancelled';
  session_id: string;
  parent_run_id?: string;
  title?: string;
  summary?: string;
  changed_files_count?: number;
  eta_actual_ms?: number;
}

/** 本端已上报的 run（近 5 分钟）：WS agent.task.completed 回流时自滤防双响 */
const reportedRuns = new Map<string, number>();
const REPORT_TTL_MS = 5 * 60 * 1000;

/** 上报前登记（本端负责本地通知，远端推送由其它端消费） */
export function markReportedRun(runId: string): void {
  reportedRuns.set(runId, Date.now());
}

/** 远端推送是否应抑制（本端刚上报过：本地通知已弹/工作台已实时展示） */
export function isLocallyReported(runId: string): boolean {
  const ts = reportedRuns.get(runId);
  if (!ts) return false;
  if (Date.now() - ts > REPORT_TTL_MS) {
    reportedRuns.delete(runId);
    return false;
  }
  return true;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/**
 * run 终态上报（尽力而为：重试 3 次 500ms/1s/2s 退避后放弃，不阻塞不打扰；
 * 非 Tauri 宿主（浏览器 dev/mock）不上报——服务端事件源只对真实宿主有意义）
 */
export async function reportAgentTask(p: AgentTaskReport): Promise<void> {
  markReportedRun(p.run_id);
  if (!isTauriAvailable()) return;
  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      await http.post('/notify/agent-tasks', p);
      return;
    } catch {
      await sleep(500 * 2 ** attempt);
    }
  }
}

// ── 事件桌面通知统一出口（2026-12-28）──
/**
 * IM 新消息 / 通知中心各 kind / Agent 回合结束……统一走这里（别在各处直调插件）：
 * - `priority='info'`（缺省）：受「会话消息通知」总开关 + 免打扰时段，且**窗口在前台时静默**
 *   （应用内红点/角标/语音照旧）；`mentionOnly` 额外要求「@我特别提醒」开关；
 * - `priority='action'`：审批/提问等阻塞中 Agent 需用户动作的，穿透开关与免打扰（现行口径），
 *   由调用方自行判断「用户是否正看着那张卡」；
 * - 同 key 10s 节流（同会话消息与 @我 通知共键，避免一条消息弹两次）；
 * - 带 `target` 的通知可点击直达，点击处理由 App 侧 `setNotificationActionHandler` 注册。
 */
export interface NotificationTarget {
  /** 目标路由 */
  path: string;
  /** 工作台会话（/agent 页切到该会话） */
  sessionId?: string;
}

export interface EventNotification {
  title: string;
  body?: string;
  /** 节流键：同键 10s 内只弹一次 */
  key: string;
  target?: NotificationTarget;
  /** 缺省 info */
  priority?: 'action' | 'info';
  /** 额外要求「@我特别提醒」开关（mention/reply） */
  mentionOnly?: boolean;
}

const THROTTLE_MS = 10_000;
const lastFiredAt = new Map<string, number>();
/** 通知 id → 点击目标（平台按 32 位整数 id 回传被点的那条） */
const targetById = new Map<number, NotificationTarget>();
let nextNotifId = 1;
let actionHandler: ((t: NotificationTarget) => void) | null = null;
let actionBound = false;

/** 注册通知点击处理（App 侧 BrowserRouter 内；传 null 解绑） */
export function setNotificationActionHandler(h: ((t: NotificationTarget) => void) | null): void {
  actionHandler = h;
  if (!h || actionBound || !isTauriAvailable()) return;
  actionBound = true;
  void onAction((e) => {
    const t = e.notification ? targetById.get(e.notification.id) : undefined;
    if (t) actionHandler?.(t);
  }).catch(() => {
    // 宿主不支持/注册失败：下次调用重试，通知本身照旧弹
    actionBound = false;
  });
}

/** 同键节流（顺手清过期项，表不无限长） */
function throttled(key: string): boolean {
  const now = Date.now();
  const last = lastFiredAt.get(key) ?? 0;
  if (now - last < THROTTLE_MS) return true;
  lastFiredAt.set(key, now);
  if (lastFiredAt.size > 200) {
    for (const [k, at] of lastFiredAt) if (now - at >= THROTTLE_MS) lastFiredAt.delete(k);
  }
  return false;
}

/** 事件桌面通知（任何失败静默——通知是增益不是依赖） */
export async function sendEventNotification(o: EventNotification): Promise<void> {
  if (!isTauriAvailable()) return;
  try {
    if ((o.priority ?? 'info') === 'info') {
      if (foregroundActive()) return;
      const pref = await currentPref();
      if (!pref.msg_notify) return;
      if (o.mentionOnly && !pref.mention_notify) return;
      if (dndActive(pref.dnd_range)) return;
    }
    if (throttled(o.key)) return;
    let granted = await isPermissionGranted();
    if (!granted) granted = (await requestPermission()) === 'granted';
    if (!granted) return;
    const id = nextNotifId;
    nextNotifId = (nextNotifId % 1_000_000) + 1;
    if (o.target) {
      targetById.set(id, o.target);
      if (targetById.size > 64) {
        const oldest = targetById.keys().next().value;
        if (oldest !== undefined) targetById.delete(oldest);
      }
    }
    sendNotification({ id, title: o.title, body: o.body });
  } catch {
    // 插件缺失/宿主不支持：静默
  }
}
