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
import { apiCancelAccount, apiChangePassword, apiLogin, apiLogout, apiMyPermissions, apiRefresh, USE_MOCK, type AuthUser, type LoginResult } from '../api/auth';
import { authAccountsClearAuto, authAccountsList, authAccountsRemove, authAccountsUpsert, authLoginPasswordDelete, authLoginPasswordGet, authLoginPasswordSet } from '../bridge/accounts';

type LoginStatus = 'idle' | 'submitting' | 'locked';

/** 登录时的账号记忆意图（QQ 式记住密码/自动登录）；不传=不动本地账号记忆 */
export interface LoginAccountOpts {
  rememberPwd: boolean;
  autoLogin: boolean;
}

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
  /** 退出登录进行中（D40）：全屏遮罩「正在退出登录…」，清理按序完成后整页重载 */
  loggingOut: boolean;

  login: (account: string, password: string, opts?: LoginAccountOpts) => Promise<void>;
  /** 首登/自助改密（D11）：成功后清 user.must_change_pwd */
  changePassword: (oldPwd: string, newPwd: string) => Promise<void>;
  /** 个人签名更新（2026-11-17 个人签名模块）：成功后同步 user.signature */
  setSignature: (signature: string) => void;
  logout: () => Promise<void>;
  /**
   * 自助注销（2026-12-19 批3）：服务端口令校验+挂冷静期+断链（踢线/吊销/退群）成功后，
   * 删除本机账号记忆（logout 是保留记忆，注销=该账号不再出现在登录页）再走登出清理链。
   * 冷静期内登录即撤销——注销后用户仍可用原口令在冷静期内登回（登录页账号下拉已无此号，手输工号可进）
   */
  cancelAccount: (password: string) => Promise<void>;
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
  if (result.accessToken && isTauriHost()) {
    if (result.user?.uid) {
      try {
        await invoke('auth_switch_user', { userId: result.user.uid, userName: result.user.name });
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
  };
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
export function isTauriHost(): boolean {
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

  login: async (account, password, opts) => {
    set({ loginStatus: 'submitting', error: null });
    try {
      const did = await ensureDeviceId(); // 稳定设备号：登录请求携带（03 §2.2 设备绑定）
      const result = await apiLogin(account, password, did);
      set(await applyLogin(result)); // 等壳切好用户目录后再落登录态（D40）
      scheduleSilentRefresh(() => useAuthStore.getState()); // 静默刷新骨架
      // 账号记忆记账（QQ 式，2026-11-27）：置顶账号 + 口令按勾选落/清钥匙串。
      // fire-and-forget 不阻断进主界面；autoLogin 语义=登录即重申（壳侧互斥收口）
      if (isTauriHost() && !USE_MOCK && opts) {
        const name = result.user?.name ?? '';
        void authAccountsUpsert(account, name, opts.rememberPwd, opts.autoLogin).catch(() => undefined);
        void (opts.rememberPwd
          ? authLoginPasswordSet(account, password)
          : authLoginPasswordDelete(account)
        ).catch(() => undefined);
      }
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
    // ② Rust 宿主：切到空用户（停 RT/清会话缓存/定时任务解绑）+ token 缓存清理 +
    //    钥匙串弃凭据（显式登出=下次启动不再免密）+ 取消自动登录标记（登出=显式意图，
    //    账号记忆保留——下次登录页仍可选、可重新勾回）；遮罩时限内等壳清完再走 ③
    if (isTauriHost()) {
      void authAccountsClearAuto().catch(() => undefined);
      // 应用图标角标一并清零（2026-12-03）：壳侧角标状态不随 WebView reload 清零，
      // 登出后停登录页时任务栏/dock 不应残留上一账号的未读数
      await settleWithin(
        Promise.allSettled([
          invoke('auth_clear_token'),
          invoke('auth_clear_login'),
          invoke('win_set_badge', { count: 0 }),
        ]),
        remain,
      );
    }
    // ③ 本地缓存清理（IM 消息/outbox/游标随账号退出抹除，D03 §6.2 隐私面）
    await settleWithin(import('../../im/api/local').then((m) => m.localLogoutCleanup()), remain);
    // ④ 清登录态并重载（loggingOut 保持 true 到页面卸载——遮罩不闪断）
    set({ token: null, refreshToken: null, expiresAt: null, user: null, loginStatus: 'idle', error: null, lockUntil: 0 });
    window.location.reload();
  },

  clearError: () => set({ error: null }),

  cancelAccount: async (password) => {
    const u = useAuthStore.getState().user;
    await apiCancelAccount(password);
    // 服务端已挂冷静期+断链：本机删账号记忆（登录页下拉不再出现；钥匙串口令一并清）
    if (isTauriHost() && u) {
      void authAccountsRemove(u.uid).catch(() => undefined);
    }
    await useAuthStore.getState().logout(); // 复用 D40 清理链：吊销兜底→清壳态→本地缓存→重载
  },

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

/** 跨整页重载携带的登出提示（sessionStorage：随标签页，登录页取出即清） */
const LOGOUT_NOTICE_KEY = 'bbc-logout-notice';

/**
 * 带提示的登出（D55 单设备在线被踢）：logout 以整页重载收尾，当场 toast 会被冲掉——
 * 提示先落 sessionStorage，登录页挂载时 takeLogoutNotice 取出弹 message.warning。清理链不变
 */
export function logoutWithNotice(text: string): Promise<void> {
  try {
    sessionStorage.setItem(LOGOUT_NOTICE_KEY, text);
  } catch {
    /* 隐私模式/被禁：提示降级为无 */
  }
  return useAuthStore.getState().logout();
}

/** 登录页取回登出提示（一次性） */
export function takeLogoutNotice(): string | null {
  try {
    const text = sessionStorage.getItem(LOGOUT_NOTICE_KEY);
    if (text) sessionStorage.removeItem(LOGOUT_NOTICE_KEY);
    return text;
  } catch {
    return null;
  }
}

let restoreStarted = false;

/**
 * 启动静默恢复（D28 批0 起骨架；2026-11-27 改为显式自动登录驱动）：
 * 1) 有自动登录账号（记忆文件标记）→ 钥匙串 refresh 快路径 → 失败落记住密码兜底；
 *    失败分类收口：1001 口令失效=删口令+取消自动登录；1003/1007=只取消自动登录；
 *    网络类=保标记回登录页（临时故障不惩罚）。
 * 2) 无自动登录账号但本地有账号记忆 → 明确不恢复（用户未勾自动登录）。
 * 3) 本地零记忆但钥匙串有 refresh → 升级迁移（老版本隐式免登）：按旧路径恢复，
 *    成功后种子账号记忆（autoLogin=true, rememberPwd=false），升级用户无感。
 */
export async function restoreLogin(): Promise<void> {
  if (restoreStarted) return;
  restoreStarted = true;
  if (USE_MOCK || !isTauriHost()) return;
  useAuthStore.setState({ restoring: true });
  try {
    const accounts = await authAccountsList().catch(() => []);
    const autoAcc = accounts.find((a) => a.autoLogin);
    const did = await ensureDeviceId();
    if (!autoAcc) {
      // 有记忆但没勾自动登录：尊重用户选择，不恢复
      if (accounts.length > 0) return;
      // 升级迁移：零记忆 + 钥匙串 refresh（老版本每次登录都写）→ 保住「重开直达」
      const saved = await invoke<string | null>('auth_load_login').catch(() => null);
      if (!saved) return;
      try {
        const result = await apiRefresh(saved, did);
        useAuthStore.setState(await applyLogin(result));
        scheduleSilentRefresh(() => useAuthStore.getState());
        if (result.user) {
          void authAccountsUpsert(result.user.uid, result.user.name, false, true).catch(() => undefined);
        }
      } catch {
        void invoke('auth_clear_login').catch(() => undefined); // 恢复失败即弃凭据
      }
      return;
    }
    // ① refresh 快路径（钥匙串单槽恒为最后活跃账号=自动登录账号，见 store 记账语义）
    const saved = await invoke<string | null>('auth_load_login').catch(() => null);
    if (saved) {
      try {
        const result = await apiRefresh(saved, did);
        useAuthStore.setState(await applyLogin(result));
        scheduleSilentRefresh(() => useAuthStore.getState());
        return;
      } catch {
        void invoke('auth_clear_login').catch(() => undefined); // 重放/过期/吊销均弃凭据
      }
    }
    // ② 记住密码兜底：refresh 30 天过期/被吊销后，自动登录仍可用存量口令续命
    const pwd = autoAcc.rememberPwd ? await authLoginPasswordGet(autoAcc.account).catch(() => null) : null;
    if (!pwd) {
      // 无凭据可兑现标记（未记密码或已被清）→ 取消自动登录，回登录页
      void authAccountsClearAuto().catch(() => undefined);
      return;
    }
    await useAuthStore.getState().login(autoAcc.account, pwd, { rememberPwd: true, autoLogin: true });
    if (useAuthStore.getState().token) return; // 兜底成功，直达主界面
    const code = useAuthStore.getState().error?.code;
    if (code === 1001) {
      // 口令已在别处修改：清失效口令 + 取消自动登录（防每次开机失败重演）
      void authLoginPasswordDelete(autoAcc.account).catch(() => undefined);
      void authAccountsClearAuto().catch(() => undefined);
    } else if (code === 1003 || code === 1007) {
      // refresh 已吊销且口令撞锁定/失效：只取消自动登录（口令可能仍对，锁定期满可手登）
      void authAccountsClearAuto().catch(() => undefined);
    }
    // 其余（网络 9004 等）：保留标记与口令，回登录页可手登，恢复后自动登录继续有效
  } finally {
    useAuthStore.setState({ restoring: false });
  }
}
