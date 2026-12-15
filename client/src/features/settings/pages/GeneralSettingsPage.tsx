/**
 * 设置 · 通用（D01 §4.2）：
 * - 外观方案：浅色 + 四套深色 + 跟随系统（2026-12-02 多套深色，取代原三态 Segmented）——
 *   带层次预览的卡片式单选；主题色六套（D27 修订2 accent 化）与外观方案正交
 *   ——经 shared/store/theme 持久化（UI 偏好，localStorage bbc-theme / bbc-theme-dark / bbc-accent）
 * - 语言三态真实生效（E12：zh-CN/en/system——切换即时生效，antd 内置文案联动）
 * D26-O3：语言下拉→Select、卡片壳→Card（theme-card/settings-* 退役）。
 */

import type { ReactNode } from 'react';
import { Card, Flex, Select, Space, Typography, theme } from 'antd';
import { Languages, Monitor, Palette } from 'lucide-react';
import { useThemeStore } from '../../../shared/store/theme';
import { SCHEMES, SCHEME_ORDER, type ThemeScheme } from '../../../shared/ui/themeConstants';
import { useI18nStore } from '../../../shared/i18n';
import { AccentSwatches } from '../../../shared/ui/AccentSwatches';
import { SchemePreview } from '../../../shared/ui/SchemePreview';
import { AutostartSection } from '../components/AutostartSection';
import { HooksSection } from '../components/HooksSection';
import { WorkspaceLocationSection } from '../components/WorkspaceLocationSection';

/** 外观方案单选卡：预览缩略图 + 名称（+ 可选副文案）；选中=主色描边 */
function SchemeOption({
  selected,
  onClick,
  preview,
  label,
  hint,
}: {
  selected: boolean;
  onClick: () => void;
  preview: ReactNode;
  label: string;
  hint?: string;
}) {
  const { token } = theme.useToken();
  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={onClick}
      style={{
        display: 'flex',
        flexDirection: 'column',
        alignItems: 'center',
        gap: 6,
        padding: '8px 10px',
        borderRadius: 8,
        cursor: 'pointer',
        background: 'transparent',
        border: `1.5px solid ${selected ? token.colorPrimary : token.colorBorder}`,
        color: selected ? token.colorPrimary : token.colorText,
        fontSize: 12,
        lineHeight: 1.4,
        fontFamily: 'inherit',
      }}
    >
      {preview}
      <span>{label}</span>
      {hint ? <span style={{ fontSize: 11, color: token.colorTextSecondary }}>{hint}</span> : null}
    </button>
  );
}

export function GeneralSettingsPage() {
  // E12：语言偏好（三态；切换即时生效——设置页与导航文案走 t()，antd 走 ConfigProvider）
  const pref = useI18nStore((s) => s.pref);
  const setPref = useI18nStore((s) => s.setPref);
  const mode = useThemeStore((s) => s.mode);
  const resolved = useThemeStore((s) => s.resolved);
  const setMode = useThemeStore((s) => s.setMode);

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <Typography.Title level={5} style={{ margin: 0 }}>
        通用
      </Typography.Title>

      <Card size="small" title="外观 · 主题">
        <Flex align="center" gap={12} wrap="wrap">
          <Flex gap={8} wrap="wrap">
            {SCHEME_ORDER.map((key: ThemeScheme) => (
              <SchemeOption
                key={key}
                selected={mode === key}
                onClick={() => setMode(key)}
                preview={<SchemePreview scheme={key} />}
                label={SCHEMES[key].label}
              />
            ))}
            <SchemeOption
              selected={mode === 'system'}
              onClick={() => setMode('system')}
              // 跟随系统没有自己的层表：预览当前实际生效的那套，角标系统图标
              preview={
                <span style={{ position: 'relative', display: 'inline-block' }}>
                  <SchemePreview scheme={resolved} />
                  <Monitor size={12} aria-hidden style={{ position: 'absolute', right: 2, bottom: 2, color: 'var(--bbc-gray-7)' }} />
                </span>
              }
              label="跟随系统"
              hint={mode === 'system' ? `当前：${SCHEMES[resolved].label}` : undefined}
            />
          </Flex>
          <Typography.Text type="secondary">
            内容区最暗，导航与列表稍浅，输入框与卡片再浅一档；深色方案可随时切换，跟随系统时沿用你上次手选的深色
          </Typography.Text>
        </Flex>
      </Card>

      <Card size="small" title={<Space size={6}><Palette size={14} /> 外观 · 主题色</Space>}>
        <Flex align="center" gap={12} wrap="wrap">
          <AccentSwatches />
          <Typography.Text type="secondary">
            主按钮/链接/聊天气泡/选中态等主色系即时切换，亮/暗两模式各自适配；灰阶与红绿黄语义色不变
          </Typography.Text>
        </Flex>
      </Card>

      <Card size="small" title={<Space size={6}><Languages size={14} /> 语言</Space>}>
        <Flex align="center" gap={12} wrap="wrap">
          <Select
            value={pref}
            onChange={(v) => setPref(v as 'zh-CN' | 'en' | 'system')}
            style={{ width: 200 }}
            options={[
              { value: 'zh-CN', label: '简体中文' },
              { value: 'en', label: 'English' },
              { value: 'system', label: '跟随系统 / System' },
            ]}
            data-testid="locale-select"
          />
          <Typography.Text type="secondary">切换即时生效（界面文案 + antd 组件内置文案）；英文覆盖范围渐入，未覆盖处回退中文</Typography.Text>
        </Flex>
      </Card>

      {/* 开机自启（2026-12-09）：三平台原生登录项，默认关 */}
      <HooksSection />
      <AutostartSection />

      {/* 工作空间存储位置（D40 增量 2026-11-27 二次拍板）：账号数据根可整体挪动 */}
      <WorkspaceLocationSection />
    </Space>
  );
}
