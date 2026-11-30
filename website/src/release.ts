/**
 * 发布信息数据源（D21）：运行时拉取同源 /update/release-info.json
 * （管理后台发布后由服务端动态生成；脚本链路则由 gen-manifest.mjs 生成、publish.sh 发布）——
 * 发新版官网自动跟进各平台最新版本与下载直链，无需重建网站。
 * 各平台独立推进（2026-11-30）：每张平台卡片展示该平台自己的线上版本与历史版本。
 * 拉取失败（未发布/更新源不可达）回落 null → 页面呈现「暂未发布」占位态。
 */

export interface DownloadItem {
  /** 平台键（darwin-x86_64 / darwin-aarch64 / linux-x86_64 / windows-x86_64） */
  platform: string;
  /** 展示名 */
  label: string;
  /** 文件名 */
  file: string;
  /** 下载直链（绝对地址） */
  url: string;
  /** 字节数 */
  size: number;
  sha256: string;
  /** 是否参与应用内自动更新（.app.tar.gz / .AppImage / -setup.exe 为 true） */
  autoUpdate: boolean;
}

export interface ReleaseEntry {
  version: string;
  date: string;
  notes: string;
  downloads: DownloadItem[];
}

/** 按平台视图的一行：该平台线上版本及其下载项（服务端动态清单提供；各平台独立推进） */
export interface PlatformRelease {
  platform: string;
  label: string;
  version: string;
  date: string;
  notes: string;
  downloads: DownloadItem[];
}

export interface ReleaseInfo {
  version: string;
  date: string;
  notes: string;
  downloads: DownloadItem[];
  /** 历史版本（含最新，按版本倒序；旧清单无此字段时缺省） */
  releases?: ReleaseEntry[];
  /** 按平台视图（反映各平台线上版本与回滚；脚本链路的静态清单无此字段，官网自行从 releases 推导） */
  platforms?: PlatformRelease[];
}

export async function loadReleaseInfo(): Promise<ReleaseInfo | null> {
  try {
    const res = await fetch('/update/release-info.json', { cache: 'no-store' });
    if (!res.ok) return null;
    const data = (await res.json()) as ReleaseInfo;
    if (!data || typeof data.version !== 'string' || !Array.isArray(data.downloads)) return null;
    return data;
  } catch {
    return null;
  }
}

/** 人类可读大小（MB 保留一位） */
export function formatSize(bytes: number): string {
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

/** 日期展示（2026-11-12） */
export function formatDate(iso: string): string {
  return iso.slice(0, 10);
}

/** 单个平台自己的历史版本（各平台分别记录；沿用清单 releases 的版本倒序） */
export interface PlatformHistoryEntry {
  version: string;
  date: string;
  items: DownloadItem[];
}

/**
 * 一个平台的下载卡片：该平台的线上版本 + 该平台自己的历史版本。
 * 过滤掉 updater 专用中间产物（.app.tar.gz——官网只给 .dmg/.exe 等安装形态）。
 * 各平台独立推进（2026-11-30）：线上版本互不对齐，发 Windows 0.1.9 不影响 macOS 0.1.10。
 */
export interface PlatformGroup {
  key: string;
  title: string;
  hint: string;
  /** 该平台线上版本；无已发布包=null */
  version: string | null;
  date: string | null;
  notes: string;
  /** 线上版本的安装形态 */
  items: DownloadItem[];
  /** 该平台自己的历史版本（不含线上版本；可回退下载） */
  history: PlatformHistoryEntry[];
  current: boolean;
}

const isInstaller = (d: DownloadItem) => !d.file.endsWith('.app.tar.gz');

type PlatformKind = 'mac-arm' | 'mac-x64' | 'linux' | 'win';

export function groupDownloads(info: ReleaseInfo): PlatformGroup[] {
  // 极旧清单无 releases：用顶层字段合成单版本，后续逻辑统一
  const releases: ReleaseEntry[] =
    info.releases && info.releases.length > 0
      ? info.releases
      : [{ version: info.version, date: info.date, notes: info.notes, downloads: info.downloads }];
  const group = (key: string, title: string, hint: string, kind: PlatformKind): PlatformGroup => {
    // 该平台自己的版本线（版本倒序，只留有安装形态的版本）
    const line = releases
      .map((r) => ({
        version: r.version,
        date: r.date,
        notes: r.notes,
        items: r.downloads.filter((d) => d.platform === key && isInstaller(d)),
      }))
      .filter((e) => e.items.length > 0);
    // 线上版本：服务端按平台视图优先（回滚后线上版本未必是版本号最高的那个）；
    // 无该字段（脚本链路静态清单/旧服务端）→ 取版本号最高的一版
    const live = info.platforms?.find((p) => p.platform === key);
    const liveItems = live?.downloads.filter(isInstaller) ?? [];
    const top = line[0];
    const head =
      live && liveItems.length > 0
        ? { version: live.version, date: live.date, notes: live.notes, items: liveItems }
        : top ?? { version: null, date: null, notes: '', items: [] };
    return {
      key,
      title,
      hint,
      ...head,
      history: line.filter((e) => e.version !== head.version),
      current: isPlatform(kind),
    };
  };
  return [
    group(
      'darwin-aarch64',
      'macOS · Apple 芯片',
      'M 系列 Mac 原生包。首次安装如提示无法验证开发者：右键安装包 →「打开」。',
      'mac-arm',
    ),
    group('darwin-x86_64', 'macOS · Intel 芯片', 'Intel Mac 原生包（Apple 芯片机器可经 Rosetta 运行）。', 'mac-x64'),
    group('linux-x86_64', 'Linux · x86_64', 'AppImage 支持应用内自动更新；deb 需手动到官网重新下载升级。', 'linux'),
    group('windows-x86_64', 'Windows · x64', 'NSIS 安装器，支持应用内自动更新（passive 静默装）。', 'win'),
  ];
}

/** 粗粒度平台识别（高亮「推荐下载」；识别不了全部不高亮） */
function isPlatform(kind: PlatformKind): boolean {
  if (typeof navigator === 'undefined') return false;
  const ua = navigator.userAgent;
  if (!ua.includes('Mac OS')) {
    if (kind === 'linux') return ua.includes('Linux') && !ua.includes('Android');
    if (kind === 'win') return ua.includes('Windows');
    return false;
  }
  // macOS：Safari/WebKit UA 不暴露架构——Apple 芯片版优先（Intel 机器经 Rosetta 亦可运行）
  if (kind === 'mac-arm') return true;
  return false;
}
