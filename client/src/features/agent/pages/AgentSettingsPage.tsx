/**
 * Agent · 设置（2026-11-25 自设置域迁入 agent 工作台域，与定时任务/插件同域；
 * D01 §4.2 / D08 + 0023 多供应商）：
 * - 模型供应商卡（2026-12-06 模型直连重做，原「我的供应商」BYOK 卡；2026-12-08 按走查
 *   改为厂商卡片 + 配置页两步弹框、已添加的供应商也用卡片并标主/备）：本机供应商清单
 *   CRUD + 测试连接 + 设主模型。服务端网关与个人 BYOK REST 退役——供应商配置只存
 *   本机（{用户数据目录}/ai-providers.json），密钥明文落盘（用户拍板），对界面只写不读。
 *   实现见 components/ModelProvidersCard
 * - 默认模型卡此前已退役（2026-11-26 对话档位单档化）：常用模型是「选择即记住」的本地
 *   偏好；「默认模型」= 主模型，选「默认」的会话与定时任务用它
 * - 权限模式/紧急停止为 D08 既定约定（骨架；三级记忆管理卡已随记忆浏览面退役删除）
 * - Hooks 卡（D50 §5，2026-12-15 用户拍板自系统设置·通用迁入）：Agent hooks 的枚举/
 *   启停/打开配置文件（组件在 features/settings/components/HooksSection，跨域复用）
 * D26-O3：卡片壳→Card、行→List.Item、表单控件→Input/Select（settings-、admin-、bbc- 系自研类退役）。
 * 2026-12-15：左侧锚点导航（可拖宽，Splitter 同款）+ 右侧完整设置页——菜单只是锚点跳转，
 * 不做内容过滤（用户拍板「右边还是完整的设置页面」）；S 档窄屏不显示导航。
 */

import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Card, List, Menu, Space, Typography, theme } from 'antd';
import type { MenuProps } from 'antd';
import { Bot, Cloud, PlugZap, Trash2, Workflow, Wrench, Zap } from 'lucide-react';
import { useLocation } from 'react-router-dom';
import { ModelProvidersCard } from '../components/ModelProvidersCard';
import { CloudBackupCard } from '../components/CloudBackupCard';
import { SessionCleanupCard } from '../components/SessionCleanupCard';
import { ExtAgentCard } from '../components/ExtAgentCard';
import { ModelContextCard } from '../components/ModelContextCard';
import { AgentSubNav } from '../components/AgentSubNav';
import { HooksSection } from '../../settings/components/HooksSection';
import { SplitHandle, useSplitWidth } from '../../../shared/ui/Splitter';
import { useBreakpoint } from '../../../shared/utils/useBreakpoint';

/** 设置行统一渲染：名称（可带图标）+ 描述 + 右侧控件 */
function SettingRow({ name, desc, control }: { name: ReactNode; desc: ReactNode; control: ReactNode }) {
  return (
    <List.Item actions={[control]}>
      <div>
        <div>{name}</div>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {desc}
        </Typography.Text>
      </div>
    </List.Item>
  );
}

/** 锚点分区清单（与下方渲染顺序一一对应；label 即导航文案） */
const SECTIONS = [
  { key: 'providers', label: '模型供应商', icon: Bot },
  { key: 'context', label: '模型上下文', icon: Wrench },
  { key: 'ext', label: '外部 Agent 接入', icon: PlugZap },
  { key: 'backup', label: '云备份', icon: Cloud },
  { key: 'cleanup', label: '会话清理', icon: Trash2 },
  { key: 'hooks', label: 'Hooks（生命周期挂钩）', icon: Workflow },
  { key: 'panic', label: '紧急停止', icon: Zap },
] as const;

export function AgentSettingsPage() {
  const { token } = theme.useToken();
  const location = useLocation();
  const cardRef = useRef<HTMLDivElement | null>(null);
  const [flash, setFlash] = useState(false);
  // 错误卡「去设置/去配置」、模型选择器「管理模型」带参进入：?focus=providers 定位到
  // 供应商卡并高亮一下；?provider=<id> 另由卡直接打开该供应商的编辑抽屉
  const focus = new URLSearchParams(location.search).get('focus');
  const focusProvider = new URLSearchParams(location.search).get('provider');

  // 左侧锚点导航：可拖宽（SettingsLayout 同款 Splitter）；右侧内容整页滚动容器
  const navSplit = useSplitWidth('agent-settings-nav', 196, 150, 300);
  const scrollRef = useRef<HTMLDivElement>(null);
  const sectionRefs = useRef<Record<string, HTMLDivElement | null>>({});
  const [active, setActive] = useState<string>('providers');
  const bp = useBreakpoint();
  const navShown = bp !== 'S';

  const jumpTo = (key: string) => {
    sectionRefs.current[key]?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    setActive(key);
  };

  useEffect(() => {
    if (focus !== 'providers' && !focusProvider) return;
    const t = window.setTimeout(() => {
      cardRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      setActive('providers');
      setFlash(true);
      window.setTimeout(() => setFlash(false), 1800);
    }, 80);
    return () => window.clearTimeout(t);
  }, [focus, focusProvider]);

  // 滚动定位当前分区（scrollspy）：容器顶下方 96px 内最高的分区视为当前——
  // 纯几何读，6 个分区代价可忽略，不做节流
  const onScroll = () => {
    const c = scrollRef.current;
    if (!c) return;
    const top = c.getBoundingClientRect().top + 96;
    let current: string = SECTIONS[0].key;
    for (const sec of SECTIONS) {
      const el = sectionRefs.current[sec.key];
      if (el && el.getBoundingClientRect().top <= top) current = sec.key;
    }
    setActive(current);
  };

  const menuItems: MenuProps['items'] = SECTIONS.map((sec) => ({
    key: sec.key,
    icon: <sec.icon size={15} strokeWidth={1.8} />,
    label: sec.label,
  }));

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minWidth: 0 }}>
      <AgentSubNav />
      <div style={{ display: 'flex', flex: 1, minHeight: 0, minWidth: 0 }}>
        {navShown ? (
          <>
            <aside
              ref={navSplit.paneRef}
              style={{ width: navSplit.width, flexShrink: 0, minHeight: 0, overflowY: 'auto', padding: '10px 0' }}
            >
              <Menu
                mode="inline"
                style={{ width: '100%', borderInlineEnd: 'none' }}
                items={menuItems}
                selectedKeys={[active]}
                onClick={(e) => jumpTo(e.key)}
              />
            </aside>
            <SplitHandle bind={navSplit.bind} />
          </>
        ) : null}
        <div ref={scrollRef} onScroll={onScroll} style={{ flex: 1, overflow: 'auto', padding: '16px 20px', minWidth: 0 }}>
          <Space direction="vertical" size={16} style={{ width: '100%' }}>
            <Typography.Title level={5} style={{ margin: 0 }}>
              Agent
            </Typography.Title>

            <div
              ref={(el) => {
                sectionRefs.current['providers'] = el;
                (cardRef as { current: HTMLDivElement | null }).current = el;
              }}
              style={
                flash
                  ? { outline: `2px solid ${token.colorPrimary}`, outlineOffset: 6, borderRadius: token.borderRadius, transition: 'outline-color 0.4s' }
                  : undefined
              }
            >
              <ModelProvidersCard openProviderId={focusProvider} />
            </div>
            <div ref={(el) => { sectionRefs.current['context'] = el; }}>
              <ModelContextCard />
            </div>
            <div ref={(el) => { sectionRefs.current['ext'] = el; }}>
              <ExtAgentCard />
            </div>
            <div ref={(el) => { sectionRefs.current['backup'] = el; }}>
              <CloudBackupCard />
            </div>
            <div ref={(el) => { sectionRefs.current['cleanup'] = el; }}>
              <SessionCleanupCard />
            </div>
            <div ref={(el) => { sectionRefs.current['hooks'] = el; }}>
              <HooksSection />
            </div>
            <div ref={(el) => { sectionRefs.current['panic'] = el; }}>
              <Card size="small">
                <List size="small">
                  <SettingRow
                    name={
                      <Space size={6}>
                        <Zap size={14} style={{ color: token.colorWarning }} /> 紧急停止
                      </Space>
                    }
                    desc="全局快捷键立即中止所有 Agent 任务（D08 紧急停止）"
                    control={<Typography.Text keyboard>⌘ ⇧ .</Typography.Text>}
                  />
                </List>
              </Card>
            </div>

          </Space>
        </div>
      </div>
    </div>
  );
}
