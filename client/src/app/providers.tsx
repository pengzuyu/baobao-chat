/**
 * 全局 Provider 组合层（app/）：React Query + AntD 主题融合 + i18n locale（E12）。
 * antd 内置文案随 bbc-locale 切换；应用文案经 shared/i18n t()。
 * AntD token 融合（D27 主题机制与色彩规范；修订2 增 accent 维度）：
 * - antd 组件：ConfigProvider theme=antdThemeFrom(mode, accent) 单源；
 * - 残余自研 CSS：cssVarsFrom(mode, accent) 注入 document root --bbc-*，与 antd 同源联动。
 */

import { QueryClient, QueryClientProvider, useQueryClient } from '@tanstack/react-query';
import { ConfigProvider } from 'antd';
import zhCN from 'antd/locale/zh_CN';
import enUS from 'antd/locale/en_US';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useThemeStore } from '../shared/store/theme';
import { useI18nStore } from '../shared/i18n';
import { useAuthStore } from '../features/auth/store/auth';
import { useKbTabs } from '../features/kb/store/kbTabs';
import { antdThemeFrom, cssVarsFrom } from '../shared/ui/themeConstants';

// Query 全局默认：不自动重试（错误态由用户点重试，六态 error）；窗口聚焦不自动刷
const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      retry: false,
      refetchOnWindowFocus: false,
      staleTime: 30_000,
    },
  },
});

/**
 * 账号切换缓存隔离（2026-11-13 真机修复）：登出不刷新页面时 react-query 缓存
 * （['kb','nodes',spaceId] 等）跨账号泄漏——新账号前端拿旧账号的空间 ID 发请求
 * → 服务端正确回 7002「无该空间的访问权限」。user 变 null（登出/令牌过期）即
 * 全清服务端数据缓存 + kb 本地残留（最近查看 localStorage/tab 页签），覆盖全部登出路径。
 */
function AuthCacheBoundary({ children }: { children: ReactNode }) {
  const qc = useQueryClient();
  const user = useAuthStore((s) => s.user);
  const hadUser = useRef(!!user);
  useEffect(() => {
    if (hadUser.current && !user) {
      qc.clear();
      try {
        localStorage.removeItem('bbc:kb:recent');
      } catch {
        /* 隐私模式写失败静默 */
      }
      useKbTabs.setState({ tabs: [{ key: 'home', title: '首页' }], activeKey: 'home' });
    }
    hadUser.current = !!user;
  }, [user, qc]);
  return <>{children}</>;
}

export function AppProviders({ children }: { children: ReactNode }) {
  const resolved = useThemeStore((s) => s.resolved);
  const accent = useThemeStore((s) => s.accent);
  const locale = useI18nStore((s) => s.locale);
  // resolved 即外观方案（2026-12-02 起深色有四套，不再折成 light/dark 二值；两工厂直接吃方案）
  const scheme = resolved;
  // 系统「减少动态效果」（Windows：设置→辅助功能→视觉效果→动画效果=关）
  const reduceMotion = useReducedMotion();

  // D27 机制核心：--bbc-* CSS 变量随 antd 主题单源注入（残余自研 CSS 与 antd 组件同源联动）
  useEffect(() => {
    const root = document.documentElement;
    for (const [k, v] of Object.entries(cssVarsFrom(scheme, accent))) root.style.setProperty(k, v);
  }, [scheme, accent]);

  return (
    <QueryClientProvider client={queryClient}>
      <AuthCacheBoundary>
        <ConfigProvider locale={locale === 'en' ? enUS : zhCN} theme={antdThemeFrom(scheme, accent, reduceMotion)}>
          {children}
        </ConfigProvider>
      </AuthCacheBoundary>
    </QueryClientProvider>
  );
}

/** prefers-reduced-motion 订阅（跟随系统切换，不必重启应用） */
function useReducedMotion(): boolean {
  const [reduced, setReduced] = useState(false);
  useEffect(() => {
    const mq = window.matchMedia('(prefers-reduced-motion: reduce)');
    setReduced(mq.matches);
    const onChange = (e: MediaQueryListEvent) => setReduced(e.matches);
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }, []);
  return reduced;
}
