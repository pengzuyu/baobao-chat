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
 * D26-O3：卡片壳→Card、行→List.Item、表单控件→Input/Select（settings-、admin-、bbc- 系自研类退役）。
 */

import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Card, List, Space, Typography, theme } from 'antd';
import { Zap } from 'lucide-react';
import { useLocation } from 'react-router-dom';
import { ModelProvidersCard } from '../components/ModelProvidersCard';
import { CloudBackupCard } from '../components/CloudBackupCard';
import { ExtAgentCard } from '../components/ExtAgentCard';
import { ModelContextCard } from '../components/ModelContextCard';
import { AgentSubNav } from '../components/AgentSubNav';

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

export function AgentSettingsPage() {
  const { token } = theme.useToken();
  const location = useLocation();
  const cardRef = useRef<HTMLDivElement>(null);
  const [flash, setFlash] = useState(false);
  // 错误卡「去设置/去配置」、模型选择器「管理模型」带参进入：?focus=providers 定位到
  // 供应商卡并高亮一下；?provider=<id> 另由卡直接打开该供应商的编辑抽屉
  const focus = new URLSearchParams(location.search).get('focus');
  const focusProvider = new URLSearchParams(location.search).get('provider');
  useEffect(() => {
    if (focus !== 'providers' && !focusProvider) return;
    const t = window.setTimeout(() => {
      cardRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
      setFlash(true);
      window.setTimeout(() => setFlash(false), 1800);
    }, 80);
    return () => window.clearTimeout(t);
  }, [focus, focusProvider]);

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minWidth: 0 }}>
      <AgentSubNav />
      <div style={{ flex: 1, overflow: 'auto', padding: '16px 20px' }}>
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <Typography.Title level={5} style={{ margin: 0 }}>
            Agent
          </Typography.Title>

          <div
            ref={cardRef}
            style={
              flash
                ? { outline: `2px solid ${token.colorPrimary}`, outlineOffset: 6, borderRadius: token.borderRadius, transition: 'outline-color 0.4s' }
                : undefined
            }
          >
            <ModelProvidersCard openProviderId={focusProvider} />
          </div>
          <ModelContextCard />
          <ExtAgentCard />
          <CloudBackupCard />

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

        </Space>
      </div>
    </div>
  );
}
