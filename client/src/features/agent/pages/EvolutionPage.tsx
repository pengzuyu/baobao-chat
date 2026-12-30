/**
 * 项目进化页（D57 /agent/evolution，实验）：独立于工作台与定时任务的同级菜单。
 * - 左栏：工作台登记的项目列表（含未开启分组）/ 右侧：选中项目的 8 个页签（v3：「计划」并入全览左栏；v5：「全部事项」跟在全览之后）
 * - 未开启项目：开启引导卡（愿景/倾向/档位/范围 → evolution_enable 立即起首轮）
 * - 数据权威在壳（project.json/state.json/rounds.jsonl）；本页只持 store 投影，事件驱动刷新
 * - 非 Tauri（浏览器 dev）显示空态提示
 */

import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { useNavigate, useParams, useSearchParams } from 'react-router-dom';
import { Alert, Tabs, Typography, message } from 'antd';
import { Orbit } from 'lucide-react';
import { AgentSubNav } from '../components/AgentSubNav';
import { EvolutionProjectList } from '../components/evolution/EvolutionProjectList';
import { EvolutionEnableForm } from '../components/evolution/EvolutionEnableForm';
import { EvolutionOverview } from '../components/evolution/EvolutionOverview';
import { EvolutionIssues } from '../components/evolution/EvolutionIssues';
import { useProjectIssues } from '../components/evolution/useProjectIssues';
import { EvolutionProposals } from '../components/evolution/EvolutionProposals';
import { EvolutionDecisions } from '../components/evolution/EvolutionDecisions';
import { EvolutionAgents } from '../components/evolution/EvolutionAgents';
import { EvolutionRounds } from '../components/evolution/EvolutionRounds';
import { EvolutionKnowledge } from '../components/evolution/EvolutionKnowledge';
import { EvolutionSettings } from '../components/evolution/EvolutionSettings';
import { useEvolutionStore } from '../store/evolution';
import { useAgentStore } from '../store/agent';
import { evolutionAvailable, onEvolutionEvent } from '../bridge/evolution';

type TabKey = 'overview' | 'issues' | 'proposals' | 'decisions' | 'agents' | 'rounds' | 'knowledge' | 'settings';

const TAB_KEYS: TabKey[] = ['overview', 'issues', 'proposals', 'decisions', 'agents', 'rounds', 'knowledge', 'settings'];

function isTabKey(v: string | null | undefined): v is TabKey {
  return !!v && (TAB_KEYS as string[]).includes(v);
}

export function EvolutionPage() {
  const navigate = useNavigate();
  const { workspaceId } = useParams<{ workspaceId: string }>();
  const [searchParams, setSearchParams] = useSearchParams();
  const available = evolutionAvailable();
  const projects = useEvolutionStore((s) => s.projects);
  const current = useEvolutionStore((s) => s.current);
  const currentId = useEvolutionStore((s) => s.currentId);
  const loading = useEvolutionStore((s) => s.loading);
  const loadList = useEvolutionStore((s) => s.loadList);
  const select = useEvolutionStore((s) => s.select);
  const handleEvent = useEvolutionStore((s) => s.handleEvent);
  const [listError, setListError] = useState<string | null>(null);

  const tabParam = searchParams.get('tab');
  const proposalParam = searchParams.get('proposal');
  const tab: TabKey = isTabKey(tabParam) ? tabParam : 'overview';
  const setTab = (k: TabKey) => {
    const next = new URLSearchParams(searchParams);
    next.set('tab', k);
    setSearchParams(next, { replace: true });
  };

  // 列表：进页拉一次 + 壳事件驱动（事件订阅在页面级，离开页面即退订）
  const reload = useCallback(async () => {
    if (!available) return;
    try {
      await loadList();
      setListError(null);
    } catch (e) {
      setListError(e instanceof Error ? e.message : String(e));
    }
  }, [available, loadList]);

  useEffect(() => {
    void reload();
  }, [reload]);

  // 模型清单（「模型」下拉用）= agent store 单源（与对话/定时任务同一份）
  useEffect(() => {
    void useAgentStore.getState().loadProviders();
  }, []);

  useEffect(() => {
    if (!available) return;
    const off = onEvolutionEvent((ev) => handleEvent(ev));
    return off;
  }, [available, handleEvent]);

  // 选中：URL :workspaceId 优先；没有则默认选第一个已开启的，再否则第一个。
  // 只跟 workspaceId 走（projects 变化不重选——否则每次列表刷新都重拉一次详情）
  useEffect(() => {
    if (!available) return;
    if (workspaceId) {
      void select(workspaceId);
      return;
    }
    if (projects.length === 0) return;
    if (currentId && projects.some((p) => p.workspaceId === currentId)) return;
    const first = projects.find((p) => p.status !== 'disabled') ?? projects[0];
    navigate(`/agent/evolution/${first.workspaceId}${tabParam ? `?tab=${tabParam}` : ''}`, { replace: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [available, workspaceId, projects.length, currentId]);

  // 只认与 URL 一致的详情（select 异步，切项目瞬间 current 可能还是上一个）
  const currentOfUrl = current && current.project.workspaceId === workspaceId ? current : undefined;

  // 事项全量：全览与「全部事项」共用这一份（project_issues → 失败回落 evolution_get.issues）
  const { issues, reload: reloadIssues } = useProjectIssues(currentOfUrl);

  const onSelect = (id: string) => {
    navigate(`/agent/evolution/${id}${tabParam ? `?tab=${tabParam}` : ''}`);
  };

  const pendingCount = currentOfUrl?.decisions.filter((d) => d.status === 'pending').length ?? 0;
  const finalCount = currentOfUrl?.state.proposals.filter((x) => x.status === 'final').length ?? 0;

  // 非页签态（不可用/未选项目/未开启/读取中/失败）也是整块区域：自带内边距与滚动
  const plain = (node: ReactNode) => (
    <div style={{ flex: 1, minHeight: 0, overflow: 'auto', padding: '12px 20px 20px' }}>{node}</div>
  );

  const body = () => {
    if (!available) {
      return plain(
        <Alert
          type="info"
          showIcon
          message="赛博包工头仅在桌面端应用内可用"
          description="浏览器预览不启动本地调度器与负责人会话；请使用 Tauri 桌面端。"
          style={{ maxWidth: 640, margin: '40px auto' }}
        />,
      );
    }
    if (listError) {
      return plain(<Alert type="error" showIcon message={listError} style={{ maxWidth: 640, margin: '40px auto' }} />);
    }
    if (!workspaceId) {
      return plain(
        <div style={{ maxWidth: 640, margin: '60px auto', textAlign: 'center' }}>
          <Orbit size={36} style={{ opacity: 0.4 }} />
          <Typography.Title level={5} style={{ marginTop: 12 }}>
            选一个项目，让负责人 Agent 持续认识它、发现机会、形成提案
          </Typography.Title>
          <Typography.Paragraph type="secondary" style={{ fontSize: 13 }}>
            项目来自工作台左栏登记的项目；开启后负责人会先通读项目建立认知，然后按你设定的倾向自主推进——
            需要你拍板的事会汇总成决策，不会在你没看的地方乱改代码。
          </Typography.Paragraph>
        </div>,
      );
    }
    // 列表视图（evolution_list 含未开启项目）先于详情：未开启项目的 evolution_get 会报
    // 「项目未开启进化」，开启引导卡只能从列表视图渲染
    const listed = projects.find((x) => x.workspaceId === workspaceId);
    if (listed && (listed.status === 'disabled' || !listed.enabled)) {
      return plain(
        <EvolutionEnableForm
          project={listed}
          onEnabled={() => {
            message.success('已开启，负责人正在认识项目');
            void reload();
            void select(listed.workspaceId);
            setTab('overview');
          }}
        />,
      );
    }
    if (loading && !currentOfUrl) {
      return plain(<div style={{ padding: 40 }}><Typography.Text type="secondary">读取项目…</Typography.Text></div>);
    }
    if (!currentOfUrl) {
      if (listed) {
        return plain(
          <div style={{ padding: 24 }}>
            <Alert
              type="warning"
              showIcon
              message="读取项目详情失败"
              description="可能磁盘上的进化目录尚未建立，或该项目已被关闭进化；点「重试」再读一次。"
              action={<a onClick={() => void select(workspaceId)}>重试</a>}
            />
          </div>,
        );
      }
      if (loading && !listed && projects.length === 0) {
        return plain(<div style={{ padding: 40 }}><Typography.Text type="secondary">读取项目列表…</Typography.Text></div>);
      }
      return plain(<Alert type="warning" showIcon message="项目不存在或已被移除" style={{ margin: 24 }} />);
    }
    const current = currentOfUrl;

    // 非全览页签都是「满高容器 + 自己滚」：.evolution-pane-scroll（global.css）
    const sc = (node: ReactNode) => <div className="evolution-pane-scroll">{node}</div>;

    const items = [
      {
        key: 'overview',
        label: '全览',
        children: (
          <EvolutionOverview
            detail={current}
            issues={issues}
            onReloadIssues={reloadIssues}
            onOpenTab={setTab}
            onOpenProposal={(id) => {
              const next = new URLSearchParams(searchParams);
              next.set('tab', 'proposals');
              next.set('proposal', id);
              setSearchParams(next);
            }}
          />
        ),
      },
      {
        key: 'issues',
        label: '全部事项',
        children: (
          <EvolutionIssues
            detail={current}
            issues={issues}
            onReload={reloadIssues}
            onOpenTab={setTab}
            onOpenProposal={(id) => {
              const next = new URLSearchParams(searchParams);
              next.set('tab', 'proposals');
              next.set('proposal', id);
              setSearchParams(next);
            }}
          />
        ),
      },
      {
        key: 'proposals',
        label: `提案${finalCount ? ` · ${finalCount}` : ''}`,
        children: sc(
          <EvolutionProposals
            detail={current}
            openProposalId={proposalParam}
            onDiscuss={(prefill) => {
              const next = new URLSearchParams(searchParams);
              next.set('tab', 'overview');
              setSearchParams(next);
              window.dispatchEvent(new CustomEvent('evolution:prefill', { detail: prefill }));
            }}
          />,
        ),
      },
      { key: 'decisions', label: `决策${pendingCount ? ` · ${pendingCount}` : ''}`, children: sc(<EvolutionDecisions detail={current} />) },
      { key: 'agents', label: 'Agent 团队', children: sc(<EvolutionAgents detail={current} />) },
      { key: 'rounds', label: '进化记录', children: sc(<EvolutionRounds detail={current} />) },
      { key: 'knowledge', label: '项目知识', children: sc(<EvolutionKnowledge detail={current} />) },
      { key: 'settings', label: '设置', children: sc(<EvolutionSettings detail={current} onChanged={() => void reload()} />) },
    ];
    return (
      <Tabs
        className="evolution-tabs"
        activeKey={tab}
        onChange={(k) => setTab(k as TabKey)}
        items={items}
        destroyInactiveTabPane={false}
        data-testid="evolution-tabs"
      />
    );
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minWidth: 0 }} data-testid="evolution-page">
      <AgentSubNav />
      {available ? (
        <div style={{ flex: 1, minHeight: 0, display: 'flex' }}>
          <EvolutionProjectList currentId={workspaceId ?? currentId} onSelect={onSelect} />
          {/* 右侧主体：撑满高度（全览页签里是「中对话 / 右事项」两栏，各自滚）；
              其它页签用 .evolution-pane-scroll 自己滚 */}
          <div style={{ flex: 1, minWidth: 0, minHeight: 0, display: 'flex', flexDirection: 'column' }}>{body()}</div>
        </div>
      ) : (
        <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' }}>{body()}</div>
      )}
    </div>
  );
}
