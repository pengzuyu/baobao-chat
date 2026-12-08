/**
 * 视图本地存储（`bbc/storage.*`，D45 §6.3 / D41 §4.2）：插件级键值，同插件各视图共享。
 *
 * 落在宿主的 localStorage——沙箱里的页面没有 localStorage（不透明源下抛 SecurityError），
 * 数据只能经桥存到宿主。键按「用户 + 插件」隔离：同一台机器换账号登录互不可见，
 * 页面经桥也只能读写自己插件、当前用户的这一份。
 *
 * 限额：单值 ≤64KB、单插件合计 ≤512KB；超限抛错不静默丢（数据是页面的，让它自己决定怎么办）。
 */

import { userScopedKey } from '../../../shared/utils/userStorage';

const STORE_KEY = 'bbc:plugin-storage';
const MAX_VALUE_BYTES = 64 << 10;
const MAX_TOTAL_BYTES = 512 << 10;
const MAX_KEY_CHARS = 128;

const utf8Bytes = (s: string) => new TextEncoder().encode(s).length;

function storageKey(pluginId: string): string {
  return `${userScopedKey(STORE_KEY)}:${pluginId}`;
}

/** 该插件的整张表（读不出来按空表） */
function readAll(pluginId: string): Record<string, string> {
  try {
    const raw = localStorage.getItem(storageKey(pluginId));
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? (parsed as Record<string, string>) : {};
  } catch {
    return {};
  }
}

function totalBytes(table: Record<string, string>): number {
  let n = 0;
  for (const [k, v] of Object.entries(table)) n += utf8Bytes(k) + utf8Bytes(v);
  return n;
}

function writeAll(pluginId: string, table: Record<string, string>): void {
  localStorage.setItem(storageKey(pluginId), JSON.stringify(table));
}

function checkKey(key: unknown): string {
  if (typeof key !== 'string' || key.length === 0) throw new Error('storage：key 须为非空字符串');
  if (key.length > MAX_KEY_CHARS) throw new Error(`storage：key 过长（>${MAX_KEY_CHARS} 字符）`);
  return key;
}

export function storageGet(pluginId: string, key: unknown): string | null {
  return readAll(pluginId)[checkKey(key)] ?? null;
}

export function storageSet(pluginId: string, key: unknown, value: unknown): void {
  const k = checkKey(key);
  if (typeof value !== 'string') throw new Error('storage：value 须为字符串');
  if (utf8Bytes(value) > MAX_VALUE_BYTES) throw new Error(`storage：单个值超过上限（${MAX_VALUE_BYTES >> 10}KB）`);
  const table = readAll(pluginId);
  const next = { ...table, [k]: value };
  if (totalBytes(next) > MAX_TOTAL_BYTES) throw new Error(`storage：该插件的存储合计超过上限（${MAX_TOTAL_BYTES >> 10}KB）`);
  writeAll(pluginId, next);
}

export function storageDelete(pluginId: string, key: unknown): void {
  const k = checkKey(key);
  const table = readAll(pluginId);
  if (!(k in table)) return;
  delete table[k];
  writeAll(pluginId, table);
}

export function storageKeys(pluginId: string): string[] {
  return Object.keys(readAll(pluginId)).sort();
}
