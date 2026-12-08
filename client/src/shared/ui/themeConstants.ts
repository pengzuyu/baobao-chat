/**
 * 主题单源（D27 主题机制与色彩规范——见 docs/detail/D27-主题机制与色彩规范.md）：
 * 1) antd theme：providers 只调 antdThemeFrom(scheme, accent)，antd 组件取色全走 ConfigProvider；
 * 2) CSS 变量：cssVarsFrom(scheme, accent) 由 providers 注入 document root 的 --bbc-*，
 *    残余自研 CSS（气泡/markdown 等）与 antd 组件**同一份令牌源**，切主题即时联动。
 * tokens.css 仅作 React 挂载前的首屏兜底基线（值=浅色 + 默认深色方案暮蓝，与本文件一致）。
 *
 * 两个正交维度（2026-12-02 三维化：明暗 → 多套外观方案）：
 * - scheme 外观方案：浅色 + 四套深色，每套=一张「层 → 色」表（表面分层 + 灰阶 + 语义色）；
 * - accent 主题色：六套预置主色，只主色系跟随，其余令牌不动；
 * - 「跟随系统」由 theme store 落到浅色或上次手选的深色方案（不在本文件）。
 *
 * 表面分层模型（2026-12-02 用户口径「整个页面一片黑没层次；内容区黑、导航/列表稍浅、
 * 输入框另算」）：四层按明度递增，相邻层差 3~4 个明度点才肉眼可辨（旧暮蓝三层差仅 1~3 点）——
 * - canvas 内容区（聊天/工作台消息流）最暗；chrome 框架（主导航/会话列表/工作台左右栏/聊天头部）
 *   上一档；panel 面板（输入框/卡片/对方气泡/引用块）再上一档=antd colorBgContainer（antd
 *   组件默认面，几十处卡片/输入框零改动自动变亮）；overlay 浮层（弹窗/下拉/抽屉）最浅。
 * - 布局区域一律经 useSurface() 取层名，不直接取色值——这是多套方案一键切换的前提。
 *
 * 色彩方向（2026-11-14 黑白反色 → 11-16 修订1 暗色蓝调 → 11-16 修订2 accent 化 → 12-02 多套深色）：
 * - 深色不用纯黑做默认（纯黑配白字有光晕、刺眼）：暮蓝/中性灰/暖褐内容区明度 11~12%；纯黑
 *   作可选方案（OLED 省电），靠框架/面板层做层次；
 * - 亮色弃纯黑主色：纯黑遇 antd 调色板派生（colorPrimaryBg 每档仅 +5% 明度）产出炭灰
 *   选中底→黑块，故亮色默认晨蓝 #1677ff（antd 官方蓝）；
 * - 墨黑 accent 保留原黑白反色极简风（Menu 选中态显式覆写后观感正常）；
 * - 语义色（success/warning/danger）按底色调亮度（暗底提亮、白底压深），不随 accent/scheme 变。
 * - 第二强调色（secondary）随 accent 变（亮/暗各一档）——主题内需要与主色成对出现又必须
 *   一眼区分的场合用它，不与语义色混用。
 */

import { theme as antdTheme } from 'antd';
import type { ThemeConfig } from 'antd';

/** accent 主题色的亮/暗档位键（深色方案统一取 dark 档） */
export type ToneKey = 'light' | 'dark';

/** 主题色 accent：六套预置，主色系（primary/hover/light）随其切换，其余令牌不动 */
export type ThemeAccent = 'blue' | 'violet' | 'teal' | 'orange' | 'rose' | 'graphite';

/** 单档主题色（light 档=选中浅底 / 己方气泡底；secondary 档=主题内第二强调色） */
interface AccentTone {
  primary: string;
  hover: string;
  light: string;
  secondary: string;
}

/**
 * 主题色注册表（D27 修订2 唯一主色源）：每套 × 亮/暗各 4 档。
 * 亮档=白底压深（antd 官方蓝 #1677ff 系）；暗档=暗底提亮一档 + accent 调深底作选中/气泡。
 * 其余派生档（colorPrimaryBg/hover 等）由 antd 算法从 primary 自动生成。
 *
 * secondary=主题内第二强调色（2026-12-02 用户口径「状态点颜色要随主题色一起变」）：
 * 与本套主色色相差足够大（6px 圆点上一眼能分）、避开 warning（橙）/danger（红）语义区间
 * 以免与「需处理/出错」混淆；亮档压深、暗档提亮。作为类级通用令牌暴露（--bbc-secondary），
 * 不绑定单一用途——首个消费者=会话列表「回答完毕未读」点（与运行中的主色呼吸点成对出现）
 */
export const ACCENTS: Record<ThemeAccent, { label: string; light: AccentTone; dark: AccentTone }> = {
  blue: {
    label: '晨蓝',
    light: { primary: '#1677ff', hover: '#4096ff', light: '#e6f4ff', secondary: '#059669' },
    dark: { primary: '#5b8cff', hover: '#7ba3ff', light: '#1d2739', secondary: '#34d399' },
  },
  violet: {
    label: '紫罗兰',
    light: { primary: '#7c3aed', hover: '#6d28d9', light: '#f1eafd', secondary: '#0891b2' },
    dark: { primary: '#a78bfa', hover: '#c0aefb', light: '#272145', secondary: '#22d3ee' },
  },
  teal: {
    label: '青碧',
    light: { primary: '#0d9488', hover: '#0f766e', light: '#e5f5f2', secondary: '#c026d3' },
    dark: { primary: '#2dd4bf', hover: '#57e0cf', light: '#10312f', secondary: '#e879f9' },
  },
  orange: {
    label: '暖橙',
    light: { primary: '#ea580c', hover: '#c2410c', light: '#fdeee2', secondary: '#4f46e5' },
    dark: { primary: '#fb923c', hover: '#fdb074', light: '#37210f', secondary: '#818cf8' },
  },
  rose: {
    label: '玫红',
    light: { primary: '#e11d48', hover: '#be123c', light: '#fce8ee', secondary: '#0284c7' },
    dark: { primary: '#fb7185', hover: '#fda0ae', light: '#361626', secondary: '#38bdf8' },
  },
  graphite: {
    label: '墨黑',
    light: { primary: '#171717', hover: '#262626', light: '#f0f0f0', secondary: '#4f46e5' },
    dark: { primary: '#e8eaf0', hover: '#dde2ec', light: '#232a36', secondary: '#818cf8' },
  },
};

export const DEFAULT_ACCENT: ThemeAccent = 'blue';

/** 外观方案：浅色 + 四套深色（2026-12-02）。枚举值即持久化值（localStorage bbc-theme） */
export type ThemeScheme = 'light' | 'dusk' | 'slate' | 'umber' | 'midnight';

/** 单套外观方案=一张「层 → 色」表 */
export interface SchemeTone {
  label: string;
  kind: ToneKey;
  /** 页面布局底（antd colorBgLayout）：深色=canvas；浅色沿用 #f5f5f5（保持现状） */
  layout: string;
  /** 内容区：聊天/工作台消息流——四层中最暗 */
  canvas: string;
  /** 框架：主导航/会话列表/工作台左右栏/聊天头部/知识库侧栏 */
  chrome: string;
  /** 面板：输入框/卡片/对方气泡/引用块（= antd colorBgContainer，antd 组件默认面） */
  panel: string;
  /** 浮层：弹窗/下拉/抽屉（= antd colorBgElevated，显式给值不靠算法派生——旧暮蓝派生出
   *  #192743 蓝通道跳变，是色相跳变不是明度层次） */
  overlay: string;
  border: string;
  borderSecondary: string;
  /** 灰阶 10 阶（1=容器表面=panel / 2=次级面（hover/骨架/代码头）/ 3=边框分隔线 /
   *  4~5=滚动条 hover·弱化文本·虚线边框 / 6=次要文字 / 8=正文 / 9=强文本 / 10=标题） */
  gray: readonly string[];
  success: string;
  warning: string;
  danger: string;
}

/** 深色方案共用语义色（暗底提亮档；D27 修订1 起沿用） */
const DARK_SEMANTIC = { success: '#4ade80', warning: '#fbbf24', danger: '#f87171' } as const;

/**
 * 外观方案注册表（唯一表面/灰阶/语义色源）。明度=平均通道占比，括注便于对齐层差。
 * 暮蓝=原「深色」蓝调风格提亮 + 重分层（替换为深色默认）；中性灰/暖褐同明度阶梯换色温；
 * 纯黑内容区 #000（OLED），层差压缩到 5~6 点仍可辨
 */
export const SCHEMES: Record<ThemeScheme, SchemeTone> = {
  light: {
    label: '浅色',
    kind: 'light',
    layout: '#f5f5f5',
    canvas: '#ffffff',
    chrome: '#ffffff',
    panel: '#ffffff',
    overlay: '#ffffff',
    border: '#e5e5e5',
    borderSecondary: '#f0f0f0',
    gray: ['#ffffff', '#f5f5f5', '#e5e5e5', '#d4d4d4', '#a3a3a3', '#737373', '#525252', '#3f3f3f', '#262626', '#171717'],
    success: '#16a34a',
    warning: '#d97706',
    danger: '#dc2626',
  },
  dusk: {
    label: '暮蓝',
    kind: 'dark',
    layout: '#191d25',
    canvas: '#191d25', // 12%
    chrome: '#20252e', // 15%
    panel: '#292f3a', // 19%
    overlay: '#323947', // 23%
    border: '#38404f',
    borderSecondary: '#2f3542',
    gray: ['#292f3a', '#303744', '#38404f', '#3f4756', '#4d5668', '#8a93a5', '#9aa3b2', '#c6ccd8', '#dde2ec', '#e8eaf0'],
    ...DARK_SEMANTIC,
  },
  slate: {
    label: '中性灰',
    kind: 'dark',
    layout: '#1c1c1c',
    canvas: '#1c1c1c', // 11%
    chrome: '#242424', // 14%
    panel: '#2e2e2e', // 18%
    overlay: '#373737', // 22%
    border: '#3d3d3d',
    borderSecondary: '#343434',
    gray: ['#2e2e2e', '#353535', '#3d3d3d', '#444444', '#525252', '#8f8f8f', '#9e9e9e', '#c9c9c9', '#dcdcdc', '#e8e8e8'],
    ...DARK_SEMANTIC,
  },
  umber: {
    label: '暖褐',
    kind: 'dark',
    layout: '#1f1c19',
    canvas: '#1f1c19', // 11%
    chrome: '#282420', // 14%
    panel: '#342f28', // 18%
    overlay: '#3e382f', // 22%
    border: '#464036',
    borderSecondary: '#3b362e',
    gray: ['#342f28', '#3b352d', '#464036', '#4d463b', '#5c5447', '#948d82', '#a39b8f', '#cdc5b9', '#e0d9cf', '#ece6dc'],
    ...DARK_SEMANTIC,
  },
  midnight: {
    label: '纯黑',
    kind: 'dark',
    layout: '#000000',
    canvas: '#000000', // 0%
    chrome: '#0f0f10', // 6%
    panel: '#1a1a1c', // 11%
    overlay: '#242427', // 14%
    border: '#2c2c30',
    borderSecondary: '#222225',
    gray: ['#1a1a1c', '#1f1f22', '#2c2c30', '#323236', '#3c3c40', '#8a8f99', '#9aa0ab', '#c4c9d2', '#dadfe7', '#e8eaf0'],
    ...DARK_SEMANTIC,
  },
};

/** 外观方案注册表键序（切换界面按此排列：浅色在前，深色按默认优先） */
export const SCHEME_ORDER: readonly ThemeScheme[] = ['light', 'dusk', 'slate', 'umber', 'midnight'];

/** 「跟随系统」命中深色时的回落方案（用户未手选过深色时） */
export const DEFAULT_DARK_SCHEME: ThemeScheme = 'dusk';

export function isScheme(v: unknown): v is ThemeScheme {
  return typeof v === 'string' && v in SCHEMES;
}

export function isDarkScheme(scheme: ThemeScheme): boolean {
  return SCHEMES[scheme].kind === 'dark';
}

const schemeOf = (scheme: ThemeScheme): SchemeTone => SCHEMES[scheme];
const toneOf = (scheme: ThemeScheme, accent: ThemeAccent): AccentTone => ACCENTS[accent][SCHEMES[scheme].kind];

const FONT_FAMILY = `-apple-system, 'PingFang SC', 'Microsoft YaHei', 'Inter', sans-serif`;

/** 表面层令牌（经 useSurface 读取；antd 侧对应键见 antdThemeFrom） */
export interface Surface {
  canvas: string;
  chrome: string;
  panel: string;
  overlay: string;
}

/** 扩展令牌：antd 5 把 theme.token 里的自定义键原样透出到 useToken()（5.22 实测） */
type SurfaceToken = { colorBgCanvas: string; colorBgChrome: string };

/**
 * 布局区域取层色的唯一入口：内容区/框架/面板/浮层四层。组件只引用层名不引用色值，
 * 多套外观方案才能一键切换。兜底：无 ConfigProvider 注入时回落 antd 原生令牌
 */
export function useSurface(): Surface {
  const { token } = antdTheme.useToken();
  const t = token as typeof token & Partial<SurfaceToken>;
  return {
    canvas: t.colorBgCanvas ?? token.colorBgLayout,
    chrome: t.colorBgChrome ?? token.colorBgContainer,
    panel: token.colorBgContainer,
    overlay: token.colorBgElevated,
  };
}

/**
 * antd ThemeConfig 单源工厂（D26 §2 起沿用；D27 修订2 扩 accent 维度；2026-12-02 扩 scheme 维度）
 *
 * `reduceMotion`：系统「减少动态效果」（Windows 辅助功能里关闭「动画效果」即命中）。
 * 命中时显式关掉 antd 动效（token.motion=false）而不是靠 global.css 的
 * `animation-duration: .01ms !important` 硬压——后者会把弹层（Dropdown/Select 的下拉、
 * Modal）的 rc-motion 生命周期掐在半路，2026-11-23 Windows 真机出现过「点了不弹出」。 */
export function antdThemeFrom(scheme: ThemeScheme, accent: ThemeAccent = DEFAULT_ACCENT, reduceMotion = false): ThemeConfig {
  const s = schemeOf(scheme);
  const t = toneOf(scheme, accent);
  // 自定义键须经变量赋值绕开对象字面量的多余属性检查（antd 的 token 类型不认识它们）
  const token: NonNullable<ThemeConfig['token']> & SurfaceToken = {
    colorPrimary: t.primary,
    colorInfo: t.primary,
    colorSuccess: s.success,
    colorWarning: s.warning,
    colorError: s.danger,
    colorText: s.gray[9],
    colorTextSecondary: s.gray[6],
    colorBorder: s.border,
    colorBorderSecondary: s.borderSecondary,
    colorBgContainer: s.panel,
    colorBgLayout: s.layout,
    colorBgBase: s.canvas,
    colorBgElevated: s.overlay,
    colorBgCanvas: s.canvas,
    colorBgChrome: s.chrome,
    borderRadius: 6, // = --bbc-radius-control
    fontSize: 14, // = --bbc-font-14
    controlHeight: 32,
    fontFamily: FONT_FAMILY,
    motion: !reduceMotion,
  };
  return {
    algorithm: s.kind === 'dark' ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm,
    token,
    components: {
      Button: { borderRadius: 6 },
      Modal: { titleFontSize: 16 }, // = --bbc-font-16
      // 表头底：深色取框架层（与表面同源）；浅色沿用 #f5f5f5（保持现状）
      Table: { headerBg: s.kind === 'dark' ? s.chrome : '#f5f5f5' },
      // D27 修订2：显式覆写选中态——antd 默认 itemSelectedBg=colorPrimaryBg（主色调色板派生
      // 第 1 档），纯黑/近白主色派生异常（炭灰黑块），走 accent 注册表三档才可控；
      // 全局生效（主导航竖排 + 设置页/管理页水平菜单）
      Menu: { itemSelectedBg: t.light, itemSelectedColor: t.primary },
    },
  };
}

/**
 * CSS 变量注入源（D27 机制核心）：providers 在主题切换时把本表写入 document root，
 * 使残余自研 CSS（var(--bbc-*)）与 antd 组件同源取色。键名与 tokens.css 对齐。
 * --bbc-bg-* 为表面四层（global.css 的布局栏/body 经它们取层色，与 useSurface 同源）
 */
export function cssVarsFrom(scheme: ThemeScheme, accent: ThemeAccent = DEFAULT_ACCENT): Record<string, string> {
  const s = schemeOf(scheme);
  const t = toneOf(scheme, accent);
  const vars: Record<string, string> = {
    '--bbc-primary': t.primary,
    '--bbc-primary-hover': t.hover,
    '--bbc-primary-light': t.light,
    '--bbc-secondary': t.secondary, // 主题内第二强调色（随 accent）
    '--bbc-success': s.success,
    '--bbc-warning': s.warning,
    '--bbc-danger': s.danger,
    '--bbc-info': t.primary, // info 跟随主题色
    '--bbc-bg-canvas': s.canvas,
    '--bbc-bg-chrome': s.chrome,
    '--bbc-bg-panel': s.panel,
    '--bbc-bg-overlay': s.overlay,
  };
  s.gray.forEach((v, i) => {
    vars[`--bbc-gray-${i + 1}`] = v;
  });
  return vars;
}

// ── MCP Apps 官方样式变量（D45 §6.4）：插件视图首帧注入 + hostContext.styles ──────

const FONT_MONO = `ui-monospace, 'JetBrains Mono', Consolas, monospace`;

/** 投影两档：与 tokens.css 同值（浅色一套，深色方案共用一套）——两张表谁改了都要同步另一张 */
const SHADOWS: Record<ToneKey, { pop: string; card: string }> = {
  light: { pop: '0 4px 16px rgba(31, 35, 41, 0.12)', card: '0 8px 32px rgba(31, 35, 41, 0.08)' },
  dark: { pop: '0 4px 16px rgba(0, 0, 0, 0.5)', card: '0 8px 32px rgba(0, 0, 0, 0.45)' },
};

/**
 * 官方变量键全集（@modelcontextprotocol/ext-apps 2.1.0 的 `McpUiStyleVariableKey`，共 76 个）。
 * 官方 SDK 用这份枚举校验 `hostContext.styles`：键不在表内的会被判非法——bbc 自家变量
 * 因此不进 `styles`，走 `hostContext.bbc.vars`。升级官方包时对照这里
 */
export type McpUiStyleVariableKey =
  | '--color-background-primary' | '--color-background-secondary' | '--color-background-tertiary'
  | '--color-background-inverse' | '--color-background-ghost' | '--color-background-info'
  | '--color-background-danger' | '--color-background-success' | '--color-background-warning'
  | '--color-background-disabled'
  | '--color-text-primary' | '--color-text-secondary' | '--color-text-tertiary'
  | '--color-text-inverse' | '--color-text-ghost' | '--color-text-info'
  | '--color-text-danger' | '--color-text-success' | '--color-text-warning' | '--color-text-disabled'
  | '--color-border-primary' | '--color-border-secondary' | '--color-border-tertiary'
  | '--color-border-inverse' | '--color-border-ghost' | '--color-border-info'
  | '--color-border-danger' | '--color-border-success' | '--color-border-warning'
  | '--color-border-disabled'
  | '--color-ring-primary' | '--color-ring-secondary' | '--color-ring-inverse' | '--color-ring-info'
  | '--color-ring-danger' | '--color-ring-success' | '--color-ring-warning'
  | '--font-sans' | '--font-mono'
  | '--font-weight-normal' | '--font-weight-medium' | '--font-weight-semibold' | '--font-weight-bold'
  | '--font-text-xs-size' | '--font-text-sm-size' | '--font-text-md-size' | '--font-text-lg-size'
  | '--font-heading-xs-size' | '--font-heading-sm-size' | '--font-heading-md-size'
  | '--font-heading-lg-size' | '--font-heading-xl-size'
  | '--font-heading-2xl-size' | '--font-heading-3xl-size'
  | '--font-text-xs-line-height' | '--font-text-sm-line-height' | '--font-text-md-line-height'
  | '--font-text-lg-line-height'
  | '--font-heading-xs-line-height' | '--font-heading-sm-line-height' | '--font-heading-md-line-height'
  | '--font-heading-lg-line-height' | '--font-heading-xl-line-height'
  | '--font-heading-2xl-line-height' | '--font-heading-3xl-line-height'
  | '--border-radius-xs' | '--border-radius-sm' | '--border-radius-md' | '--border-radius-lg'
  | '--border-radius-xl' | '--border-radius-full'
  | '--border-width-regular'
  | '--shadow-hairline' | '--shadow-sm' | '--shadow-md' | '--shadow-lg';

/**
 * bbc 提供的官方变量键。有意不提供的 6 个（壳里没有对应的值，写了就是编）：
 * `--shadow-hairline` / `--shadow-lg`、`--font-heading-2xl-*` / `--font-heading-3xl-*`
 */
export const MCP_STYLE_VAR_KEYS = [
  '--color-background-primary',
  '--color-background-secondary',
  '--color-background-tertiary',
  '--color-background-inverse',
  '--color-background-ghost',
  '--color-background-info',
  '--color-background-danger',
  '--color-background-success',
  '--color-background-warning',
  '--color-background-disabled',
  '--color-text-primary',
  '--color-text-secondary',
  '--color-text-tertiary',
  '--color-text-inverse',
  '--color-text-ghost',
  '--color-text-info',
  '--color-text-danger',
  '--color-text-success',
  '--color-text-warning',
  '--color-text-disabled',
  '--color-border-primary',
  '--color-border-secondary',
  '--color-border-tertiary',
  '--color-border-inverse',
  '--color-border-ghost',
  '--color-border-info',
  '--color-border-danger',
  '--color-border-success',
  '--color-border-warning',
  '--color-border-disabled',
  '--color-ring-primary',
  '--color-ring-secondary',
  '--color-ring-inverse',
  '--color-ring-info',
  '--color-ring-danger',
  '--color-ring-success',
  '--color-ring-warning',
  '--font-sans',
  '--font-mono',
  '--font-weight-normal',
  '--font-weight-medium',
  '--font-weight-semibold',
  '--font-weight-bold',
  '--font-text-xs-size',
  '--font-text-sm-size',
  '--font-text-md-size',
  '--font-text-lg-size',
  '--font-heading-xs-size',
  '--font-heading-sm-size',
  '--font-heading-md-size',
  '--font-heading-lg-size',
  '--font-heading-xl-size',
  '--font-text-xs-line-height',
  '--font-text-sm-line-height',
  '--font-text-md-line-height',
  '--font-text-lg-line-height',
  '--font-heading-xs-line-height',
  '--font-heading-sm-line-height',
  '--font-heading-md-line-height',
  '--font-heading-lg-line-height',
  '--font-heading-xl-line-height',
  '--border-radius-xs',
  '--border-radius-sm',
  '--border-radius-md',
  '--border-radius-lg',
  '--border-radius-xl',
  '--border-radius-full',
  '--border-width-regular',
  '--shadow-sm',
  '--shadow-md',
] as const;

type ProvidedKey = (typeof MCP_STYLE_VAR_KEYS)[number];
/** 官方有、bbc 不提供的键（与上面列的 6 个一一对应） */
type WithheldKey =
  | '--shadow-hairline' | '--shadow-lg'
  | '--font-heading-2xl-size' | '--font-heading-2xl-line-height'
  | '--font-heading-3xl-size' | '--font-heading-3xl-line-height';
type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends (<T>() => T extends B ? 1 : 2) ? true : false;
type Assert<T extends true> = T;
// 编译期锁两件事：提供的键都是官方键（拼错即红）；官方键 − 提供的键恰好是有意不给的 6 个
export type ProvidedKeysAreOfficial = Assert<ProvidedKey extends McpUiStyleVariableKey ? true : false>;
export type AllOfficialKeysAccountedFor = Assert<Equal<Exclude<McpUiStyleVariableKey, ProvidedKey>, WithheldKey>>;

export type McpStyleVars = Record<ProvidedKey, string>;

/**
 * 官方样式变量映射表（D45 §6.4；`cssVarsFrom` 的姊妹函数——同一张 SCHEMES / ACCENTS 表取值）。
 * 纯函数、不碰 DOM：容器把它写进入口的 `<head>`，也放进 `hostContext.styles`。
 *
 * 几处取值口径：
 * - 文字三档 = `gray[9]` / `gray[6]`（与 antd colorText / colorTextSecondary 同源）/ `gray[5]`；禁用 `gray[4]`
 * - 官方变量里没有强调色：主色的文字、底、边框、焦点环借用 info 四键，焦点环另给
 *   `--color-ring-primary` / `-secondary`（主题色 / 第二强调色）
 * - 字号与行高取 antd 派生令牌（种子 fontSize 14：fontHeight 22 / SM 20 / LG 24；
 *   标题 16 / 20 / 24 / 30 / 38 对应行高 24 / 28 / 32 / 38 / 46）
 * - 圆角：xs 2、md 8 取 antd 派生；sm 6 / lg 10 / xl 12 = 控件 / 卡片 / 弹窗
 */
export function mcpStyleVarsFrom(scheme: ThemeScheme, accent: ThemeAccent = DEFAULT_ACCENT): McpStyleVars {
  const s = schemeOf(scheme);
  const t = toneOf(scheme, accent);
  const text = s.gray[9];
  return {
    '--color-background-primary': s.canvas,
    '--color-background-secondary': s.panel,
    '--color-background-tertiary': s.chrome,
    '--color-background-inverse': text,
    '--color-background-ghost': 'transparent',
    '--color-background-info': t.light,
    '--color-background-danger': s.danger,
    '--color-background-success': s.success,
    '--color-background-warning': s.warning,
    '--color-background-disabled': s.gray[3],
    '--color-text-primary': text,
    '--color-text-secondary': s.gray[6],
    '--color-text-tertiary': s.gray[5],
    '--color-text-inverse': s.canvas,
    '--color-text-ghost': 'transparent',
    '--color-text-info': t.primary,
    '--color-text-danger': s.danger,
    '--color-text-success': s.success,
    '--color-text-warning': s.warning,
    '--color-text-disabled': s.gray[4],
    '--color-border-primary': s.border,
    '--color-border-secondary': s.borderSecondary,
    '--color-border-tertiary': s.gray[1],
    '--color-border-inverse': text,
    '--color-border-ghost': 'transparent',
    '--color-border-info': t.primary,
    '--color-border-danger': s.danger,
    '--color-border-success': s.success,
    '--color-border-warning': s.warning,
    '--color-border-disabled': s.gray[3],
    '--color-ring-primary': t.primary,
    '--color-ring-secondary': t.secondary,
    '--color-ring-inverse': text,
    '--color-ring-info': t.primary,
    '--color-ring-danger': s.danger,
    '--color-ring-success': s.success,
    '--color-ring-warning': s.warning,
    '--font-sans': FONT_FAMILY,
    '--font-mono': FONT_MONO,
    '--font-weight-normal': '400',
    '--font-weight-medium': '500',
    '--font-weight-semibold': '600',
    '--font-weight-bold': '700',
    '--font-text-xs-size': '12px',
    '--font-text-sm-size': '13px',
    '--font-text-md-size': '14px',
    '--font-text-lg-size': '16px',
    '--font-heading-xs-size': '16px',
    '--font-heading-sm-size': '20px',
    '--font-heading-md-size': '24px',
    '--font-heading-lg-size': '30px',
    '--font-heading-xl-size': '38px',
    '--font-text-xs-line-height': '20px',
    '--font-text-sm-line-height': '20px',
    '--font-text-md-line-height': '22px',
    '--font-text-lg-line-height': '24px',
    '--font-heading-xs-line-height': '24px',
    '--font-heading-sm-line-height': '28px',
    '--font-heading-md-line-height': '32px',
    '--font-heading-lg-line-height': '38px',
    '--font-heading-xl-line-height': '46px',
    '--border-radius-xs': '2px',
    '--border-radius-sm': '6px',
    '--border-radius-md': '8px',
    '--border-radius-lg': '10px',
    '--border-radius-xl': '12px',
    '--border-radius-full': '9999px',
    '--border-width-regular': '1px',
    '--shadow-sm': SHADOWS[s.kind].pop,
    '--shadow-md': SHADOWS[s.kind].card,
  };
}
