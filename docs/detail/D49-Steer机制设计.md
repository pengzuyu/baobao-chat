# D49 · Steer 机制设计（运行中补充指令）

> 2026-12-26。起因：agent 回合常跑几十秒到几分钟（长命令、子任务 fanout），用户中途发现方向不对想插一句——
> 现状工作台输入框在 running / subagent_fanout / waiting_* 全程禁用（「Agent 处理中，可点停止中断」），只能
> 「停止 → 重发」：已完成的步骤作废、新回合从头再来；绕过 UI 直发在 Runtime 被 `Busy` 8001 拒掉，而壳侧回执
> 仍报 `queued`（先「已入队」后报错）。
> 参考：change-my-life（agentscope-agent，agent-java）的 steer 三件套——`SteerChannel` 暂存 + `SteerMiddleware`
> 每次模型调用前注入 + `Gateway` 回合收尾补发。它的两次生产事故（回放当催促 → 过度修正；注入块被格式化器
> 静默丢弃）与「刷新丢角标 / regenerate 命中补充」两处遗留，是本设计的反面清单。
> 口径：**运行中发的消息 = 对当前任务的补充指令（steer）：不打断、步界注入、回合内续跑**；停止仍是显式中断。

## 0. 设计决策

| # | 决策 | 理由 | 被否方案 |
|---|---|---|---|
| 1 | 回合活跃期（running / subagent_fanout / waiting_permission / waiting_clarify）到达的 `user.message`（非斜杠命令）**一律按 steer 受理**：入会话级队列，**不打断在跑的工具**；停止 = 显式 `session.interrupt` 不变 | 「停止→重发」丢已完成工作；change-my-life 默认即 steer | 沿用打断（旧回合作废）；`AGENT_BUSY_MODE` 双模式开关（两套语义测两遍；要打断有停止钮） |
| 2 | **复用 `user.message`，Runtime 按会话态分流**；受理回执新变体 `steer.accepted{seq}`，壳侧 `agent_input` 返回 `{ok, mode: turn\|steer, seq}` | 会话态真值在 Runtime（无人值守回合、子任务 fanout 客户端未必知道）；判定与入队在同一把 runner 锁下，天然消掉「客户端以为在跑、其实刚结束」竞态 | change-my-life 式独立 `POST /chat/steer` + `accepted` + 前端回退正常发送（竞态下两次往返、两套入口） |
| 3 | 注入点 = **步界**：`'turn: loop` 顶部中断检查之后、compaction 判定之前 drain；形态 = **独立 `Round::User` 轮**（`[用户补充指令]` 前缀，同 `subagent.adjust` 先例），**进持久历史** | 运行时已有三处「步界 push user 轮再 continue」先例（计划提醒 / 汇报兜底 / 台账收尾），与子 agent 补充指令同构；入历史后后续每步都看得见——避开 change-my-life「注入不进持久化 context、后续步靠模型自己的推理引用携带」的弱点；尾部追加保 prompt cache 前缀 | hermes 式写进最后一条 tool 结果末尾（`Round::Tool` 无可追加 output 槽；工具结果在预算里摘要单源计量，混入用户文本污染计量与压缩锚点） |
| 4 | **收口前再 drain 两次**：④ 无工具收口段有排队补充 → push 后 `continue`（回合内续跑）；**归还 runner 前**（持锁）仍有排队 → 非中断收口则同线程以合并文本再跑一回合 | ④ 关掉「补充晚于本回合最后一次模型调用」主窗口；归还前检查是受理/归还同一把锁下的唯一无窗口同步点 | 照搬 Gateway 收尾补发（独立回合 + 续轮上限 + 补发不可停）；只做 ④（归还前几毫秒窗口里的补充会被当残留丢掉） |
| 5 | 停止 / 错误出口的**残留补充丢弃**：`steer.event{dropped}` + 流尾系统行「N 条补充指令未处理」；不自动补发 | 用户按停止后自起回合违背停止语义；错误后空转一轮无意义；可见丢弃优于不可见排队 | 残留入队等下一回合（用户以为说了没反应） |
| 6 | **受理即落 WAL** `user.steer{seq,text,attachments?}`；注入 / 丢弃各落 `steer.injected` / `steer.dropped` | 受理 = 对用户的承诺（change-my-life 同口径先落库）；崩溃、被丢弃后回放仍看得到「我说过什么」与「是否生效」——修掉它「刷新丢角标」的遗留 | 注入时才落行（回放顺序更贴模型历史，但受理后崩溃 / 丢弃的补充彻底消失） |
| 7 | 标记**自描述**，不改系统提示词 | 补充是独立 user 轮、不在工具输出里，无「工具输出伪造标记」面；历史里早先的补充轮天然是「过去的用户消息」，不需要 hermes 式新鲜度规则；`SYSTEM_PROMPT_BODY` 主 / 子 agent 共用且有断言锁定 | 系统提示追加「生成期间的补充消息」段（每步多 ~150 token；改共用提示词要跑子 agent 回归） |
| 8 | 工作台运行中**输入框可用**：placeholder「补充指令…」、发送钮「补充」与停止钮并排；补充行带「补充」角标且**不开新回合**（`groupTurns` 识别 `steer` 标记） | change-my-life 前端同款（虚线气泡 + 「补充」pill）；「user 条目开回合」是现有不变量，不加标记会把当前回合切两段、`active` 态与回合统计错位 | 只做 Runtime 侧（用户面无变化 = 没做） |
| 9 | 排队上限 **16 条/会话**，超出同步拒 **8014**；同一步界多条**合并成一轮**（`#1..#N` 编号） | 防失控客户端；合并避免连续 user 轮（各 provider 角色交替约束不一） | 无上限（change-my-life 现状） |
| 10 | 斜杠命令（`slash` 非空）不走 steer，运行中照旧 Busy 8001；补充**不绕过审批链**；`thinking` 档位对补充不生效 | 斜杠是控制动作不是任务补充（change-my-life 命令拦截先于 steer）；门控按工具调用判定，与消息来源无关 | — |
| 11 | IM 嵌入式会话同链路：运行中提问 = 补充（本地提问气泡带角标），EmbeddedAgentSync「一轮一卡」**不把补充行计为新回合** | RT 分流对客户端不可见，IM 不改就会把补充当新回合落第二张卡；D18 §3.4-⑤ 早已预留「补充」角标 | IM 单独禁用（同一会话两套语义） |

## 1. 现状与缺口

- **输入链路**：`user.message` → `dispatch`（`bbrt/src/main.rs:474-537`）→ 独立线程 `SessionManager::run_turn_with` → runner 被
  turn 线程借走（`.take()`）→ `ManagerError::Busy` → 异步 `Error 8001「会话 X 正在处理上一条输入」`
  （`bbrt-session/src/manager.rs:466-471`、`main.rs:524-526`）；回执在 spawn 之前就返回 `Running/"queued"`
  （`main.rs:531-536`）——「已入队」是假象，前端乐观上的提问行随后配一条 8001 错误。
- **工作台**：`composerDisabledFor`（`client/src/features/agent/store/agent.ts:2300-2322`）running / waiting_permission /
  waiting_clarify / subagent_fanout 全禁；门控期 Composer 整条不渲染（GateDock）。
- **流模型**：`kind:'user'` 条目一律开新回合（`AgentStreamView.tsx:20-35 groupTurns`）；`StreamItem user` 无补充标记位；
  回合打点 `turnDoneAt / llmCalls`「覆盖式打最后一个 user」（`agent.ts:1899-1901`）。
- **IM**：嵌入式提问走 `sendTextTo` 同一链路，运行中再问同吃 8001。
- **已是 steer 形态的先例**：运行时在步界 push 一条 `Round::User` 再 `continue`——计划未完成提醒
  （`loop_runner.rs:1760-1770`）、汇报缺失兜底（`:1781-1786`）、台账收尾（`:1952-1957`）；子 agent 补充指令
  `subagent.adjust` → `BgHostMsg::Input` → 子 agent 步循环顶部 drain + WAL `subagent.input` + `[主 Agent 补充指令]`
  前缀（`subagent.rs:353-386`）。本设计是把它补到主会话、入口换成用户。

## 2. change-my-life 参考设计的取与舍

| 件 | change-my-life（agent-java） | 本设计 |
|---|---|---|
| 入口 | `POST /chat/steer` → `Gateway.steer`：判 `running.containsKey`、先落库、`SteerChannel.offer`、回 `accepted`；未受理时前端回退正常发送 | RT 分流（决策 2） |
| 队列 | `SteerChannel`：sessionId → 内存 FIFO，`drain` 合并 / `drainAll` 逐条；无上限、无去重、不持久化 | `ManagedSession.steer_q`（同构 FIFO）+ 上限 + WAL（决策 6/9） |
| 注入 | `SteerMiddleware.onReasoning`（每次 LLM 调用前）取走，写进**最后一条 TOOL 结果的 output 末尾**；无 tool 消息时合成 synthetic USER；注入内容不进持久化 context | 步界独立 `Round::User`，进持久历史（决策 3） |
| 标记 | `[OUT-OF-BAND USER MESSAGE #N —…]` + 系统提示「新鲜度规则」 | `[用户补充指令]` 自描述（决策 7） |
| 晚到 | 段末 drain 续跑 ≤3 段，超出由 Gateway 收尾补发新回合（补发回合不可 stop） | ④ 段续跑 + 归还前检查（决策 4），异常出口丢弃（决策 5） |
| 前端 | 生成中可发；`steer:true` 气泡按发送时间排、虚线 + 「补充」pill；placeholder 仍写「将打断」；刷新丢角标 | 同款角标 + WAL 保角标 + placeholder 对齐新口径 |
| 事故 | ① active 累积每轮重注入 → 模型把回放当催促、过度修正 ② 顶层 content 追加块被格式化器丢弃 → 补充从未到达模型 ③ 落库无 steer 标记 → regenerate 可能命中一条补充 | ① 注入一次、入历史即「过去的用户消息」 ② 独立 user 轮无序列化歧义 ③ WAL 带标记，「编辑重发」对补充行 = 普通新消息 |

## 3. Runtime 设计

### 3.1 受理（`SessionManager::steer`）

`dispatch` 的 `UserMessage` 分支（`main.rs:474`）：`slash` 为空时先 `mgr.steer(&sid, &text, &atts)`：

```
持 entry.runner 锁：
  runner == None（回合进行中：含等待审批/提问、子任务 fanout、续跑）
    → 队列长度 ≥ 16            → Err(QueueFull)        → 同步 Error 8014
    → seq = 会话内单调递增（复活时从 WAL 最大 seq 续）
    → WAL user.steer{seq, text, attachments?}  → 队列 push → Ok(SteerAccepted{seq})
  runner == Some                → Ok(NotRunning)        → 走原路径（新回合 / 会话复活）
```

- 回执：`RuntimeToHost::SteerAccepted{session_id, seq}`（新变体，只作请求回执——`SessionInterrupted` 同类先例）；
  壳侧 `agent_input` 识别后返回 `{ok:true, mode:'steer', seq}`，否则 `{ok:true, mode:'turn'}`。
- 队列：`ManagedSession.steer_q: Arc<Mutex<VecDeque<PendingSteer>>>`——与 `interrupt_flag` 同一「与 runner 共享的 Arc
  单独存」模式（`manager.rs:99-118`），start 时注入 `SessionRunner`。
- 会话状态机不动：steer 不触发 state 迁移、不发 `session.state`。

### 3.2 注入

- **步界 drain**：`'turn: loop` 顶部 `:1183-1186` 中断检查之后、⓪ 固定部分之前——此处 push 的 `Round::User` 既进
  budget 计量也进 compaction 判定（补充在压缩输入里；`latest_user_anchor` 取到它 = 用户最新意图，这是对的——它是
  真实用户消息，**不加** `HARNESS_NOTE_PREFIX`）。
- **形态**：同一步界排队的多条合并成一轮，单条不带编号；常量 `STEER_PREFIX`，与子 agent 的 `[主 Agent 补充指令]` 并列：

```
[用户补充指令 — 用户在你执行本任务期间发来的最新要求，与原始请求同等效力：立即据此调整当前工作，不再适用的步骤直接放弃。历史中更早的补充指令已处理过，不要重复响应。]
#1 别用 sed 了，改用 Python 脚本改
#2 顺便把测试补上
```

  每次注入发 `RuntimeToHost::SteerEvent{session_id, state:"injected", seqs}` + WAL `steer.injected{seqs}`。
- **不打断在跑工具**：模型流与工具执行期间不排空队列（停止旗要尽快生效、补充等边界无妨）。生效延迟 = 当前工具剩余
  时长（长命令上限 300s）——UI 靠「补充 → 已生效」角标变化告知。
- 附件随 `Round::User.attachments`，走与首条消息相同的预载链（把 `run_turn_with` 的附件预处理抽成 helper 复用）。

### 3.3 收口与残留

- **④ 无工具收口段**（`loop_runner.rs:1741-1789`）：进入收口前，非中断且队列非空 → drain push + `continue`，排在计划
  提醒 / 汇报兜底之前（用户补充优先于运行时提醒；两者标记位不置，下一步仍可触发）。
- **归还前检查**（`manager.rs:483-489`）：持 runner 锁归还时队列非空——`!report.interrupted` → 不归还，同线程
  `run_turn_with(合并文本, continuation=true)`（写 `turn.start`，**不写 `user.text`**——文本已在 `user.steer` 行；循环
  到队空，每轮由用户输入驱动、无自生循环）；中断 / 错误收口 → 清队。续跑回合会先 idle 再 running 闪一次（罕见窗口，
  可接受）。
- **丢弃可见**：清队时 `SteerEvent{state:"dropped", seqs}` + WAL `steer.dropped{seqs}`；客户端把对应补充行标「未处理」，
  流尾系统行「已停止：你手动中断了本轮，可继续追问（N 条补充指令未处理）」。
- 步数耗尽出口（`:1174-1180`）不经 ④：归还前检查按非中断处理——用户补充相当于「继续 + 补充」，续跑一回合是用户想要的。

### 3.4 WAL / 回放 / 崩溃恢复

| 行 | 时刻 | 内容 |
|---|---|---|
| `user.steer` | 受理 | `{seq, text, attachments?}` |
| `steer.injected` | 注入 | `{seqs}` |
| `steer.dropped` | 清队 | `{seqs}` |

- `wal_history`：`user.steer` → `HistoryItem::User{steer:true, ts:行时刻, …}`（`#[serde(default)]` additive）；
  `steer.injected / dropped` → 回写对应 user 项的 `steerState`，dropped 另出一条系统行；回合 `turnDoneAt` 打点改
  「最后一个**非补充** user」。
- `recover()`：`user.steer` 与 `user.text` 同进 pending 槽、在下一个 `assistant.done` 前 flush 为
  `Round::User{STEER_PREFIX + text}`——**不得夹在 Assistant(tool_calls) 与其 Tool 结果之间**（OpenAI 要求 tool 结果
  紧跟 tool_calls 消息）；已 dropped 的 seq 不进模型历史。
- 回放位置 = 行序：运行中发送的补充在回放里可能排在当时在跑的工具卡之前（受理早于 `tool.result` 行）——可接受；
  P1 若要严格对齐，`wal_history` 把 `user.steer` 项挂到下一个 `tool.result` 之后。
- 续跑回合「有 `turn.start` 无 `user.text`」：`wal_history` 不补提问行；客户端 `backfillTurnUserLine` 取最近
  `user.text` 照旧。

### 3.5 与停止 / 门控 / 子任务 / 无人值守的关系

- **停止**：`session.interrupt` 不变（旗在步界与等待轮询生效）；收口清队 + 可见丢弃。补充后立刻停止 = 停止优先。
- **审批 / 提问等待**：工作台门控期 Composer 不渲染，无入口；IM 或其它端此时发来的消息按 steer 入队，门控解决后的
  下一个步界注入——不替代 `PermissionResponse / ClarifyResponse`（门控未决时发送的补充，角标提示「审批后生效」）。
- **子任务 fanout**：主 agent 的「工具」就是 `task.wait`，补充要等 wait 返回才注入（P2：wait 循环检查队列提前返回
  「用户有补充」）；给子 agent 的补充仍由主 agent 调 `subagent.adjust`。
- **无人值守**（定时 / 事件唤醒）：用户在看的无人值守回合同样可补充，`UNATTENDED_NOTE` 不变。
- 补充触发的工具照常过门控。

### 3.6 协议与错误码（全部 additive）

| 件 | 变更 |
|---|---|
| `HostToRuntime::UserMessage` | 不变（`slash` 非空不走 steer） |
| `RuntimeToHost::SteerAccepted{session_id, seq}` | 新变体，仅作 `user.message` 受理回执 |
| `RuntimeToHost::SteerEvent{session_id, state: injected\|dropped, seqs}` | 新变体，直播通知 |
| `HistoryItem::User` | 加 `steer: bool`（default）、`steerState?: injected\|dropped` |
| WAL | `user.steer` / `steer.injected` / `steer.dropped` 三种行 |
| 错误码 | **8014** 补充指令排队过多（同步拒，`fatal:false`）；8001 Busy 仅剩斜杠命令 |
| 壳侧 | `agent_input` 返回 `{ok, mode, seq?}`；`agent://event` 透传 `steer.event` |

## 4. 工作台客户端

- **输入可用**：`composerDisabledFor` running / subagent_fanout → `{disabled:false, steer:true, hint:'补充指令：运行中发送将
  注入当前任务，不打断'}`；waiting_* 不变。Composer steer 态：placeholder「补充指令，Enter 发送（不打断当前任务）」、
  发送钮文案「补充」、停止钮并排保留。D08 §3.3「运行中不可发」口径同步修订。
- **发送**：`sendText` 按 running 态预判，乐观行 `{kind:'user', steer:true}`；桥返回 `mode:'turn'` → 去掉 steer 标记（回合
  恰好结束，成了新回合）；同步被拒（8014）→ 现有 `withdrawRejectedMessage` 撤回 + 系统行。
- **分组**：`groupTurns` 对 `kind:'user' && steer` 不开回合、按序归入当前回合 `items`（无当前回合 → head）；`TurnBlock`
  按序渲染 items 内的补充行——`UserBlock` steer 变体：虚线边框 + 右上「补充」pill（title：运行期间发送，已注入当前
  回答 / 未处理），运行中不可编辑；最终回答仍 = 最后一个 agentText。
- **状态**：`steer.event` → 行角标「补充」→「已生效」/「未处理」；丢弃时流尾系统行。
- **统计**：`turnDoneAt / llmCalls` 打最后一个非补充 user；回合统计（N 轮 LLM · N 次工具 · 耗时）不受补充行影响。
- **回放**：`historyToStreamItem` 映射 `HistoryItem::User.steer / steerState`。
- **mock 桥**：运行中 `sendMessage` 受理为 steer（回 `mode:'steer'` + 剧本发 `steer.event`），供夹具与演示。

## 5. IM 嵌入式会话

- `sendTextTo` 同链路：运行中提问 = 补充；`appendLocalQuestion` 的本地提问气泡带「补充」角标；受理失败
  `dropLocalQuestion` 照旧。
- `EmbeddedAgentSync`「流内 user 条目数变化 = 新回合」排除 steer 行；落流卡（用户点「发送」）不受影响。
  D18 §3.4-⑤「补充指令标签（steer 模式）」到此落地。

## 6. 端到端场景

用户让 agent 重构一个模块（回合进行到第 6 步，正在跑 `cargo test`，约 40s）：

1. 用户在输入框打「测试别全跑，只跑 bbrt-session」→ Enter。行立即上屏（虚线 +「补充」），发送钮显示的是「补充」，
   `cargo test` 没被打断。
2. 工具结束，步界 drain：历史追加一轮 `[用户补充指令] 测试别全跑…`，`steer.event injected` → 角标变「已生效」。
3. 下一步模型输出「收到，后续只跑 bbrt-session 的测试」并继续——已完成的前 5 步不作废。
4. 若用户在第 1 步后立刻点「停止」：收口 idle(user-interrupt)，该补充 `dropped` → 角标「未处理」+ 系统行
   「已停止…（1 条补充指令未处理）」。
5. 重开应用：回放保留「补充」角标与「未处理」状态。

## 7. 测试

- **Rust**（`loop_tests` / manager / recovery）：① running 时 steer → 下一步模型输入末尾是带前缀的 user 轮、在跑工具
  不被打断；② 两条合并编号；③ ④ 段晚到补充续跑、同回合；④ 归还前窗口补充 → 续跑回合（有 `turn.start` 无
  `user.text`）；⑤ 中断收口 → dropped 事件 + WAL + 模型历史不含；⑥ 8014 上限；⑦ 斜杠命令仍 8001；⑧ `wal_history`
  映射 steer / 状态、`recover()` 不把补充夹进 tool_calls 与结果之间、`latest_user_anchor` 取到补充；⑨ 无人值守会话
  steer 受理。
- **客户端**（harness-steer，headless Chrome）：running 态输入可用 + placeholder；乐观行角标；`groupTurns` 不切回合、
  `active` 保持；`steer.event` 角标翻转；`mode:'turn'` 去标记；回放映射；EmbeddedAgentSync 不计新回合。HEAD worktree
  对照确认非假绿。
- **真机走查**（沙箱无 GUI）：§6 场景 + 长命令（`sleep 30`）中补充 + 停止 + 重开回放 + IM 嵌入卡不分裂。

## 8. 落地分期

| 期 | 内容 |
|---|---|
| **P0 Runtime + 工作台** | 受理分流（`steer()` 锁判定 / 8014）+ 队列 + 步界注入 + ④ / 归还前检查 + 三种 WAL 行 + `SteerAccepted / SteerEvent / HistoryItem.steer` + 壳 `agent_input` mode + 工作台输入可用 / 角标 / 分组 / 回放 + IM 回合计数排除 + mock 桥 + Rust / TS 测试 |
| **P1 打磨** | IM 嵌入卡文案与角标、回放位置对齐（挂到 `tool.result` 之后）、系统提示一句「只认 user 轮里的补充标记」（可选）、文档同步（08 / 14 篇、D08 §3.3、D11 §4 / §9、D18） |
| **P2 扩展** | `task.wait` 队列检查提前返回；「停止并发送」快捷键；跨端补充（随多端同步机制一并） |

## 9. 不做清单

- 不做打断模式开关（决策 1）；不做补充指令撤回 / 编辑（发出即受理；「编辑重发」= 普通新消息）
- 不打断在跑工具来投递补充（停止才打断）
- 不改 `SYSTEM_PROMPT_BODY`、不加 hermes 式新鲜度规则（决策 7）
- 不做跨端补充（无多端同步通道，D16 先例同口径）
- 不做补充历史去重 / 文本相似合并
- 不做服务端中转（会话流纯本机）
