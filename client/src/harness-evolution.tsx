/**
 * 走查夹具：项目进化页（D57）。真实 EvolutionPage + 假 Tauri IPC（harness-fake-tauri）。
 * 断言：列表加载/自动选中/全览渲染/决策定夺参数名/未开启项目开启引导（evolution_get 拒也不影响）/
 * trace 事件追加/角标刷新/工作台列表过滤 [进化] 会话/
 * v2 提案卡：四段式四字段/补充一句话 evolution_comment 参数/「方向不对」理由框空理由被拦/
 * v2.2：提案全景漏斗四列/成本区与预算覆盖（maxNewOpportunitiesPerRound 数字/null）/证据列/运行中进度行/记录页跳过·成果·token 小标。
 * v3（契约 §4 §6）：S13 dashboard（状态条文案/机会卡抽屉+证据芯片/对话流 history+直播/输入调 evolution_chat）/
 * S14 采纳并实施调 evolution_implement + implemented 态/S15 巡检建议条采纳·忽略/S12h 巡检间隔。
 * v5 批量调整（M5）：S18 多选工具条/计数/批量暂停逐项指令/终态不可选/取消选择。
 * v5 全部事项（M5）：S19 页签位置与切换/全量行/排序/阶段·优先级·关键词·只看有任务的筛选/
 * 行尾指令钮按状态出/行可点开抽屉/空态文案/切回全览同一份数据。
 * D61（2026-12-31）助手分诊与答案回流 §11/§12：F1–F6 六剧本 + 反断言——测「路由封闭性」
 * （分诊的每种输出各当一份剧本注入，断言 UI 出口封闭）。注入全走真实链路：用户消息=Composer
 * 真发送（evolution_chat 受理 turn 并落 fake WAL）；助手回答=stream.delta/done；派发行=subagent.spawn
 * （过程明细 subagent.trace 只进右坞 sideStreams）；里程碑/收尾动态=fake WAL 推 user 行 +
 * session.state running 触发 backfillTurnUserLine 对账落流（与真壳 notify 轮同路径，无新增消息
 * kind）；事项列表变化=project_issues 数据源 + round_finished 重拉。
 * 跑法：node out/build-harness.mjs src/harness-evolution.tsx out/harness-evolution.js &&
 *       node out/cdp-run-nofreeze.mjs "$PWD/out/harness-evolution.html" 120
 */
import './harness-fake-tauri';
import './styles/tokens.css';
import './styles/global.css';
import { setFakeInvoke, emit, callsOf, resetCalls } from './harness-fake-tauri';
import { StrictMode, useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { MemoryRouter, Route, Routes } from 'react-router-dom';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { EvolutionPage } from './features/agent/pages/EvolutionPage';
import { AgentSessionList } from './features/agent/components/AgentSessionList';
import type { AgentSessionMeta, AgentWorkspaceInfo } from './features/agent/bridge/types';
import { ConfigProvider } from 'antd';
import { antdThemeFrom, cssVarsFrom } from './shared/ui/themeConstants';
import { useEvolutionStore } from './features/agent/store/evolution';
import { ensureAgentEventSubscribed } from './features/agent/store/agent';

const log = (s: string) => {
  const el = document.getElementById('log')!;
  el.textContent = `${el.textContent ?? ''}${s}\n`;
};
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function waitFor(cond: () => boolean, ms = 8000) {
  const t0 = Date.now();
  while (!cond()) {
    if (Date.now() - t0 > ms) return false;
    await sleep(50);
  }
  return true;
}
/**
 * 慢等待上限（S13d 系列专用）：这些断言都跟在「点一下后等壳重拉事项/抽屉」之后，
 * 机器被并行构建压满时 4s 不够（S13d6 就是因此偶发超时），统一给 12s。
 */
const SLOW_MS = 12000;
let pass = 0;
let fail = 0;
function check(name: string, ok: boolean, extra?: unknown) {
  if (ok) {
    pass += 1;
    log(`✅ ${name}`);
  } else {
    fail += 1;
    log(`❌ ${name} ${extra !== undefined ? JSON.stringify(extra) : ''}`);
  }
}

const NOW = Date.now();
const P_ENABLED = {
  workspaceId: 'ws-1', workspacePath: '/p/alpha', name: 'Alpha', vision: '成为最好用的工具', tendency: 3,
  mode: 'auto-edit', model: null, scope: { externalResearch: false, sessionHistory: true },
  status: 'sleeping', enabled: true, initializedAt: NOW - 86_400_000,
  nextWakeup: { mode: 'after', at: NOW + 3 * 3_600_000, afterSeconds: 21_600, reason: '等测试跑完', focus: '性能', decisionIds: [] },
  lastRound: { at: NOW - 3_600_000, outcome: 'researched', summary: '读了模块 A，发现两处可优化', sessionId: 's1' },
  noActionStreak: 0, activeRoundId: 'er-2', activeSessionId: null,
  // v3：常驻助手会话（dashboard 底部对话流投影它）+ 巡检间隔
  residentSessionId: 's-res', patrolEveryMinutes: 720,
  attention: { pendingDecisions: 2, finalProposals: 1 },
  // D62：事项聚合——需要决定 chip = 待定夺 2 + 提案 1 + 事项等你决定 2 = 5；事项运行 chip = 1+1 = 2
  issueStats: { processing: 1, judging: 1, waiting: 2 },
  cost7d: { rounds: 2, tokensIn: 12345, tokensOut: 678, queuedMs: 0 },
  funnel: { opportunities: 1, confirmed: 0, proposals: 1, final: 0, decided: 0 },
  sessionCount: 4, lastOpenedAt: NOW, isRepo: true, createdAt: NOW - 10 * 86_400_000, updatedAt: NOW,
};
const P_DISABLED = { ...P_ENABLED, workspaceId: 'ws-2', name: 'Beta', status: 'disabled', enabled: false, nextWakeup: null, lastRound: null, attention: { pendingDecisions: 0, finalProposals: 0 }, issueStats: { processing: 0, judging: 0, waiting: 0 } };
// D62：从未开启的合成项目（initializedAt=null，壳归一 status=disabled）——与 Beta 的
// 「已停止」（关闭进化过，initializedAt 保留）分判
const P_NEVER = { ...P_ENABLED, workspaceId: 'ws-3', name: 'Gamma', status: 'disabled', enabled: false, initializedAt: null, nextWakeup: null, lastRound: null, attention: { pendingDecisions: 0, finalProposals: 0 }, issueStats: { processing: 0, judging: 0, waiting: 0 } };
const DECISION = {
  id: 'D-001', title: '缓存层用 Caffeine 还是手写？', whyUser: '两条路都可行，影响依赖面',
  options: [
    { label: '引入 Caffeine', description: '成熟稳定', tradeoff: '多一个依赖' },
    { label: '手写 LRU', description: '零依赖', tradeoff: '要自己维护并发正确性' },
  ],
  recommendation: 0, note: '', opportunityId: 'O-001', proposalId: null, status: 'pending', resolution: null, createdAt: NOW, resolvedAt: null,
};
const DETAIL = {
  project: P_ENABLED,
  state: {
    version: 1, updatedAt: NOW, counters: { opportunity: 1, proposal: 1, decision: 1 },
    opportunities: [{
      id: 'O-001', title: '热点查询加缓存', kind: 'performance', source: 'code', status: 'evaluating', goal: '',
      problem: '热点查询每次都打到数据库，高峰期 P99 到 800ms。可以在服务层加一层本地缓存。',
      evidence: ['src/cache/Cache.java:42 每次都新建客户端', 'benchmarks/load.ts 报告里 QPS 越高延迟越差'],
      expectedValue: '高峰 P99 降到 100ms 以内', alternatives: [], risks: ['缓存失效策略写错会读到旧数据'], unknowns: [], reason: '', createdAt: NOW, updatedAt: NOW,
    }],
    proposals: [{
      id: 'P-001', opportunityId: 'O-001', title: '缓存提案', status: 'shaping', note: '', rev: 1, createdAt: NOW, updatedAt: NOW,
      scenario: '同时开着 6 个项目的会话时，列表混在一起找不到当前项目的会话',
      current: '按时间排序，项目名只在悬停提示里',
      approach: '项目为一级、会话为二级；折叠态显示「N 运行中」角标',
      cost: '列表高度增加；折叠后新会话不易被注意',
      userVisible: true, directionDecisionId: 'D-002', researchRef: 'O-001',
      userComments: [{ at: NOW - 60_000, text: '折叠态要能看到待处理数，光看运行中不够', consumedRound: null }],
      reviews: [{ at: NOW - 120_000, runId: 'agent-r1', roundId: 'er-2', verdict: 'approve', objections: ['折叠后新会话不易被注意'], addressed: ['折叠态加「新」角标'] }],
    }, {
      // v3 S14：待定夺提案 → 「采纳并实施」
      id: 'P-002', opportunityId: 'O-001', title: '服务层加本地缓存', status: 'final', note: '', rev: 2, createdAt: NOW - 5000, updatedAt: NOW - 2000,
      scenario: '高峰期列表与详情接口 P99 超过 800ms', current: '每次请求直查数据库', approach: '服务层加 Caffeine 本地缓存，写路径失效', cost: '多一个依赖；失效逻辑要写对',
      userVisible: false, directionDecisionId: null, researchRef: 'O-001', userComments: [], reviews: [],
    }],
    roundEnd: null,
  },
  // v3 巡检建议：1 条待处理 + 1 条已采纳（S15）
  suggestions: [
    { id: 'S-001', at: NOW - 1_200_000, title: 'CI 上 flaky 的用例可以跑三次取多数', why: '近 7 天测试三次超时里两次是同一个用例', ask: '要不要我在下一个实施轮里把它标成 retry？', status: 'new' },
    { id: 'S-002', at: NOW - 86_400_000, title: 'README 里的启动命令已过时', why: '脚本改名后文档没跟', ask: '可以提一个小提案改文档', status: 'adopted' },
    { id: 'S-003', at: NOW - 600_000, title: '日志里反复出现同一告警', why: '近 3 天同一告警 40 次', ask: '要不要建个机会看看？', status: 'new' },
  ],
  decisions: [
    DECISION,
    { ...DECISION, id: 'D-000', title: '旧决策', status: 'resolved', resolvedAt: NOW - 1000, resolution: { optionIndex: 1, text: null, note: null, at: NOW - 1000 } },
    {
      ...DECISION, id: 'D-002', title: '会话列表按项目分组还是按状态分组？', whyUser: '改变列表观感', proposalId: 'P-001',
      options: [
        { label: '项目分组', description: '项目为一级', tradeoff: '列表变长' },
        { label: '按状态分组', description: '运行中/待处理/空闲', tradeoff: '项目边界模糊' },
      ],
      recommendation: 0, status: 'pending',
    },
  ],
  rounds: [
    { id: 'er-1', projectId: 'ws-1', trigger: 'init', startedAt: NOW - 7_200_000, finishedAt: NOW - 7_100_000, outcome: 'researched', summary: '初始化完成', reason: '', sessionId: 's1', finished: true, nextWakeup: null, agents: [], visibleOutcome: true, newOpportunities: 1, tokensIn: 12000, tokensOut: 600, queuedMs: 0 },
    { id: 'er-2', projectId: 'ws-1', trigger: 'scheduled', startedAt: NOW - 3_600_000, finishedAt: NOW - 3_500_000, outcome: 'no_action', summary: '', reason: '', sessionId: 's1', finished: true, nextWakeup: null, agents: [{ runId: 'agent-1', role: '技术分析', kind: 'explorer', summary: '读了缓存层', ok: true, durationMs: 400_000 }], visibleOutcome: false, newOpportunities: 0, tokensIn: 345, tokensOut: 78, queuedMs: 30_000 },
    { id: 'er-3', projectId: 'ws-1', trigger: 'precheck', startedAt: NOW - 1_800_000, finishedAt: NOW - 1_800_000 + 50, outcome: 'skipped', summary: '', reason: '项目无变化且上轮无成果', sessionId: null, finished: true, nextWakeup: null, agents: [], visibleOutcome: false, newOpportunities: 0, tokensIn: 0, tokensOut: 0, queuedMs: 0 },
  ],
  budget: { maxMinutesPerRound: 60, maxPendingDecisions: 6, maxNewOpportunitiesPerRound: 2, customized: false, maxSubagentsPerRound: 4, curiosityQuota: 1 },
  docs: { goals: '目标一：稳定\n目标二：快', principles: '不破坏接口', overview: '概览正文', capabilities: '能力正文', roadmap: '## 路线' },
};

/** S6g/S13h/S13i 用：evolution_get 回 project 覆盖后的项目（running / waiting_event），否则节流刷新把状态刷回 sleeping */
let projectOverride: Record<string, unknown> | null = null;
/** S14 用：采纳并实施后 evolution_get 回 P-002 implemented（与真壳 settle 同形） */
let implemented: boolean = false;
/** S12 用：壳的预算覆盖落盘后 evolution_get 回 customized=true+新值（与真壳一致） */
let savedBudget: Record<string, unknown> | null = null;
/** S15 用：建议定夺落盘后 evolution_get 回新 status（与真壳一致） */
const suggestionStatus: Record<string, string> = {};
/** S4d 用：决策定夺落盘后 evolution_get 回 resolved（与真壳一致；否则节流刷新把本地就地更新刷回 pending） */
let decided: Record<string, unknown> | null = null;
/** v4：机会「不要这个」后 evolution_get 的事项视图把 O-001 折成 cancelled */
let rejectedOpp = false;
/** v5 回落断言用：project_issues 命令失败 → 全览回落 detail.issues（v4 派生） */
let projectIssuesFail = false;
/** 「全部事项」空态（S19k）：让 project_issues 返回空列表 */
let projectIssuesEmpty = false;

const PROGRESS_NONE = { research: 'none', plan: 'none', implement: 'none', verify: 'none' };
/** v4 事项（夹具侧轻量类型；真壳按契约 §1 下发） */
type FixtureIssue = {
  id: string;
  kind: string;
  source: string;
  title: string;
  stage: string;
  stageLabel: string;
  priority: string;
  summary: string;
  nextAction: string;
  progress: Record<string, string>;
  refs: Record<string, unknown>;
  counts: { evidence: number; risks: number; comments: number };
  actions: string[];
  createdAt: number;
  updatedAt: number;
};
/** v4 事项视图（契约 §1）：真壳侧派生；夹具按当前状态（实施/定夺/建议/否决）动态推导 */
function issuesFor() {
  const list: FixtureIssue[] = [
    {
      id: 'D-001', kind: 'decision', source: 'agent', title: '缓存层用 Caffeine 还是手写？',
      stage: 'awaiting_user', stageLabel: '等你决定', priority: 'high',
      summary: '两条路都可行，影响依赖面', nextAction: '等你定夺',
      progress: { research: 'done', plan: 'current', implement: 'none', verify: 'none' },
      refs: { decisionId: 'D-001', opportunityId: 'O-001' }, counts: { evidence: 2, risks: 1, comments: 1 },
      actions: ['decide'], createdAt: NOW, updatedAt: NOW + 3,
    },
    {
      id: 'O-001', kind: 'defect', source: 'agent', title: '热点查询加缓存',
      stage: rejectedOpp ? 'cancelled' : 'investigating', stageLabel: rejectedOpp ? '已否决' : '调查中', priority: 'normal',
      summary: '热点查询每次都打到数据库，高峰期 P99 到 800ms。可以在服务层加一层本地缓存。',
      nextAction: rejectedOpp ? '已否决 · 缓存层已由中间件提供' : '技术分析调查中',
      progress: rejectedOpp
        ? { research: 'none', plan: 'none', implement: 'none', verify: 'none' }
        : { research: 'current', plan: 'todo', implement: 'none', verify: 'none' },
      refs: { opportunityId: 'O-001' }, counts: { evidence: 2, risks: 1, comments: 1 },
      actions: rejectedOpp ? [] : ['comment', 'reject'], createdAt: NOW, updatedAt: NOW + 2,
    },
    {
      id: 'P-002', kind: 'improvement', source: 'agent', title: '服务层加本地缓存',
      stage: implemented ? 'done' : 'planned', stageLabel: implemented ? '已完成' : '方案就绪', priority: 'normal',
      summary: '高峰期列表与详情接口 P99 超过 800ms',
      nextAction: implemented ? '已实施 · 合入由你定' : '方案就绪 · 可采纳实施',
      progress: implemented
        ? { research: 'done', plan: 'done', implement: 'done', verify: 'current' }
        : { research: 'done', plan: 'done', implement: 'todo', verify: 'none' },
      refs: { proposalId: 'P-002', opportunityId: 'O-001', branch: 'evo/P-002-1734', testsPassed: 12 },
      counts: { evidence: 2, risks: 1, comments: 0 },
      actions: implemented ? [] : ['implement', 'reject', 'comment'], createdAt: NOW - 5000, updatedAt: NOW - 2000,
    },
    {
      id: 'P-000', kind: 'research', source: 'agent', title: '统一日志前缀',
      stage: 'done', stageLabel: '已完成', priority: 'low',
      summary: '日志行首统一带上模块名', nextAction: '已实施 · 合入由你定',
      progress: { research: 'done', plan: 'done', implement: 'done', verify: 'current' },
      refs: { branch: 'evo/P-000-1', testsPassed: 8 }, counts: { evidence: 1, risks: 0, comments: 0 },
      actions: [], createdAt: NOW - 86_400_000, updatedAt: NOW - 86_400_000,
    },
  ];
  // 已采纳/已忽略的建议不再出事项（契约 §1.1）
  if ((suggestionStatus['S-001'] ?? 'new') === 'new') {
    list.push({
      id: 'S-001', kind: 'idea', source: 'patrol', title: 'CI 上 flaky 的用例可以跑三次取多数',
      stage: 'awaiting_user', stageLabel: '等你决定', priority: 'low',
      summary: '近 7 天测试三次超时里两次是同一个用例', nextAction: '要不要我在下一个实施轮里把它标成 retry？',
      progress: PROGRESS_NONE, refs: { suggestionId: 'S-001' }, counts: { evidence: 0, risks: 0, comments: 0 },
      actions: ['suggest_accept', 'suggest_dismiss'], createdAt: NOW - 1_200_000, updatedAt: NOW - 1_200_000,
    });
  }
  return list;
}

/** v5 事项（契约 §2）：project_issues 的数据源；未列出的 v4 派生对象（提案 S-xxx 已处理等）随状态推导 */
type V5Issue = {
  id: string;
  title: string;
  kind: string;
  source: string;
  priority: string;
  stage: string;
  runState: string;
  outcome: string;
  nextStep: string;
  summary: string;
  pauseReason?: string;
  requirements: { at: number; text: string; source: string; consumed: boolean }[];
  plan: { steps: { id: string; title: string; status: string }[]; updatedAt: number };
  links: Record<string, unknown>;
  tasks: { id: string; issueId: string; kind: string; goal: string; status: string }[];
  claims: { taskId: string; runId: string; state: string; worker?: string }[];
  /** D57 v7：事项会话 id（null=还没派发） */
  sessionId?: string | null;
  /** D57 v8 §4.1：正在评估（事项行出「评估中…」） */
  judging?: boolean;
  /** 2026-12-31：实时态（processing=处理中 / judging=评估中 / 空=没在干） */
  live?: string;
  createdAt: number;
  updatedAt: number;
};
function projectIssuesFor(): V5Issue[] {
  if (projectIssuesEmpty) return [];
  const list: V5Issue[] = [
    {
      id: 'D-001', title: '缓存层用 Caffeine 还是手写？', kind: 'question', source: 'agent', priority: 'high',
      stage: 'reviewing', runState: 'waiting_decision', outcome: 'none',
      nextStep: '等你定夺', summary: '两条路都可行，影响依赖面',
      requirements: [],
      plan: {
        steps: [
          { id: 's1', title: '对比两种实现的依赖面', status: 'done' },
          { id: 's2', title: '等你定夺后定方案', status: 'doing' },
        ],
        updatedAt: NOW,
      },
      links: { decisionIds: ['D-001'], opportunityId: 'O-001' },
      sessionId: 'sess-issue-D001',
      tasks: [], claims: [], createdAt: NOW, updatedAt: NOW + 3,
    },
    {
      id: 'O-001', title: '热点查询加缓存', kind: 'defect', source: 'agent', priority: 'normal',
      stage: rejectedOpp ? 'cancelled' : 'investigating',
      runState: rejectedOpp ? 'ended' : 'running',
      outcome: rejectedOpp ? 'none' : 'none',
      nextStep: rejectedOpp ? '已否决 · 缓存层已由中间件提供' : '技术分析调查中',
      summary: '热点查询每次都打到数据库，高峰期 P99 到 800ms。可以在服务层加一层本地缓存。',
      requirements: [
        { at: NOW - 120_000, text: '只在重新打开历史会话时出现', source: 'user', consumed: false },
        { at: NOW - 300_000, text: '顺手把命中率写进日志', source: 'user', consumed: true },
      ],
      plan: {
        steps: [
          { id: 's1', title: '复现并定位到查询层', status: 'done' },
          { id: 's2', title: '确认缓存改动的范围', status: 'doing' },
          { id: 's3', title: '给出实施与验证方案', status: 'todo' },
        ],
        updatedAt: NOW,
      },
      links: { opportunityId: 'O-001', taskIds: ['T-001-1'] },
      tasks: rejectedOpp ? [] : [{ id: 'T-001-1', issueId: 'O-001', kind: 'investigate', goal: '确认问题是否存在并定位发生环节', status: 'queued' }],
      claims: rejectedOpp ? [] : [{ taskId: 'T-001-1', runId: 'r-7a1', state: 'running', worker: 'w-1' }],
      createdAt: NOW, updatedAt: NOW + 2,
    },
    {
      id: 'P-002', title: '服务层加本地缓存', kind: 'improvement', source: 'agent', priority: 'normal',
      stage: implemented ? 'done' : 'ready',
      runState: implemented ? 'ended' : 'idle',
      outcome: implemented ? 'verified' : 'none',
      nextStep: implemented ? '已实施 · 合入由你定' : '方案就绪 · 可采纳实施',
      summary: '高峰期列表与详情接口 P99 超过 800ms',
      requirements: [],
      plan: {
        steps: [
          { id: 's1', title: '服务层加 Caffeine 本地缓存', status: implemented ? 'done' : 'todo' },
          { id: 's2', title: '写路径失效', status: implemented ? 'done' : 'todo' },
        ],
        updatedAt: NOW,
      },
      links: { proposalId: 'P-002', opportunityId: 'O-001' },
      tasks: [], claims: [], createdAt: NOW - 5000, updatedAt: NOW - 2000,
    },
    {
      id: 'P-000', title: '统一日志前缀', kind: 'maintenance', source: 'agent', priority: 'low',
      stage: 'done', runState: 'ended', outcome: 'verified',
      nextStep: '已实施 · 合入由你定', summary: '日志行首统一带上模块名',
      requirements: [], plan: { steps: [], updatedAt: NOW },
      links: {},
      tasks: [], claims: [], createdAt: NOW - 86_400_000, updatedAt: NOW - 86_400_000,
    },
    {
      // v5：已暂停的事项 → 出「恢复」钮（运行中出「暂停」）
      id: 'I-002', title: '列表滚动位置偶尔丢失', kind: 'defect', source: 'user', priority: 'normal',
      stage: 'implementing', runState: 'paused', outcome: 'partial',
      nextStep: '等你恢复后继续实施', pauseReason: '改动范围等你确认',
      summary: '切会话回来偶尔回到顶部',
      requirements: [{ at: NOW - 60_000, text: '只在长会话里出现', source: 'user', consumed: true }],
      plan: { steps: [{ id: 's1', title: '定位滚动恢复链路', status: 'done' }], updatedAt: NOW },
      links: {},
      tasks: [], claims: [], createdAt: NOW - 7_200_000, updatedAt: NOW - 3_600_000,
      // D57 v8 §4.1 夹具：I-002 正在评估（事项会话停了但判定在跑）——事项行出「评估中…」
      judging: true,
    },
  ];
  // 已采纳/已忽略的建议不再出事项（契约 §1.1）
  if ((suggestionStatus['S-001'] ?? 'new') === 'new') {
    list.push({
      id: 'S-001', title: 'CI 上 flaky 的用例可以跑三次取多数', kind: 'improvement', source: 'patrol', priority: 'low',
      stage: 'received', runState: 'waiting_decision', outcome: 'none',
      nextStep: '要不要我在下一个实施轮里把它标成 retry？',
      summary: '近 7 天测试三次超时里两次是同一个用例',
      requirements: [], plan: { steps: [], updatedAt: NOW }, links: {},
      tasks: [], claims: [], createdAt: NOW - 1_200_000, updatedAt: NOW - 1_200_000,
    });
  }
  // D61（2026-12-31）：六剧本的工作项随剧本变更（见 D61_ISSUES 注释）
  list.push(...D61_ISSUES);
  return list;
}

/** v5 工作进展（project_worker_recent）：最近 5 条，新的在前 */
const PROGRESS_LINES = [
  { at: NOW - 60_000, kind: 'note', text: '已确认历史数据中存在对应记录' },
  { at: NOW - 120_000, kind: 'tool', text: 'read_file src/history.rs' },
  { at: NOW - 180_000, kind: 'note', text: '复现步骤：打开历史会话后过程记录缺失' },
  { at: NOW - 240_000, kind: 'phase', text: 'received → investigating' },
  { at: NOW - 300_000, kind: 'note', text: '开始排查恢复链路的阶段过滤' },
];

/** 事项事件流转（project_issue_timeline）：按事项号给一份时间线 */
const TIMELINE_BY_ISSUE: Record<string, { at: number; kind: string; text: string }[]> = {
  'O-001': [
    { at: NOW - 600_000, kind: 'issue.created', text: '创建事项（来源 agent · 中 优先）：热点查询加缓存' },
    { at: NOW - 500_000, kind: 'issue.dispatched', text: '派发事项会话 sess-issue-O001' },
    { at: NOW - 420_000, kind: 'task.created', text: '安排任务 T-001-1（investigate · readonly · 限 30 分钟）：确认问题是否存在并定位发生环节' },
    { at: NOW - 300_000, kind: 'task.leased', text: 'w-1 领取 T-001-1（r-7a1）' },
    { at: NOW - 240_000, kind: 'issue.updated', text: '阶段：已接收 → 调查中；下一步：技术分析调查中' },
  ],
  'I-002': [
    { at: NOW - 3_600_000, kind: 'issue.paused', text: '用户让先停一下（I-002）：改动范围等你确认' },
  ],
  'D-001': [
    { at: NOW - 120_000, kind: 'decision.requested', text: '需要你决定 D-001：缓存层用 Caffeine 还是手写？' },
  ],
};

/** D61 专用常驻会话 s-d61 的 fake WAL（剧本轮次往这里推 user 行：里程碑/事项动态通知；
 *  起轮时由 store 的 backfillTurnUserLine 按行数对账落流——与真壳 notify 轮同一路径） */
const D61_HISTORY: { kind: 'user' | 'assistant'; text: string; ts: number; source?: string }[] = [
  { kind: 'user', text: '先看下项目现状，别急着动手', ts: NOW - 900_000 },
  { kind: 'assistant', text: '已看完：两条历史事项都在推进，暂无阻塞。', ts: NOW - 890_000 },
];
/** D61 六剧本的工作项（F3/F4/F5 随「建卡/推进/收尾」就地变更；真实壳=project_issue_* 落盘） */
const D61_ISSUES: V5Issue[] = [];
/** D61 段的 evolution_chat 受理为新对话轮（mode=turn）并把用户原文落进 fake WAL */
let d61Chat = false;

/** v3 常驻会话（s-res）的 WAL 历史：dashboard 底部对话流渲染它 */
const RESIDENT_HISTORY = [
  // 旧版对话轮首条消息的模板包裹：显示层应剥掉模板，只留用户原文
  { kind: 'user', text: '【用户对项目负责人说】先看 O-001 的缓存方案\n\n先 project_snapshot 对齐现状再行动；按消息类型处理：问答直接答。本轮 ≤60 分钟；待决策 ≥6 时不要再建决策（用户注意力有限）。', ts: NOW - 600_000 },
  { kind: 'assistant', text: '已派调查 agent 看**缓存层**。', ts: NOW - 599_000 },
];
const P002_IMPLEMENTED = {
  ...DETAIL.state.proposals[1], status: 'implemented',
  implement: [{ at: NOW, outcome: 'implemented', branch: 'evo/P-002-1734', commits: ['feat: 本地缓存', 'test: 缓存失效'], testsRun: 13, testsPassed: 12, gateTail: 'make verify: ok' }],
};

setFakeInvoke((cmd, args) => {
  switch (cmd) {
    case 'evolution_list':
      return Promise.resolve({ projects: [P_ENABLED, P_DISABLED, P_NEVER] });
    case 'evolution_get':
      if (args.workspaceId === 'ws-1') {
        const budget = savedBudget ? { ...DETAIL.budget, ...savedBudget } : DETAIL.budget;
        const base = implemented ? { ...DETAIL, state: { ...DETAIL.state, proposals: [DETAIL.state.proposals[0], P002_IMPLEMENTED] } } : DETAIL;
        const withSugg = { ...base, suggestions: (DETAIL.suggestions as { id: string; status: string }[]).map((s) => ({ ...s, status: suggestionStatus[s.id] ?? s.status })) };
        const withDecided = decided ? { ...withSugg, decisions: withSugg.decisions.map((d: { id: string }) => (d.id === (decided as { id: string }).id ? decided : d)) } : withSugg;
        return Promise.resolve({ ...withDecided, budget, issues: issuesFor(), project: { ...P_ENABLED, ...(projectOverride ?? {}) } });
      }
      return Promise.reject('项目未开启进化');
    case 'evolution_issues':
      return Promise.resolve({ issues: issuesFor() });
    // v5：事项全量（契约 §2）+ 精简快照 + 工作进展 + 项目指令
    case 'project_issues':
      if (projectIssuesFail) return Promise.reject('project_issues 暂不可用');
      return Promise.resolve({ issues: projectIssuesFor() });
    case 'project_snapshot':
      return Promise.resolve({ issues: projectIssuesFor(), tasks: [], claims: [], decisions: [], events: [] });
    case 'project_worker_recent':
      return Promise.resolve({ lines: String(args.taskId) === 'T-001-1' ? PROGRESS_LINES : [] });
    case 'project_issue_timeline':
      return Promise.resolve({ events: TIMELINE_BY_ISSUE[String(args.issueId)] ?? [] });
    case 'project_issue_priority':
    case 'project_issue_requirement':
      return Promise.resolve({ ok: true });
    case 'project_issue_pause':
    case 'project_issue_resume':
    case 'project_issue_close':
    case 'project_issue_reopen':
    case 'project_task_stop':
      return Promise.resolve({ ok: true });
    case 'project_task_adjust':
      return Promise.resolve({ delivered: true });
    case 'evolution_decide':
      decided = { ...DECISION, status: 'resolved', resolution: { optionIndex: args.optionIndex, text: args.text, note: args.note, at: NOW } };
      return Promise.resolve({ decision: decided });
    case 'evolution_enable':
      return Promise.resolve({ project: { ...P_DISABLED, status: 'initializing', enabled: true } });
    case 'evolution_read_doc':
      return Promise.resolve({ content: args.name === 'proposal' ? '提案正文' : args.name === 'research' ? '## 研究\n缓存命中率实测 62%' : '' });
    case 'evolution_implement':
      implemented = true;
      return Promise.resolve({ round: { id: 'er-4', projectId: 'ws-1', trigger: 'implement', startedAt: NOW, finishedAt: null, outcome: null, summary: '', reason: '', sessionId: 's-impl', finished: false, nextWakeup: null, agents: [] } });
    case 'evolution_suggest_decide':
      suggestionStatus[String(args.id)] = args.action === 'adopt' ? 'adopted' : 'ignored';
      return Promise.resolve({ suggestion: { ...(DETAIL.suggestions as { id: string }[]).find((s) => s.id === args.id), status: suggestionStatus[String(args.id)] } });
    case 'evolution_chat':
      // D61 段：受理为新对话轮（mode=turn，用户行开回合），并把用户原文落进 s-d61 的
      // fake WAL（与真实壳同构——chat 轮的 user.message 行进 history，backfill 按行数对账不漂移）
      if (d61Chat) {
        D61_HISTORY.push({ kind: 'user', text: String(args.text), ts: Date.now() });
        return Promise.resolve({ round: null });
      }
      return Promise.resolve({ round: null, steered: true });
    case 'evolution_reject_opportunity':
      rejectedOpp = true;
      return Promise.resolve({ opportunity: { ...DETAIL.state.opportunities[0], status: 'rejected', reason: String(args.reason) } });
    // v3 dashboard 对话流：常驻会话 history（session_history）+ 外部会话列表补行（session_list）
    case 'session_history':
      return Promise.resolve({ items: args.sessionId === 's-res' ? RESIDENT_HISTORY : args.sessionId === 's-d61' ? D61_HISTORY : [] });
    case 'session_list':
      return Promise.resolve({ items: [] });
    // D61：subagentSpawn/终态事件会触发 loadRuns——回空表（右坊 run 面板无内容即可）
    case 'agent_runs_list':
      return Promise.resolve({ items: [] });
    // 证据芯片存在性查询：全部回「存在」→ path:line 渲染成可点芯片
    case 'sys_paths_exist':
      return Promise.resolve((args.paths as string[]).map(() => ({ exists: true, dir: false })));
    case 'evolution_comment':
      return Promise.resolve({
        proposal: {
          ...DETAIL.state.proposals[0], status: 'shaping',
          userComments: [...(DETAIL.state.proposals[0] as { userComments: unknown[] }).userComments, { at: NOW, text: args.text, consumedRound: null }],
        },
      });
    case 'evolution_reject_proposal':
      return Promise.resolve({ proposal: { ...DETAIL.state.proposals[0], status: 'rejected', note: String(args.reason) } });
    case 'evolution_set_proposal_status':
      return Promise.resolve({ proposal: { ...DETAIL.state.proposals[0], status: args.status } });
    case 'evolution_update_settings':
      if (args.input && 'maxNewOpportunitiesPerRound' in (args.input as Record<string, unknown>)) {
        const v = (args.input as Record<string, unknown>).maxNewOpportunitiesPerRound;
        savedBudget = typeof v === 'number' ? { customized: true, maxNewOpportunitiesPerRound: v } : null;
      }
      return Promise.resolve({ project: { ...P_ENABLED } });
    case 'plugin:event|listen':
    case 'plugin:event|unlisten':
      return Promise.resolve(1);
    default:
      return Promise.reject(`fake ipc 未配置：${cmd}`);
  }
});

function SessionHarness() {
  const sessions: AgentSessionMeta[] = [
    { id: 'a', title: '[进化] Alpha', workspace: '', mode: 'auto-edit', status: 'idle', createdAt: NOW, updatedAt: NOW, form: 'workbench', origin: 'project-lead' },
    { id: 'b', title: '正常会话', workspace: '', mode: 'auto-edit', status: 'idle', createdAt: NOW, updatedAt: NOW, form: 'workbench' },
    // D57（2026-12-31）：事项会话进工作台——工作树在 evolution/wt/I-002，壳富化 parentWorkspace 归到 Alpha 项目下
    {
      id: 'c', title: '[事项] 列表滚动位置偶尔丢失', workspace: '/Users/x/.baobaochat/u-1/evolution/wt/I-002',
      mode: 'auto-edit', status: 'idle', createdAt: NOW, updatedAt: NOW, form: 'workbench',
      origin: 'project-issue', issueId: 'I-002', parentWorkspace: '/p/alpha',
    },
    // 老壳没富化 parentWorkspace 的事项会话 → 保持隐形（不冒出以 issueId 命名的项目）
    {
      id: 'd', title: '[事项] 老壳行', workspace: '/Users/x/.baobaochat/u-1/evolution/wt/I-009',
      mode: 'auto-edit', status: 'idle', createdAt: NOW, updatedAt: NOW, form: 'workbench', origin: 'project-issue',
    },
  ];
  const workspaces: AgentWorkspaceInfo[] = [
    { id: 'ws-1', path: '/p/alpha', name: 'Alpha', isRepo: true, trusted: true, lastOpenedAt: NOW, createdAt: NOW },
  ];
  return (
    <div data-testid="session-list-host">
      <AgentSessionList
        sessions={sessions}
        workspaces={workspaces}
        activeId={null}
        createError={null}
        onSelect={() => {}}
        onNewTask={() => {}}
        onRenameSession={() => {}}
        onDeleteSession={() => {}}
        onOpenProject={() => {}}
        onNewProjectSession={() => {}}
        onForgetProject={() => {}}
      />
    </div>
  );
}

/** 点事项标题进详情抽屉（headless 下渲染可能晚到：轮询重试） */
async function openIssueDetail(id: string): Promise<boolean> {
  for (let i = 0; i < 10; i++) {
    (document.querySelector(`[data-testid="evolution-issue-open-${id}"]`) as HTMLElement | null)?.click();
    if (await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') !== null, 600)) return true;
  }
  return false;
}
/** 事项 → 详情抽屉 → 「机会」关联 → 机会抽屉（v4 对象继续可挂） */
async function openOpportunityOf(id: string): Promise<boolean> {
  await openIssueDetail(id);
  (document.querySelector('[data-testid="evolution-issue-link-opportunity"]') as HTMLElement | null)?.click();
  return waitFor(() => document.querySelector('[data-testid="evolution-opp-problem"]') !== null, 12000);
}
const issueText = (testId: string) => document.querySelector(`[data-testid="${testId}"]`)?.textContent ?? '';

function Harness() {
  const [route, setRoute] = useState('/agent/evolution');
  const nav = (r: string) => setRoute(r);
  useEffect(() => {
    document.title = 'boot';
    void (async () => {
      // S1 列表 + 二级导航
      await waitFor(() => callsOf('evolution_list').length >= 1);
      check('S1a evolution_list 调用', callsOf('evolution_list').length >= 1);
      const navTexts = [...document.querySelectorAll('.ant-menu-horizontal .ant-menu-title-content')].map((e) => e.textContent ?? '');
      check('S1b 二级导航含「赛博包工头实验」', navTexts.some((t) => t.includes('赛博包工头') && t.includes('实验')), navTexts);
      await waitFor(() => document.querySelector('.ant-menu-horizontal .ant-badge-count') !== null, 4000);
      const badge = document.querySelector('.ant-menu-horizontal .ant-badge-count')?.textContent;
      check('S1c 角标=待决策 2 + 待定夺提案 1 + 事项等你决定 2 = 5（D62 合计口径）', badge?.trim() === '5', { badge, all: [...document.querySelectorAll('.ant-menu-horizontal .ant-badge-count')].map((e) => e.textContent), pending: useEvolutionStore.getState().pendingAttention, projects: useEvolutionStore.getState().projects.map((x) => ({ id: x.workspaceId, a: x.attention, s: x.issueStats })) });

      // S2 自动选中首个已开启项目并拉详情
      await waitFor(() => callsOf('evolution_get').length >= 1);
      check('S2 evolution_get(ws-1)', callsOf('evolution_get').some((c) => c.args.workspaceId === 'ws-1'), callsOf('evolution_get').map((c) => c.args));
      await waitFor(() => document.querySelector('[data-testid="evolution-status-bar"]') !== null);
      // v5 事项全量（project_issues）异步到达：等到事项卡带 runState 三维标再断流水线
      await waitFor(() => !!document.querySelector('[data-testid="evolution-issue-live-O-001"]'), 8000);
      check('S2b dashboard 状态条渲染', !!document.querySelector('[data-testid="evolution-tab-overview"]'));

      // S3 dashboard 内容（v3：全览=状态条 + 建议 + 计划/机会两栏 + 对话流；漏斗已退役）
      const ov = document.querySelector('[data-testid="evolution-tab-overview"]')?.textContent ?? '';
      check('S3a 愿景', ov.includes('成为最好用的工具'));
      check('S3b 上次结论', ov.includes('读了模块 A'));
      check('S3c 下次唤醒相对时间 3h 后', ov.includes('3h后') || ov.includes('3h 后'), ov.slice(0, 200));
      const list = document.querySelector('[data-testid="evolution-project-list"]')?.textContent ?? '';
      check('S3e 左栏含未开启分组（Gamma 未开启 / Beta 已停止，D62 分判）',
        list.includes('未开启') && list.includes('Beta') && list.includes('已停止 · 点开可重新开启') && list.includes('Gamma') && list.includes('未开启 · 点开可开启进化'),
        list);
      // D62：多状态并存——休眠主状态行 + 需要决定 5（合并 chip）+ 事项运行 2（呼吸 chip）
      check('S3e2 项目卡多状态并存：休眠 · 下次 / 需要决定 5 / 事项运行 2',
        (document.querySelector('[data-testid="evolution-project-sub-ws-1"]')?.textContent ?? '').includes('休眠')
          && (document.querySelector('[data-testid="evolution-project-need-ws-1"]')?.textContent ?? '').includes('需要决定 5')
          && (document.querySelector('[data-testid="evolution-project-issuerun-ws-1"]')?.textContent ?? '').includes('事项运行 2')
          && !document.querySelector('[data-testid="evolution-project-pending-ws-1"]'),
        {
          sub: document.querySelector('[data-testid="evolution-project-sub-ws-1"]')?.textContent,
          need: document.querySelector('[data-testid="evolution-project-need-ws-1"]')?.textContent,
          run: document.querySelector('[data-testid="evolution-project-issuerun-ws-1"]')?.textContent,
        });
      // 全览状态卡：事项运行 chip 与待你定夺/提案分列并存（D62：全览保留分列）
      check('S3e3 状态卡出「事项运行 2」chip（与待你定夺 2 分列）',
        (document.querySelector('[data-testid="evolution-status-issuerun"]')?.textContent ?? '').includes('事项运行 2')
          && (document.querySelector('[data-testid="evolution-status-pending"]')?.textContent ?? '').includes('2'),
        {
          run: document.querySelector('[data-testid="evolution-status-issuerun"]')?.textContent,
          pending: document.querySelector('[data-testid="evolution-status-pending"]')?.textContent,
        });
      check('S3d 状态条待你定夺计数=2', (document.querySelector('[data-testid="evolution-status-pending"]')?.textContent ?? '').includes('2'), document.querySelector('[data-testid="evolution-status-pending"]')?.textContent);
      // v4 四区（契约 §3）：需要你决定 / 正在推进 / 最近成果 / 助手对话
      check('S3f 四区分区：需要你决定 / 正在推进 / 最近成果', !!document.querySelector('[data-testid="evolution-zone-awaiting"]') && !!document.querySelector('[data-testid="evolution-zone-active"]') && !!document.querySelector('[data-testid="evolution-zone-done"]'));
      // v4 事项卡：分区归属 + priority 高标 + 四格流水线四态（done/current/todo/none）
      const zoneHas = (zone: string, id: string) => !!document.querySelector(`[data-testid="evolution-zone-${zone}"] [data-testid="evolution-issue-${id}"]`);
      check('S3i 分区归属：待决定含 D-001/S-001、在推进含 O-001/P-002、D-001 出「高」标',
        zoneHas('awaiting', 'D-001') && zoneHas('awaiting', 'S-001') && zoneHas('active', 'O-001') && zoneHas('active', 'P-002') && !!document.querySelector('[data-testid="evolution-issue-priority-D-001"]'),
        { a: document.querySelector('[data-testid="evolution-zone-awaiting"]')?.textContent?.slice(0, 80), b: document.querySelector('[data-testid="evolution-zone-active"]')?.textContent?.slice(0, 80) });
      const stepState = (id: string, k: string) => document.querySelector(`[data-testid="evolution-issue-step-${id}-${k}"]`)?.getAttribute('data-state');
      // 2026-12-24：待定夺的决策卡直接渲染在「需要你决定」区（选顶即定夺，不再只开在决策页签）
      check(
        'S3n 需要你决定区直接出决策卡（带选项）',
        !!document.querySelector('[data-testid="evolution-zone-awaiting"] [data-testid="evolution-decision-D-001"]') &&
          document.querySelectorAll('[data-testid="evolution-zone-awaiting"] [data-testid^="evolution-decision-option-"]').length > 0,
      );
      check('S3j 流水线四态 A：D-001 调研=done、方案=current、实施=todo（v5 按 stage 映射）', stepState('D-001', 'research') === 'done' && stepState('D-001', 'plan') === 'current' && stepState('D-001', 'implement') === 'todo', { r: stepState('D-001', 'research'), p: stepState('D-001', 'plan'), i: stepState('D-001', 'implement') });
      check('S3k 流水线四态 B：P-002 调研·方案=done、实施·验证=todo（方案就绪）', stepState('P-002', 'research') === 'done' && stepState('P-002', 'plan') === 'done' && stepState('P-002', 'implement') === 'todo' && stepState('P-002', 'verify') === 'todo', { r: stepState('P-002', 'research'), p: stepState('P-002', 'plan'), i: stepState('P-002', 'implement'), v: stepState('P-002', 'verify') });
      check('S3l 紧凑行：标题在行内、摘要/下一步不在行内（细节进抽屉）', (document.querySelector('[data-testid="evolution-issue-O-001"]')?.textContent ?? '').includes('热点查询加缓存') && !(document.querySelector('[data-testid="evolution-issue-O-001"]')?.textContent ?? '').includes('P99') && !!document.querySelector('[data-testid="evolution-issue-open-O-001"]'), issueText('evolution-issue-O-001').slice(0, 160));
      check('S3l2 行内优先级标：普通事项也显（中）', issueText('evolution-issue-priority-O-001').includes('中'), issueText('evolution-issue-priority-O-001'));
      check('S3m 最近成果默认折叠', !!document.querySelector('[data-testid="evolution-done-hint"]') && !document.querySelector('[data-testid="evolution-done-toggle"]')?.textContent?.includes('收起'));
      // v8 排版：三栏（左项目卡栏 / 中与助手对话 / 右项目状态+事项），正在推进与最近成果合并一张卡
      const rectOf = (sel: string) => document.querySelector(sel)?.getBoundingClientRect() ?? null;
      const rList = rectOf('[data-testid="evolution-project-list"]');
      const rChat = rectOf('[data-testid="evolution-chat-col"]');
      const rRight = rectOf('[data-testid="evolution-right-col"]');
      check(
        'S21a 三栏顺序：左项目栏 → 中对话 → 右事项',
        !!rList && !!rChat && !!rRight && rList.right <= rChat.left + 1 && rChat.right <= rRight.left + 1 && rChat.width > 0 && rRight.width > 0,
        { list: rList && [rList.left, rList.right], chat: rChat && [rChat.left, rChat.right], right: rRight && [rRight.left, rRight.right] },
      );
      check('S21b 左项目栏收窄（≤230px）', !!rList && rList.width <= 230, rList?.width);
      check('S21c 右栏默认宽 440（比占满剩余时小一半）', !!rRight && rRight.width <= 480 && rRight.width >= 380, rRight?.width);
      check(
        'S21d 右栏顶部是项目状态卡（下次运行/暂停）；状态卡在推进卡上方',
        !!document.querySelector('[data-testid="evolution-right-col"] [data-testid="evolution-status-bar"]') &&
          (rectOf('[data-testid="evolution-status-bar"]')?.top ?? 1e9) < (rectOf('[data-testid="evolution-zone-active"]')?.top ?? 0) &&
          (rectOf('[data-testid="evolution-status-bar"]')?.bottom ?? 1e9) <= (rectOf('[data-testid="evolution-zone-awaiting"]')?.top ?? 0),
        { status: rectOf('[data-testid="evolution-status-bar"]')?.top, awaiting: rectOf('[data-testid="evolution-zone-awaiting"]')?.top },
      );
      // S21f 分界条拖动调右栏宽（向右拖=变窄 60px，再拖回原宽）+ localStorage 持久化
      const dragSplit = (dx: number) => {
        const h = document.querySelector('[data-testid="split-handle"]') as HTMLElement | null;
        if (!h) return;
        const x0 = h.getBoundingClientRect().left + 2;
        h.dispatchEvent(new PointerEvent('pointerdown', { clientX: x0, pointerId: 1, bubbles: true, cancelable: true }));
        document.dispatchEvent(new PointerEvent('pointermove', { clientX: x0 + dx, pointerId: 1, bubbles: true }));
        document.dispatchEvent(new PointerEvent('pointerup', { clientX: x0 + dx, pointerId: 1, bubbles: true }));
      };
      const rightW = () => document.querySelector('[data-testid="evolution-right-col"]')?.getBoundingClientRect().width ?? 0;
      const w0 = rightW();
      dragSplit(60); // 向右拖 60px → 右栏变窄 60
      await waitFor(() => Math.abs(rightW() - (w0 - 60)) < 3, 4000);
      check('S21f 拖分界条调右栏宽（向右拖=变窄 60px）', Math.abs(rightW() - (w0 - 60)) < 3, { before: w0, after: rightW() });
      check('S21f2 宽度落盘 localStorage（bbc:split:evolution-right）', Number(localStorage.getItem('bbc:split:evolution-right')) === Math.round(w0 - 60), localStorage.getItem('bbc:split:evolution-right'));
      dragSplit(-60); // 拖回原宽
      await waitFor(() => Math.abs(rightW() - w0) < 3, 4000);
      check('S21f3 反向拖动拖回原宽', Math.abs(rightW() - w0) < 3, { w0, now: rightW() });
      const board = document.querySelector('[data-testid="evolution-work-board"]');
      check(
        'S21e 正在推进与最近成果合在一张卡（同卡两个区）',
        !!board && !!board.querySelector('[data-testid="evolution-zone-active"]') && !!board.querySelector('[data-testid="evolution-zone-done"]') && !!board.querySelector('[data-testid="evolution-issue-O-001"]'),
      );
      check('S3g 页签无「计划」（并入全览）', ![...document.querySelectorAll('.ant-tabs-tab')].some((t) => t.textContent?.trim() === '计划'));
      (document.querySelector('[data-testid="evolution-status-pending"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-tab-decisions"]') !== null, 4000);
      check('S3h 点「待你定夺」切到决策页签', !!document.querySelector('[data-testid="evolution-tab-decisions"]'));
      nav('/agent/evolution/ws-1?tab=overview');
      await waitFor(() => document.querySelector('[data-testid="evolution-status-bar"]') !== null, 4000);

      // S4 决策定夺：切到决策页签 → 选第 2 项 → 确认
      nav('/agent/evolution/ws-1?tab=decisions');
      await waitFor(() => document.querySelector('[data-testid="evolution-tab-decisions"]') !== null);
      // headless 下点击→渲染可能晚到：轮询重试直到选中（而非固定 sleep）
      // 2026-12-24：全览的「需要你决定」也渲染决策卡（同一张 D-001 有两份，antd Tabs
      // 默认不卸载已访问面板）→ 选区锁定在决策页签内查，否则会点到隐藏那一份
      const decTab = () => document.querySelector('[data-testid="evolution-tab-decisions"]');
      for (let i = 0; i < 10; i++) {
        (decTab()?.querySelector('[data-testid="evolution-decision-option-1"]') as HTMLElement | null)?.click();
        if (await waitFor(() => decTab()?.querySelector('[data-testid="evolution-decision-option-1"]')?.getAttribute('data-picked') === '1', 600)) break;
      }
      const buttons = [...document.querySelectorAll('[data-testid="evolution-tab-decisions"] button')] as HTMLButtonElement[];
      const confirm = buttons.find((b) => b.textContent?.includes('确认决定'));
      check("S4a 确认按钮可用", !!confirm && confirm.disabled === false, confirm?.disabled);
      resetCalls();
      confirm?.click();
      await waitFor(() => callsOf('evolution_decide').length >= 1);
      const d = callsOf('evolution_decide')[0];
      check('S4b decide 参数名=契约', d && d.args.workspaceId === 'ws-1' && d.args.decisionId === 'D-001' && d.args.action === 'resolve' && d.args.optionIndex === 1, d?.args);
      await waitFor(() => callsOf('evolution_list').length >= 1 && callsOf('evolution_get').length >= 1, 8000);
      // v2.2 起详情刷新走 500ms 节流：这里只断言「决策后列表立即重拉」；详情重拉由 S4d 的 DOM 变化证明
      check('S4c 决策后重拉列表（详情走节流）', callsOf('evolution_list').length >= 1, { list: callsOf('evolution_list').length, get: callsOf('evolution_get').length });
      // S4d 节流窗后详情重拉：D-001 卡显示已定夺（evolution_get 回 resolved）
      await waitFor(() => (document.querySelector('[data-testid="evolution-decision-D-001"]')?.textContent ?? '').includes('已定夺') || document.querySelector('[data-testid="evolution-decision-D-001"]') === null, 8000);
      const d1 = document.querySelector('[data-testid="evolution-decision-D-001"]')?.textContent ?? '(已从待定夺列表移除)';
      check('S4d 节流后详情重拉：D-001 不再是待定夺', !d1.includes('确认'), d1.slice(0, 80));
      decided = null;

      // S5 未开启项目：evolution_get 拒 → 开启引导卡
      resetCalls();
      useEvolutionStore.setState({ trace: [] });
      nav('/agent/evolution/ws-2');
      await waitFor(() => document.querySelector('[data-testid="evolution-enable-form"]') !== null);
      check('S5a 开启引导卡', !!document.querySelector('[data-testid="evolution-enable-form"]'));
      resetCalls();
      (document.querySelector('[data-testid="evolution-enable-submit"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_enable').length >= 1);
      const e = callsOf('evolution_enable')[0];
      check('S5b enable 嵌套 input 含 workspaceId', e && (e.args.input as Record<string, unknown>)?.workspaceId === 'ws-2' && typeof (e.args.input as Record<string, unknown>)?.tendency === 'number', e?.args);

      // S6 trace 事件 → 回到 ws-1 Agent 团队页签
      nav('/agent/evolution/ws-1?tab=agents');
      await waitFor(() => document.querySelector('[data-testid="evolution-trace-card"]') !== null);
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'tool.call', sessionId: 's1', callId: 'c1', tool: 'run_command', args: { cmd: 'ls' } });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'tool.result', sessionId: 's1', callId: 'c1', ok: true, summary: 'a.rs', durationMs: 12 });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'subagent.trace', sessionId: 's1', subId: 'agent-1', item: { kind: 'tool_call', call_id: 'c9', tool: 'read_file', args_masked: '{"path":"x"}' } });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'subagent.trace', sessionId: 's1', subId: 'agent-1', item: { kind: 'tool_result', call_id: 'c9', ok: true, summary: 'ok', duration_ms: 5 } });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'stream.delta', sessionId: 's1', delta: '先看', channel: 'text' });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-1', type: 'stream.delta', sessionId: 's1', delta: '目录', channel: 'text' });
      emit('evolution://event', { kind: 'trace', projectId: 'ws-2', type: 'stream.delta', sessionId: 's9', delta: '别的项目', channel: 'text' });
      await sleep(200);
      const tr = useEvolutionStore.getState().trace;
      check('S6a trace 条数=6（非当前项目丢弃）', tr.length === 6, tr.length);
      check('S6b tool_result 按 callId 回查工具名', tr[1].kind === 'tool_result' && tr[1].tool === 'run_command', tr[1]);
      check('S6c subagent.trace item.kind 识别', tr[2].kind === 'tool_call' && tr[2].tool === 'read_file' && (tr[2].argsMasked ?? '').includes('path'), tr[2]);
      const traceText = document.querySelector('[data-testid="evolution-trace-card"]')?.textContent ?? '';
      check('S6d 渲染 run_command + 合并文本「先看目录」', traceText.includes('run_command') && traceText.includes('先看目录'), traceText.slice(0, 200));
      // v2.2 §5.4 证据列：agent-1 的 read_file tool_call 参数 path 进证据（去重 ≤20）；点「证据 N」展开右侧列
      const tog = document.querySelector('[data-testid="evolution-agent-agent-1-toggle"]') as HTMLElement | null;
      check('S6e 子 agent 卡显「证据 1」（read_file path=x）', !!tog?.textContent?.includes('证据 1'), tog?.textContent);
      tog?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-agent-agent-1-evidence"]') !== null, 4000);
      check('S6f 展开出证据列且含 x', (document.querySelector('[data-testid="evolution-agent-agent-1-evidence"]')?.textContent ?? '').includes('x'));
      // v2.2 §5.3 状态条运行中进度：project 改 running + 当前轮 agents 含 agent-1 → 行「技术分析 · 第 1 步 · read_file」
      projectOverride = { status: 'running', activeRoundId: 'er-2' };
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, status: 'running', activeRoundId: 'er-2' } });
      nav('/agent/evolution/ws-1?tab=overview');
      await waitFor(() => document.querySelector('[data-testid="evolution-running-agent-agent-1"]') !== null, 6000);
      await sleep(700);
      const prog = document.querySelector('[data-testid="evolution-running-agent-agent-1"]')?.textContent ?? '';
      check('S6g 运行中进度行「技术分析 · 第 1 步 · read_file」', prog.includes('技术分析') && prog.includes('第 1 步') && prog.includes('read_file'), prog);
      projectOverride = null;
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: P_ENABLED });

      // S7 project_changed → 列表更新 + 角标（v2.2 角标=待决策+待定夺提案，两项都归零才消失；
      // D62 载荷补 issueStats——与真壳同形，不补会把旧 waiting 留在 store 里角标不掉）
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, attention: { pendingDecisions: 0, finalProposals: 0 }, issueStats: { processing: 0, judging: 0, waiting: 0 } } });
      await waitFor(() => document.querySelector('.ant-menu-horizontal .ant-badge-count') === null, 3000);
      check('S7 角标随 project_changed 归零消失', document.querySelector('.ant-menu-horizontal .ant-badge-count') === null);
      // S7b 只剩待定夺提案也算（用户未读 final 提案进角标）
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, attention: { pendingDecisions: 0, finalProposals: 1 }, issueStats: { processing: 0, judging: 0, waiting: 0 } } });
      await waitFor(() => document.querySelector('.ant-menu-horizontal .ant-badge-count') !== null, 3000);
      check('S7b 只有待定夺提案时角标=1', document.querySelector('.ant-menu-horizontal .ant-badge-count')?.textContent?.trim() === '1');

      // S9 v2 提案卡四段式：提案页签 → 打开 P-001 → 四字段标 + 内容 + 行内 •1/✓1 小标 + 方向征询内嵌
      nav('/agent/evolution/ws-1?tab=proposals');
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-row-P-001"]') !== null);
      const rowText = document.querySelector('[data-testid="evolution-proposal-row-P-001"]')?.textContent ?? '';
      check('S9a 列表行小标 •1（待消化补充）与 ✓1（评审通过）', rowText.includes('•1') && rowText.includes('✓1'), rowText);
      (document.querySelector('[data-testid="evolution-proposal-row-P-001"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-fourpart"]') !== null);
      const four = ['场景', '现状', '方案', '代价'].map((l) => document.querySelector(`[data-testid="evolution-proposal-section-${l}"]`)?.textContent ?? '');
      check('S9b 四段式卡渲染四个字段标', four.every((t) => t.length > 0), four);
      check('S9c 四段内容在场', four[0].includes('6 个项目') && four[2].includes('项目为一级') && four[3].includes('列表高度增加'), four);
      check('S9d 已有补充显「待消化」', (document.querySelector('[data-testid="evolution-proposal-comment"]')?.textContent ?? '').includes('待消化'));
      check('S9e 方向征询内嵌（pending 两选项）', !!document.querySelector('[data-testid="evolution-proposal-direction-option-0"]') && !!document.querySelector('[data-testid="evolution-proposal-direction-option-1"]'));
      // 技术细节折叠：展开后读 research 并渲染
      (document.querySelector('[data-testid="evolution-proposal-research"] > a') as HTMLElement | null)?.click();
      await waitFor(() => (document.querySelector('[data-testid="evolution-proposal-research"]')?.textContent ?? '').includes('62%'), 4000);
      check('S9f 技术细节展开读 research', (document.querySelector('[data-testid="evolution-proposal-research"]')?.textContent ?? '').includes('62%'));

      // S10 补充一句话 → evolution_comment 参数名=契约
      resetCalls();
      const ci = document.querySelector('[data-testid="evolution-proposal-comment-input"]') as HTMLInputElement | null;
      if (ci) {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(ci, '折叠态要显示待处理数');
        ci.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      const send = document.querySelector('[data-testid="evolution-proposal-comment-send"]') as HTMLButtonElement | null;
      check('S10a 填写后发送钮可用', !!send && send.disabled === false, send?.disabled);
      resetCalls();
      send?.click();
      await waitFor(() => callsOf('evolution_comment').length >= 1);
      const c = callsOf('evolution_comment')[0];
      check('S10b evolution_comment 参数=契约', c && c.args.workspaceId === 'ws-1' && c.args.proposalId === 'P-001' && c.args.text === '折叠态要显示待处理数', c?.args);
      await waitFor(() => document.querySelectorAll('[data-testid="evolution-proposal-comment"]').length >= 2, 4000);
      check('S10c 补充后列表就地刷新（2 条）', document.querySelectorAll('[data-testid="evolution-proposal-comment"]').length >= 2);

      // S11 「方向不对」→ 理由框：空理由被拦；填理由 → evolution_reject_proposal
      resetCalls();
      (document.querySelector('[data-testid="evolution-proposal-reject"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-reject-reason"]') !== null);
      check('S11a 点「方向不对」弹理由框', !!document.querySelector('[data-testid="evolution-proposal-reject-reason"]'));
      (document.querySelector('[data-testid="evolution-proposal-reject-ok"]') as HTMLElement | null)?.click();
      await sleep(150);
      const modalText = document.querySelector('.ant-modal')?.textContent ?? '';
      check('S11b 空理由被拦（不出 IPC、弹提示）', callsOf('evolution_reject_proposal').length === 0 && modalText.includes('请写一下理由'), { calls: callsOf('evolution_reject_proposal').length, modal: modalText.slice(0, 120) });
      const ta = document.querySelector('[data-testid="evolution-proposal-reject-reason"]') as HTMLTextAreaElement | null;
      if (ta) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(ta, '近期不做这块');
        ta.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      (document.querySelector('[data-testid="evolution-proposal-reject-ok"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_reject_proposal').length >= 1);
      const r = callsOf('evolution_reject_proposal')[0];
      check('S11c 填理由后 evolution_reject_proposal 参数=契约', r && r.args.workspaceId === 'ws-1' && r.args.proposalId === 'P-001' && r.args.reason === '近期不做这块', r?.args);
      await waitFor(() => (document.querySelector('[data-testid="evolution-proposal-row-P-001"]')?.textContent ?? '').includes('已拒绝'), 4000);
      check('S11d 拒绝后列表行状态=已拒绝', (document.querySelector('[data-testid="evolution-proposal-row-P-001"]')?.textContent ?? '').includes('已拒绝'));

      // S12 v2.2 设置页成本区 + 预算覆盖：近 7 天 3 轮（12345+678 token）；勾选自定义 → 改 3 → 保存传数字；取消勾选 → 保存传 null
      nav('/agent/evolution/ws-1?tab=settings');
      await waitFor(() => document.querySelector('[data-testid="evolution-cost-card"]') !== null);
      const costRounds = document.querySelector('[data-testid="evolution-cost-rounds"]')?.textContent?.trim();
      const costTokens = document.querySelector('[data-testid="evolution-cost-tokens"]')?.textContent ?? '';
      check('S12a 成本区近 7 天轮次=3', costRounds === '3', costRounds);
      check('S12b 成本区 token 入/出格式化（1.2 万 / 678）', costTokens.includes('1.2 万') && costTokens.includes('678'), costTokens);
      check('S12c 排队占比=13%（30s / 100s+100s+30s）', (document.querySelector('[data-testid="evolution-cost-queued"]')?.textContent ?? '').includes('13%'), document.querySelector('[data-testid="evolution-cost-queued"]')?.textContent);
      check('S12d 预算视图三值', (document.querySelector('[data-testid="evolution-budget-view"]')?.textContent ?? '').includes('每轮新机会 ≤ 2'));
      // S12m v5：执行模型池入口已收（项目助手与 worker 统一跟随全局模型）
      const settingsText = document.querySelector('[data-testid="evolution-settings-card"]')?.textContent ?? '';
      check(
        'S12m1 设置页不再出现「执行模型池」',
        !settingsText.includes('执行模型池') &&
          !document.querySelector('[data-testid="evolution-model-pool"]') &&
          !document.querySelector('[data-testid^="evolution-model-pool-"]'),
        settingsText.slice(0, 200),
      );
      check(
        'S12m2 设置页出现「跟随全局主模型」说明',
        (document.querySelector('[data-testid="evolution-global-model-note"]')?.textContent ?? '').includes('跟随全局主模型'),
        document.querySelector('[data-testid="evolution-global-model-note"]')?.textContent,
      );
      // 2026-12-31：模型从自由文本 Input 换成与对话/定时任务同源的下拉（默认 + 我的供应商）
      check(
        'S12m3 模型是下拉（不再是 p:<供应商>:<模型> 手填框）',
        !!document.querySelector('[data-testid="evolution-model-select"]') && !(document.querySelector('[data-testid="evolution-settings-card"] input[placeholder^="留空=默认模型"]')),
        document.querySelector('[data-testid="evolution-model-select"]')?.textContent,
      );
      const cb = document.querySelector('[data-testid="evolution-budget-override"] input[type="checkbox"]') as HTMLInputElement | null;
      cb?.click();
      await sleep(100);
      const num = document.querySelector('[data-testid="evolution-budget-override"] .ant-input-number-input') as HTMLInputElement | null;
      check('S12e 勾选后 InputNumber 可用', !!num && num.disabled === false, num?.disabled);
      if (num) {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(num, '3');
        num.dispatchEvent(new Event('input', { bubbles: true }));
        num.dispatchEvent(new Event('blur', { bubbles: true }));
      }
      await sleep(100);
      resetCalls();
      const saveBtn = ([...document.querySelectorAll('[data-testid="evolution-settings-card"] button')] as HTMLButtonElement[]).find((b) => (b.textContent ?? '').replace(/\s+/g, '').includes('保存'));
      check('S12e2 保存钮可用（oppsDirty）', !!saveBtn && saveBtn.disabled === false, { found: !!saveBtn, disabled: saveBtn?.disabled, num: num?.value, btns: [...document.querySelectorAll('[data-testid="evolution-settings-card"] button')].map((b) => b.textContent) });
      saveBtn?.click();
      await waitFor(() => callsOf('evolution_update_settings').length >= 1);
      const u = callsOf('evolution_update_settings')[0];
      check('S12f 保存传 maxNewOpportunitiesPerRound=3', (u?.args.input as Record<string, unknown>)?.maxNewOpportunitiesPerRound === 3, u?.args.input);
      check('S12f2 保存参数不再带 modelPool', u !== undefined && !('modelPool' in (u.args.input as Record<string, unknown>)), u?.args.input);
      // 取消勾选再保存 → null（夹具 evolution_get 已回 customized=true，取消后 dirty）
      await waitFor(() => !!document.querySelector('[data-testid="evolution-budget-override"] input[type="checkbox"]:checked'), 4000);
      // 等壳刷新回 customized=true（否则 baseline 还在旧值，取消勾选后不 dirty）
      await waitFor(() => useEvolutionStore.getState().current?.budget?.customized === true, 6000);
      // 第一次保存后 busy 仍为 true 期间 Checkbox 是 disabled（点击被吞）：等它解禁再点
      const cbSel = '[data-testid="evolution-budget-override"] input[type="checkbox"]';
      await waitFor(() => document.querySelector(cbSel)?.getAttribute('disabled') === null, 6000);
      const cb2 = document.querySelector(cbSel) as HTMLInputElement | null;
      resetCalls();
      cb2?.click();
      await waitFor(() => cb2?.checked === false, 3000);
      const saveBtn2 = ([...document.querySelectorAll('[data-testid="evolution-settings-card"] button')] as HTMLButtonElement[]).find((b) => (b.textContent ?? '').replace(/\s+/g, '').includes('保存'));
      check('S12e3 取消勾选后 checked=false', cb2?.checked === false, cb2?.checked);
      saveBtn2?.click();
      await waitFor(() => callsOf('evolution_update_settings').length >= 1, 4000);
      const u2 = callsOf('evolution_update_settings')[0];
      check('S12g 取消勾选保存传 null（恢复按倾向）', u2 !== undefined && (u2.args.input as Record<string, unknown>)?.maxNewOpportunitiesPerRound === null, u2?.args.input);

      // S12h v3 巡检间隔：默认 720 → 改 120（下限）→ 保存带 patrolEveryMinutes=120（其余未改不下发）
      await waitFor(() => (document.querySelector('[data-testid="evolution-patrol-interval"] .ant-input-number-input') as HTMLInputElement | null)?.disabled === false, 8000);
      const patrolInput = document.querySelector('[data-testid="evolution-patrol-interval"] .ant-input-number-input') as HTMLInputElement | null;
      check('S12h1 巡检间隔默认 720', patrolInput?.value === '720', patrolInput?.value);
      if (patrolInput) {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(patrolInput, '120');
        patrolInput.dispatchEvent(new Event('input', { bubbles: true }));
        patrolInput.dispatchEvent(new Event('blur', { bubbles: true }));
      }
      const findSave = () => ([...document.querySelectorAll('[data-testid="evolution-settings-card"] button')] as HTMLButtonElement[]).find((b) => (b.textContent ?? '').replace(/\s+/g, '').includes('保存'));
      await waitFor(() => findSave()?.disabled === false, 3000);
      resetCalls();
      findSave()?.click();
      await waitFor(() => callsOf('evolution_update_settings').length >= 1, 4000);
      const u3 = callsOf('evolution_update_settings')[0];
      check('S12h2 保存带 patrolEveryMinutes=120', (u3?.args.input as Record<string, unknown>)?.patrolEveryMinutes === 120, u3?.args.input);

      // S13 v3 dashboard（契约 §4）：状态条 / 机会卡抽屉 / 对话流 / 输入
      nav('/agent/evolution/ws-1?tab=overview');
      await waitFor(() => document.querySelector('[data-testid="evolution-status-bar"]') !== null, 4000);
      await waitFor(() => (document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '').includes('下次'), 6000);
      const line = document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '';
      check('S13a 休眠状态条「下次 3h 后 · 原因」', line.includes('下次') && (line.includes('3h后') || line.includes('3h 后')) && line.includes('等测试跑完'), line);
      check('S13a2 上次结论行', (document.querySelector('[data-testid="evolution-status-last"]')?.textContent ?? '').includes('读了模块 A'));
      // 对话流 history 拉取由 S13e2（DOM 渲染出 history 文本）证明，不单独断言调用时序
      const barText = document.querySelector('[data-testid="evolution-status-bar"]')?.textContent ?? '';
      check('S13a3 状态条右侧「立即唤醒」「暂停」', barText.includes('立即唤醒') && barText.includes('暂停'), barText.slice(-80));
      const issueCard = document.querySelector('[data-testid="evolution-issue-O-001"]')?.textContent ?? '';
      check('S13b 事项行：标题 + 详情入口（点开抽屉），行内不摆 problem 正文', issueCard.includes('热点查询加缓存') && !issueCard.includes('热点查询每次都打到数据库') && !!document.querySelector('[data-testid="evolution-issue-open-O-001"]'), issueCard.slice(0, 160));

      // S16 v5（契约 §2/§5/§9）：三维状态 / nextStep / 最近进展 / 指令钮 / 详情抽屉
      await waitFor(() => !!document.querySelector('[data-testid="evolution-issue-run-I-002"]'), 8000);
      check(
        'S16a 三维状态 A：O-001「调查中」+ 实时态「处理中」（运行态不再当状态标签）',
        issueText('evolution-issue-stage-O-001').includes('调查中') && issueText('evolution-issue-live-O-001').includes('处理中') && !document.querySelector('[data-testid="evolution-issue-run-O-001"]') && !document.querySelector('[data-testid="evolution-issue-outcome-O-001"]'),
        { stage: issueText('evolution-issue-stage-O-001'), live: issueText('evolution-issue-live-O-001') },
      );
      const stateI2 = issueText('evolution-issue-state-I-002');
      check('S16b 三维状态 B：I-002「实施中 · 已暂停 · 部分完成」', stateI2.includes('实施中') && stateI2.includes('已暂停') && stateI2.includes('部分完成'), stateI2);
      check('S16c 列表行不摆 nextStep/现状（细节在抽屉里），行内留进度流水线', !issueText('evolution-issue-O-001').includes('技术分析调查中') && !issueText('evolution-issue-O-001').includes('P99') && !!document.querySelector('[data-testid="evolution-issue-pipeline-O-001"]'), issueText('evolution-issue-O-001').slice(0, 160));
      check('S16d 列表行不拉最近进展（project_worker_recent 只在抽屉）', document.querySelectorAll('[data-testid^="evolution-issue-progress-O-001-"]').length === 0, document.querySelectorAll('[data-testid^="evolution-issue-progress-O-001-"]').length);
      // v8：指令钮在详情抽屉底部（列表行只留优先级/状态/进度）；先验已暂停事项 I-002 的「恢复」
      await openIssueDetail('I-002');
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-resume-I-002"]') !== null, 6000);
      check(
        'S16e 抽屉动作条按状态出钮：已暂停=恢复（无暂停）',
        !!document.querySelector('[data-testid="evolution-issue-resume-I-002"]') && !document.querySelector('[data-testid="evolution-issue-pause-I-002"]'),
      );
      (document.querySelector('.ant-drawer-close') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') === null, SLOW_MS);
      // 运行中事项 O-001：暂停 / 停止任务 / 补充要求
      await openIssueDetail('O-001');
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-pause-O-001"]') !== null, 6000);
      check(
        'S16e2 抽屉动作条：运行中=暂停/停止任务/补充要求',
        !!document.querySelector('[data-testid="evolution-issue-pause-O-001"]') &&
          !!document.querySelector('[data-testid="evolution-issue-stop-O-001"]') &&
          !!document.querySelector('[data-testid="evolution-issue-adjust-O-001"]'),
      );
      resetCalls();
      (document.querySelector('[data-testid="evolution-issue-pause-O-001"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('project_issue_pause').length >= 1, 5000);
      const pa = callsOf('project_issue_pause')[0];
      check('S16f 暂停 → project_issue_pause(ws-1, O-001)', pa?.args.workspaceId === 'ws-1' && pa?.args.issueId === 'O-001', pa?.args);
      resetCalls();
      await waitFor(() => (document.querySelector('[data-testid="evolution-issue-stop-O-001"]') as HTMLButtonElement | null)?.disabled === false, 6000);
      (document.querySelector('[data-testid="evolution-issue-stop-O-001"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('project_task_stop').length >= 1, 5000);
      const sp = callsOf('project_task_stop')[0];
      check('S16g 停止任务 → project_task_stop(ws-1, T-001-1)', sp?.args.workspaceId === 'ws-1' && sp?.args.taskId === 'T-001-1', sp?.args);
      // 补充要求：弹输入 → project_task_adjust
      resetCalls();
      await waitFor(() => (document.querySelector('[data-testid="evolution-issue-adjust-O-001"]') as HTMLButtonElement | null)?.disabled === false, 6000);
      (document.querySelector('[data-testid="evolution-issue-adjust-O-001"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-adjust-input"]') !== null, 5000);
      check('S16h 补充要求弹输入框', !!document.querySelector('[data-testid="evolution-issue-adjust-input"]'));
      const adj = document.querySelector('[data-testid="evolution-issue-adjust-input"]') as HTMLTextAreaElement | null;
      if (adj) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(adj, '先只改恢复链路，别动正常流程');
        adj.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      resetCalls();
      (document.querySelector('[data-testid="evolution-issue-adjust-ok"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('project_task_adjust').length >= 1, 5000);
      const ad = callsOf('project_task_adjust')[0];
      check(
        'S16i 补充要求 → project_task_adjust(ws-1, T-001-1, 文本)',
        ad?.args.workspaceId === 'ws-1' && ad?.args.taskId === 'T-001-1' && ad?.args.text === '先只改恢复链路，别动正常流程',
        ad?.args,
      );
      // 事项详情抽屉（当前状态 / 用户要求 / 解决计划 / 执行进展）
      await openIssueDetail('O-001');
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer-state-line"]') !== null, 5000);
      check(
        'S16j 详情「当前状态」三维 + nextStep',
        issueText('evolution-issue-drawer-state-line').includes('调查中') && issueText('evolution-issue-drawer-state-line').includes('处理中') && issueText('evolution-issue-drawer-next').includes('技术分析调查中'),
        { state: issueText('evolution-issue-drawer-state-line'), next: issueText('evolution-issue-drawer-next') },
      );
      check(
        'S16k 用户要求列表带已消化标记',
        issueText('evolution-issue-requirement-0').includes('只在重新打开历史会话时出现') && issueText('evolution-issue-requirement-0-flag').includes('待消化') && issueText('evolution-issue-requirement-1-flag').includes('已消化'),
        { req: issueText('evolution-issue-requirement-0'), f0: issueText('evolution-issue-requirement-0-flag'), f1: issueText('evolution-issue-requirement-1-flag') },
      );
      const planStatus = (sid: string) => document.querySelector(`[data-testid="evolution-issue-plan-step-${sid}"]`)?.getAttribute('data-status');
      check('S16l 解决计划勾选态（s1 done / s2 doing / s3 todo）', planStatus('s1') === 'done' && planStatus('s2') === 'doing' && planStatus('s3') === 'todo', { a: planStatus('s1'), b: planStatus('s2'), c: planStatus('s3') });
      await waitFor(() => document.querySelectorAll('[data-testid^="evolution-issue-progress-line-"]').length >= 5, 8000);
      const drawerLines = document.querySelectorAll('[data-testid^="evolution-issue-progress-line-"]');
      check('S16m 执行进展最近 5 条', drawerLines.length === 5 && (drawerLines[0]?.textContent ?? '').includes('已确认历史数据'), { n: drawerLines.length, first: drawerLines[0]?.textContent });
      const recentBefore = callsOf('project_worker_recent').length;
      (document.querySelector('[data-testid="evolution-issue-progress-refresh"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('project_worker_recent').length > recentBefore, 5000);
      check('S16n 刷新钮重拉进展', callsOf('project_worker_recent').length > recentBefore, { before: recentBefore, after: callsOf('project_worker_recent').length });
      // S16p 阶段流转 stepper：O-001 在「调查」步（接收=done、调查=current、完成=todo）
      check(
        'S16p 阶段流转 stepper：接收=done、调查=current',
        document.querySelector('[data-testid="evolution-issue-phase-receive"]')?.getAttribute('data-state') === 'done' &&
          document.querySelector('[data-testid="evolution-issue-phase-investigate"]')?.getAttribute('data-state') === 'current' &&
          document.querySelector('[data-testid="evolution-issue-phase-done"]')?.getAttribute('data-state') === 'todo',
        document.querySelector('[data-testid="evolution-issue-phases"]')?.textContent,
      );
      // S16q 事件流转时间线：5 条、升序、带中文标签
      await waitFor(() => document.querySelectorAll('[data-testid^="evolution-issue-timeline-item-"]').length >= 5, 8000);
      const tlItems = [...document.querySelectorAll('[data-testid^="evolution-issue-timeline-item-"]')];
      check(
        'S16q 事件流转时间线：5 条升序 + 中文标签',
        tlItems.length === 5 &&
          tlItems[0]?.getAttribute('data-kind') === 'issue.created' &&
          tlItems[4]?.getAttribute('data-kind') === 'issue.updated' &&
          (tlItems[0]?.textContent ?? '').includes('创建') &&
          (tlItems[4]?.textContent ?? '').includes('阶段：已接收 → 调查中'),
        tlItems.map((e) => e.getAttribute('data-kind')),
      );
      // S16r 改优先级（高/中/低 三段）→ project_issue_priority(ws-1, O-001, high)
      resetCalls();
      const prioBox = document.querySelector('[data-testid="evolution-issue-priority-pick-O-001"]');
      const prioInput = prioBox?.querySelectorAll('.ant-segmented-item-input')[0] as HTMLInputElement | undefined;
      (prioBox?.querySelectorAll('.ant-segmented-item')[0] as HTMLElement | undefined)?.click();
      await waitFor(() => callsOf('project_issue_priority').length >= 1, 3000);
      if (callsOf('project_issue_priority').length === 0) prioInput?.click(); // 兜底：直接点 input
      await waitFor(() => callsOf('project_issue_priority').length >= 1, 5000);
      const prioCall = callsOf('project_issue_priority')[0];
      check(
        'S16r 改优先级 → project_issue_priority(ws-1, O-001, high)',
        prioCall?.args.workspaceId === 'ws-1' && prioCall?.args.issueId === 'O-001' && prioCall?.args.priority === 'high',
        {
          found: !!prioBox, n: prioBox?.querySelectorAll('.ant-segmented-item-input').length,
          disabled: prioBox?.querySelector('.ant-segmented-disabled') !== null,
          inputDisabled: prioInput?.disabled, call: prioCall?.args,
          text: prioBox?.textContent,
        },
      );
      // S16s 补充要求弹框 → project_issue_requirement
      resetCalls();
      await waitFor(
        () => (document.querySelector('[data-testid="evolution-issue-requirement-O-001"]') as HTMLButtonElement | null)?.disabled === false,
        6000,
      );
      (document.querySelector('[data-testid="evolution-issue-requirement-O-001"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-req-input"]') !== null, 5000);
      check('S16s 补充要求弹输入框', !!document.querySelector('[data-testid="evolution-issue-req-input"]'));
      const reqBox = document.querySelector('[data-testid="evolution-issue-req-input"]') as HTMLTextAreaElement | null;
      if (reqBox) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(reqBox, '超时时间改成可配置默认 5 秒');
        reqBox.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      resetCalls();
      (document.querySelector('[data-testid="evolution-issue-req-ok"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('project_issue_requirement').length >= 1, 5000);
      const reqCall = callsOf('project_issue_requirement')[0];
      check(
        'S16t 补充要求 → project_issue_requirement(ws-1, O-001, 文本)',
        reqCall?.args.workspaceId === 'ws-1' && reqCall?.args.issueId === 'O-001' && reqCall?.args.text === '超时时间改成可配置默认 5 秒',
        reqCall?.args,
      );
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-req-input"]') === null, 5000);
      // 下钻：事项 → 机会抽屉（v4 对象继续可挂）
      (document.querySelector('[data-testid="evolution-issue-link-opportunity"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-problem"]') !== null, 12000);
      check('S16o 事项 → 机会抽屉下钻', !!document.querySelector('[data-testid="evolution-opp-problem"]'));
      const prob = document.querySelector('[data-testid="evolution-opp-problem"]')?.textContent ?? '';
      const evid = document.querySelectorAll('[data-testid="evolution-opp-evidence"] li');
      check('S13c 抽屉：问题 / 证据逐条 / 风险', prob.includes('P99') && evid.length === 2 && (evid[1]?.textContent ?? '').includes('QPS') && (document.querySelector('[data-testid="evolution-opp-risks"]')?.textContent ?? '').includes('旧数据'), { prob: prob.slice(0, 80), n: evid.length });
      await waitFor(() => document.querySelectorAll('[data-testid="evolution-opp-evidence"] [data-testid="tool-param-path"]').length >= 1, 4000);
      const chip = document.querySelector('[data-testid="evolution-opp-evidence"] [data-testid="tool-param-path"]');
      check('S13c2 证据 path:line 渲染成可点芯片', !!chip?.textContent?.includes('src/cache/Cache.java:42') && document.querySelectorAll('[data-testid="evolution-opp-evidence"] [data-testid="tool-param-path"]').length === 2, chip?.textContent);
      await waitFor(() => (document.querySelector('[data-testid="evolution-opp-research"]')?.textContent ?? '').includes('62%'), 4000);
      check('S13c3 研究笔记（research）', (document.querySelector('[data-testid="evolution-opp-research"]')?.textContent ?? '').includes('62%'));
      resetCalls();
      (document.querySelector('[data-testid="evolution-opp-do-now"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_chat').length >= 1, SLOW_MS);
      const chat1 = callsOf('evolution_chat')[0];
      check('S13d 「现在就做」=chat「先做 O-001」', chat1?.args.workspaceId === 'ws-1' && chat1?.args.text === '先做 O-001', chat1?.args);
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-problem"]') === null, SLOW_MS);
      check('S13d2 发送后抽屉关闭', !document.querySelector('[data-testid="evolution-opp-problem"]'));
      // 补充：弹输入 → chat「补充 O-xxx：…」
      await openOpportunityOf('O-001');
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-supplement"]') !== null, SLOW_MS);
      (document.querySelector('[data-testid="evolution-opp-supplement"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-supplement-input"]') !== null);
      const sup = document.querySelector('[data-testid="evolution-opp-supplement-input"]') as HTMLTextAreaElement | null;
      if (sup) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(sup, '失效要走写路径触发');
        sup.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      resetCalls();
      (document.querySelector('[data-testid="evolution-opp-supplement-ok"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_chat').length >= 1, SLOW_MS);
      const chat2 = callsOf('evolution_chat')[0];
      check('S13d3 「补充」=chat「补充 O-001：…」', chat2?.args.text === '补充 O-001：失效要走写路径触发', chat2?.args);
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-problem"]') === null, SLOW_MS);
      // S19 「全部事项」页签（M5）：事项全量一屏看完 + 筛选 + 行尾指令钮
      await waitFor(() => document.querySelector('[data-testid="evolution-tab-overview"]') !== null, SLOW_MS);
      const tabTexts = () => [...document.querySelectorAll('.ant-tabs-tab')].map((t) => (t.textContent ?? '').trim());
      const tabOf = (name: string) => [...document.querySelectorAll('.ant-tabs-tab')].find((t) => (t.textContent ?? '').trim() === name) as HTMLElement | undefined;
      check(
        'S19a 页签「全部事项」紧跟在全览之后',
        tabTexts().includes('全部事项') && tabTexts().indexOf('全部事项') === tabTexts().indexOf('全览') + 1,
        tabTexts(),
      );
      tabOf('全部事项')?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-tab-issues"]') !== null, SLOW_MS);
      await waitFor(() => document.querySelectorAll('[data-testid^="evolution-all-row-"]').length >= 5, SLOW_MS);
      const rowIds = () => [...document.querySelectorAll('[data-testid^="evolution-all-row-"]')].map((e) => e.getAttribute('data-issue-id'));
      check(
        'S19b 切到「全部事项」：全量 5 项（含已暂停 I-002 与终态 P-000，不再按区分区折叠）',
        !!document.querySelector('[data-testid="evolution-tab-issues"]') && ['D-001', 'O-001', 'P-002', 'I-002', 'P-000'].every((id) => rowIds().includes(id)),
        rowIds(),
      );
      check('S19c 排序：高优先级在前、低优先级沉底', rowIds()[0] === 'D-001' && rowIds()[rowIds().length - 1] === 'P-000', rowIds());
      // 阶段筛选（Segmented 内部是 radio input）
      const segItem = (host: string, idx: number) =>
        document.querySelector(`[data-testid="${host}"]`)?.querySelectorAll('.ant-segmented-item-input')[idx] as HTMLElement | undefined;
      segItem('evolution-all-filter-stage', 2)?.click(); // 等你决定
      const zonesOf = () => [...document.querySelectorAll('[data-testid^="evolution-all-row-"]')].map((e) => e.getAttribute('data-zone'));
      await waitFor(() => zonesOf().length > 0 && zonesOf().every((z) => z === 'awaiting'), 5000);
      check(
        'S19d 阶段筛选「等你决定」只剩等待定的行（D-001/S-001），进行中与终态被滤掉',
        rowIds().length > 0 && zonesOf().every((z) => z === 'awaiting') && !rowIds().includes('O-001') && !rowIds().includes('P-000'),
        { ids: rowIds(), zones: zonesOf() },
      );
      segItem('evolution-all-filter-stage', 4)?.click(); // 已取消
      await waitFor(() => rowIds().length === 0, 5000);
      check(
        'S19e 阶段筛选「已取消」无事项时给「没有匹配的事项」空态',
        !!document.querySelector('[data-testid="evolution-all-empty"]') && (document.querySelector('[data-testid="evolution-all-empty"]')?.textContent ?? '').includes('没有匹配的事项'),
        document.querySelector('[data-testid="evolution-all-empty"]')?.textContent,
      );
      segItem('evolution-all-filter-stage', 0)?.click(); // 全部
      await waitFor(() => rowIds().length === 5, 5000);
      // 优先级筛选
      segItem('evolution-all-filter-priority', 1)?.click(); // 高
      await waitFor(() => rowIds().length === 1, 5000);
      check('S19f 优先级筛选「高」只剩 D-001', rowIds().length === 1 && rowIds()[0] === 'D-001', rowIds());
      segItem('evolution-all-filter-priority', 0)?.click();
      await waitFor(() => rowIds().length === 5, 5000);
      // 关键词：命中 title、不命中给空态
      const kwInput = document.querySelector('[data-testid="evolution-all-search"]') as HTMLInputElement | null;
      const setKw = (v: string) => {
        if (!kwInput) return;
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(kwInput, v);
        kwInput.dispatchEvent(new Event('input', { bubbles: true }));
      };
      setKw('滚动');
      await waitFor(() => rowIds().length === 1, 5000);
      check('S19g 关键词搜「滚动」命中 I-002', rowIds().length === 1 && rowIds()[0] === 'I-002', rowIds());
      setKw('这条不存在的关键词');
      await waitFor(() => rowIds().length === 0, 5000);
      check(
        'S19h 关键词搜不到时不出任何行',
        rowIds().length === 0 && !!document.querySelector('[data-testid="evolution-all-empty"]'),
        { rows: rowIds().length, empty: document.querySelector('[data-testid="evolution-all-empty"]')?.textContent },
      );
      setKw('');
      await waitFor(() => rowIds().length === 5, 5000);
      // 只看在干的（处理中/评估中）
      (document.querySelector('[data-testid="evolution-all-running-toggle"]') as HTMLElement | null)?.click();
      await waitFor(() => rowIds().length === 2, 5000);
      check('S19i 「只看在干的」只剩 O-001（处理中）与 I-002（评估中）', rowIds().length === 2 && rowIds().includes('O-001') && rowIds().includes('I-002'), rowIds());
      (document.querySelector('[data-testid="evolution-all-running-toggle"]') as HTMLElement | null)?.click();
      await waitFor(() => rowIds().length === 5, 5000);
      // 行尾指令钮按状态出
      check(
        'S19j 行尾钮按状态：进行中出暂停/关闭、已暂停出恢复、终态无钮',
        !!document.querySelector('[data-testid="evolution-all-pause-O-001"]') &&
          !!document.querySelector('[data-testid="evolution-all-close-D-001"]') &&
          !!document.querySelector('[data-testid="evolution-all-resume-I-002"]') &&
          !document.querySelector('[data-testid="evolution-all-pause-I-002"]') &&
          !document.querySelector('[data-testid="evolution-all-pause-P-000"]') &&
          !document.querySelector('[data-testid="evolution-all-close-P-000"]'),
        [...document.querySelectorAll('[data-testid^="evolution-all-row-P-000"] button')].map((b) => b.textContent),
      );
      // 行可点 → 事项详情抽屉
      (document.querySelector('[data-testid="evolution-all-open-D-001"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') !== null, SLOW_MS);
      check('S19k 行可点开事项详情抽屉，且显三维状态', !!document.querySelector('[data-testid="evolution-issue-drawer"]') && issueText('evolution-issue-drawer-state-line').includes('等你决定'));
      (document.querySelector('.ant-drawer-close') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') === null, SLOW_MS);
      // 空态：project_issues 返回空
      projectIssuesEmpty = true;
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => !!document.querySelector('[data-testid="evolution-all-empty"]'), SLOW_MS);
      check(
        'S19l 还没有事项时给「在下面直接告诉助手要做什么」空态',
        (document.querySelector('[data-testid="evolution-all-empty"]')?.textContent ?? '').includes('还没有事项——在下面直接告诉助手要做什么'),
        document.querySelector('[data-testid="evolution-all-empty"]')?.textContent,
      );
      projectIssuesEmpty = false;
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => rowIds().length === 5, SLOW_MS);
      // 切回全览：两页用的是同一份事项（全览事项卡同样在）
      tabOf('全览')?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-open-O-001"]') !== null, SLOW_MS);
      check('S19m 切回全览仍渲染同一份事项（事项卡在）', !!document.querySelector('[data-testid="evolution-issue-open-O-001"]'));

      // 不要这个：空理由被拦 → 填理由 → evolution_reject_opportunity → 事项进「已结束」
      await openIssueDetail('O-001');
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-link-opportunity"]') !== null, 4000);
      (document.querySelector('[data-testid="evolution-issue-link-opportunity"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-reject"]') !== null, SLOW_MS);
      (document.querySelector('[data-testid="evolution-opp-reject"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-opp-reject-reason"]') !== null);
      resetCalls();
      (document.querySelector('[data-testid="evolution-opp-reject-ok"]') as HTMLElement | null)?.click();
      const rejectModal = () => document.querySelector('[data-testid="evolution-opp-reject-ok"]')?.closest('.ant-modal')?.textContent ?? '';
      await waitFor(() => rejectModal().includes('请写一下理由'), SLOW_MS);
      check('S13d4 「不要这个」空理由被拦', callsOf('evolution_reject_opportunity').length === 0 && rejectModal().includes('请写一下理由'), { calls: callsOf('evolution_reject_opportunity').length, modal: rejectModal().slice(0, 100) });
      const rr = document.querySelector('[data-testid="evolution-opp-reject-reason"]') as HTMLTextAreaElement | null;
      if (rr) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(rr, '缓存层已由中间件提供');
        rr.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      (document.querySelector('[data-testid="evolution-opp-reject-ok"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_reject_opportunity').length >= 1, SLOW_MS);
      const ro = callsOf('evolution_reject_opportunity')[0];
      check('S13d5 evolution_reject_opportunity 参数=契约', ro?.args.workspaceId === 'ws-1' && ro?.args.opportunityId === 'O-001' && ro?.args.reason === '缓存层已由中间件提供', ro?.args);
      await waitFor(() => (document.querySelector('[data-testid="evolution-zone-done"]')?.textContent ?? '').includes('已结束 1'), SLOW_MS);
      check('S13d6 否决后机会事项移出「正在推进」、计入已结束', !document.querySelector('[data-testid="evolution-issue-O-001"]') && (document.querySelector('[data-testid="evolution-zone-done"]')?.textContent ?? '').includes('已结束 1'), document.querySelector('[data-testid="evolution-zone-done"]')?.textContent);
      // 对话流：直播（history 拉取已在 S13a0 断言）
      await waitFor(() => (document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '').includes('已派调查 agent'), 4000);
      const body = document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '';
      check('S13e2 对话流渲染 history（用户行 + 助手行）', body.includes('先看 O-001') && body.includes('已派调查 agent') && body.includes('缓存层'), body.slice(0, 200));
      ensureAgentEventSubscribed();
      emit('agent://event', { type: 'stream.delta', session_id: 's-res', seq: 1, delta: '缓存命中率', channel: 'text' });
      emit('agent://event', { type: 'stream.delta', session_id: 's-res', seq: 2, delta: ' 62%', channel: 'text' });
      emit('agent://event', { type: 'stream.done', session_id: 's-res', finish_reason: 'stop', usage: { in: 10, out: 5 } });
      await waitFor(() => (document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '').includes('缓存命中率 62%'), 4000);
      check('S13e3 直播 stream.delta 落进对话流', (document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '').includes('缓存命中率 62%'));
      const chatTa = document.querySelector('[data-testid="evolution-chat-input"] textarea') as HTMLTextAreaElement | null;
      if (chatTa) {
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(chatTa, '先看测试结果再定');
        chatTa.dispatchEvent(new Event('input', { bubbles: true }));
      }
      await sleep(100);
      const sendBtn = document.querySelector('[data-testid="evolution-chat-input"] [data-testid="agent-composer-send"]') as HTMLButtonElement | null;
      check('S13e4 输入后发送钮可用（工作台 Composer）', !!sendBtn && sendBtn.disabled === false, sendBtn?.disabled);
      resetCalls();
      sendBtn?.click();
      await waitFor(() => callsOf('evolution_chat').length >= 1, 4000);
      const chat3 = callsOf('evolution_chat')[0];
      check('S13e5 输入框 → evolution_chat(ws-1, text)', chat3?.args.workspaceId === 'ws-1' && chat3?.args.text === '先看测试结果再定', chat3?.args);
      await waitFor(() => (document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '').includes('先看测试结果再定'), 4000);
      check('S13e6 发出后用户消息立刻上进（乐观上屏）', (document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '').includes('先看测试结果再定'));
      check('S13e7 旧模板包裹已剥掉（历史只显示用户原文）', !(document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '').includes('用户对项目负责人说'));
      // 状态条：运行中「负责人 · 第 N 步 · 工具」（trace 主负责人 c1 run_command）；等你定夺「D-001」
      projectOverride = { status: 'running', activeRoundId: 'er-2' };
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, status: 'running', activeRoundId: 'er-2' } });
      await waitFor(() => (document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '').includes('负责人'), 6000);
      const rl = document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '';
      check('S13f 运行中「负责人 · 第 1 步 · run_command」', rl.includes('负责人') && rl.includes('第 1 步') && rl.includes('run_command'), rl);
      projectOverride = { status: 'waiting_event' };
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, status: 'waiting_event' } });
      await waitFor(() => (document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '').includes('等你定夺'), 6000);
      const wl = document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '';
      check('S13g 等你定夺「D-001」', wl.includes('等你定夺') && wl.includes('D-001'), wl);
      projectOverride = null;
      emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: P_ENABLED });
      await waitFor(() => (document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '').includes('下次'), 6000);

      // S14 v3 采纳并实施（v8：动作钮在事项详情抽屉底部，列表行只留优先级/状态/进度）→ evolution_implement
      await openIssueDetail('P-002');
      await waitFor(() => document.querySelector('[data-testid="evolution-implement-P-002"]') !== null, 6000);
      check('S14a 待定夺提案对应事项：抽屉底部出「采纳并实施」（shaping 的不出）', !!document.querySelector('[data-testid="evolution-implement-P-002"]') && !document.querySelector('[data-testid="evolution-implement-P-001"]'));
      resetCalls();
      (document.querySelector('[data-testid="evolution-implement-P-002"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_implement').length >= 1, 4000);
      const im = callsOf('evolution_implement')[0];
      check('S14b evolution_implement 参数=契约', im?.args.workspaceId === 'ws-1' && im?.args.proposalId === 'P-002', im?.args);
      (document.querySelector('.ant-drawer-close') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') === null, SLOW_MS);
      // v4：实施完成后事项转 done，落进默认折叠的「最近成果」——展开后再看实施信息
      await waitFor(() => document.querySelector('[data-testid="evolution-done-toggle"]') !== null, 6000);
      (document.querySelector('[data-testid="evolution-done-toggle"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-implement-info"]') !== null, 6000);
      const ii = document.querySelector('[data-testid="evolution-implement-info"]')?.textContent ?? '';
      check('S14c implemented 态：分支名 + 测试数 +「已实施 · 合入由你定」', ii.includes('evo/P-002-1734') && ii.includes('12/13') && ii.includes('已实施 · 合入由你定'), ii);
      check('S14d 实施后不再出「采纳并实施」钮', !document.querySelector('[data-testid="evolution-implement-P-002"]'));
      nav('/agent/evolution/ws-1?tab=proposals&proposal=P-002');
      await waitFor(() => document.querySelector('[data-testid="evolution-proposal-fourpart"]') !== null, 4000);
      check('S14e 提案抽屉：implemented 显实施信息、无「采纳并实施」钮', !!document.querySelector('[data-testid="evolution-implement-info"]') && !document.querySelector('[data-testid="evolution-proposal-implement"]'));

      // S15 v3 巡检建议条：采纳 / 忽略（evolution_suggest_decide）
      nav('/agent/evolution/ws-1?tab=overview');
      await waitFor(() => document.querySelector('[data-testid="evolution-suggest-bar"]') !== null, 4000);
      const sb = document.querySelector('[data-testid="evolution-suggest-bar"]')?.textContent ?? '';
      check('S15a 「巡检建议 2 条」（只计待处理）', sb.includes('巡检建议') && sb.includes('2 条'), sb);
      (document.querySelector('[data-testid="evolution-suggest-toggle"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-suggest-list"]') !== null, 4000);
      check('S15a2 展开列 title/why；已采纳行无操作钮', (document.querySelector('[data-testid="evolution-suggest-S-002"]')?.textContent ?? '').includes('已采纳为机会') && !document.querySelector('[data-testid="evolution-suggest-adopt-S-002"]') && !!document.querySelector('[data-testid="evolution-suggest-adopt-S-001"]'));
      resetCalls();
      (document.querySelector('[data-testid="evolution-suggest-adopt-S-001"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_suggest_decide').length >= 1, 4000);
      const sd = callsOf('evolution_suggest_decide')[0];
      check('S15b 采纳 → evolution_suggest_decide(ws-1, S-001, adopt)', sd?.args.workspaceId === 'ws-1' && sd?.args.id === 'S-001' && sd?.args.action === 'adopt', sd?.args);
      await waitFor(() => (document.querySelector('[data-testid="evolution-suggest-S-001"]')?.textContent ?? '').includes('已采纳为机会'), 4000);
      check('S15b2 行就地变「已采纳为机会」、条头变 1 条', (document.querySelector('[data-testid="evolution-suggest-bar"]')?.textContent ?? '').includes('1 条'));
      resetCalls();
      await waitFor(() => (document.querySelector('[data-testid="evolution-suggest-ignore-S-003"]') as HTMLButtonElement | null)?.disabled === false, 6000);
      (document.querySelector('[data-testid="evolution-suggest-ignore-S-003"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('evolution_suggest_decide').length >= 1, 4000);
      const si = callsOf('evolution_suggest_decide')[0];
      check('S15c 忽略 → evolution_suggest_decide(ws-1, S-003, ignore)', si?.args.workspaceId === 'ws-1' && si?.args.id === 'S-003' && si?.args.action === 'ignore', si?.args);
      await waitFor(() => (document.querySelector('[data-testid="evolution-suggest-S-003"]')?.textContent ?? '').includes('已忽略'), 4000);
      check('S15c2 行变「已忽略」、条头 0 条（已处理）', (document.querySelector('[data-testid="evolution-suggest-bar"]')?.textContent ?? '').includes('0 条'));

      // S18 v5 批量调整事项（M5）：多选工具条 + 逐个 project_issue_* 指令 + 终态不可选
      nav('/agent/evolution/ws-1?tab=overview');
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-D-001"]') !== null, SLOW_MS);
      check('S18a 未选中时不出批量工具条', !document.querySelector('[data-testid="evolution-bulk-bar"]'));
      // 已终态（P-000 stage=done）不可选
      await waitFor(() => document.querySelector('[data-testid="evolution-done-toggle"]') !== null, SLOW_MS);
      (document.querySelector('[data-testid="evolution-done-toggle"]') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-bulk-check-P-000"]') !== null, SLOW_MS);
      const cbDone = document.querySelector('[data-testid="evolution-bulk-check-P-000"]') as HTMLInputElement | null;
      check('S18b 已终态事项（P-000 已完成）的 checkbox 不可选', !!cbDone && cbDone.disabled === true, cbDone?.disabled);
      resetCalls();
      cbDone?.click();
      await sleep(200);
      check('S18b2 点终态 checkbox 选不上（不出工具条）', !document.querySelector('[data-testid="evolution-bulk-bar"]'));
      // 选中两项 → 工具条 + 计数
      (document.querySelector('[data-testid="evolution-bulk-check-D-001"]') as HTMLElement | null)?.click();
      await waitFor(() => (document.querySelector('[data-testid="evolution-bulk-bar"]')?.textContent ?? '').includes('已选 1 项'), 4000);
      (document.querySelector('[data-testid="evolution-bulk-check-I-002"]') as HTMLElement | null)?.click();
      await waitFor(() => (document.querySelector('[data-testid="evolution-bulk-bar"]')?.textContent ?? '').includes('已选 2 项'), 4000);
      const bulkText = document.querySelector('[data-testid="evolution-bulk-bar"]')?.textContent ?? '';
      check('S18c 选中 2 项出工具条与计数（先不做/恢复/关闭/取消选择）', bulkText.includes('已选 2 项') && bulkText.includes('先不做') && bulkText.includes('恢复') && bulkText.includes('关闭') && bulkText.includes('取消选择'), bulkText);
      // 批量暂停 = 逐项调 project_issue_pause
      resetCalls();
      (document.querySelector('[data-testid="evolution-bulk-pause"]') as HTMLElement | null)?.click();
      await waitFor(() => callsOf('project_issue_pause').length >= 2, SLOW_MS);
      const bp = callsOf('project_issue_pause');
      check(
        'S18d 批量暂停逐项调 project_issue_pause（2 次，D-001/I-002）',
        bp.length === 2 && bp.every((c) => c.args.workspaceId === 'ws-1') && ['D-001', 'I-002'].every((id) => bp.some((c) => c.args.issueId === id)),
        bp.map((c) => c.args),
      );
      await waitFor(() => !document.querySelector('[data-testid="evolution-bulk-bar"]'), SLOW_MS);
      check('S18e 执行后清空选择、工具条消失', !document.querySelector('[data-testid="evolution-bulk-bar"]'));
      // 再选一项 → 取消选择钮清空（不发任何指令）
      resetCalls();
      (document.querySelector('[data-testid="evolution-bulk-check-I-002"]') as HTMLElement | null)?.click();
      await waitFor(() => (document.querySelector('[data-testid="evolution-bulk-bar"]')?.textContent ?? '').includes('已选 1 项'), SLOW_MS);
      (document.querySelector('[data-testid="evolution-bulk-clear"]') as HTMLElement | null)?.click();
      await waitFor(() => !document.querySelector('[data-testid="evolution-bulk-bar"]'), 4000);
      check('S18f 「取消选择」清空工具条且不发指令', !document.querySelector('[data-testid="evolution-bulk-bar"]') && callsOf('project_issue_pause').length === 0, callsOf('project_issue_pause').length);

      // S12r v2.2 进化记录：er-3 precheck 显「跳过」标；er-1 显「✓ 成果」+ token；er-2 显「• 无成果」
      nav('/agent/evolution/ws-1?tab=rounds');
      await waitFor(() => document.querySelector('[data-testid="evolution-round-er-3"]') !== null);
      check('S12r1 precheck 行显「跳过」标', (document.querySelector('[data-testid="evolution-round-er-3-skipped"]')?.textContent ?? '').includes('跳过'));
      check('S12r2 er-1 显「✓ 成果」与 token 1.2 万 / 600', (document.querySelector('[data-testid="evolution-round-er-1-visible"]')?.textContent ?? '').includes('✓') && (document.querySelector('[data-testid="evolution-round-er-1-tokens"]')?.textContent ?? '').includes('1.2 万'));
      check('S12r3 er-2 显「• 无成果」且仍出 OutcomeTag', (document.querySelector('[data-testid="evolution-round-er-2-visible"]')?.textContent ?? '').includes('•') && (document.querySelector('[data-testid="evolution-round-er-2"]')?.textContent ?? '').includes('无进展'));
      check('S12r4 er-3 跳过行无成果标/无 token', !document.querySelector('[data-testid="evolution-round-er-3-visible"]') && !document.querySelector('[data-testid="evolution-round-er-3-tokens"]'));

      // S17 v5 回落：project_issues 失败（旧壳无该命令）→ 用 evolution_get 的 issues（v4 派生视图）
      nav('/agent/evolution/ws-1?tab=overview');
      await waitFor(() => document.querySelector('[data-testid="evolution-zone-awaiting"]') !== null, 8000);
      await waitFor(() => !!document.querySelector('[data-testid="evolution-issue-run-D-001"]'), 8000);
      check('S17a 正常态：事项带 runState 三维标（project_issues 数据源）', !!document.querySelector('[data-testid="evolution-issue-run-D-001"]'));
      // D57 v7：事项会话不在左栏 → 有 sessionId 的事项才出「看过程」入口（S20 段）
      check('S20a 已派发事项出「看过程」（sessionId 在位）', !!document.querySelector('[data-testid="evolution-issue-process-D-001"]'));
      check('S20b 未派发事项不出「看过程」', !document.querySelector('[data-testid="evolution-issue-process-O-001"]'));
      // D57 v8 §4.1：正在评估的事项出「评估中…」（会话停了但判定在跑）；2026-12-31 起是独立实时态徽标，不进状态标签簇
      check('S20c 正在评估的事项出「评估中…」徽标', (document.querySelector('[data-testid="evolution-issue-live-I-002"]')?.textContent ?? '').includes('评估中'));
      check('S20d 未在评估/未在干的事项不出实时态徽标', !document.querySelector('[data-testid="evolution-issue-live-D-001"]'));
      check(
        'S20e 实时态与状态标签分家：评估中不在状态标签簇里',
        !issueText('evolution-issue-state-I-002').includes('评估中') &&
          issueText('evolution-issue-live-I-002').includes('评估中'),
        { state: issueText('evolution-issue-state-I-002'), live: issueText('evolution-issue-live-I-002') },
      );
      projectIssuesFail = true;
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => !document.querySelector('[data-testid="evolution-issue-run-D-001"]'), 12000);
      check(
        'S17b 回落：project_issues 失败后仍渲染事项（用 evolution_get 的 issues）',
        !document.querySelector('[data-testid="evolution-issue-run-D-001"]') && !!document.querySelector('[data-testid="evolution-issue-D-001"]'),
        document.querySelector('[data-testid="evolution-zone-awaiting"]')?.textContent?.slice(0, 120),
      );
      check(
        'S17c 回落视图不出 v5 指令钮/runState 标（抽屉底部也不出暂停）',
        !document.querySelector('[data-testid="evolution-issue-run-I-002"]') && !document.querySelector('[data-testid="evolution-issue-pause-D-001"]'),
      );

      // ───────── D61（2026-12-31）助手分诊与答案回流 §11 六剧本 + §12 反断言 ─────────
      // 夹具测「路由封闭性」（设计 §12）：分诊的每种输出各当一份剧本注入，断言每种输出在
      // UI 上都有被定义的出口。注入全走真实链路（见文件头注释）；里程碑/收尾动态没有新增
      // 消息 kind——以用户消息形态（【里程碑】/【事项动态】文案）进对话流，断言锚在
      // 文案/消息形态/列表计数上，不发明不存在的 DOM。
      ensureAgentEventSubscribed();
      projectIssuesFail = false; // S17 留了回落态；D61 段恢复 project_issues 数据源
      d61Chat = true;
      const d61Body = () => document.querySelector('[data-testid="evolution-resident-stream-body"]')?.textContent ?? '';
      const d61Status = () => document.querySelector('[data-testid="evolution-status-line"]')?.textContent ?? '';
      const d61Rows = () => document.querySelectorAll('.evo-issue-row').length;
      const d61LastAnswer = () => [...document.querySelectorAll('[data-testid="agent-answer-wrap"]')].pop() ?? null;
      const d61LastUserRow = () => [...document.querySelectorAll('[data-testid="agent-user-row"]')].pop() ?? null;
      /** 末条回答在末条用户消息之后（收尾必有回复的反断言判据） */
      const d61AnswerFollowsLastUser = () => {
        const ans = d61LastAnswer();
        const usr = d61LastUserRow();
        return !!ans && !!usr && (ans.compareDocumentPosition(usr) & Node.DOCUMENT_POSITION_PRECEDING) !== 0;
      };
      const d61Send = async (text: string) => {
        const ta = document.querySelector('[data-testid="evolution-chat-input"] textarea') as HTMLTextAreaElement | null;
        if (!ta) return;
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
        setter.call(ta, text);
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        await sleep(100);
        (document.querySelector('[data-testid="evolution-chat-input"] [data-testid="agent-composer-send"]') as HTMLButtonElement | null)?.click();
        await waitFor(() => d61Body().includes(text), 4000);
      };
      const d61Reply = (text: string) => {
        emit('agent://event', { type: 'stream.delta', session_id: 's-d61', seq: 1, delta: text, channel: 'text' });
        emit('agent://event', { type: 'stream.done', session_id: 's-d61', finish_reason: 'stop', usage: { in: 10, out: 5 } });
      };
      const d61RoundStart = () => emit('agent://event', { type: 'session.state', session_id: 's-d61', state: 'running' });
      const d61RoundEnd = () => emit('agent://event', { type: 'session.state', session_id: 's-d61', state: 'idle' });
      /** 外部驱动轮（里程碑/事项动态）：notify 文本落 fake WAL（带 source=external，
       *  D61 v2 起系统注入渲染为系统通知行而非用户气泡），起轮按行数对账落流 */
      const d61PushNotice = async (text: string, marker: string) => {
        D61_HISTORY.push({ kind: 'user', text, ts: Date.now(), source: 'external' });
        d61RoundStart();
        await waitFor(() => d61Body().includes(marker), 6000);
      };
      /** 换运行态（residentSessionId 只换一次：对话流切到干净常驻会话 s-d61） */
      const d61SetProject = (extra: Record<string, unknown>) => {
        projectOverride = { residentSessionId: 's-d61', ...extra };
        emit('evolution://event', { kind: 'project_changed', projectId: 'ws-1', project: { ...P_ENABLED, residentSessionId: 's-d61', ...extra } });
      };

      // 切到 D61 剧本：独立常驻会话（干净对话流，不动其它夹具状态）
      d61SetProject({});
      await waitFor(() => d61Body().includes('暂无阻塞'), SLOW_MS);
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-D-001"]') !== null, SLOW_MS);

      // ── F1 状态问答：直答（状态类 → 从项目状态直接答，零派活零建卡）
      const rowsF1 = d61Rows();
      await d61Send('Alpha 现在整体什么状态？');
      d61RoundStart();
      d61Reply('项目在休眠，下次唤醒约 3 小时后（等测试跑完）。没有等你拍板的新事项。');
      d61RoundEnd();
      await waitFor(() => d61Body().includes('没有等你拍板'), 4000);
      check('F1a 状态问答：回答渲染在对话流（答的是状态卡内容）', d61Body().includes('等测试跑完') && d61Body().includes('没有等你拍板'), d61Body().slice(-120));
      check('F1b 直答不建卡（✗ 无建卡回执文案）', !d61Body().includes('已立项「') && !d61Body().includes('立了项「'));
      check('F1c 直答零派活（✗ 推进区零新增）', d61Rows() === rowsF1, { before: rowsF1, after: d61Rows() });

      // ── F2 只读调查·当场答：一次性只读子 agent（隔离上下文），派发行可见、调查噪音隔离
      const rowsF2 = d61Rows();
      await d61Send('为什么打开历史会话会缺几轮？');
      d61SetProject({ status: 'running', activeRoundId: 'er-2' });
      await waitFor(() => d61Status().includes('负责人'), SLOW_MS);
      d61RoundStart();
      emit('agent://event', { type: 'subagent.spawn', session_id: 's-d61', sub_id: 'agent-f2', task_digest: '只读调查：历史会话缺轮的根因', task: '只读调查「为什么打开历史会话会缺几轮」：查恢复链路与事件窗口的截断口径，只读、一回合内收结论，报告带 file:line 证据。', kind: 'explorer' });
      // 调查过程：subagent.trace 只落右坞 sideStreams（右坞过程视图的数据源），不进主对话流
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f2', item: { kind: 'tool_call', callId: 'cf21', tool: 'read_file', argsMasked: '{"path":"client/src/features/agent/store/agent.ts"}', risk: 'low' } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f2', item: { kind: 'tool_result', callId: 'cf21', ok: true, summary: '1292 行：按 updated_at 截断', durationMs: 40 } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f2', item: { kind: 'tool_call', callId: 'cf22', tool: 'grep_files', argsMasked: '{"pattern":"events_after"}', risk: 'low' } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f2', item: { kind: 'tool_result', callId: 'cf22', ok: true, summary: '3 处命中', durationMs: 30 } });
      await waitFor(() => d61Body().includes('只读调查：历史会话缺轮的根因'), 4000);
      check('F2a 派发行（子任务行）在对话流可见（运行中过程平铺）', d61Body().includes('只读调查：历史会话缺轮的根因') && d61Body().includes('探查中'), d61Body().slice(-260));
      check('F2b 调查过程不进常驻对话流（✗ 无 read_file/grep_files 工具卡——噪音只在右坞）', !d61Body().includes('read_file') && !d61Body().includes('grep_files'), d61Body().slice(-160));
      emit('agent://event', { type: 'subagent.event', session_id: 's-d61', sub_id: 'agent-f2', phase: 'done', summary: '恢复链路按 updated_at 截断取历史，超窗旧轮不在窗口内' });
      d61Reply('根因是恢复链路按 updated_at 截断取历史，超窗的旧轮不在窗口内（证据：client/src/features/agent/store/agent.ts:1292）。属于加载链路的问题，要修就说一声。');
      d61SetProject({});
      await waitFor(() => d61Status().includes('下次'), SLOW_MS);
      await waitFor(() => d61Body().includes('根因是恢复链路'), 4000);
      check('F2c 结论当场回答且带证据锚点（file:line）', d61Body().includes('根因是恢复链路') && d61Body().includes('agent.ts:1292'));
      check('F2d 收口后结论以最终回答形态常开（调查过程已折叠）', (d61LastAnswer()?.textContent ?? '').includes('根因是恢复链路'), (d61LastAnswer()?.textContent ?? '').slice(0, 80));
      check('F2e 只读调查零建卡零回执（✗）', d61Rows() === rowsF2 && !d61Body().includes('已立项「') && !d61Body().includes('立了项「'), { before: rowsF2, after: d61Rows() });

      // ── F3 超预算·升级：调查若干步 → 建卡回执（四要素）+ issues+1（带部分结论）
      const rowsF3 = d61Rows();
      await d61Send('评估一下：缺轮这个问题值得整体修吗？');
      d61SetProject({ status: 'running', activeRoundId: 'er-2' });
      await waitFor(() => d61Status().includes('负责人'), SLOW_MS);
      d61RoundStart();
      emit('agent://event', { type: 'subagent.spawn', session_id: 's-d61', sub_id: 'agent-f3', task_digest: '只读评估：缺轮问题的修复范围与影响面', task: '只读评估「历史会话缺轮问题是否值得整体修」：估范围与影响面；超出一次性调查预算就回报升级。', kind: 'explorer' });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f3', item: { kind: 'tool_call', callId: 'cf31', tool: 'read_file', argsMasked: '{"path":"client/src/features/agent/store/agent.ts"}', risk: 'low' } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f3', item: { kind: 'tool_result', callId: 'cf31', ok: true, summary: '截断口径确认', durationMs: 35 } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f3', item: { kind: 'tool_call', callId: 'cf32', tool: 'grep_files', argsMasked: '{"pattern":"WAL"}', risk: 'low' } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f3', item: { kind: 'tool_result', callId: 'cf32', ok: true, summary: '尾窗上限', durationMs: 28 } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f3', item: { kind: 'tool_call', callId: 'cf33', tool: 'read_file', argsMasked: '{"path":"agent/crates/bbrt-store/src/event.rs"}', risk: 'low' } });
      emit('agent://event', { type: 'subagent.trace', session_id: 's-d61', sub_id: 'agent-f3', item: { kind: 'tool_result', callId: 'cf33', ok: true, summary: 'events_after 升序', durationMs: 33 } });
      emit('agent://event', { type: 'subagent.event', session_id: 's-d61', sub_id: 'agent-f3', phase: 'done', summary: '这事比一句话大：恢复链路、WAL 尾窗、判定回填三处都要动' });
      // 升级：建卡（真实壳=project_issue_create 落盘，部分结论随 requirements）+ 升级回执
      D61_ISSUES.push({
        id: 'I-102', title: '历史会话缺轮兜底', kind: 'improvement', source: 'user', priority: 'normal',
        stage: 'investigating', runState: 'idle', outcome: 'none',
        nextStep: '带着已查到的线索继续调查', summary: '',
        requirements: [{ at: Date.now(), text: '已查到的部分结论：恢复链路按 updated_at 截断（client/src/features/agent/store/agent.ts:1292），WAL 尾窗上限是第二处', source: 'user', consumed: false }],
        plan: { steps: [{ id: 's1', title: '确认截断口径与影响面', status: 'doing' }], updatedAt: Date.now() },
        links: {}, tasks: [], claims: [], sessionId: null,
        createdAt: Date.now(), updatedAt: Date.now(),
      });
      d61Reply('查了开头，这事值得整项工作：我立了项「历史会话缺轮兜底」，带着已查到的线索继续，预计今天内，完成时这里会有结论。');
      d61RoundEnd();
      d61SetProject({});
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-I-102"]') !== null, SLOW_MS);
      await waitFor(() => d61Body().includes('立了项「历史会话缺轮兜底」'), 4000);
      const f3Body = d61Body();
      check('F3a 升级回执四要素（建了什么/为什么升级/预期/承诺回流）', f3Body.includes('立了项「历史会话缺轮兜底」') && f3Body.includes('带着已查到的线索') && f3Body.includes('预计今天内') && f3Body.includes('完成时这里会有结论'), f3Body.slice(-200));
      check('F3b 升级建卡：事项列表 +1（I-102 进「正在推进」）', d61Rows() === rowsF3 + 1 && (document.querySelector('[data-testid="evolution-zone-active"]')?.textContent ?? '').includes('I-102'), { before: rowsF3, after: d61Rows() });
      const f3cOk = await openIssueDetail('I-102');
      const f3cReq = issueText('evolution-issue-requirement-0');
      check('F3c 升级带部分结论（新卡 requirements 可见）', f3cOk && f3cReq.includes('updated_at 截断'), f3cReq.slice(0, 120));
      (document.querySelector('.ant-drawer-close') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') === null, SLOW_MS);
      check('F3d 升级不刷屏（✗ 调查过程不进流、未出里程碑形态）', !d61Body().includes('read_file') && !d61Body().includes('【里程碑】'));

      // ── F4 直接派活：即时回执 + 里程碑×2（仅阶段跃迁进流）+ 非跃迁进度只进卡面
      await d61Send('把登录改成手机号。');
      d61SetProject({ status: 'running', activeRoundId: 'er-2' });
      await waitFor(() => d61Status().includes('负责人'), SLOW_MS);
      d61RoundStart();
      D61_ISSUES.push({
        id: 'I-101', title: '登录改手机号', kind: 'improvement', source: 'user', priority: 'normal',
        stage: 'received', runState: 'idle', outcome: 'none', nextStep: '先定方案', summary: '',
        requirements: [],
        plan: { steps: [
          { id: 's1', title: '定方案（手机号+验证码）', status: 'todo' },
          { id: 's2', title: '改造登录链路', status: 'todo' },
          { id: 's3', title: '跑全量验证', status: 'todo' },
        ], updatedAt: Date.now() },
        links: {}, tasks: [], claims: [], sessionId: null,
        createdAt: Date.now(), updatedAt: Date.now(),
      });
      d61Reply('已立项「登录改手机号」：先定方案 → 改造 → 跑验证，预计 2 小时，完成时这里会有结论。');
      d61RoundEnd();
      d61SetProject({});
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-I-101"]') !== null, SLOW_MS);
      await waitFor(() => d61Body().includes('已立项「登录改手机号」'), 4000);
      const f4a = d61Body();
      check('F4a 直接派活回执四要素（建了什么/计划/预期/承诺回流）', f4a.includes('已立项「登录改手机号」') && f4a.includes('先定方案 → 改造 → 跑验证') && f4a.includes('预计 2 小时') && f4a.includes('完成时这里会有结论'), f4a.slice(-200));
      // 里程碑 1：已接收 → 制定方案（阶段跃迁；文案=notify.rs KIND_MILESTONE 模板 + mod.rs 尾注）
      await d61PushNotice('【里程碑】I-101 登录改手机号 · 阶段：已接收 → 制定方案\n\n（阶段推进的系统通知：一句话确认即可，无事不必展开；不调 evolution_finish_round。）', '【里程碑】I-101');
      d61Reply('方案定了，开始改造。');
      d61RoundEnd();
      // 里程碑 2：制定方案 → 实施中
      await d61PushNotice('【里程碑】I-101 登录改手机号 · 阶段：制定方案 → 实施中\n\n（阶段推进的系统通知：一句话确认即可，无事不必展开；不调 evolution_finish_round。）', '制定方案 → 实施中');
      d61Reply('开始改造登录模块。');
      d61RoundEnd();
      // 非跃迁进度（同阶段推进）：只进卡面/时间线，不进对话流
      const i101 = D61_ISSUES.find((x) => x.id === 'I-101');
      if (i101) {
        i101.stage = 'implementing';
        i101.runState = 'running';
        i101.live = 'processing';
        i101.nextStep = '第 18 步 · 跑集成测试';
        i101.plan = { steps: [
          { id: 's1', title: '定方案（手机号+验证码）', status: 'done' },
          { id: 's2', title: '改造登录链路', status: 'done' },
          { id: 's3', title: '跑全量验证', status: 'doing' },
        ], updatedAt: Date.now() };
        i101.updatedAt = Date.now();
      }
      TIMELINE_BY_ISSUE['I-101'] = [
        { at: Date.now() - 600_000, kind: 'issue.created', text: '创建事项（来源 user · 中 优先）：登录改手机号' },
        { at: Date.now() - 400_000, kind: 'issue.updated', text: '阶段：已接收 → 制定方案' },
        { at: Date.now() - 200_000, kind: 'issue.updated', text: '阶段：制定方案 → 实施中' },
        { at: Date.now(), kind: 'task.progress', text: 'w-1 第 18 步 · 跑集成测试（非跃迁，不进对话流）' },
      ];
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => issueText('evolution-issue-live-I-101').includes('处理中'), SLOW_MS);
      await waitFor(() => d61Body().includes('开始改造登录模块。'), 4000);
      check('F4b 消息流只多两条里程碑行（✗ 同阶段进度不进流）', d61Body().split('【里程碑】').length - 1 === 2, d61Body().split('【里程碑】').length - 1);
      check('F4c 里程碑以系统通知行进对话流（D61 v2：source=external 非用户气泡）', [...document.querySelectorAll('[data-testid="agent-system-notice-row"]')].some((r) => (r.textContent ?? '').includes('【里程碑】I-101')));
      check('F4d 每条里程碑后助手一句话确认', d61Body().includes('方案定了，开始改造。') && d61Body().includes('开始改造登录模块。'));
      check('F4e 非跃迁进度不进对话流（✗ 无「第 18 步」逐步直播）', !d61Body().includes('第 18 步') && !d61Body().includes('跑集成测试'));
      const f4fOk = await openIssueDetail('I-101');
      await waitFor(() => issueText('evolution-issue-drawer-timeline').includes('第 18 步'), 4000);
      check(
        'F4f 细粒度进展只进状态卡（下一步/时间线/实时徽标）',
        f4fOk && issueText('evolution-issue-drawer-next').includes('第 18 步 · 跑集成测试') && issueText('evolution-issue-drawer-timeline').includes('第 18 步') && issueText('evolution-issue-drawer-live-I-101').includes('处理中'),
        { next: issueText('evolution-issue-drawer-next'), live: issueText('evolution-issue-drawer-live-I-101') },
      );
      (document.querySelector('.ant-drawer-close') as HTMLElement | null)?.click();
      await waitFor(() => document.querySelector('[data-testid="evolution-issue-drawer"]') === null, SLOW_MS);

      // ── F6 中途问进展（在 F5 收尾之前跑：I-101 还在实施中）：回答来自卡面、不打扰在跑的活
      const rowsF6 = d61Rows();
      await d61Send('I-101 现在到哪了？');
      d61RoundStart();
      d61Reply('「登录改手机号」在实施中，第 18 步，最近动作是跑集成测试。');
      d61RoundEnd();
      await waitFor(() => d61Body().includes('最近动作是跑集成测试'), 4000);
      check('F6a 中途问进展：回答来自状态卡（标题/阶段/步数/最近动作）', d61Body().includes('「登录改手机号」') && d61Body().includes('第 18 步') && d61Body().includes('跑集成测试'));
      check('F6b 问进展不打扰在跑的活（✗ 实时徽标不变、零建卡）', issueText('evolution-issue-live-I-101').includes('处理中') && d61Rows() === rowsF6, { live: issueText('evolution-issue-live-I-101'), rows: d61Rows() });

      // ── F5 结论回投：事实指针通知 + 助手取结论转述（✗ 收尾必有回复——不得静默）
      // I-101 收尾（真实壳=判定回填 + notify 恒入队 issue_done；D61 v2 起通知只带事实
      // 指针——事项号/会话 id/交付，不带结论；结论由助手取回后在回复里说）
      const i101Done = D61_ISSUES.find((x) => x.id === 'I-101');
      if (i101Done) {
        i101Done.stage = 'done';
        i101Done.runState = 'ended';
        i101Done.outcome = 'verified';
        i101Done.live = undefined;
        i101Done.nextStep = '已实施 · 合入由你定';
        i101Done.summary = '登录改为手机号+验证码；主流程与找回流程测试全过（214/0）';
        i101Done.updatedAt = Date.now();
      }
      await d61PushNotice(
        '【事项动态】I-101 登录改手机号 · 已完成\n事项会话：sess_d61_101\n阶段：实施中 → 已完成（verified）\n交付：分支 issue/I-101；docs/login-report.md',
        '【事项动态】I-101',
      );
      d61Reply('登录改手机号完成了：主流程与找回流程都过了测试（通过 214/失败 0），改动在分支 login-phone 上。建议合入；要合的话说一声。');
      d61RoundEnd();
      emit('evolution://event', { kind: 'round_finished', projectId: 'ws-1' });
      await waitFor(() => d61Body().includes('建议合入'), 4000);
      const f5Body = d61Body();
      check(
        'F5a 通知以系统通知行渲染（source=external——✗ 不是用户气泡、无重复回显）',
        [...document.querySelectorAll('[data-testid="agent-system-notice-row"]')].some((r) => (r.textContent ?? '').includes('【事项动态】I-101')) && f5Body.split('【事项动态】I-101').length - 1 === 1,
        (document.querySelector('[data-testid="agent-system-notice-row"]')?.textContent ?? '').slice(0, 80),
      );
      check('F5b 通知只带事实指针（会话 id/交付——✗ 无结论/证据正文）', f5Body.includes('事项会话：sess_d61_101') && f5Body.includes('交付：分支 issue/I-101') && !f5Body.includes('结论：登录') && !f5Body.includes('证据：client/src/features/auth/Login.tsx'), f5Body.slice(-220));
      check('F5c 结论在助手回复里、收尾必有回复（✗ 无静默轮）', d61AnswerFollowsLastUser() && (d61LastAnswer()?.textContent ?? '').includes('建议合入') && (d61LastAnswer()?.textContent ?? '').includes('214'), (d61LastAnswer()?.textContent ?? '').slice(0, 80));
      // 事项卡终态：I-101 移出「正在推进」、进「最近成果」（等事项重拉落地再取样）
      await waitFor(() => !(document.querySelector('[data-testid="evolution-zone-active"]')?.textContent ?? '').includes('I-101'), SLOW_MS);
      const f5Active = document.querySelector('[data-testid="evolution-zone-active"]')?.textContent ?? '';
      const doneZoneText = () => document.querySelector('[data-testid="evolution-zone-done"]')?.textContent ?? '';
      if (!doneZoneText().includes('I-101')) {
        (document.querySelector('[data-testid="evolution-done-toggle"]') as HTMLElement | null)?.click();
        await waitFor(() => doneZoneText().includes('I-101'), SLOW_MS);
      }
      check(
        'F5d 事项卡终态（移出正在推进、进「最近成果」）',
        !f5Active.includes('I-101') && doneZoneText().includes('I-101') && !!document.querySelector('[data-testid="evolution-issue-I-101"]')?.closest('[data-testid="evolution-zone-done"]'),
        f5Active.slice(0, 80),
      );
      // 卡住（偏差恒达、恒入队）：同为事实指针形态，结论由助手取回转述
      const i102Blocked = D61_ISSUES.find((x) => x.id === 'I-102');
      if (i102Blocked) {
        i102Blocked.runState = 'blocked';
        i102Blocked.outcome = 'blocked';
        i102Blocked.nextStep = '要你决定是否接受一次性尾窗重建（有迁移成本）';
        i102Blocked.updatedAt = Date.now();
      }
      await d61PushNotice(
        '【事项动态】I-102 历史会话缺轮兜底 · 卡住了\n事项会话：sess_d61_102\n阶段：调查中 → 调查中（blocked）\n交付：分支 issue/I-102；results/t-f5.md',
        '【事项动态】I-102',
      );
      d61Reply('缺轮兜底卡住了：改动牵到 WAL 尾窗重建（证据 agent/crates/bbrt-store/src/event.rs:94 events_after 升序取最早 1 万条），需要你决定是否接受一次性迁移成本——定了我就继续。');
      d61RoundEnd();
      await waitFor(() => d61Body().includes('定了我就继续'), 4000);
      const f5bBody = d61Body();
      check(
        'F5e 阻塞通知同事实指针（会话/交付），结论在回复（含证据锚点）',
        f5bBody.includes('【事项动态】I-102') && f5bBody.includes('卡住了') && f5bBody.includes('事项会话：sess_d61_102') && !f5bBody.includes('结论：改动牵到 WAL') && (d61LastAnswer()?.textContent ?? '').includes('event.rs:94') && (d61LastAnswer()?.textContent ?? '').includes('需要你决定'),
        f5bBody.slice(-240),
      );
      check('F5f 阻塞轮收尾也有回复（✗ 无静默轮）', d61AnswerFollowsLastUser() && (d61LastAnswer()?.textContent ?? '').includes('需要你决定'), (d61LastAnswer()?.textContent ?? '').slice(0, 80));

      log(`RESULT pass=${pass} fail=${fail}`);
      log(`结果：pass=${pass} fail=${fail}`);
      document.title = 'DONE';
    })();
  }, []);
  return (
    <ConfigProvider theme={antdThemeFrom('light')}>
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter key={route} initialEntries={[route]}>
        <div style={cssVarsFrom('light') as React.CSSProperties} data-theme="light">
        <div style={{ height: 600 }}>
          <Routes>
            <Route path="/agent/evolution" element={<EvolutionPage />} />
            <Route path="/agent/evolution/:workspaceId" element={<EvolutionPage />} />
          </Routes>
        </div>
        <div style={{ height: 200, borderTop: '1px solid #ccc' }}>
          <SessionHarness />
        </div>
        </div>
      </MemoryRouter>
    </QueryClientProvider>
    </ConfigProvider>
  );
}

// S8 工作台列表过滤：挂载后查 DOM
setTimeout(() => {
  const t = document.querySelector('[data-testid="session-list-host"]')?.textContent ?? '';
  check('S8 会话列表剔除 [进化] 会话、保留正常会话', !t.includes('[进化]') && t.includes('正常会话'), t.slice(0, 200));
  // D57：事项会话进工作台——带「事项 I-002」徽标、归在所属项目 Alpha 下面
  const tag = document.querySelector('[data-testid="session-issue-tag-c"]');
  check('S8b 事项会话进工作台并带「事项 I-002」徽标', !!tag && (tag.textContent ?? '').includes('I-002'), tag?.textContent);
  const sub = tag?.closest('.ant-menu-submenu');
  check(
    'S8c 事项会话归到所属项目 Alpha 下面',
    !!sub && (sub.textContent ?? '').includes('Alpha') && (sub.textContent ?? '').includes('[事项] 列表滚动位置偶尔丢失'),
    sub?.textContent?.slice(0, 120),
  );
  const titles = [...document.querySelectorAll('[data-testid="session-list-host"] .ant-menu-submenu-title')].map((e) => e.textContent ?? '');
  check('S8d 不凭空冒出以 issueId 命名的项目（老壳行保持隐形）', !titles.some((x) => x.includes('I-002') || x.includes('I-009')) && !t.includes('老壳行'), titles);
}, 2500);

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <Harness />
  </StrictMode>,
);
