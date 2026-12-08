/**
 * 插件界面资源地址（D45 §6.2）：`{origin}/{pluginId}/{version}/{path}`。
 *
 * origin 按平台分两种，判据与 Tauri 自带的 convertFileSrc 相同（UA 含 Windows）：
 * Windows 上自定义协议必须以 http 形态出现，其余平台是 `<scheme>://localhost`。
 * 两边壳都注册了（plugin_ui.rs），这里只是给入口 fetch 与页面里的 `<base href>` 选对那个。
 */

export const PLUGIN_UI_SCHEME = 'bbc-plugin';

export function pluginUiOrigin(): string {
  const ua = typeof navigator !== 'undefined' ? navigator.userAgent : '';
  return ua.includes('Windows') ? `http://${PLUGIN_UI_SCHEME}.localhost` : `${PLUGIN_UI_SCHEME}://localhost`;
}

/** 包内某个文件的地址。路径逐段编码（文件名里的空格、中文照常） */
export function pluginUiUrl(pluginId: string, version: string, relPath: string): string {
  const segs = relPath
    .replace(/^\.\//, '')
    .split('/')
    .filter((s) => s !== '' && s !== '.')
    .map((s) => encodeURIComponent(s));
  return `${pluginUiOrigin()}/${encodeURIComponent(pluginId)}/${encodeURIComponent(version)}/${segs.join('/')}`;
}

/** 入口所在目录的地址（以 / 结尾）——注入页面的 `<base href>`，相对路径靠它解析 */
export function pluginUiDirUrl(pluginId: string, version: string, entry: string): string {
  const normalized = entry.replace(/^\.\//, '');
  const cut = normalized.lastIndexOf('/');
  const dir = cut < 0 ? '' : normalized.slice(0, cut);
  return `${pluginUiUrl(pluginId, version, dir === '' ? '.' : dir)}/`;
}
