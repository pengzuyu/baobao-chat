/**
 * 认证状态（token 仅内存持有，D01 §12.2-5：禁止 localStorage 存业务数据）：
 * - login：成功持有 token；1007 错误锁定时记录 lockUntil 供倒计时展示
 * - 静默刷新骨架：过期前 60s 定时 apiRefresh（真实端点待 03 篇定稿）
 * - 登录/登出与按用户分区（D40）：登录先等壳切到该用户的数据目录（auth_switch_user）
 *   再落登录态；登出=「登出中」遮罩 → 按序清理 → 整页重载（内存态必然归零）
 */

import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import { setTokenProvider, setUnauthorizedHandler, ApiError } from '../../../shared/api/http';
import { ensureDeviceId, getDeviceId } from '../../../shared/deviceId';
import { setUserScopedUidProvider } from '../../../shared/utils/userStorage';
import { apiChangePassword, apiLogin, apiLogout, apiMyPermissions, apiRefresh, USE_MOCK, type AuthUser, type LoginResult } from '../api/auth';

type LoginStatus = 'idle' | 'submitting' | 'locked';

interface AuthState {
  /** access token：仅内存（进程级），刷新页面即失效需重登（正式版配合 Rust 钥匙串） */
  token: string | null;
  refreshToken: string | null;
  expiresAt: number | null;
  user: AuthUser | null;
  loginStatus: LoginStatus;
  /** 最近一次登录错误（LoginPage 展示） */
  error: ApiError | null;
  /** 1007 锁定截止时间戳（ms），倒计时展示用 */
  lockUntil: number;
  /** 启动静默恢复中（D28 批0）：App 壳显示占位防登录页闪跳 */
  restoring: boolean;
  /** 工作空间未初始化（D40 增量三次收正）：登录后壳检测地址索引缺失 → 全屏
   *  setup 向导选数据存储位置；完成/浏览器 dev=false */
  needsSetup: boolean;
  /** 退出登录进行中（D40）：全屏遮罩「正在退出登录…」，清理按序完成后整页重载 */
  loggingOut: boolean;

  login: (account: string, password: string) => Promise<void>;
  /** 首登/自助改密（D11）：成功后清 user.must_change_pwd */
  changePassword: (oldPwd: string, newPwd: string) => Promise<void>;
  /** 个人签名更新（2026-11-17 个人签名模块）：成功后同步 user.signature */
  setSignature: (signature: string) => void;
  logout: () => Promise<void>;
  clearError: () => void;
  /** 重拉权限摘要（perm.changed 推送后；导航显隐实时收窄，03 篇 §4） */
  refreshPerms: () => Promise<void>;
}

/** 静默刷新定时器（模块级，登出即清） */
let refreshTimer: ReturnType<typeof setTimeout> | null = null;

function scheduleSilentRefresh(getState: () => AuthState): void {
  if (refreshTimer) clearTimeout(refreshTimer);
  const { refreshToken, expiresAt } = getState();
  if (!refreshToken || !expiresAt) return;
  const wait = expiresAt - Date.now() - 60_000; // 过期前 60s 触发
  if (wait <= 0) return;
  refreshTimer = setTimeout(async () => {
    try {
      const did = await ensureDeviceId();
      const result = await apiRefresh(refreshToken, did);
      useAuthStore.setState(await applyLogin(result));
      scheduleSilentRefresh(() => useAuthStore.getState()); // 续期后重排
    } catch {
      void useAuthStore.getState().logout(); // 刷新失败：回登录页
    }
  }, wait);
}

/**
 * 登录态落地（登录/静默刷新/启动恢复共用），返回待并入 store 的字段。
 * Tauri 宿主下先等 auth_switch_user 返回（D40 按用户分区：壳在这一步停上一个用户的
 * RT、把数据目录切到 u-{uid}）——必须先于登录态落 store，随后前端发出的会话类命令
 * 才恒落新用户目录；壳内 auth_set_token 仍会兜底切换，故此处失败不阻断登录
 */
async function applyLogin(result: LoginResult): Promise<Partial<AuthState>> {
  let needsSetup = false;
  if (result.accessToken && isTauriHost()) {
    if (result.user?.uid) {
      try {
        await invoke('auth_switch_user', { userId: result.user.uid, userName: result.user.name });
        // 工作空间初始化检测（D40 增量三次收正）：地址索引缺失=首次登录 → setup 向导。
        // 检测失败按已初始化放行（浏览器 dev / 壳旧版本无此命令，不卡登录）
        try {
          const loc = await invoke<{ initialized?: boolean }>('workspace_location_get');
          needsSetup = loc.initialized === false;
        } catch {
          needsSetup = false;
        }
      } catch {
        /* 切换失败不阻断登录：壳内 auth_set_token 兜底 */
      }
    }
    void invoke('auth_set_token', {
      token: result.accessToken,
      expiresAt: result.expiresAt,
      userId: result.user?.uid,
      userName: result.user?.name,
      did: getDeviceId() ?? undefined, // OBO agent_session_id 归因前缀（D28 批0）
      perms: result.user?.perms, // OBO scope=用户权限集（服务端子集校验）
    }).catch(() => undefined);
  }
  // refresh 落 OS 钥匙串（D28 批0/Q0-1）：唯一落盘点，启动恢复依据；
  // 失败降级=下次启动重输口令（会话内静默刷新不受影响）
  if (result.refreshToken && isTauriHost()) {
    void invoke('auth_save_login', { refreshToken: result.refreshToken }).catch(() => undefined);
  }
  return {
    token: result.accessToken,
    refreshToken: result.refreshToken ?? null,
    expiresAt: result.expiresAt,
    user: result.user,
    loginStatus: 'idle' as LoginStatus,
    error: null,
    lockUntil: 0,
    needsSetup,
  };
}

/** setup 向导完成回调（WorkspaceSetupGate 调用）：落索引后解除门禁进主界面 */
export function finishWorkspaceSetup(): void {
  useAuthStore.setState({ needsSetup: false });
}

/** 退出清理总时限（D40）：任一步卡住也到点重载，不把用户困在「登出中」遮罩上 */
const LOGOUT_TIMEOUT_MS = 5_000;

/** 清理步骤限时等待：成功/失败/超时都算走完（登出不能被单步失败卡住） */
function settleWithin(step: Promise<unknown>, remainMs: () => number): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(resolve, Math.max(0, remainMs()));
    step.then(
      () => {
        clearTimeout(timer);
        resolve();
      },
      () => {
        clearTimeout(timer);
        resolve();
      },
    );
  });
}

/** Tauri WebView 探测（与 agent bridge/index.ts 同口径的轻量版，避免跨 feature 依赖） */
function isTauriHost(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export const useAuthStore = create<AuthState>((set) => ({
  token: null,
  refreshToken: null,
  expiresAt: null,
  user: null,
  loginStatus: 'idle',
  error: null,
  lockUntil: 0,
  restoring: false,
  loggingOut: false,
  needsSetup: false,

  login: async (account, password) => {
    set({ loginStatus: 'submitting', error: null });
    try {
      const did = await ensureDeviceId(); // 稳定设备号：登录请求携带（03 §2.2 设备绑定）
      const result = await apiLogin(account, password, did);
      set(await applyLogin(result)); // 等壳切好用户目录后再落登录态（D40）
      scheduleSilentRefresh(() => useAuthStore.getState()); // 静默刷新骨架
    } catch (err) {
      err instanceof ApiError && err.claim(); // 表单自展示——认领防全局兜底双显
      const apiError = err instanceof ApiError ? err : new ApiError(9004, '登录失败，请稍后重试');
      // 1007：错误锁定，展示倒计时（retry_after 秒）
      if (apiError.code === 1007 && apiError.retryAfterSec) {
        set({ loginStatus: 'locked', error: apiError, lockUntil: Date.now() + apiError.retryAfterSec * 1000 });
      } else {
        set({ loginStatus: 'idle', error: apiError });
      }
    }
  },

  changePassword: async (oldPwd, newPwd) => {
    await apiChangePassword(oldPwd, newPwd);
    const u = useAuthStore.getState().user;
    if (u) set({ user: { ...u, must_change_pwd: false } });
  },

  setSignature: (signature) => {
    const u = useAuthStore.getState().user;
    if (u) set({ user: { ...u, signature } });
  },

  /**
   * 退出登录（D40）：遮罩 → 按序清理 → 整页重载。
   * 重载而非就地清态：会话列表/聊天列表/各类模块级缓存/消息重发定时器都活在内存里，
   * 就地逐项重置必漏——漏掉的后果是下一个登录的人看到上一个人的会话，未发完的消息
   * 甚至以新身份发出；重载让所有内存态必然归零
   */
  logout: async () => {
    const { loggingOut, token } = useAuthStore.getState();
    if (loggingOut) return; // 防重入：401 处理器/WS 4001/手动点击可能同触
    if (refreshTimer) clearTimeout(refreshTimer);
    refreshTimer = null;
    set({ loggingOut: true }); // 全屏遮罩立即上屏，清理在遮罩下进行
    const deadline = Date.now() + LOGOUT_TIMEOUT_MS;
    const remain = () => deadline - Date.now();
    // ① 服务端吊销 refresh（D28 批0：失败由 30 天自然过期兜底）——须先于清 token：
    //    /auth/logout 要 Bearer，此前先清后发实际不带 Authorization
    if (token && !USE_MOCK) {
      await settleWithin(
        ensureDeviceId().then((did) => apiLogout(did)),
        remain,
      );
    }
    // ② Rust 宿主：切到空用户（停 RT/清会话缓存/定时任务解绑）+ 钥匙串弃凭据
    //    （显式登出=下次启动不再免密）
    if (isTauriHost()) {
      await settleWithin(
        Promise.allSettled([invoke('auth_clear_token'), invoke('auth_clear_login')]),
        remain,
      );
    }
    // ③ 本地缓存清理（IM 消息/outbox/游标随账号退出抹除，D03 §6.2 隐私面）
    await settleWithin(import('../../im/api/local').then((m) => m.localLogoutCleanup()), remain);
    // ④ 清登录态并重载（loggingOut 保持 true 到页面卸载——遮罩不闪断）
    set({ token: null, refreshToken: null, expiresAt: null, user: null, loginStatus: 'idle', error: null, lockUntil: 0, needsSetup: false });
    window.location.reload();
  },

  clearError: () => set({ error: null }),

  refreshPerms: async () => {
    const { token, user } = useAuthStore.getState();
    if (!token || !user) return;
    try {
      const perms = await apiMyPermissions();
      // 仅权限变化才写（避免无谓重渲染导航）
      if (perms.length !== user.perms.length || perms.some((p, i) => p !== user.perms[i])) {
        useAuthStore.setState({ user: { ...user, perms } });
      }
    } catch {
      // 拉取失败保持现状——权限判定以服务端守卫为准（2001/2003 拒绝兜底）
    }
  },
}));

/** 应用装配期调用（main.tsx）：注入 token 提供者与 401 处理（避免 shared→features 反向依赖） */
export function installHttpAuthBridge(): void {
  setTokenProvider(() => useAuthStore.getState().token);
  setUnauthorizedHandler(() => useAuthStore.getState().logout());
  // D40：用户级本地偏好键的 uid 来源（shared/userStorage 不反向依赖 auth store）
  setUserScopedUidProvider(() => useAuthStore.getState().user?.uid ?? '');
}

let restoreStarted = false;

/**
 * 启动静默恢复（D28 批0/Q0-1，03 §2.3 落地）：钥匙串 refresh → /auth/refresh
 * → 直达主界面；失败（过期/吊销/重放）清钥匙串回登录页。main.tsx 装配期调用一次。
 */
export async function restoreLogin(): Promise<void> {
  if (restoreStarted) return;
  restoreStarted = true;
  if (USE_MOCK || !isTauriHost()) return;
  useAuthStore.setState({ restoring: true });
  try {
    const saved = await invoke<string | null>('auth_load_login');
    if (saved) {
      const did = await ensureDeviceId();
      const result = await apiRefresh(saved, did);
      useAuthStore.setState(await applyLogin(result));
      scheduleSilentRefresh(() => useAuthStore.getState());
    }
  } catch {
    void invoke('auth_clear_login').catch(() => undefined); // 恢复失败即弃凭据
  } finally {
    useAuthStore.setState({ restoring: false });
  }
}
