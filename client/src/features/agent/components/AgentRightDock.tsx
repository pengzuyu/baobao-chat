/**
 * 工作台右栏内容坞（D33 §3.6 2026-11-19 修订：右栏通用化为「内容坞」）：
 * - **无固定 tab**：内容全部按需打开（子 agent 过程=点中栏子任务卡「查看过程」
 *   或中栏头部「历史子任务」下拉）；tab 可逐个关闭，全关后整坞不渲染
 * - **按主会话归属/隔离**：子任务 tab 登记 sessionId（调用它的主会话），只渲染当前
 *   会话的 tab——切会话整条 tab 条切换，A 会话的子 agent 不会出现在 B 会话下
 * - 多子 agent 并行 = 多个 tab；tab 内容复用 AgentStreamView（与中栏同款渲染）：
 *   直播 sideStreams[runId] / run.history 回放
 * - 右上角（tab 条尾部）收起按钮 → dockCollapsed；展开入口在中栏 header 最右
 * - 宽度由页面拖拽分界条控制（useSplitWidth side='right'），本组件不管宽
 * - **插件视图 tab（D45 §5.3）**：工作台级、不属于任何会话，切会话保留；tab 条尾部带「+」。
 *   2026-12-24 用户口径：「+」不再弹小下拉（插件多了放不下）——点开右坞整面板的
 *   视图清单（与「没有 tab 时的空态」同内容同面积），选中开 tab、返回钮/选中后回页签。
 *   切 tab 不销毁只隐藏，隐藏实例上限 3 个，超出的按最近可见淘汰
 *   （淘汰前让视图存状态）。没有 tab 时可从工作台头部按钮展开同一空态
 * - **文件预览 tab（2026-12-28）**：点文件芯片进来的工作台级 tab，目标在 filePreview store
 *   （不进 dockTabs），有目标即出现、关 tab=清目标；同 ZCode 预览面板（代码定位/图片/markdown）
 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Button, Tabs, Tag, Typography, theme } from 'antd';
import { ArrowLeft, PanelRightClose, Plus } from 'lucide-react';
import { dockTabInSession, useAgentStore, type DockTab, type StreamItem } from '../store/agent';
import type { AgentSessionMeta, RunInfo } from '../bridge/types';
import { runKindLabel, RUN_STATUS_LABELS } from '../bridge/types';
import { AgentStreamView } from './stream/AgentStreamView';
import { PluginDockPanel } from '../../eco/ui/PluginDockPanel';
import { ViewIcon } from '../../eco/ui/ViewIcon';
import { viewKey } from '../../eco/ui/types';
import { usePluginViews } from '../../eco/ui/viewRegistry';
import { useFilePreview } from '../../../shared/components/filePreview';
import { FileIcon, fileNameOf } from '../../../shared/components/fileIcon';
import { FilePreviewPanel } from './FilePreviewPanel';

/** 文件预览 tab 的 key（不进 dockTabs 存储：目标在 filePreview store，关 tab=清目标） */
const PREVIEW_KEY = 'preview';

type PluginTab = Extract<DockTab, { type: 'plugin' }>;

/** 隐藏实例上限（D45 §5.4） */
const MAX_HIDDEN_INSTANCES = 3;

/** 右坞里挂着的插件面板：mounted=活着；retiring=正在让视图存状态、存完卸载 */
interface Panels {
  mounted: string[];
  retiring: string[];
}

const EMPTY_PANELS: Panels = { mounted: [], retiring: [] };

/** 两条列表逐项相同即视为相等（effect 里的 setState 没变化就沿用旧引用，不触发重渲） */
function samePanels(a: Panels, b: Panels): boolean {
  return (
    a.mounted.length === b.mounted.length &&
    a.mounted.every((k, i) => k === b.mounted[i]) &&
    a.retiring.length === b.retiring.length &&
    a.retiring.every((k, i) => k === b.retiring[i])
  );
}

/** run 类型徽标色（专家=紫/终端=绿，探查默认） */
function runKindColor(kind: RunInfo['kind']): string | undefined {
  if (kind === 'expert') return 'purple';
  if (kind === 'terminal') return 'green';
  return undefined;
}

function formatDuration(ms: number): string {
  if (ms <= 0) return '';
  return ms >= 60_000 ? `${Math.round(ms / 60_000)}min` : ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${ms}ms`;
}

/** 空流常量（selector 稳定返回：无条目时不随渲染新建引用） */
const EMPTY_ITEMS: StreamItem[] = [];

interface AgentRightDockProps {
  /** 当前会话（tab tooltip 带所属会话标题；tab 过滤按 session.id） */
  session: AgentSessionMeta;
  /** 当前会话 run 记录（tab 类型/状态/耗时反查） */
  runs: RunInfo[];
}

/** tab 内容：单个子 agent 过程（kind/状态/摘要头 + 同款流渲染，内容区自滚动）。
 *  流顶部 user 条目=主 agent 发给子 agent 的完整任务提示词（2026-12-26 起 spawn 带
 *  task 原文；此前只有 60 字摘要，看不出到底派了什么）；过程明细与结果也只在这里看
 *  （聊天流里的子任务行不再行内展开） */
function RunProcessPanel({ runId, run, sessionId }: { runId: string; run?: RunInfo; sessionId: string }) {
  const { token } = theme.useToken();
  const items = useAgentStore((s) => s.sideStreams[runId]) ?? EMPTY_ITEMS;
  // 活跃态以直播为准（2026-12-18）：subagent.event 的终态才意味结束，run 行
  // 只作重启后的补充。此前只看 run?.status==='running'——run 行因写库故障缺失时
  // 恒 false，过程被当成已完成折叠（思考/工具/中间过程全部收起、不吸底）
  const liveStatus = useAgentStore((s) => {
    for (const it of s.streams[sessionId] ?? []) {
      if (it.kind === 'subagent' && it.runId === runId) return it.status;
    }
    return undefined;
  });
  const running = liveStatus ? liveStatus === 'running' : run?.status === 'running';
  const taskText = items[0]?.kind === 'user' ? items[0].text : (run?.summary ?? '');
  // 终态结果说明：失败/取消/中断的原因只在 run 终态摘要里（过程流没有对应行）；
  // 完成态流里已有最终报告正文（trace text）不重复——没有正文的 run 类型（专家）
  // 摘要就是唯一结果
  const resultNote =
    run && !running && run.summary && (run.status !== 'done' || !items.some((it) => it.kind === 'agentText'))
      ? { text: `${RUN_STATUS_LABELS[run.status]}：${run.summary}`, failed: run.status === 'failed' }
      : null;

  // ---- 滚动跟随（2026-11-24 对齐中栏口径：贴底跟随新输出，用户上滚即停跟）----
  // RO 观察内容层增高吸底（内容层恒挂载，观察器一次注册即稳）+ 运行中 300ms 兜底
  // 轮询（对齐聊天页 agentRunning 口径，cleanup 补滚一次兜收口）；切 tab 重置贴底首跳
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);
  const onDockScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    stickRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  }, []);
  useEffect(() => {
    stickRef.current = true;
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [runId]);
  useEffect(() => {
    const el = scrollRef.current;
    const content = contentRef.current;
    if (!el || !content) return;
    let raf = 0;
    const ro = new ResizeObserver(() => {
      if (!stickRef.current) return;
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        if (stickRef.current) el.scrollTop = el.scrollHeight;
      });
    });
    ro.observe(content);
    return () => {
      ro.disconnect();
      cancelAnimationFrame(raf);
    };
  }, []);
  useEffect(() => {
    if (!running) return;
    const follow = () => {
      const el = scrollRef.current;
      if (el && stickRef.current) el.scrollTop = el.scrollHeight;
    };
    const timer = window.setInterval(follow, 300);
    return () => {
      window.clearInterval(timer);
      follow();
    };
  }, [running]);

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, gap: 8 }}>
      <div style={{ flexShrink: 0, display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
        {run ? (
          <Tag color={runKindColor(run.kind)} style={{ marginInlineEnd: 0, flexShrink: 0 }}>
            {runKindLabel(run.kind)}
          </Tag>
        ) : null}
        <Typography.Text type="secondary" ellipsis style={{ fontSize: 12, flex: 1, minWidth: 0 }} title={taskText.slice(0, 200)}>
          {taskText || '（子任务过程）'}
        </Typography.Text>
        <span
          style={{
            flexShrink: 0,
            fontSize: 12,
            color: running ? token.colorSuccess : run?.status === 'failed' || run?.status === 'interrupted' ? token.colorError : token.colorTextTertiary,
          }}
        >
          {run ? RUN_STATUS_LABELS[run.status] : ''}
          {run && run.etaActualMs > 0 ? ` ${formatDuration(run.etaActualMs)}` : ''}
        </span>
      </div>
      <div style={{ flex: 1, minHeight: 0, overflowY: 'auto', borderTop: `1px solid ${token.colorBorderSecondary}`, paddingTop: 8 }} ref={scrollRef} onScroll={onDockScroll}>
        {/* 内容层恒挂载（RO 观察本层高度，空提示↔流渲染互切不换观察目标）；gap/块间距对齐中栏内容层 */}
        <div ref={contentRef} style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
          {items.length === 0 ? (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {running ? '正在执行，过程即将出现…' : '暂无过程记录（该类型子任务不记录过程明细）'}
            </Typography.Text>
          ) : (
            <AgentStreamView items={items} onRespond={() => undefined} active={running} sessionId={sessionId} />
          )}
        </div>
      </div>
      {resultNote ? (
        <div
          data-testid="bbc-dock-run-result"
          style={{
            flexShrink: 0,
            fontSize: 12,
            lineHeight: 1.6,
            color: resultNote.failed ? token.colorError : token.colorWarning,
            background: resultNote.failed ? token.colorErrorBg : token.colorWarningBg,
            border: `1px solid ${resultNote.failed ? token.colorErrorBorder : token.colorWarningBorder}`,
            borderRadius: token.borderRadius,
            padding: '6px 10px',
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-word',
            maxHeight: 160,
            overflowY: 'auto',
          }}
        >
          {resultNote.text}
        </div>
      ) : null}
    </div>
  );
}

/** dock tab 文案：类型徽标 + 摘要（截断）+ 运行中圆点；tooltip=所属会话（归属双保险） */
function TabLabel({ title, kind, running, sessionTitle }: { title: string; kind?: RunInfo['kind']; running: boolean; sessionTitle: string }) {
  const { token } = theme.useToken();
  return (
    <span
      style={{ display: 'inline-flex', alignItems: 'center', gap: 5, maxWidth: 220, verticalAlign: 'middle' }}
      title={`${kind ? `${runKindLabel(kind)} · ` : ''}${title}\n所属会话：${sessionTitle}`}
    >
      {kind ? (
        <Tag color={runKindColor(kind)} style={{ marginInlineEnd: 0, fontSize: 10, lineHeight: '16px', paddingInline: 4, flexShrink: 0 }}>
          {runKindLabel(kind)}
        </Tag>
      ) : null}
      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: 12 }}>{title || '子任务'}</span>
      {running ? (
        <span aria-hidden style={{ width: 6, height: 6, borderRadius: 3, background: token.colorSuccess, flexShrink: 0 }} />
      ) : null}
    </span>
  );
}

/** 插件视图 tab 的文案：图标 + 标题（视图可经 bbc/setTitle 改）；tooltip=插件名 */
function PluginTabLabel({ tab, pluginName, iconDataUrl }: { tab: PluginTab; pluginName?: string; iconDataUrl?: string }) {
  return (
    <span
      data-testid={`bbc-dock-plugin-tab-${tab.pluginId}-${tab.viewId}`}
      style={{ display: 'inline-flex', alignItems: 'center', gap: 5, maxWidth: 220, verticalAlign: 'middle' }}
      title={`${tab.title}\n插件：${pluginName ?? tab.pluginId}`}
    >
      <ViewIcon iconDataUrl={iconDataUrl} size={14} />
      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: 12 }}>{tab.title || '视图'}</span>
    </span>
  );
}

/** 文件预览 tab 的文案：类型图标 + 文件名（+行号）；tooltip=完整路径 */
function PreviewTabLabel({ path, line }: { path: string; line?: { start: number; end?: number } }) {
  return (
    <span data-testid="bbc-dock-preview-tab" style={{ display: 'inline-flex', alignItems: 'center', gap: 5, maxWidth: 220, verticalAlign: 'middle' }} title={path}>
      <FileIcon path={path} size={14} />
      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: 12 }}>{fileNameOf(path)}</span>
      {line ? <span style={{ fontSize: 11, opacity: 0.65, flexShrink: 0 }}>:{line.start}</span> : null}
    </span>
  );
}

/** 可添加的视图清单（tab 条「+」整面板与无 tab 空态共用；2026-12-24 卡片行加大版） */
function DockViewList({ onPick }: { onPick: (pluginId: string, viewId: string, title: string) => void }) {
  const { token } = theme.useToken();
  const { dock } = usePluginViews();
  const byPlugin = useMemo(() => {
    const m = new Map<string, typeof dock>();
    for (const v of dock) {
      const list = m.get(v.pluginId);
      if (list) list.push(v);
      else m.set(v.pluginId, [v]);
    }
    return m;
  }, [dock]);
  return (
    <div data-testid="bbc-dock-picker" style={{ padding: 12 }}>
      <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginBottom: 8 }}>
        添加视图（工作台级，切换会话后保留）
      </Typography.Text>
      {dock.length === 0 ? (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          没有可添加的视图——安装带界面的插件后出现在这里
        </Typography.Text>
      ) : (
        [...byPlugin].map(([pluginId, views]) => (
          <div key={pluginId} style={{ marginBottom: 12 }}>
            <Typography.Text type="secondary" style={{ fontSize: 12, display: 'block', marginBottom: 4 }}>
              {views[0].pluginName}
            </Typography.Text>
            {views.map((v) => (
              <div
                key={v.key}
                role="button"
                tabIndex={0}
                data-testid={`bbc-dock-pick-${v.pluginId}-${v.view.id}`}
                onClick={() => onPick(v.pluginId, v.view.id, v.view.title)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    onPick(v.pluginId, v.view.id, v.view.title);
                  }
                }}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 10,
                  padding: '10px 12px',
                  borderRadius: token.borderRadiusLG,
                  border: `1px solid ${token.colorBorderSecondary}`,
                  cursor: 'pointer',
                  marginBottom: 6,
                }}
              >
                <ViewIcon iconDataUrl={v.view.iconDataUrl} size={18} />
                <span style={{ fontSize: 13 }}>{v.view.title}</span>
                <Typography.Text type="secondary" style={{ fontSize: 12, marginLeft: 'auto' }} ellipsis>
                  {pluginId}
                </Typography.Text>
              </div>
            ))}
          </div>
        ))
      )}
    </div>
  );
}

/**
 * 右栏内容坞本体：antd Tabs（editable-card=可关闭、无 + 号）。
 * 无 tab 时调用方不渲染本组件；本组件只负责「当前会话的 tab 条 + 内容」。
 */
export function AgentRightDock({ session, runs }: AgentRightDockProps) {
  const allTabs = useAgentStore((s) => s.dockTabs);
  const activeBySession = useAgentStore((s) => s.dockActiveBySession);
  const closeDockTab = useAgentStore((s) => s.closeDockTab);
  const setDockActive = useAgentStore((s) => s.setDockActive);
  const setDockCollapsed = useAgentStore((s) => s.setDockCollapsed);
  const { all: viewById } = usePluginViews();
  // 文件预览（2026-12-28）：点文件芯片进来的工作台级 tab，不在 dockTabs 里，有目标即出现
  const previewTarget = useFilePreview((s) => s.target);

  // 会话归属/隔离：本会话的子任务 tab + 全部插件 tab（工作台级，每个会话的 tab 条里都在）
  const tabs = useMemo(() => allTabs.filter((t) => dockTabInSession(t, session.id)), [allTabs, session.id]);
  // 激活项兜底：记录的 key 不在本会话 tab 集 → 有预览取预览（最新动作），否则取最后一个（关 tab 后的过渡态）
  const requested = activeBySession[session.id] ?? null;
  const requestedValid = !!requested && (tabs.some((t) => t.key === requested) || (requested === PREVIEW_KEY && !!previewTarget));
  const activeKey = requestedValid
    ? (requested as string)
    : previewTarget
      ? PREVIEW_KEY
      : (tabs[tabs.length - 1]?.key ?? undefined);

  // ---- 插件面板的挂载 / 销毁队列 ----
  const pluginKeys = useMemo(() => tabs.filter((t): t is PluginTab => t.type === 'plugin').map((t) => t.key), [tabs]);
  const pluginSig = pluginKeys.join('\n');
  const activeIsPlugin = !!activeKey && activeKey.startsWith('plugin:');
  const [panels, setPanels] = useState<Panels>(EMPTY_PANELS);
  /** 每个插件 tab 最近一次成为激活项的时刻（淘汰按它排） */
  const lastVisible = useRef(new Map<string, number>());
  /** tab 被关后它的信息还要留给销毁中的面板用（存完状态才清） */
  const tabInfo = useRef(new Map<string, PluginTab>());
  for (const t of tabs) if (t.type === 'plugin') tabInfo.current.set(t.key, t);
  for (const k of [...tabInfo.current.keys()]) {
    if (!pluginKeys.includes(k) && !panels.retiring.includes(k)) tabInfo.current.delete(k);
  }

  const retireDone = useCallback((k: string) => {
    setPanels((prev) => (prev.retiring.includes(k) ? { ...prev, retiring: prev.retiring.filter((x) => x !== k) } : prev));
  }, []);

  useEffect(() => {
    const alive = new Set(pluginKeys);
    if (activeIsPlugin && activeKey) lastVisible.current.set(activeKey, Date.now());
    setPanels((prev) => {
      const mounted = prev.mounted.filter((k) => alive.has(k));
      // tab 关了 / 视图没了：它的面板离场前先进销毁队列
      const entering = prev.mounted.filter((k) => !alive.has(k) && !prev.retiring.includes(k));
      const retiring = [...prev.retiring, ...entering].filter((k) => {
        const t = tabInfo.current.get(k);
        // 插件已卸载：视图本身都没了，没有可托付存状态的对象，直接出队
        return !!t && viewById.has(viewKey(t.pluginId, t.viewId));
      });
      const next: Panels = { mounted, retiring };
      if (activeIsPlugin && activeKey && !next.mounted.includes(activeKey) && !next.retiring.includes(activeKey)) {
        next.mounted.push(activeKey);
      }
      // 隐藏实例上限：超出按最近可见淘汰
      const hidden = next.mounted.filter((k) => k !== activeKey);
      if (hidden.length > MAX_HIDDEN_INSTANCES) {
        const lru = [...hidden]
          .sort((a, b) => (lastVisible.current.get(a) ?? 0) - (lastVisible.current.get(b) ?? 0))
          .slice(0, hidden.length - MAX_HIDDEN_INSTANCES);
        next.mounted = next.mounted.filter((k) => !lru.includes(k));
        next.retiring.push(...lru);
      }
      return samePanels(prev, next) ? prev : next;
    });
  }, [pluginSig, pluginKeys, activeKey, activeIsPlugin, panels, viewById]);

  const viewOf = (tab: PluginTab) => viewById.get(viewKey(tab.pluginId, tab.viewId));

  const items = tabs.map((tab) => {
    if (tab.type === 'plugin') {
      const view = viewOf(tab);
      // 挂着的正常渲染；淘汰中的继续挂在原位（让视图存完状态再走）；都不是=不渲染内容
      const show = panels.mounted.includes(tab.key) || panels.retiring.includes(tab.key);
      return {
        key: tab.key,
        closable: true,
        label: <PluginTabLabel tab={tab} pluginName={view?.pluginName} iconDataUrl={view?.view.iconDataUrl} />,
        children:
          show && view ? (
            <PluginDockPanel
              view={view}
              tabKey={tab.key}
              path={tab.path}
              retiring={panels.retiring.includes(tab.key)}
              onRetired={() => retireDone(tab.key)}
            />
          ) : null,
      };
    }
    const run = runs.find((r) => r.id === tab.runId);
    return {
      key: tab.key,
      closable: true,
      label: <TabLabel title={tab.title} kind={run?.kind} running={run?.status === 'running'} sessionTitle={session.title} />,
      children: <RunProcessPanel runId={tab.runId} run={run} sessionId={session.id} />,
    };
  });
  if (previewTarget) {
    items.unshift({
      key: PREVIEW_KEY,
      closable: true,
      label: <PreviewTabLabel path={previewTarget.path} line={previewTarget.line} />,
      children: <FilePreviewPanel target={previewTarget} />,
    });
  }

  // 「+」整面板模式（2026-12-24 用户口径：不再弹小下拉）：点开右坞整面板视图清单，
  // 选中开 tab 或点返回钮即回页签
  const [pickerOverlay, setPickerOverlay] = useState(false);

  if (pickerOverlay) return <DockPickerOverlay onClose={() => setPickerOverlay(false)} />;

  return (
    <Tabs
      className="agent-dock-tabs"
      type="editable-card"
      hideAdd
      size="small"
      activeKey={activeKey}
      onChange={(key) => setDockActive(session.id, key)}
      onEdit={(key, action) => {
        if (action !== 'remove') return;
        if (String(key) === PREVIEW_KEY) useFilePreview.getState().close();
        else closeDockTab(String(key));
      }}
      tabBarExtraContent={
        <>
          {/* 入口常驻（2026-12-21 用户报修「右边没办法展开」）：此前只在装了带视图的插件时
              才出「+」，没装的用户找不到任何入口；现在清单的空态自己解释「装带界面的插件后出现」 */}
          <Button
            variant="text"
            size="small"
            icon={<Plus size={15} aria-hidden />}
            onClick={() => setPickerOverlay(true)}
            title="添加视图"
            aria-label="添加视图"
            data-testid="bbc-dock-add"
          />
          <Button
            variant="text"
            size="small"
            icon={<PanelRightClose size={15} aria-hidden />}
            onClick={() => setDockCollapsed(true)}
            title="收起右栏"
          />
        </>
      }
      items={items}
    />
  );
}

/** 「+」整面板视图清单（2026-12-24）：与无 tab 空态同一清单，多一个返回钮回页签 */
function DockPickerOverlay({ onClose }: { onClose: () => void }) {
  const { token } = theme.useToken();
  const openPluginDockTab = useAgentStore((s) => s.openPluginDockTab);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}>
      <div
        style={{
          flexShrink: 0,
          height: 36,
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          paddingInline: 4,
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
        }}
      >
        <Button
          variant="text"
          size="small"
          icon={<ArrowLeft size={15} aria-hidden />}
          onClick={onClose}
          title="返回"
          aria-label="返回页签"
          data-testid="bbc-dock-picker-back"
        />
        <Button
          variant="text"
          size="small"
          icon={<PanelRightClose size={15} aria-hidden />}
          onClick={() => useAgentStore.getState().setDockCollapsed(true)}
          title="收起右栏"
        />
      </div>
      <div style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
        <DockViewList
          onPick={(pluginId, viewId, title) => {
            openPluginDockTab(pluginId, viewId, title);
            onClose();
          }}
        />
      </div>
    </div>
  );
}

/** 没有 tab 时的「添加视图」空态（D45 §5.3；由工作台在 pickerOpen 时渲染） */
export function DockPickerPanel() {
  const { token } = theme.useToken();
  const openPluginDockTab = useAgentStore((s) => s.openPluginDockTab);
  const setDockCollapsed = useAgentStore((s) => s.setDockCollapsed);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0 }}>
      <div
        style={{
          flexShrink: 0,
          height: 36,
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'flex-end',
          paddingInline: 4,
          borderBottom: `1px solid ${token.colorBorderSecondary}`,
        }}
      >
        <Button
          variant="text"
          size="small"
          icon={<PanelRightClose size={15} aria-hidden />}
          onClick={() => setDockCollapsed(true)}
          title="收起右栏"
        />
      </div>
      <div style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}>
        <DockViewList onPick={(pluginId, viewId, title) => openPluginDockTab(pluginId, viewId, title)} />
      </div>
    </div>
  );
}
