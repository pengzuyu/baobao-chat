/**
 * 设置 · Agent「Hooks」卡（D50 §5 P1）：用户级 eco/hooks.json + 启用中插件的两源
 * hooks 枚举（hooks_list，id 与 Runtime 推导同源锁定），启停 = 改写用户级
 * disabled 名单（hooks_set_disabled 全量替换、写前 .bak 备份）。Runtime 侧
 * match_event 每回合入口按 mtime 重扫，改完下一回合即生效（无热重载帧）。
 * 「打开配置文件」走系统默认应用（tauri-plugin-opener，编辑后本卡刷新可见）。
 * 浏览器 dev 环境无壳：整卡降级说明文案（同 AutostartSection 口径）。
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { Card, Empty, Flex, Space, Switch, Tag, Typography, message } from 'antd';
import { SquarePen, Workflow } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { hooksList, hooksSetDisabled, type HookListItem } from '../../eco/api/plugins';

/** Tauri 宿主可用性（与 AutostartSection 同判定口径） */
function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 来源徽标文案：user / plugin:<id>@<ver> */
function sourceTag(source: string): ReactNode {
  if (source === 'user') return <Tag>用户级</Tag>;
  const id = source.replace(/^plugin:/, '');
  return <Tag color="purple">插件 {id}</Tag>;
}

/** 事件中文名映射（展示层单源；未知值原样） */
const EVENT_LABEL: Record<string, string> = {
  SessionStart: '会话启动',
  UserPromptSubmit: '提交提问',
  PreToolUse: '工具执行前',
  PostToolUse: '工具执行后',
  Notification: '通知',
  Stop: '回合收口',
  SessionEnd: '会话结束',
  SubagentStop: '子任务结束',
  PreCompact: '压缩前',
  PostCompact: '压缩后',
  Interrupt: '用户停止',
};

export function HooksSection() {
  const [items, setItems] = useState<HookListItem[] | null>(null);
  const [disabled, setDisabled] = useState<string[]>([]);
  const [disableAll, setDisableAll] = useState(false);
  const [busyId, setBusyId] = useState('');
  const [hooksPath, setHooksPath] = useState('');

  const refresh = useCallback(async () => {
    if (!isTauri()) return;
    try {
      const r = await hooksList();
      setItems(r.items);
      setDisabled(r.disabled);
      setDisableAll(r.disableAllHooks);
      setHooksPath(r.hooksPath);
    } catch (e) {
      void message.error(String(e));
      setItems([]);
    }
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    void refresh();
  }, [refresh]);

  const toggle = async (item: HookListItem, enable: boolean) => {
    if (busyId) return;
    setBusyId(item.id);
    try {
      const next = enable
        ? disabled.filter((id) => id !== item.id)
        : [...disabled, item.id];
      await hooksSetDisabled(next);
      setDisabled(next);
    } catch (e) {
      void message.error(String(e));
    } finally {
      setBusyId('');
    }
  };

  let body: ReactNode;
  if (!isTauri()) {
    body = (
      <Typography.Text type="secondary">
        浏览器环境无壳命令，hooks 管理仅在桌面应用可用。
      </Typography.Text>
    );
  } else if (items == null) {
    body = <Typography.Text type="secondary">加载中…</Typography.Text>;
  } else if (disableAll) {
    body = (
      <Typography.Text type="warning">
        hooks 已被 disableAllHooks 全局关闭（eco/hooks.json），列表停用。
      </Typography.Text>
    );
  } else if (items.length === 0) {
    body = (
      <Empty
        image={Empty.PRESENTED_IMAGE_SIMPLE}
        description={
          <Typography.Text type="secondary">
            尚未配置 hooks。用户级配置文件 eco/hooks.json（Claude Code 同形），或随启用中的插件携带。
          </Typography.Text>
        }
      />
    );
  } else {
    body = (
      <Flex vertical gap={8}>
        {items.map((it) => {
          const enabled = !disabled.includes(it.id);
          return (
            <Flex key={it.id} align="center" gap={8} wrap="wrap">
              <Switch
                size="small"
                checked={enabled}
                loading={busyId === it.id}
                onChange={(v) => void toggle(it, v)}
              />
              <Typography.Text strong>{EVENT_LABEL[it.event] ?? it.event}</Typography.Text>
              {sourceTag(it.source)}
              {it.matcher ? <Tag>{it.matcher}</Tag> : null}
              {it.async ? <Tag>异步</Tag> : null}
              <Typography.Text
                type="secondary"
                style={{ fontSize: 12, maxWidth: 420, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
                title={it.command}
              >
                {it.command}
                {it.statusMessage ? `（${it.statusMessage}）` : ''}
              </Typography.Text>
            </Flex>
          );
        })}
      </Flex>
    );
  }

  return (
    <Card
      size="small"
      title={
        <Space size={6}>
          <Workflow size={14} /> Agent Hooks（生命周期挂钩）
        </Space>
      }
      extra={
        hooksPath && isTauri() ? (
          <a
            onClick={() => {
              void invoke('sys_reveal_path', { path: hooksPath }).catch((e: unknown) =>
                void message.error(String(e)),
              );
            }}
          >
            <Space size={4}>
              <SquarePen size={13} /> 打开配置文件
            </Space>
          </a>
        ) : null
      }
    >
      <Flex vertical gap={8}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          在回合生命周期上执行你配置的命令（契约对齐 Claude Code hooks：stdin 收 JSON、
          exit 2 / JSON 决策可阻断）。hook 的 allow 不越过危险命令双重确认。
        </Typography.Text>
        {body}
      </Flex>
    </Card>
  );
}
