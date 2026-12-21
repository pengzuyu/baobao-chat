/**
 * 系统通知卡 ↔ Agent 的联动区（D55 通知驱动自动分析）：
 * - IntegrationNotifActions：底部操作——无映射「让 Agent 分析」（手动路径：跳过并发/日限/时效），
 *   有映射「查看会话」；有映射时上方出状态块：读 agent store 里该会话的状态——运行中 /
 *   完成（附「继续处理」）/ 失败 / 已结束，整块点击打开会话（与工作台列表同一路由）
 * - IntegrationNotifMore：右上 ···——把「此类事件」的到达后动作改成 自动分析 / 仅通知 / 不通知，
 *   或「屏蔽此项目」。都是读当前偏好（列表端点按 system 过滤），以该连接
 *   （meta.source_id，缺省 0=系统级）那一行为底合并后整行 PUT
 * - 「屏蔽此项目」= 把 meta.scope.project 追加进 muted_scopes：服务端按前缀匹配任一 scope 值，
 *   口径对得上才显示该项（Jenkins 的 job 维度没有 project 键就不出）
 */

import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { Dropdown, Space, Typography, message, theme } from 'antd';
import { Bot, MoreHorizontal } from 'lucide-react';
import { errText } from '../../../shared/api/http';
import { Button } from '../../../shared/ui/Button';
import { useAgentStore } from '../../agent/store/agent';
import { isBlockedStatus, isRunningStatus, type SessionStatus } from '../../agent/bridge/types';
import { clearMapping, openSession, trigger, useAnalyzeMap } from '../../agent/bridge/notificationAutomation';
import {
  fetchIntegrationPrefs,
  normalizeTypeStates,
  saveIntegrationPref,
  type IntegrationPref,
  type IntegrationTypeState,
} from '../../settings/api/integrations';
import type { NotificationItem } from '../model/types';

/** 分析会话状态 → 卡上状态块（会话不在列表=已删/未加载：不出状态块，只留「查看会话」） */
function analysisStatus(status: SessionStatus | undefined): { text: string; kind: 'running' | 'done' | 'failed' | 'ended' } | null {
  if (status === undefined) return null;
  if (isRunningStatus(status) || isBlockedStatus(status)) return { text: 'Agent 分析中…', kind: 'running' };
  if (status === 'error') return { text: 'Agent 分析失败', kind: 'failed' };
  if (status === 'idle') return { text: 'Agent 分析完成', kind: 'done' };
  return { text: 'Agent 分析已结束', kind: 'ended' };
}

/** 读当前偏好 → 以本连接（或系统级）那行为底合并 → 整行 PUT；成功后失效偏好缓存 */
async function patchPrefFor(item: NotificationItem, patch: { typeState?: IntegrationTypeState; muteScope?: string }): Promise<void> {
  const meta = item.meta ?? {};
  const system = meta.system;
  if (!system) throw new Error('通知未带来源系统，无法定位偏好');
  const sourceId = meta.source_id ?? 0;
  const rows = (await fetchIntegrationPrefs()).filter((p) => p.system === system);
  // 本连接的行；没设过则沿用系统级那行作底（与偏好面板同口径：一动就落成本连接自己的行）
  const base: IntegrationPref =
    rows.find((p) => (p.source_id ?? 0) === sourceId) ??
    rows.find((p) => !p.source_id) ?? { system, enabled: true, muted_types: [], muted_scopes: [], type_states: {} };
  const typeStates = { ...base.type_states };
  if (patch.typeState && meta.event_type) typeStates[meta.event_type] = patch.typeState;
  const mutedScopes =
    patch.muteScope && !base.muted_scopes.includes(patch.muteScope) ? [...base.muted_scopes, patch.muteScope] : base.muted_scopes;
  await saveIntegrationPref(system, {
    source_id: sourceId,
    enabled: base.enabled,
    muted_types: base.muted_types,
    muted_scopes: mutedScopes,
    type_states: normalizeTypeStates(typeStates),
  });
}

export function IntegrationNotifActions({ item }: { item: NotificationItem }) {
  const { token } = theme.useToken();
  // 映射按事件 id 查（服务端 meta.event_id；推送聚合时与通知 id 不同——卡状态仍能对上）
  const mapId = item.meta?.event_id ?? item.id;
  const mapping = useAnalyzeMap((s) => s.map[mapId]);
  const status = useAgentStore((s) => (mapping ? s.sessions.find((x) => x.id === mapping.sid)?.status : undefined));
  const [busy, setBusy] = useState(false);
  // D56 steer 路径：外部事件按补充注入，dropped（用户中断/队列满）=没分析——卡标「未分析」给重试，
  // 不跟着会话后来的状态显示「完成」
  const dropped = mapping?.steerState === 'dropped';
  const st = mapping ? (dropped ? { text: '未分析（回合被中断）', kind: 'failed' as const } : analysisStatus(status)) : null;

  const analyze = () => {
    setBusy(true);
    void trigger(item, { manual: true })
      .catch((e) => message.error(errText(e, '分析未能启动')))
      .finally(() => setBusy(false));
  };
  const retry = () => {
    setBusy(true);
    // 重试=清掉本事件的映射后按手动路径再发（归属会话仍在则追加）
    clearMapping(mapId);
    void trigger(item, { manual: true })
      .catch((e) => message.error(errText(e, '分析未能启动')))
      .finally(() => setBusy(false));
  };

  return (
    <>
      {mapping && st ? (
        <button
          type="button"
          data-testid={`notif-analysis-${st.kind}`}
          onClick={() => openSession(mapping.sid)}
          title="打开分析会话"
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 8,
            width: '100%',
            marginTop: 6,
            padding: '4px 8px',
            border: `1px solid ${st.kind === 'failed' ? token.colorErrorBorder : token.colorBorderSecondary}`,
            borderRadius: token.borderRadius,
            background: st.kind === 'failed' ? token.colorErrorBg : token.colorFillTertiary,
            cursor: 'pointer',
            textAlign: 'left',
            color: 'inherit',
            fontSize: 12,
          }}
        >
          <Typography.Text type={st.kind === 'failed' ? 'danger' : 'secondary'} style={{ fontSize: 12 }}>
            {st.text}
          </Typography.Text>
          {st.kind === 'done' ? (
            <Typography.Text strong style={{ fontSize: 12, color: token.colorPrimary }}>
              继续处理
            </Typography.Text>
          ) : null}
        </button>
      ) : null}
      <Space size={4} style={{ marginTop: 6 }}>
        {dropped ? (
          <Button size="small" variant="text" loading={busy} onClick={retry} icon={<Bot size={14} aria-hidden />} data-testid="notif-analysis-retry">
            重新分析
          </Button>
        ) : mapping ? (
          <Button size="small" variant="text" onClick={() => openSession(mapping.sid)} data-testid="notif-analysis-open">
            查看会话
          </Button>
        ) : (
          <Button size="small" variant="text" loading={busy} onClick={analyze} icon={<Bot size={14} aria-hidden />} data-testid="notif-analysis-btn">
            让 Agent 分析
          </Button>
        )}
      </Space>
    </>
  );
}

export function IntegrationNotifMore({ item }: { item: NotificationItem }) {
  const qc = useQueryClient();
  const [busy, setBusy] = useState(false);
  const meta = item.meta ?? {};
  const project = meta.scope?.project?.trim() ?? '';
  const label = meta.event_type ?? '此类事件';
  const menuItems = [
    { key: 'analyze', label: '以后自动分析此类事件' },
    { key: 'notify', label: '仅通知此类事件' },
    { key: 'ignore', label: '不通知此类事件' },
    ...(project ? [{ key: 'mute-project', label: `屏蔽此项目（${project}）` }] : []),
  ];

  const onMenu = (key: string) => {
    setBusy(true);
    const run =
      key === 'mute-project'
        ? patchPrefFor(item, { muteScope: project }).then(() => message.success(`已屏蔽项目 ${project} 在这条连接上的全部通知`))
        : patchPrefFor(item, { typeState: key as IntegrationTypeState }).then(() =>
            message.success(key === 'analyze' ? `以后「${label}」到达后自动分析` : key === 'notify' ? `「${label}」改为仅通知` : `已不通知「${label}」`),
          );
    void run
      .then(() => qc.invalidateQueries({ queryKey: ['integration-prefs'] }))
      .catch((e) => message.error(errText(e, '保存失败')))
      .finally(() => setBusy(false));
  };

  return (
    <Dropdown trigger={['click']} placement="bottomRight" menu={{ items: menuItems, onClick: ({ key }) => onMenu(key) }}>
      <Button variant="text" size="small" loading={busy} icon={<MoreHorizontal size={16} />} title="更多操作" data-testid="notif-item-more" />
    </Dropdown>
  );
}
