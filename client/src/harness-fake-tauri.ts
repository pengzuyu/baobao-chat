/**
 * 走查夹具用的假 Tauri IPC（2026-12-03）：在纯浏览器里模拟 window.__TAURI_INTERNALS__，
 * 让走 Tauri 分支的代码（invoke/listen/convertFileSrc）可以脱离桌面壳跑通链路。
 * 必须作为第一个 import 引入——ES 模块按导入顺序求值，晚于业务模块安装就拦不住
 * 它们在模块求值期做的宿主判定。
 *
 * - invoke：按命令名分派到 fakeInvoke；plugin:event|listen 登记（事件名 → 回调 id）；
 *   其余未知命令抛错（夹具里不该有漏网的原生调用）
 * - emit(event, payload)：按 Tauri 投递形态 {event,id,payload} 调回调
 * - 记录 calls：每次 invoke 的 {cmd,args}，供断言参数名（camelCase ↔ 壳侧 snake_case）
 */

export interface IpcCall {
  cmd: string;
  args: Record<string, unknown>;
}

export const calls: IpcCall[] = [];
const listeners = new Map<string, number>();
const callbacks = new Map<number, (raw: unknown) => void>();
let seq = 0;

/** 夹具自定义的命令分派（未命中=抛错）；返回 Promise.reject 模拟业务拒绝。
 *  setFakeInvoke(null) 复位到装配时的缺省分派 */
const defaultFakeInvoke: (cmd: string, args: Record<string, unknown>) => unknown = () => {
  throw new Error('fake ipc 未配置');
};
export let fakeInvoke: (cmd: string, args: Record<string, unknown>) => unknown = defaultFakeInvoke;
export function setFakeInvoke(fn: ((cmd: string, args: Record<string, unknown>) => unknown) | null): void {
  fakeInvoke = fn ?? defaultFakeInvoke;
}

export function installFakeTauri(): void {
  (window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main', windowLabel: 'main' } },
    transformCallback: (cb: (raw: unknown) => void) => {
      const id = ++seq;
      callbacks.set(id, cb);
      return id;
    },
    unregisterCallback: (id: number) => callbacks.delete(id),
    convertFileSrc: (p: string) => `asset://localhost/${encodeURIComponent(p)}`,
    invoke: async (cmd: string, args: Record<string, unknown> = {}) => {
      calls.push({ cmd, args });
      if (cmd === 'plugin:event|listen') {
        const id = (args.handler as number) ?? ++seq;
        listeners.set(args.event as string, id);
        return id;
      }
      if (cmd === 'plugin:event|unlisten') {
        for (const [ev, id] of listeners) if (id === args.eventId) listeners.delete(ev);
        return null;
      }
      return fakeInvoke(cmd, args);
    },
  };
  // listen() 返回的 unlisten 会先调这个内部钩子再 invoke（卸载组件时触发）
  (window as unknown as { __TAURI_EVENT_PLUGIN_INTERNALS__: unknown }).__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: (_event: string, _eventId: number) => undefined,
  };
}

/** 按 Tauri 事件投递形态调起监听回调（未监听=抛错：说明订阅链没装上） */
export function emit(event: string, payload: unknown): void {
  const id = listeners.get(event);
  if (id === undefined) throw new Error(`fake ipc：没有监听 ${event}`);
  callbacks.get(id)?.({ event, id, payload });
}

export function callsOf(cmd: string): IpcCall[] {
  return calls.filter((c) => c.cmd === cmd);
}

export function resetCalls(): void {
  calls.length = 0;
}

installFakeTauri();
