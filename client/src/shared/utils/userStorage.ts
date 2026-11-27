/**
 * 用户级本地偏好键（D40 本地数据按用户分区）：同一台机器换账号登录时，与账号绑定的
 * 本地存储（常用模型、备份密钥缓存等）键名带 uid——互不可见、互不覆盖。
 *
 * 分级口径：设备级偏好（主题/强调色/语言/分栏宽度/模型上下文本机覆盖/传输设置等）
 * 仍用原键、全账号共享；只有与账号绑定的数据走这里。
 * uid 的读取方式由 auth 层装配期注入（setUserScopedUidProvider），避免 shared → features
 * 反向依赖。未登录（uid 未知）回落原键——这些键只在登录后读写，回落仅作防御。
 */

let uidProvider: () => string = () => '';

/** 装配期注入「当前登录用户 uid」的读取方式（auth 层调用；未登录返回空串） */
export function setUserScopedUidProvider(provider: () => string): void {
  uidProvider = provider;
}

/** 用户级键名：`${base}|u:${uid}`；未登录回落原键 */
export function userScopedKey(base: string): string {
  const uid = uidProvider();
  return uid ? `${base}|u:${uid}` : base;
}
