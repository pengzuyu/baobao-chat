/**
 * 回合容器（D33 §3.5 zcode 式平铺流）：
 * - 运行中：过程条目按发生顺序平铺全显示（思考/工具/技能/审批/子任务/正文）——
 *   2026-12-03 正文不再拎底替代：每步正文留在原位逐步下铺，当前（最后一段）正文
 *   带流式光标；左下角实时总时长走秒（2026-11-24，锚 user.ts 重挂不归零）
 * - 首段等待（无过程无正文）：TypingState 打点+已用时（同锚点）
 * - 收口：过程完整折叠为一行统计（✓ 用时 · N次LLM调用 · N次工具 · N个子agent——
 *   复用 stagesFromStream+agentStatsText 两端口径单一来源），正文常开；点击折叠行展开
 * - 未决审批/提问与 error 行强制展开（不可折叠藏起——口径延续自回合气泡时代）
 * - 尾部系统提示（最终回答之后到达：回合收口后切权限模式/会话结束）不进过程区，
 *   落回合最末（2026-11-26）
 * - 记账归并（D42 §4.6，2026-12-02）：记忆/台账工具卡与自动轨记忆回执不进过程区，
 *   回合末归并成一条「记录 N 条」折叠行（RecordRow）——记账不该是用户最后看到的
 *   东西，统计里也从「工具执行」剔出单列
 * - 计划块（D42 §4.8）：todo 工具卡不进过程区；收口后统计行下方留本回合的计划记录
 *   （PlanBlock）——全部完成折成一行，留有未完成项则展开标出停在哪。运行中不渲染：
 *   实时视图在会话动态入口（D43，头部右上角固定可见，不随流滚走）
 * - memo 逐条引用比较（appendDelta 保旧条目引用稳定是前提，2026-11-11 卡顿口径延续）
 */

import { memo, useMemo, useRef, useState, type ReactNode } from 'react';
import { Spin, Tooltip, Typography, theme } from 'antd';
import { AlertCircle, Check, CheckCircle2, ChevronRight, CircleStop, Copy, Send } from 'lucide-react';
import { MarkdownText } from '../../../../shared/components/MarkdownText';
import { agentStatsText, Elapsed, isDispatchTool, isPlanTool, isRecordTool } from '../../../../shared/components/AgentProcessCard';
import { stagesFromStream } from '../../../im/agent/embedded';
import type { TurnEndInfo } from '../../bridge/types';
import { useAgentStore, type StreamItem } from '../../store/agent';
import { ToolBlock } from './ToolBlock';
import { SkillCard } from './SkillCard';
import { ReasoningBlock } from '../../../../shared/components/ReasoningBlock';
import { PermissionCard, type PermissionDecision } from '../PermissionCard';
import { ClarifyCard, type ClarifySubmit } from '../ClarifyCard';
import { SubagentCard } from '../SubagentCard';
import { RecordRow, recordEntries } from './RecordRow';
import { PlanBlock } from './PlanBlock';
import { TypingState } from '../TypingState';
import { ModelErrorCard } from './ModelErrorCard';
import type { ErrorDetail } from '../../bridge/types';

type UserItem = Extract<StreamItem, { kind: 'user' }>;

/** 计划条目（D42 §4.8）：todo 工具调用——不进过程区，由回合内计划块展示 */
const isPlanItem = (it: StreamItem): boolean => it.kind === 'tool' && isPlanTool(it.call.tool);

/** 记账条目（D42 §4.6）：记忆/台账工具调用 + 自动轨记忆回执 */
const isRecordItem = (it: StreamItem): boolean =>
  it.kind === 'record' || (it.kind === 'tool' && isRecordTool(it.call.tool));

/** 派发子 agent 的工具调用（2026-12-26 用户口径「调到哪个子 agent 就展示那个子 agent」）：
 *  成功/进行中不进过程区——每个子 agent 各有子任务行（SubagentCard），派发卡只是把
 *  tasks JSON 再列一遍；派发失败（参数错/未知类型）仍出卡，看得出为什么没派出去 */
const isDispatchItem = (it: StreamItem): boolean =>
  it.kind === 'tool' && isDispatchTool(it.call.tool) && it.result?.ok !== false;

/** 系统提示行（记忆沉淀/子任务汇总等；居中灰条）。
 *
 * summary=上下文压缩的摘要正文（2026-12-06 压缩重做）：灰条右侧「查看摘要」展开。
 * 压缩把更早的对话换成了这份摘要，用户点开就能看到模型接下来依据的是什么——
 * 此前摘要是黑盒（伪装成用户消息插在历史里，界面完全不可见） */
export function SystemRow({ text, summary }: { text: string; summary?: string }) {
  const { token } = theme.useToken();
  const [open, setOpen] = useState(false);
  return (
    <div style={{ alignSelf: 'stretch', display: 'flex', flexDirection: 'column', alignItems: 'center' }}>
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          fontSize: 12,
          color: token.colorTextTertiary,
          background: token.colorFillQuaternary,
          borderRadius: 999,
          padding: '2px 12px',
          maxWidth: '92%',
          textAlign: 'center',
        }}
      >
        <span>{text}</span>
        {summary ? (
          <span
            role="button"
            tabIndex={0}
            style={{ color: token.colorLink, cursor: 'pointer', whiteSpace: 'nowrap', flex: 'none' }}
            onClick={() => setOpen((v) => !v)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setOpen((v) => !v);
              }
            }}
          >
            {open ? '收起摘要' : '查看摘要'}
          </span>
        ) : null}
      </div>
      {open && summary ? (
        <div
          style={{
            alignSelf: 'stretch',
            boxSizing: 'border-box',
            width: '92%',
            marginTop: 6,
            padding: '8px 12px',
            border: `1px solid ${token.colorBorderSecondary}`,
            borderRadius: token.borderRadius,
            background: token.colorFillQuaternary,
            maxHeight: '40vh',
            overflow: 'auto',
            fontSize: 12,
            color: token.colorTextSecondary,
            textAlign: 'left',
          }}
        >
          <MarkdownText text={summary} />
        </div>
      ) : null}
    </div>
  );
}

/** 错误行（8011/8010/8013 等；不可静默，红字行内卡——不可折叠藏起）。
 *  带 turn（错误终止了回合，2026-12-02）时升级为「回合级收尾卡」= ModelErrorCard
 *  （2026-12-06 模型直连重做：类别标题 / 定位行 / 上游原文 / 建议与动作按钮，见该文件
 *  头注释）；没有 turn 的非回合级错误仍是一行式（不归属某个回合的协议错等） */
export function ErrorRow({
  code,
  message,
  fatal,
  turn,
  detail,
  onRetry,
  sessionId,
}: {
  code: number;
  message: string;
  fatal: boolean;
  turn?: TurnEndInfo;
  detail?: ErrorDetail;
  onRetry?: () => void;
  /** 会话归属：「换模型」动作要切到具体会话；缺省不出该动作 */
  sessionId?: string;
}) {
  const { token } = theme.useToken();
  const box = {
    alignSelf: 'stretch',
    fontSize: 12,
    lineHeight: 1.6,
    color: token.colorError,
    background: token.colorErrorBg,
    border: `1px solid ${token.colorErrorBorder}`,
    borderRadius: token.borderRadius,
    padding: '6px 10px',
  } as const;
  if (!turn) {
    return <div style={box}>{fatal ? '严重错误' : '出错了'}（{code}）：{message}</div>;
  }
  return <ModelErrorCard code={code} message={message} fatal={fatal} turn={turn} detail={detail} onRetry={onRetry} sessionId={sessionId} />;
}

/** 中间轮正文（非最终回答，弱化展示：左边框+次要色） */
export function MidText({ children }: { children: ReactNode }) {
  const { token } = theme.useToken();
  return (
    <div style={{ fontSize: 13, color: token.colorTextSecondary, borderLeft: `2px solid ${token.colorBorderSecondary}`, paddingLeft: 8 }}>
      {children}
    </div>
  );
}

/** 运行中就地的「当前正文」（2026-12-03 正文按序下铺）：完整回答样式+流式光标，
 *  渲染在顺序位置而非拎到回合底——它大概率就是本回合最终回答，收口切底部时
 *  样式零跳变；此前的正文段仍走 MidText 弱化。收口后由折叠行+底部最终回答接管 */
function AnswerInPlace({ text, streaming }: { text: string; streaming: boolean }) {
  const { token } = theme.useToken();
  return (
    <div style={{ minWidth: 0 }}>
      <MarkdownText text={text} />
      {streaming ? (
        <span
          aria-hidden
          style={{
            display: 'inline-block',
            width: 7,
            height: 15,
            marginLeft: 2,
            verticalAlign: 'text-bottom',
            background: token.colorPrimary,
            animation: 'agc-pulse 0.9s steps(2) infinite',
          }}
        />
      ) : null}
    </div>
  );
}

/** 澄清作答默认回调（模块级引用稳定——ToolBlock memo 不因 inline 闭包失效） */
const defaultRespondClarify = (questionId: string, s: ClarifySubmit) => {
  void useAgentStore.getState().respondClarify(questionId, s.answers, s.freeText || undefined);
};

/** 过程条目 → 平铺块（D33：工具不归组，逐条平铺；skill 走专属卡）。
 *  首个 user 前的散条（历史残留）也经此渲染。
 *  2026-11-18 门控内嵌：审批/澄清不再独立开框——Runtime 约定
 *  requestId="pr-{callId}" / questionId="q-{callId}"（toolCall 先落流、
 *  门控请求后到），先扫一遍建 callId 映射把 permission/clarify 挂到
 *  对应工具卡；配对成功的独立门控条目消融（不渲染——避免同命令双卡），
 *  配对失败（时序异常防御）回落原独立卡
 *  2026-11-25 弹窗化：未决审批/提问控件一律不在流内渲染（GateDock 承载，
 *  2026-12-03 起占位在消息流下方）；流内仅保留已落定终态——配对成功挂工具卡 settledRow，
 *  未配对已决（时序异常防御）回落独立终态卡 */
export function renderStreamItems(
  items: StreamItem[],
  onRespond: (d: PermissionDecision) => void,
  onRespondClarify: (questionId: string, s: ClarifySubmit) => void = defaultRespondClarify,
  onRetry?: () => void,
  /** 运行中「当前正文」条目 key（2026-12-03 正文按序下铺）：命中者用完整回答样式
   *  就地渲染（带流式光标），其余正文走 MidText 弱化；缺省=全部弱化（收口路径） */
  answerKey?: string,
  /** 会话归属（错误卡「换模型」动作用；缺省不出该动作） */
  errorSessionId?: string,
): ReactNode[] {
  const permByCallId = new Map<string, Extract<StreamItem, { kind: 'permission' }>>();
  const clarifyByCallId = new Map<string, Extract<StreamItem, { kind: 'clarify' }>>();
  const callIds = new Set<string>();
  for (const it of items) {
    if (it.kind === 'tool') callIds.add(it.call.callId);
    else if (it.kind === 'permission' && it.request.requestId.startsWith('pr-')) permByCallId.set(it.request.requestId.slice(3), it);
    else if (it.kind === 'clarify' && it.request.questionId.startsWith('q-')) clarifyByCallId.set(it.request.questionId.slice(2), it);
  }
  const gateMatched = (id: string, prefix: 'pr-' | 'q-'): boolean => id.startsWith(prefix) && callIds.has(id.slice(prefix.length));

  return items.map((item) => {
    switch (item.kind) {
      case 'reasoning':
        return <ReasoningBlock key={item.key} text={item.text} streaming={item.streaming} />;
      case 'tool':
        return item.call.tool === 'skill' ? (
          <SkillCard key={item.key} item={item} />
        ) : (
          <ToolBlock
            key={item.key}
            item={item}
            permission={permByCallId.get(item.call.callId)}
            clarify={clarifyByCallId.get(item.call.callId)}
          />
        );
      case 'agentText':
        return item.key === answerKey ? (
          <AnswerInPlace key={item.key} text={item.text} streaming={item.streaming} />
        ) : (
          <MidText key={item.key}>
            <MarkdownText text={item.text} />
          </MidText>
        );
      case 'permission':
        return gateMatched(item.request.requestId, 'pr-') || item.outcome === null ? null : (
          <PermissionCard key={item.key} item={item} onRespond={onRespond} />
        );
      case 'clarify':
        return gateMatched(item.request.questionId, 'q-') || item.answer === null ? null : (
          <ClarifyCard key={item.key} item={item} onRespond={(qid, s) => onRespondClarify(qid, s)} />
        );
      case 'subagent':
        return <SubagentCard key={item.key} item={item} />;
      case 'system':
        return <SystemRow key={item.key} text={item.text} summary={item.summary} />;
      case 'error':
        // 已处置（续跑后消隐，2026-12-20）：不渲染整卡——重试入口在卡上，点了还
        // 挂着很难看；失败重演时 error 事件另落新卡，不影响可见性
        if (item.dismissed) return null;
        return (
          <ErrorRow
            key={item.key}
            code={item.code}
            message={item.message}
            fatal={item.fatal}
            turn={item.turn}
            detail={item.detail}
            onRetry={onRetry}
            sessionId={errorSessionId}
          />
        );
      default:
        return null;
    }
  });
}

interface TurnBlockProps {
  /** 本轮用户消息（ts=回合起点；turnDoneAt=收口时刻） */
  user: UserItem;
  /** 用户消息之后的全过程条目（含最终回答 agentText） */
  items: StreamItem[];
  /** 回合进行中：过程平铺全显示 + 实时统计不打烊 */
  active: boolean;
  onRespond: (d: PermissionDecision) => void;
  /** 回合续跑入口（2026-12-02）：仅主时间线末回合传入——收尾卡「重试」按钮；
   *  右栏子 agent 流不传（子 agent 的失败随摘要回流主对话） */
  onRetry?: () => void;
  /** 回合收口后「发送到聊天」入口（2026-11-20）：把最终回答以 bot 名义消息发到
   *  本会话对应的私聊/群聊；仅主时间线传入（右栏子 agent 流不出现）；
   *  返回是否成功（true=按钮翻「已发送到聊天」并禁用） */
  onShare?: (user: UserItem, items: StreamItem[]) => Promise<boolean> | boolean | void;
  /** 会话归属（错误卡「换模型」动作；仅主时间线传入——右栏子 agent 流不传） */
  sessionId?: string;
}

export const TurnBlock = memo(
  function TurnBlock({ user, items, active, onRespond, onRetry, onShare, sessionId }: TurnBlockProps) {
    const { token } = theme.useToken();
    // 最终回答 = 最后一段 agentText；其余进过程区
    let lastAnswerIdx = -1;
    for (let i = items.length - 1; i >= 0; i -= 1) {
      if (items[i].kind === 'agentText') {
        lastAnswerIdx = i;
        break;
      }
    }
    // 尾部系统提示（最终回答之后到达：回合收口后切权限模式/会话结束等）不属于过程——
    // 从过程区切出落回合最末（2026-11-26 修「切模式提示跑到上一个回答正文上方、还随
    // 过程折叠藏起」）；最终回答之前的系统提示照旧归过程区。
    // 回合级收尾卡（带 turn 的 error，2026-12-02）同属尾部：它说明整个回合为何停，
    // 必须是回合里最后看到的东西，不能混进可折叠的过程区
    let tailStart = items.length;
    while (tailStart > lastAnswerIdx + 1) {
      const tail = items[tailStart - 1];
      if (tail.kind === 'system' || (tail.kind === 'error' && tail.turn !== undefined)) {
        tailStart -= 1;
      } else {
        break;
      }
    }
    const tailItems = items.slice(tailStart);
    // 记账条目与计划条目抽出过程区（D42 §4.6/§4.8）：记账回合末归并成一行，计划由
    // 回合内常驻的计划块展示（运行中也一样——都不在过程里逐张展开）。
    // 派发子 agent 的工具卡同样不进过程区（2026-12-26）：子任务行各自代表。
    // 运行中最后一条正文不切出（2026-12-03 正文按序下铺：留在顺序位置，AnswerInPlace
    // 就地渲染）；收口后才切出落块底（最终回答常开，过程折叠）——现状不变
    const processItems = items.filter(
      (it, i) =>
        i < tailStart && !isRecordItem(it) && !isPlanItem(it) && !isDispatchItem(it) && (active || i !== lastAnswerIdx),
    );
    const recordItems = useMemo(() => items.filter(isRecordItem), [items]);
    const planItems = useMemo(() => items.filter(isPlanItem), [items]);
    // 统计里的「记录 N 条」= 保存+更新的成功条数（与折叠行首个数字同一来源；
    // 自动轨回执不在 stages 里，故这里给定覆盖值）
    const recordCount = useMemo(
      () => recordEntries(recordItems).filter((e) => e.kind === 'save' && !e.failed).length,
      [recordItems],
    );
    const lastAnswer = lastAnswerIdx >= 0 ? (items[lastAnswerIdx] as Extract<StreamItem, { kind: 'agentText' }>) : null;

    const turnFailed = items.some((it) => it.kind === 'error' && !it.dismissed);
    // 用户中断收口（2026-12-02）：流尾的「已停止」提示行带 reason 标记——中断的回合
    // 不是完成，折叠行不打绿勾（与提示行自相矛盾），换停止图标
    const turnInterrupted = items.some((it) => it.kind === 'system' && it.reason === 'user-interrupt');
    // 未决审批/提问/错误不可折叠藏起（口径延续）；已处置（dismissed）的错误卡
    // 照旧渲染层消隐，不把折叠行钉住
    const hasBlocking = processItems.some(
      (it) =>
        (it.kind === 'permission' && it.outcome === null) ||
        (it.kind === 'clarify' && it.answer === null) ||
        (it.kind === 'error' && !it.dismissed),
    );

    // 统计文案单一来源：stagesFromStream + agentStatsText（与 IM 卡同算法；
    // 收口后带冻结用时，运行中不带）。LLM 调用数取回合 user 条目的权威计数
    // （直播 stream.done 累加/回放 assistant.done 行数），不从 stages 反推
    const statsText = useMemo(() => {
      const { stages } = stagesFromStream(items);
      const durMs = !active && user.turnDoneAt ? user.turnDoneAt - user.ts : null;
      return agentStatsText(stages, durMs, { records: recordCount, llmCalls: user.llmCalls });
    }, [items, active, user.turnDoneAt, user.ts, recordCount, user.llmCalls]);

    const [expanded, setExpanded] = useState(false);
    /** 本回合「发送到聊天」已发态（2026-11-20）：成功后翻文案禁用（memo 内组件态，
     *  props 引用稳定时保留；切会话重挂即复位=可再发一条） */
    const [shared, setShared] = useState(false);
    /** 最终回答悬停复制（2026-12-03 消息复制）：悬停最终正文显示右上角浮动复制钮，
     *  拷最终正文 markdown 原文（MdCode 代码块同款 1.5s 已复制反馈态） */
    const [answerHover, setAnswerHover] = useState(false);
    const [answerCopied, setAnswerCopied] = useState(false);
    const answerCopyTimer = useRef<number | null>(null);
    const copyAnswer = () => {
      if (!lastAnswer) return;
      void navigator.clipboard.writeText(lastAnswer.text).then(() => {
        setAnswerCopied(true);
        if (answerCopyTimer.current !== null) window.clearTimeout(answerCopyTimer.current);
        answerCopyTimer.current = window.setTimeout(() => setAnswerCopied(false), 1500);
      });
    };
    const showProcess = active || expanded || hasBlocking;
    // 运行计时锚点=回合起点 user.ts（store 持久，切会话/切页面重挂不归零；
    // 旧行缺 ts=0 兜底挂载时刻，每回合只算一次防父级重渲漂移）
    const turnStartedAt = useMemo(() => (user.ts > 0 ? user.ts : Date.now()), [user.ts]);

    return (
      <div style={{ display: 'flex', flexDirection: 'column', gap: 6, minWidth: 0 }}>
        {/* 收口折叠行：整段过程的折叠开关（运行中不渲染——过程平铺全显示） */}
        {!active && processItems.length > 0 ? (
          <button
            type="button"
            onClick={() => setExpanded((v) => !v)}
            title={showProcess ? '收起过程' : '展开过程'}
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 6,
              width: 'fit-content',
              padding: '2px 8px 2px 4px',
              border: 'none',
              background: 'transparent',
              cursor: 'pointer',
              fontSize: 12,
              color: token.colorTextSecondary,
              borderRadius: 6,
            }}
          >
            <ChevronRight
              size={12}
              aria-hidden
              style={{ transform: showProcess ? 'rotate(90deg)' : 'none', transition: 'transform .2s', color: token.colorTextTertiary }}
            />
            {/* 失败收口的回合不打绿勾（2026-12-02：此前出错回合的折叠行照样显「✓」）；
                用户停止的回合同理（停止图标，回合未完成） */}
            {turnFailed ? (
              <AlertCircle size={12} aria-hidden style={{ color: token.colorError }} />
            ) : turnInterrupted ? (
              <CircleStop size={12} aria-hidden style={{ color: token.colorTextTertiary }} />
            ) : (
              <CheckCircle2 size={12} aria-hidden style={{ color: token.colorSuccess }} />
            )}
            <span>{statsText}</span>
          </button>
        ) : null}
        {/* 计划块（D42 §4.8）：收口后留作本回合的计划记录（历史），不随过程区折叠。
 *            运行中不渲染——实时视图在会话动态入口（D43，头部右上角固定可见）；数据=
 *            本回合最后一次被接受的 todo 调用 */}
        {!active && planItems.length > 0 ? <PlanBlock items={planItems} /> : null}
        {/* 运行中实时统计（不打烊口径） */}
        {active && processItems.length > 0 ? (
          <Typography.Text type="secondary" style={{ fontSize: 12, paddingInline: 4 }}>
            {statsText}
          </Typography.Text>
        ) : null}
        {showProcess && processItems.length > 0 ? (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6, minWidth: 0 }}>
            {renderStreamItems(processItems, onRespond, undefined, onRetry, active && lastAnswer ? lastAnswer.key : undefined, sessionId)}
          </div>
        ) : null}
        {/* 最终正文：常开 + 流式光标；悬停右上角浮动复制钮（2026-12-03，流式未完不显示）。
            仅收口后渲染——运行中当前正文已就地按序渲染（AnswerInPlace），不再重复拎底 */}
        {!active && lastAnswer ? (
          <div
            data-testid="agent-answer-wrap"
            style={{ position: 'relative', minWidth: 0, paddingBottom: 2 }}
            onMouseEnter={() => setAnswerHover(true)}
            onMouseLeave={() => setAnswerHover(false)}
          >
            {/* 复制钮在正文外的下方：wrap 的 paddingBottom 2 把缝隙纳入悬停判定区——
                鼠标从正文滑到钮上不经过判定区外的空档，不会在半路消失；钮 top 改 100% 视觉位置不变 */}
            {!lastAnswer.streaming && (answerHover || answerCopied) ? (
              <Tooltip title={answerCopied ? '已复制' : '复制回答'} mouseEnterDelay={0.3}>
                <button
                  type="button"
                  aria-label={answerCopied ? '已复制' : '复制回答'}
                  data-testid="agent-answer-copy"
                  onClick={copyAnswer}
                  style={{
                    position: 'absolute',
                    right: 0,
                    top: '100%',
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'center',
                    width: 24,
                    height: 24,
                    padding: 0,
                    border: 'none',
                    borderRadius: 6,
                    background: 'transparent',
                    cursor: 'pointer',
                    color: answerCopied ? token.colorSuccess : token.colorTextTertiary,
                    zIndex: 2,
                  }}
                >
                  {answerCopied ? <Check size={13} aria-hidden /> : <Copy size={13} aria-hidden />}
                </button>
              </Tooltip>
            ) : null}
            <MarkdownText text={lastAnswer.text} />
            {active && lastAnswer.streaming ? (
              <span
                aria-hidden
                style={{
                  display: 'inline-block',
                  width: 7,
                  height: 15,
                  marginLeft: 2,
                  verticalAlign: 'text-bottom',
                  background: token.colorPrimary,
                  animation: 'agc-pulse 0.9s steps(2) infinite',
                }}
              />
            ) : null}
          </div>
        ) : null}
        {active && processItems.length === 0 && !lastAnswer ? <TypingState text="Agent 正在处理" startedAt={turnStartedAt} /> : null}
        {/* 运行总时长（2026-11-24，zcode 口径）：回合最左下角实时走秒——首段等待期
            由 TypingState 兼带（有内容后它退场，本行顶上）；收口后由折叠行冻结用时接管 */}
        {active && (lastAnswer !== null || processItems.length > 0) ? (
          <Typography.Text type="secondary" style={{ fontSize: 12, paddingInline: 4 }}>
            <Spin size="small" aria-hidden style={{ marginInlineEnd: 6 }} />
            用时 <Elapsed startedAt={turnStartedAt} />
          </Typography.Text>
        ) : null}
        {/* 发送到聊天（2026-11-20 修订：固定发到本会话对应的来源私聊/群聊，无选择）：
            回合收口且有最终回答才出现——右对齐轻量文字按钮；已发态翻文案禁用
            （组件态不持久化，刷新后可再发=有意再发一条） */}
        {!active && onShare && lastAnswer ? (
          <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
            <button
              type="button"
              disabled={shared}
              onClick={() => {
                if (shared) return;
                void Promise.resolve(onShare(user, items)).then((ok) => {
                  if (ok !== false) setShared(true);
                });
              }}
              title={shared ? '本回合最终回答已发送' : '把本回合最终回答发送到本会话对应的聊天'}
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 4,
                padding: '2px 8px',
                border: 'none',
                background: 'transparent',
                cursor: shared ? 'default' : 'pointer',
                fontSize: 12,
                color: shared ? token.colorTextQuaternary : token.colorTextTertiary,
                borderRadius: 6,
              }}
              onMouseEnter={(e) => !shared && (e.currentTarget.style.color = token.colorPrimary)}
              onMouseLeave={(e) => (e.currentTarget.style.color = shared ? token.colorTextQuaternary : token.colorTextTertiary)}
            >
              <Send size={12} aria-hidden />
              {shared ? '已发送到聊天' : '发送到聊天'}
            </button>
          </div>
        ) : null}
        {/* 记账归并行（D42 §4.6）：最终回答之后、尾部收尾卡之前——安静的一行，
            点开看本回合记了什么；不是「最后一条回答」 */}
        {recordItems.length > 0 ? <RecordRow items={recordItems} /> : null}
        {/* 尾部系统提示：回合最末（最终回答之后到达的切模式提示/会话结束等） */}
        {tailItems.length > 0 ? renderStreamItems(tailItems, onRespond, undefined, onRetry, undefined, sessionId) : null}
      </div>
    );
  },
  (a, b) =>
    a.active === b.active &&
    a.onRespond === b.onRespond &&
    a.onRetry === b.onRetry &&
    a.onShare === b.onShare &&
    a.sessionId === b.sessionId &&
    a.user === b.user &&
    a.items.length === b.items.length &&
    a.items.every((it, i) => it === b.items[i]),
);
