/**
 * 宿主侧桥（D45 §6.3）：一个容器一个实例，守一条 `<iframe sandbox="allow-scripts">`。
 *
 * 线格式与官方 SDK（@modelcontextprotocol/ext-apps 2.1.0）同线：JSON-RPC 2.0 over
 * postMessage。官方 SDK 发消息用 `window.parent.postMessage(msg, "*")`，收消息只认
 * `event.source`；宿主这边两条都卡——来源必须是本容器的 iframe（source 引用相等）且
 * `origin === 'null'`（沙箱文档是不透明源）。
 *
 * 方法表（视图 → 宿主）：
 *   ui/initialize（官方）              握手；未握手前其它请求一律拒
 *   bbc/request                        出站请求：plugin → 壳转发；bbc → 主窗口带登录票直调
 *   bbc/getContext                     当前用户的展示字段（无令牌）+ 插件 / 视图 / 语言
 *   bbc/storage.get/set/delete/keys    插件级键值（宿主 localStorage，按用户 + 插件隔离）
 *   bbc/navigate                       nav：同步宿主 URL；dock：只记内部路由
 *   bbc/setTitle / bbc/toast           标题 / 宿主轻提示
 *   ui/open-link（官方）                外链，仅 http(s)
 * 宿主 → 视图：ui/notifications/host-context-changed、ui/resource-teardown（请求）、
 *   bbc/route-changed、bbc/connection-changed。
 * 首版不支持、回 -32601 的官方方法：tools/call、resources/read、ui/message、
 *   ui/update-model-context、ui/request-display-mode、ui/download-file。
 */

import { invoke } from '@tauri-apps/api/core';
import { message } from 'antd';
import { useAuthStore } from '../../auth/store/auth';
import { ApiError, rawRequest } from '../../../shared/api/http';
import { isTauriAvailable, pluginHttpRequest } from '../api/plugins';
import { diffHostContext, HOST_INFO, MCP_APPS_PROTOCOL_VERSION, type HostContextBundle } from './hostContext';
import { storageDelete, storageGet, storageKeys, storageSet } from './pluginStorage';
import type { RegisteredView } from './types';

// JSON-RPC 2.0 标准错误码
export const RPC_INVALID_REQUEST = -32600;
export const RPC_METHOD_NOT_FOUND = -32601;
export const RPC_INVALID_PARAMS = -32602;
export const RPC_INTERNAL = -32603;
// 宿主侧自定义（-32000 ~ -32099 是 JSON-RPC 留给实现用的区间）
export const RPC_NOT_INITIALIZED = -32000;
/** 没有身份票（未登录 / 换票失败 / 登录态失效） */
export const RPC_HOST_AUTH = -32001;
/** 后端不可达 / 网络层失败 */
export const RPC_UNREACHABLE = -32002;
export const RPC_TIMEOUT = -32003;
export const RPC_TOO_LARGE = -32004;
/** 并发已达上限 */
export const RPC_BUSY = -32005;
/** 插件未装 / 已停用 */
export const RPC_UNAVAILABLE = -32006;

type RpcId = string | number;

/** 桥错误：code 进 JSON-RPC 的 error.code；`data.code` 是壳的字母码（ENOAUTH 等）便于程序化处理 */
export class RpcError extends Error {
  constructor(
    readonly code: number,
    msg: string,
    readonly data?: Record<string, unknown>,
  ) {
    super(msg);
    this.name = 'RpcError';
  }
}

const HOST_CODE_TO_RPC: Record<string, number> = {
  EREQUEST: RPC_INVALID_PARAMS,
  ENOAUTH: RPC_HOST_AUTH,
  EUNREACHABLE: RPC_UNREACHABLE,
  ETIMEOUT: RPC_TIMEOUT,
  ETOOLARGE: RPC_TOO_LARGE,
  EBUSY: RPC_BUSY,
  EUNINSTALLED: RPC_UNAVAILABLE,
  EDISABLED: RPC_UNAVAILABLE,
};

/** 壳错误串 `ECODE: 说明` → 桥错误；认不出前缀的按内部错误 */
export function rpcErrorFromHost(err: unknown): RpcError {
  const text = err instanceof Error ? err.message : String(err);
  const m = /^([A-Z]+):\s*(.*)$/s.exec(text);
  const code = m?.[1] ?? '';
  if (code in HOST_CODE_TO_RPC) return new RpcError(HOST_CODE_TO_RPC[code], m?.[2] ?? text, { code });
  return new RpcError(RPC_INTERNAL, text);
}

interface RpcMessage {
  jsonrpc?: unknown;
  id?: unknown;
  method?: unknown;
  params?: unknown;
  result?: unknown;
  error?: unknown;
}

interface Pending {
  resolve: (v: unknown) => void;
  reject: (e: Error) => void;
  timer: number;
}

/** 归一后的请求（两个目标共用） */
interface NormalizedRequest {
  method: string;
  /** 不含 query 的路径 */
  pathname: string;
  /** 含前导 ? 的 query（没有则空串） */
  search: string;
  headers: Record<string, string>;
  body?: string;
}

export interface BridgeOptions {
  /** 容器的 iframe。监听器先于 iframe 挂载注册，所以延迟取 */
  iframe: () => HTMLIFrameElement | null;
  view: RegisteredView;
  /** 当前 hostContext——每次现组（主题 / 语言 / 路径 / 尺寸都取最新值） */
  hostContext: () => HostContextBundle;
  onInitialized?: () => void;
  onTitle?: (title: string) => void;
  /** 视图内部路由变了：nav 同步宿主 URL，dock 记到 tab 上 */
  onNavigate?: (path: string, replace: boolean) => void;
  /** 视图主动请求关闭自己（官方 ui/notifications/request-teardown） */
  onRequestTeardown?: () => void;
}

const TITLE_MAX = 80;
const TOAST_MAX = 200;
const PATH_MAX = 2048;
/** 请求体上限（与壳的转发同一口径；bbc 目标没有壳兜底，在这里判） */
const MAX_BODY_BYTES = 8 << 20;
/** 单实例并发上限 */
const MAX_INFLIGHT = 8;
const REQUEST_TIMEOUT_MS = 60_000;
/** 销毁前给视图存状态的时间上限 */
export const TEARDOWN_WAIT_MS = 2000;
const ALLOWED_METHODS = /^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)$/;

/** bbc 接口里任何插件都碰不得的保留前缀（相对 /api/v1）：认证 / 管理 / 初始化 / 旧代理 */
const BBC_RESERVED_PREFIXES = ['/auth/', '/admin/', '/setup/', '/ext/'];
/** 页面不能自带的请求头（两个目标都拒）：登录票由宿主注入，页面无从指定 */
const FORBIDDEN_HEADERS = /^(authorization|cookie|host|origin|referer)$/i;

const utf8Bytes = (s: string) => new TextEncoder().encode(s).length;

export class PluginViewBridge {
  /** 视图发过 ui/notifications/initialized（=「已接入桥」） */
  handshaken = false;
  private initializeSeen = false;
  private nextId = 1;
  private pending = new Map<RpcId, Pending>();
  /** 进行中的 bbc 目标请求（视图可用 notifications/cancelled 取消） */
  private aborts = new Map<RpcId, AbortController>();
  private disposed = false;
  private inflight = 0;
  /** 视图自己刚经 bbc/navigate 报上来的路径：宿主 URL 随之变化时不再把同一路径回通知它 */
  private selfPath: string | null = null;

  constructor(private readonly opts: BridgeOptions) {}

  /** 挂载监听器——必须在 iframe 出现之前调用 */
  start(): void {
    window.addEventListener('message', this.onMessage);
  }

  private targetWindow(): Window | null {
    return this.opts.iframe()?.contentWindow ?? null;
  }

  private post(msg: unknown): void {
    // 内容源不透明，targetOrigin 只能是 *；消息里没有任何需要对外保密的东西（票从不出宿主）
    this.targetWindow()?.postMessage(msg, '*');
  }

  private reply(id: RpcId, result: unknown): void {
    this.post({ jsonrpc: '2.0', id, result });
  }

  private replyError(id: RpcId, err: unknown): void {
    const e =
      err instanceof RpcError
        ? err
        : new RpcError(RPC_INTERNAL, err instanceof Error ? err.message : '宿主内部错误');
    this.post({ jsonrpc: '2.0', id, error: { code: e.code, message: e.message, ...(e.data ? { data: e.data } : {}) } });
  }

  /** 宿主 → 视图通知 */
  notify(method: string, params?: unknown): void {
    if (this.disposed) return;
    this.post(params === undefined ? { jsonrpc: '2.0', method } : { jsonrpc: '2.0', method, params });
  }

  /** 宿主 → 视图请求（resource-teardown 用） */
  request(method: string, params: unknown, timeoutMs: number): Promise<unknown> {
    if (this.disposed || !this.targetWindow()) return Promise.reject(new RpcError(RPC_INTERNAL, '容器已销毁'));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = window.setTimeout(() => {
        this.pending.delete(id);
        reject(new RpcError(RPC_TIMEOUT, `${method} 超时`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.post({ jsonrpc: '2.0', id, method, params });
    });
  }

  /** 主题 / 语言 / 尺寸 / 路径变了：只带变化的部分；没变就不发 */
  hostContextChanged(prev: Record<string, unknown>, next: Record<string, unknown>): void {
    const diff = diffHostContext(prev, next);
    if (diff) this.notify('ui/notifications/host-context-changed', diff);
  }

  /** 连接状态变了（视图据此提示离线） */
  connectionChanged(status: string): void {
    this.notify('bbc/connection-changed', { status });
  }

  /** 路径因宿主侧原因变了（前进后退、点到子路径）——视图自己报上来的那条不回声 */
  routeChanged(path: string): void {
    if (this.selfPath === path) return;
    this.notify('bbc/route-changed', { path });
  }

  /**
   * 先给视图 ≤2s 存状态（官方 ui/resource-teardown），完成后回调。
   * 未握手的视图不等；超时或视图回错也照常结束。之后容器仍可继续用（右坞淘汰前调用）
   */
  requestTeardown(): Promise<void> {
    if (!this.handshaken || this.disposed) return Promise.resolve();
    return this.request('ui/resource-teardown', {}, TEARDOWN_WAIT_MS)
      .then(() => undefined)
      .catch(() => undefined);
  }

  /** iframe 重建了（重新加载 / 纯静态页面重挂）：握手状态归零，未决的宿主请求收口 */
  resetForReload(): void {
    this.handshaken = false;
    this.initializeSeen = false;
    this.selfPath = null;
    this.failPending('视图已重新加载');
  }

  /** 容器销毁：监听器移除、未决请求全部以错误收口。调用方先走 requestTeardown */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    window.removeEventListener('message', this.onMessage);
    this.failPending('容器已销毁');
    for (const ac of this.aborts.values()) ac.abort();
    this.aborts.clear();
  }

  private failPending(reason: string): void {
    for (const [, p] of this.pending) {
      window.clearTimeout(p.timer);
      p.reject(new RpcError(RPC_INTERNAL, reason));
    }
    this.pending.clear();
  }

  private onMessage = (ev: MessageEvent) => {
    const win = this.targetWindow();
    // 来源双保险：只认本容器 iframe 发来的、且来源是不透明源的消息
    if (!win || ev.source !== win || ev.origin !== 'null') return;
    const msg = (ev.data ?? null) as RpcMessage | null;
    if (!msg || typeof msg !== 'object' || msg.jsonrpc !== '2.0') return;
    const id = msg.id;
    const hasId = typeof id === 'string' || typeof id === 'number';
    if (typeof msg.method === 'string') {
      if (hasId) void this.handleRequest(id, msg.method, msg.params);
      else this.handleNotification(msg.method, msg.params);
      return;
    }
    // 视图对宿主请求的应答（resource-teardown 的 result / error）
    if (!hasId) return;
    const p = this.pending.get(id);
    if (!p) return;
    this.pending.delete(id);
    window.clearTimeout(p.timer);
    if (msg.error !== undefined) p.reject(new RpcError(RPC_INTERNAL, '视图没有接受该请求'));
    else p.resolve(msg.result);
  };

  private async handleRequest(id: RpcId, method: string, params: unknown): Promise<void> {
    try {
      // 握手幂等：视图重载后再次 initialize 照常回
      if (method === 'ui/initialize') {
        this.initializeSeen = true;
        this.reply(id, {
          protocolVersion: MCP_APPS_PROTOCOL_VERSION,
          hostInfo: HOST_INFO,
          hostCapabilities: { openLinks: {} },
          hostContext: this.opts.hostContext().context,
        });
        return;
      }
      if (method === 'ping') {
        this.reply(id, {});
        return;
      }
      if (!this.handshaken) throw new RpcError(RPC_NOT_INITIALIZED, '未完成握手：请先 ui/initialize');
      const p = (params ?? {}) as Record<string, unknown>;
      switch (method) {
        case 'bbc/request':
          this.reply(id, await this.bbcRequest(id, p));
          return;
        case 'bbc/getContext':
          this.reply(id, this.getContext());
          return;
        case 'bbc/storage.get':
          this.reply(id, { value: storageGet(this.opts.view.pluginId, p.key) });
          return;
        case 'bbc/storage.set':
          storageSet(this.opts.view.pluginId, p.key, p.value);
          this.reply(id, {});
          return;
        case 'bbc/storage.delete':
          storageDelete(this.opts.view.pluginId, p.key);
          this.reply(id, {});
          return;
        case 'bbc/storage.keys':
          this.reply(id, { keys: storageKeys(this.opts.view.pluginId) });
          return;
        case 'bbc/navigate': {
          const replace = p.replace === true;
          if (typeof p.path !== 'string' || !p.path.startsWith('/')) {
            throw new RpcError(RPC_INVALID_PARAMS, 'navigate：path 须为以 / 开头的字符串');
          }
          if (p.path.length > PATH_MAX || p.path.includes('\\') || p.path.startsWith('//')) {
            throw new RpcError(RPC_INVALID_PARAMS, 'navigate：path 不合法');
          }
          this.selfPath = p.path;
          this.opts.onNavigate?.(p.path, replace);
          this.reply(id, {});
          return;
        }
        case 'bbc/setTitle': {
          if (typeof p.title !== 'string') throw new RpcError(RPC_INVALID_PARAMS, 'setTitle：title 须为字符串');
          this.opts.onTitle?.(p.title.trim().slice(0, TITLE_MAX));
          this.reply(id, {});
          return;
        }
        case 'bbc/toast': {
          if (typeof p.text !== 'string' || !p.text.trim()) {
            throw new RpcError(RPC_INVALID_PARAMS, 'toast：text 须为非空字符串');
          }
          const text = p.text.trim().slice(0, TOAST_MAX);
          if (p.level === 'success') void message.success(text);
          else if (p.level === 'warning') void message.warning(text);
          else if (p.level === 'error') void message.error(text);
          else void message.info(text);
          this.reply(id, {});
          return;
        }
        case 'ui/open-link': {
          // 仅 http(s)：其它 scheme（file: / 自定义协议 / javascript:）经系统打开等于代执行
          let u: URL;
          try {
            u = new URL(typeof p.url === 'string' ? p.url : '');
          } catch {
            throw new RpcError(RPC_INVALID_PARAMS, 'open-link：url 不合法');
          }
          if (u.protocol !== 'http:' && u.protocol !== 'https:') {
            throw new RpcError(RPC_INVALID_PARAMS, 'open-link：只支持 http(s) 地址');
          }
          if (!isTauriAvailable()) throw new RpcError(RPC_INTERNAL, '当前环境不能打开外链');
          await invoke('sys_open_url', { url: u.toString() });
          this.reply(id, {});
          return;
        }
        default:
          // tools/call、resources/read、ui/message、ui/update-model-context、
          // ui/request-display-mode、ui/download-file 首版都不支持——统一按方法不存在回
          throw new RpcError(RPC_METHOD_NOT_FOUND, `方法不存在或首版不支持：${method}`);
      }
    } catch (err) {
      this.replyError(id, err);
    }
  }

  private handleNotification(method: string, params: unknown): void {
    switch (method) {
      case 'ui/notifications/initialized':
        // 得先走过 ui/initialize 才算握手（官方顺序就是先请求后通知）
        if (!this.handshaken && this.initializeSeen) {
          this.handshaken = true;
          this.opts.onInitialized?.();
        }
        return;
      case 'ui/notifications/size-changed':
        // 视图向宿主报告自身尺寸——nav / dock 都是定容容器，忽略
        return;
      case 'ui/notifications/request-teardown':
        this.opts.onRequestTeardown?.();
        return;
      case 'notifications/cancelled': {
        const requestId = (params as { requestId?: unknown } | undefined)?.requestId;
        if (typeof requestId === 'string' || typeof requestId === 'number') this.aborts.get(requestId)?.abort();
        return;
      }
      default:
        // 未知通知（含 notifications/message 等首版不承接的）静默丢弃
    }
  }

  /** 当前用户的展示字段——没有令牌，不含任何会话内容 */
  private getContext(): Record<string, unknown> {
    const user = useAuthStore.getState().user;
    const v = this.opts.view;
    return {
      user: user ? { uid: user.uid, name: user.name, avatarUrl: user.avatar ?? null } : null,
      locale: this.opts.hostContext().context.locale,
      plugin: { id: v.pluginId, name: v.pluginName, version: v.version },
      view: { id: v.view.id, placement: v.view.placement },
    };
  }

  private async bbcRequest(reqId: RpcId, p: Record<string, unknown>): Promise<unknown> {
    const req = this.readRequest(p);
    if (p.target === 'plugin') return this.requestPlugin(req);
    if (p.target === 'bbc') return this.requestBbc(reqId, req);
    throw new RpcError(RPC_INVALID_PARAMS, "target 须为 'plugin' 或 'bbc'");
  }

  /** 入参归一：方法 / 路径 / query / 头 / 体。不合规的入参在这里就拒 */
  private readRequest(p: Record<string, unknown>): NormalizedRequest {
    const method = (typeof p.method === 'string' && p.method ? p.method : 'GET').toUpperCase();
    if (!ALLOWED_METHODS.test(method)) throw new RpcError(RPC_INVALID_PARAMS, `不支持的请求方法：${String(p.method)}`);
    let path = p.path;
    if (typeof path !== 'string' || !path.startsWith('/')) throw new RpcError(RPC_INVALID_PARAMS, 'path 须为以 / 开头的字符串');
    if (path.length > PATH_MAX || path.includes('\\') || path.startsWith('//')) throw new RpcError(RPC_INVALID_PARAMS, 'path 不合法');
    if (p.query !== undefined && p.query !== null) {
      if (typeof p.query !== 'object' || Array.isArray(p.query)) throw new RpcError(RPC_INVALID_PARAMS, 'query 须为对象');
      const qs = new URLSearchParams();
      for (const [k, v] of Object.entries(p.query as Record<string, unknown>)) {
        if (v === undefined || v === null) continue;
        if (Array.isArray(v)) for (const x of v) qs.append(k, String(x));
        else qs.append(k, String(v));
      }
      const s = qs.toString();
      if (s) path += `${path.includes('?') ? '&' : '?'}${s}`;
    }
    const cut = path.indexOf('?');
    const headers: Record<string, string> = {};
    if (p.headers !== undefined && p.headers !== null) {
      if (typeof p.headers !== 'object' || Array.isArray(p.headers)) throw new RpcError(RPC_INVALID_PARAMS, 'headers 须为对象');
      for (const [k, v] of Object.entries(p.headers as Record<string, unknown>)) {
        if (typeof v !== 'string') throw new RpcError(RPC_INVALID_PARAMS, `请求头 ${k} 的值须为字符串`);
        headers[k] = v;
      }
    }
    let body: string | undefined;
    if (p.body !== undefined && p.body !== null) {
      body = typeof p.body === 'string' ? p.body : JSON.stringify(p.body);
      if (utf8Bytes(body) > MAX_BODY_BYTES) throw new RpcError(RPC_TOO_LARGE, `请求体超过上限（${MAX_BODY_BYTES >> 20}MB）`);
    }
    return { method, pathname: cut < 0 ? path : path.slice(0, cut), search: cut < 0 ? '' : path.slice(cut), headers, body };
  }

  /** target=plugin：壳转发到清单 ui.api.baseUrl（路径前缀、请求头、票都由壳把关），页面拿不到票 */
  private async requestPlugin(req: NormalizedRequest): Promise<unknown> {
    const v = this.opts.view;
    if (!v.api) throw new RpcError(RPC_INVALID_PARAMS, '该插件未声明后端接口（清单 ui.api.baseUrl）');
    if (!isTauriAvailable()) throw new RpcError(RPC_INTERNAL, '当前环境不能转发请求');
    return this.withSlot(() =>
      pluginHttpRequest({ pluginId: v.pluginId, method: req.method, path: req.pathname + req.search, headers: req.headers, body: req.body })
        .catch((err: unknown) => {
          throw rpcErrorFromHost(err);
        }),
    );
  }

  /**
   * target=bbc：主窗口带登录票直调 bbc 接口。只放行清单 `ui.bbcApi.allow` 的前缀；
   * 认证 / 管理 / 初始化 / 旧代理这些保留前缀硬拒——插件声明了也不行
   */
  private async requestBbc(reqId: RpcId, req: NormalizedRequest): Promise<unknown> {
    const v = this.opts.view;
    const allow = v.bbcApiAllow.filter((x) => typeof x === 'string' && x.startsWith('/'));
    if (allow.length === 0) throw new RpcError(RPC_INVALID_PARAMS, '该插件未声明可访问的 bbc 接口（清单 ui.bbcApi.allow）');
    const { pathname } = req;
    if (pathname.split('/').some((seg) => seg === '..' || seg === '.')) throw new RpcError(RPC_INVALID_PARAMS, 'path 不合法');
    if (BBC_RESERVED_PREFIXES.some((pre) => pathname.startsWith(pre))) {
      throw new RpcError(RPC_INVALID_PARAMS, `该路径不允许插件访问：${pathname}`);
    }
    if (!allow.some((pre) => pathname.startsWith(pre))) {
      throw new RpcError(RPC_INVALID_PARAMS, `路径不在插件声明的范围内：${pathname}`);
    }
    for (const name of Object.keys(req.headers)) {
      if (FORBIDDEN_HEADERS.test(name) || name.toLowerCase().startsWith('x-bbc-')) {
        throw new RpcError(RPC_INVALID_PARAMS, `不允许的请求头：${name}`);
      }
    }
    return this.withSlot(async () => {
      const ac = new AbortController();
      this.aborts.set(reqId, ac);
      let timedOut = false;
      const timer = window.setTimeout(() => {
        timedOut = true;
        ac.abort();
      }, REQUEST_TIMEOUT_MS);
      try {
        return await rawRequest(req.method, pathname + req.search, req.headers, req.body, ac.signal);
      } catch (err) {
        if (timedOut) throw new RpcError(RPC_TIMEOUT, '请求超时');
        // 视图自己取消的：回什么它都不看了
        if (ac.signal.aborted) throw new RpcError(RPC_INTERNAL, '请求已取消');
        if (err instanceof ApiError) {
          // rawRequest 不解信封：这里只会有 9001（路径 / 体积）与 9004（网络层）
          throw new RpcError(err.code === 9004 ? RPC_UNREACHABLE : RPC_INVALID_PARAMS, err.message);
        }
        throw new RpcError(RPC_UNREACHABLE, err instanceof Error ? err.message : '网络层失败');
      } finally {
        window.clearTimeout(timer);
        this.aborts.delete(reqId);
      }
    });
  }

  /** 单实例并发闸：超了直接回忙，不排队 */
  private async withSlot<T>(fn: () => Promise<T>): Promise<T> {
    if (this.inflight >= MAX_INFLIGHT) throw new RpcError(RPC_BUSY, `并发请求已达上限（${MAX_INFLIGHT}）`);
    this.inflight += 1;
    try {
      return await fn();
    } finally {
      this.inflight -= 1;
    }
  }
}
