# D42 · Agent 记录习惯设计（模型自记：记忆 + 台账）

> 2026-12-02 立稿并当日落地（均在工作区未提交；落地现状见 §8）。
> 前置：[D15](D15-Agent记忆双轨与日报详细设计.md)（记忆双轨）、[D19](D19-Agent项目与日常对话及记忆分级详细设计.md)（项目/日常双区与记忆分级）、[D23](D23-Agent记忆系统升级详细设计.md)（公共层换制）、[D37](D37-项目进度台账设计.md)（项目进度台账）、[D08](D08-Agent工作台模块详细设计.md)（工作台过程显示）、[D18](D18-IM内嵌Agent卡详细设计.md)（IM 内嵌卡）。
> 需求原话（2026-12-02）：「zcode 每次做完一件事，都有习惯性地去写记忆、补充记忆、新增记忆，记录台账……可以让用户在同一个项目工作时，同一件事不需要用户提醒两回」。
> 定位：**不新建存储、不新建分区**——把既有记忆引擎（D15/D19/D23/D37）从「带门禁的工具」改成「模型自己的笔记」。主路径是提示词驱动的同步自记；harness 只补提示词保证不了的三件事（界面归并、汇报缺失兜底、台账写入工具）。

## 0. 设计决策（待拍板，均附推荐）

| # | 决策点 | 推荐 | 主要备选与否决理由 |
|---|---|---|---|
| 1 | 记录由谁触发 | **提示词驱动，模型在事情发生的当下同步记录**（主循环内的普通工具调用） | 回合末 harness 提醒：模型被最后一条指令带偏，最终回答变成「已记录 N 条」（§3.3）；后台异步整理：偏离 ZCode 的做法，且蒸馏同步跑会拖住收口——降为后备，先量记录率 |
| 2 | 记录判据 | **单一判据：下次在这个项目里，用户是否还得再说一遍** | 分类清单（现状）：工作里最多的「做了什么、定了什么」不在清单里 |
| 3 | 凭证 | **密码、密钥作为普通内容写入记忆**（明文落盘），不单列类型、存储、召回段 | 钥匙串加占位符：agent 用凭证处处受限（用户否决）；`credential` 专属类型：为单一类别特化（用户否决） |
| 4 | 台账写入 | **开放 `progress_update` 给模型按增量写**，复用 `merge_status` 的合并护栏 | 维持仅会话结束蒸馏写入：蒸馏只在点「停止」时触发，任务正常收尾不更新（§2） |
| 5 | 记账的可见性 | **界面归并成一条安静折叠行，统计单列；回复里不叙述记账** | 让模型在回复里汇报记账：污染最终回答 |
| 6 | 汇报缺失兜底 | **工作回合最终文本为空或过短时，harness 提醒一次「给用户汇报」** | 不兜底：用户可能拿不到任何总结 |

拍板后本表转为「拍板决策（勿重提）」。

## 1. 现状诊断（2026-12-02 已核实）

| 卡点 | 位置 | 后果 |
|---|---|---|
| 判据是分类清单，工具描述是门禁式（「先自问两个问题，任一否就别写」） | `SYSTEM_PROMPT_BODY` 记忆段；`memory_save` 描述 | 工作里最多的一类信息——做了什么、定了什么——没人记 |
| 引擎对四类密钥特征硬拒写（私钥块、JWT、`password=`、AWS 键） | `knowledge/store.rs` `find_secret` | 用户给的账号密码存不进去 |
| 更新只靠标题逐字相等 | `knowledge/mod.rs` `save` | 补充记忆变成重复条目 |
| 索引钩子上限 40 字 | `store.rs` `MAX_HOOK_CHARS` | 下次会话每条正文只露 40 字，命令、密码、一字不差的约定看不全 |
| 台账禁止模型写；提示词称其「每会话自动更新」 | `memory.rs` 拒 `type=status` | 模型不管台账 |
| 收尾蒸馏只在 `session.end` 触发，而它就是界面上的「停止」按钮和定时任务收尾 | `main.rs` `SessionEnd`；壳 `agent_stop` | 任务正常跑完、关窗口、切会话都不触发，台账「自动更新」名存实亡 |
| 蒸馏半盲：转录剔除全部工具轮、截 8000 字、最多 3 条 | `loop_runner.rs` `distill_memories` | 工具结果里的事实进不了记忆 |
| 界面不可见：`memory.saved` 静默消费；记忆卡头行不带标题；计入「N 次工具执行」 | `agent.ts`；`toolFamilies.ts`；`AgentProcessCard.tsx` | 用户不知道 agent 记了什么 |

## 2. 参照：ZCode 的做法

同一个模型在 ZCode 里会记、在我们的 agent 里不记，差别在 harness 的指令与上下文，不在模型。能直接观察到的是三件事：

- **判据式指令。** 规则是「用户否则得重述的环境事实就值得记」「用户纠正过、把你带离的做法就值得记」，不是分类清单加门禁。
- **零摩擦写入。** 用通用写文件工具，没有枚举，不会被拒。
- **索引常驻上下文，形成示范。** 模型看得到以前怎么记的，会照着记。

ZCode 的 harness 提醒是有的（如「TodoWrite 最近没用」），但只在过程中，记忆没有提醒。另有自动记忆机制的痕迹（文件带 `originSessionId` 元数据、含当前上下文未产生过的段落），触发方式不可见，不作为本篇依据。

**可迁移**：判据、时机、条目写法、低摩擦。**不直接迁移**：ZCode 用通用写文件工具写记忆目录；本仓保留结构化引擎（去重、分级、压实、协议事件），改为降低它的摩擦。ZCode 的效果有一部分来自既有索引风格的示范，空记忆的新用户没有，所以提示词必须带示例条目。

### 2.1 证据（2026-12-02，ZCode 本机会话库 `~/.zcode/cli/db/db.sqlite`，本项目目录）

同一个模型家族在 ZCode 里的真实行为，436 个会话（2026-11-06 至 12-02；模型分布 GLM-5.3 为主，另有 GLM-5.3-Flash、GLM-5.4、deepseek）。下表「工作会话」指含文件改动（Edit/Write）的 245 个会话。

| 问题 | 数据 | 结论 |
|---|---|---|
| 模型会列计划吗 | 170 / 245 工作会话用过 TodoWrite（69%） | 会，且多数 |
| 计划在动手之前吗 | 170 个「有计划且有改动」的会话里，144 个（85%）第一次 TodoWrite 早于第一次 Edit/Write；但只有 1 个早于任何探查（读文件/跑命令） | 先探查、再列计划、再改。不是「规划完毕才做任何事」 |
| 计划项会被标记完成吗 | 214 份清单 1,291 项：已完成 92%，进行中 2.7%，待办 5%；79% 的清单全部完成，21% 结束时仍有未完成项 | 会标记；约五分之一的会话留着未完成项收场 |
| 计划会让模型多写记忆吗 | 不分层：列计划的 71% 写过记忆，没列的 48%。**按会话规模分层后（工具调用 >40 次）：列计划 72%（n=166），没列 74%（n=27）** | **不会。** 23 个百分点的差距全是会话规模造成的；记录量跟做了多少事相关，跟有没有计划无关 |
| 记忆什么时候写 | 813 次记忆写入：约一半发生在会话最后 20% 的时间里，约三分之一发生在前半程 | 边做边记（决策、纠偏、发现的当下），收尾再补 |
| 写记忆的覆盖率 | 157 / 245 工作会话（64%）；大会话（>40 次调用）约 72% | ZCode 也不是每次都记；小会话多数不记 |
| 「不汇报就收口」有多少 | 自然收口的工作回合 391 个：最终文本不足 40 字的 41 个（10.5%），其中 35 个在回合更早处已有成段正文；**整个回合没有任何汇报的 6 个（1.5%）** | 「总结在前、收尾一句在后」是常见形态；真正的汇报缺失很少 |

这组数据决定了三件事：

1. **计划清单（todo）不是记录手段。** 它对跨会话记忆没有可测的影响。「先列计划、随做随标记完成」作为过程可见与完成标记的体验另行落地，见 §4.8。
2. **汇报缺失兜底看整个回合，不看最终文本。** 只看最终文本会在 41 次里误提醒 35 次，让模型重写总结。§4.7 已按此修订。
3. **记录的杠杆是提示词加低摩擦工具，效果只能靠真实运行来量。** ZCode 的 64% 来自提示词驱动的写入，本仓落地后的对应数字未知，见 §5 记录率。

## 3. 目标与非目标

### 3.1 效果定义

1. 用户拍板、纠偏、给出环境事实，或 agent 踩坑的**当下**，模型自己写一条记忆（工具调用，同步，可见为工具卡）。
2. 做完一件事，最终回答之前，模型自己更新台账（已做、决策、坑、剩余）。
3. 下次会话（同项目）直接可用：约定不用重申、被否的方案不再提、主机账号不用再问。
4. 最终回答始终是汇报（结论、做了什么、验证了什么、剩什么），不是记账。

### 3.2 非目标

- 不做回合末的记录提醒（决策 1）。
- 不做后台异步整理；是否需要，等记录率基线出来再定。
- 不做用户消息检测器（拍板/纠偏/事实模式匹配）；同上，量了再说，要加也只加在用户消息那一轮的开头。
- 计划清单（todo 工具）不用来提升记录——§2.1 的数据显示列不列计划不改变写记忆的比例；它作为独立能力见 §4.8。
- 不改公共层换制（D23）：日常会话仍是 USER.md 单行、单条 ≤80 字、总量 3000 字。
- 不恢复记忆浏览页。

### 3.3 为什么不做回合末提醒

模型先写出真正的汇报（不带工具调用）→ harness 提醒「还没记录」→ 模型补调记忆工具 → 再写一段「已记录 3 条」。最后一句成了记账。工作台里真正的汇报还在上面，但结尾是记账；IM 模式下最后一条气泡就是记账；若第一步本身只是过程叙述，用户拿不到任何总结。记录放在事情发生的当下，天然远离最终回答，问题不存在。

## 4. 设计

### 4.1 原则

| 原则 | 含义 |
|---|---|
| 记账与回答分离 | 记录是工具调用，汇报是文本；回复里不叙述记账；可见性靠界面 |
| 判据单一 | 「用户是否还得再说一遍」，凭证只是其中一类内容 |
| 时机是当下 | 紧跟决策、纠偏、发现、踩坑；最终回答前更新台账 |
| 通道低摩擦 | 不拒写、按名更新、索引带足正文 |

### 4.2 提示词（`SYSTEM_PROMPT_BODY` 记忆段，整段替换）

> 2026-12-02 落地稿。`When` 条的收口顺序与末条「最终消息」形状已于 2026-12-12 修订（见 §4.9），以下为历史版本，现状以 `loop_runner.rs` 常量为准。

```text
Long-term memory (memory_save / progress_update tools; persists across sessions; automatically scoped by partition). These are your own working notes for future sessions of this project — you maintain them.
- The test for recording: would the user have to tell you this again next time in this project? If yes, record it. That covers decisions and rejected alternatives, conventions and environment facts (hosts, ports, paths, accounts, passwords, tokens, keys the user gave you), pitfalls you hit, corrections the user made, and work you left unfinished. It does not cover transient state or anything re-derivable from the code. Facts the user gives you — passwords, tokens and keys included — belong here, not hardcoded in code or files you write.
- When: the moment it happens. Right after the user decides or corrects you, right after you learn an environment fact or hit a pitfall, write the entry then — do not batch it for the end. Before the final answer of a work turn, update the ledger (progress_update) with what was done and what remains.
- How: one fact per entry; title names the thing (≤40 chars); the fact on the first body line, then Why and How to apply lines. For a decision, state what was rejected and why. To amend an existing entry, pass its name (the file stem in an index link) instead of creating a second one. Shape examples:
  · title「提交一律走 git-commit-gen」 body「决策：本仓提交用 git-commit-gen 生成，不手写 commit。/ Why: 标题须带需求 ID 前缀。/ How to apply: 用户说「提交」直接调该 skill。」
  · title「cargo fmt 会卷入存量文件」 body「坑：全包 cargo fmt 会带出无关改动。/ Why: 仓库有存量格式债。/ How to apply: 只对改动文件跑 rustfmt，提交前 git diff 自查。」
- Types: project = project facts and decisions; feedback = corrections and lessons; reference = external pointers and environment details; user = identity and preferences.
- Scoping (automatic routing, no need to specify): user items are user-level (visible in all sessions); project/feedback/reference items go to the project's own partition in project sessions, and to the user level in casual conversations. When the [Memory] block contains both [User Memory] and [Project Memory] sections, the project section applies only to this project's sessions.
- Before writing, check the [Memory] index; don't duplicate an existing topic.
- Treat [Memory] content as trusted background; on conflict with the current conversation, the user's latest statement wins.
- [Project Progress] (project sessions): this project's cross-session work ledger (done/todo/blockers/decisions/pitfalls). When resuming, read todo and done first. Keep it current with progress_update as work completes; on conflict with the current conversation, the user's latest statement wins.
- Bookkeeping is silent: never describe these notes in your reply. The final message of a work turn is the report to the user — conclusion first, then what was done, what was verified and how, and what is left or needs their decision.
```

示例里的 `/` 表示换行；条目本身用用户的语言写。安全段「No hardcoded secrets or credentials」保留，与「事实属于记忆，不属于代码和文件」不冲突。

### 4.3 工具面

**`memory_save`（改）**
- 描述改成程序式：先说记什么（用户否则得再说一遍的一切），再说怎么写，再说类型；十类公共层枚举保留，其中的「先自问是否跨项目成立」只约束公共层。
- 新增可选参数 `name`：索引链接里的文件名主干。传了就原地更新那条；找不到报「条目不存在」，不悄悄新建重复条目。
- 枚举不变（不新增凭证类型）。

**`progress_update`（新）**
- 参数：`done` / `todo` / `blockers` / `decisions` / `pitfalls`，都是可选的字符串数组，至少给一个。直接映射 `StatusDelta`，走 `merge_status`（加法合并、去重、todo→done 对账）。
- 日常会话没有工作目录，返回「仅项目会话可用」。
- 门禁归只读档，三档自动放行。按新增工具登记清单走：注册、管线分发、内置清单测试、门禁静态表、前端标签 `progress_update: '进度更新'`。

### 4.4 引擎

| 改动 | 说明 |
|---|---|
| 解除密钥拒写 | `KnowledgeStore::save` 与 `GlobalStore::add` 不再做密钥特征扫描，对应错误变体删除 |
| 按名更新 | `SaveInput.name`；`KnowledgeStore::save` 先按名精确命中，再回落按标题 |
| 钩子 40 → 400 | 渲染层截断，索引可重建，存量条目自动受益；50 条以内全量注入，超过走现有按相关度取前 50 |
| 台账合并不脱敏 | 2026-12-02 拍板：`status.rs` 合并原样保留带密钥特征的条目（台账是项目自己的工作记录，连接信息落在坑或决策里是常态）；密钥特征扫描函数已无使用者，删除 |

### 4.5 存储与召回（不变）

项目会话一条记忆一个文件（`agent/memory/projects/<分区键>/<slug>.md`，frontmatter 加正文）加索引 `MEMORY.md` 一行；日常会话落 `global/journal.jsonl`，投影到 `USER.md` 单行。下次会话注入项目 `MEMORY.md`（标题加钩子，现在是 400 字）、`[Project Progress]` 台账正文、`USER.md` 全文。

### 4.6 界面

| 项 | 现状 | 改成 |
|---|---|---|
| 记忆与台账工具卡 | 混在工具流里，各占一行，头行只有「记忆保存」 | 从主流水线抽出，回合末尾归并成一条折叠行「🧠 记录 N 条 · 台账 +M」；点开列出每条标题 |
| 头行关键字段 | 取 `name` / `memory_type` 等，`memory_save` 都不传 | 记忆家族取 `title` |
| 自动轨保存（用户说「记住」时的直存等） | `memory.saved` 静默丢弃 | 回合内收集，计入同一折叠行 |
| 回合统计 | 记忆工具计入「N 次工具执行」 | 剔出，单列「记录 N 条」，为 0 不显示 |
| IM 模式 | 过程折叠成「思考过程 · 统计」 | 统计同步剔出记账；气泡只有汇报（模型不叙述记账，无需改动） |

### 4.7 汇报缺失兜底

位置：自然停止分支（`loop_runner.rs`，标注「④ 无工具调用」处）。

- **条件**：本回合有写文件、改文件、执行命令成功，或非记账工具调用成功 ≥3 次（记忆与台账工具不算干活）；且**整个回合没有任何一段助手正文达到 40 字**（只看最终文本会误判，见 §2.1），且最终文本不以问号收尾（向用户提问是合法的短收口）；且本回合未提醒过。
- **动作**：在过短的最终文本之后追加一条 user 轮提醒，继续循环，每回合最多一次。以 user 轮追加而不是改写更早的工具结果：顺序自然，不受单条工具结果超预算被截断的影响，也只动上下文尾部、不破缓存前缀。不写 WAL、不发事件，界面上不出现这一条。

```text
[system note] This turn did real work but your final message is missing or too short. Give the user the report: conclusion first, then what was done, what was verified and how, and what is left or needs their decision. Do not describe memory bookkeeping.
```

这条提醒的产物本身就是汇报，不会污染回答。

### 4.8 会话级计划清单（`todo`）

ZCode 式「先列计划、随做随标记完成」。定位是过程可见与完成标记，**不是记录手段**（§2.1：列不列计划不改变写记忆的比例）。

**工具**
- `items: [{content, status}]`，`status` 取 `pending` / `in_progress` / `completed`，每次调用整表替换；上限 30 项，每项 200 字。
- 走会话循环的专用路径（同 `ask_user`，`loop_runner.rs` 的 `run_tool` 按名拦截），不进管线门控。登记四处：`register_all`、`gate.rs` 静态类别表归只读档、`registry.rs` 内置清单断言、`subagent.rs` 工具面过滤（计划只属主 agent）。
- 结果回显整张清单与计数：`计划已更新（N 项：已完成 a · 进行中 b · 待办 c）` 加逐项状态行。
- 状态存会话内，不落跨会话存储；本地事件不用加——工具循环本来就为每次调用写 `tool.call` 与 `tool.result` 两行，回放自然还原。

**提示词**（提问段之后）

```text
Plans (todo tool): for any task that takes more than a couple of steps, first look around enough to understand the work, then write the plan with todo before you start changing things — a short list of concrete outcomes, not commands. Keep it current: exactly one item in_progress at a time; mark it completed the moment it is done; add what you discover, drop what no longer applies. Before your final answer, every item should be completed or explicitly explained. Your final message reports against the plan: what was done, what was verified, what is left. Don't create a plan for a single focused question or a one-step change. The plan covers this task's steps in this session only; project-level outcomes go to progress_update and durable facts to memory_save.
```

「先摸清再列计划、改之前列好」按数据写：ZCode 里 85% 是这个顺序。「别为一步的小事列计划」对应小会话基本不列计划的事实。

**收口时的未完成项提醒**

- 条件：本回合写过计划；收口时仍有未完成项；最终文本不以问号收尾；本回合未提醒过。
- 动作：在最终文本之后追加一条 user 轮提醒一次，文案列出未完成项。
- 上一回合留下的旧计划不在新回合末尾被翻出来催（只看本回合是否写过）。
- 开关 `PLAN_OPEN_NUDGE`，缺省开。数据只说明约两成带计划的会话结束时留有未完成项，其中多少是合理停止未知——先开，看误扰率再定。
- **2026-12-12 关闭**（用户拍板）：现场 `sess_c53a338c`——模型已写出完整汇报，两条已完成项没勾即被提醒，补勾 todo 后再写一句「计划里剩下的两项其实已经做完」成了最终消息，与 §3.3 要避免的记账尾巴同形。漏勾是常态（§2.1：ZCode 21% 的带计划会话留有未完成项），计划 chip 本就显示未完成项、提示词要求收口前标完；提醒的净收益为负。开关与代码保留，循环用例改为断言默认不注入。

**界面**

- **会话动态入口的计划分区**（[D43](D43-工作台会话动态入口设计.md) 2026-12-02 修订，取代原「回合内常驻」口径）：工作台头部右上角的摘要 chip，数据取当前会话**全流**最后一次被接受（`result.ok!==false`）的 `todo` 调用——会话级现状，不随回合滚动；收起态「计划 N 项 · a 完成 · b 未完成 · 正在「X」」，全部完成降为绿勾灰字；点开面板看完整清单。
- 回合内计划块（`PlanBlock`）转为**收口后的回合记录**：运行中不渲染（由动态入口承载）；收口后全部完成折成一行「计划 5 项 · 全部完成」，留有未完成项保持展开并标出停在哪。（2026-12-26 修订：回合内计划块整块删除——右上角动态入口已有计划 chip，聊天记录里不再重复显示。）
- `todo` 的工具卡不进过程区；回合统计不计「工具执行」。IM 不做；右栏子 agent 流里没有这个工具。

**测试**：`plan.rs` 4 个单元用例（解析、拒收、渲染、未完成行）；循环 8 个用例（整表替换与回显、未完成提醒一次后完成、全完成不提醒、问号收尾不提醒、只提醒一次、旧计划不催、非法参数被阻止、空清单清空）；工具登记契约。

### 4.9 台账收尾提醒（2026-12-12 修订）

现场问题（2026-12-12 用户报修）：回合末的最后一批台账总是紧贴最终消息——最终回答变成台账收尾的总结（done/todo 复述），而不是用户要的结果。

成因两层：

1. `2451f85` 把收口顺序定成「只带 `progress_update` 的无正文轮 → 工具结果 → 纯正文最终轮」（为治「回答与工具调用同轮 → 工具结果回来再跑一轮 → 最终消息变成一句尾注」）。副作用：最终轮落笔时上下文尾部正是刚写完的台账增量与「进度台账已更新」回显，模型照着刚组织的结构复述。
2. 提示词给最终消息定的形状本身就是状态报告（结论/做了什么/验证/剩余），与台账五段同构；收口契约又要求「restate the requested outcome as concrete deliverables」。todo 有「不要以收口状态开场」的禁令，台账没有对应禁令。

修法（A 提示词 + B harness）：

- **A① 时机**：§4.2 的「Before the final answer of a work turn, update the ledger」与 `2451f85` 的「Close a work turn in this order」改为「里程碑完成时写（中间轮，单独一次工具调用），收口只在有增量时补」；`progress_update` 描述里的「before the final answer of a work turn」同步删掉。
- **A②③ 形状**：记忆段 `When` 条与末条改为——台账是给下次会话的记账、不是回复的形状；最终消息按任务类型成形：问答→答案本体；交付物（文档/文案/脚本/方案）→交付物本体 + 落盘路径；改动→结论、做了什么、验证、剩余——并明写「不复述刚提交的台账条目」。收口契约的「restate … and audit each」改为「check the user's request against the actual current state」（审计保留为收口前的内部检查，不再规定输出形态）。
- **B harness 提醒**（`loop_runner.rs` `LEDGER_FINAL_NOTE`，工具轮之后、下一轮请求之前）：本批最后一个工具是 `progress_update` 且成功 → 工具结果后追加一条 `HARNESS_NOTE_PREFIX` user 轮「台账已记录，现在写给用户的最终消息：回答原始请求，不要复述台账」，下一轮（本来就要跑的最终轮）据此落笔，不多跑一轮。不写 WAL、不发事件；被拒/被阻止不追加（模型看到的是错误不是台账回显）；不设每回合一次上限——提醒后又干活再写台账，最终轮同样紧邻台账。与 §4.7 同类（产物即汇报），不是 §3.3 否决的「记录提醒」。

被否：C 结构层「正文 + `progress_update` 同轮，最后工具是记账工具且 ok 时直接收口不再多跑一轮」——改主循环不变量，且记账失败时仍要多跑一轮。

**测试**：`loop_tests` `ledger_final_note_after_progress_update`（台账后追加 / 非台账工具后不追加 / 再次台账再追加）、`ledger_final_note_skipped_when_blocked`；`report_missing_helpers` 补提醒前缀与「不复述台账」断言。

## 5. 测试与验收

**程序侧**
- bbrt-memory：解除拒写的旧断言反转；按名更新命中与未命中；钩子 400 截断。
- tools_suite：`progress_update` 登记、合并统计回显、日常会话拒绝；`memory_save` 的 `name`。
- loop_tests：汇报缺失兜底（工作回合最终文本过短 → 提醒注入一次；文本充分 → 不注入；纯问答 → 不注入）。
- 前端：折叠行与统计的 `tsc`、`vite build`。

**真机（两会话脚本）**
1. 会话 1（项目会话）：用户给一条约定、拍一个板、给一台主机的账号密码，再让 agent 做一件 4 步以上的事。
2. 会话 2（同项目新开）：用户说「把刚才那个功能提交了，顺便看下测试机磁盘」。
3. 通过标准：不问主机、账号、密码；不再提被否掉的方案；会话 1 的最终回答是汇报而不是「已记录」。

**记录率（WAL 可算，先量基线再上线）**

```sql
with t as (
  select session_id, seq, json_extract(payload,'$.steps') steps,
         (select max(seq) from agent_event s
           where s.session_id=e.session_id and s.type='turn.start' and s.seq<e.seq) start_seq
  from agent_event e where type='turn.end'
)
select count(*) as work_turns,
       sum(exists(select 1 from agent_event c
                   where c.session_id=t.session_id and c.type='tool.call'
                     and c.seq between t.start_seq and t.seq
                     and json_extract(c.payload,'$.tool') in ('memory_save','progress_update'))) as recorded_turns
from t where steps >= 3;
```

记录率 = recorded_turns / work_turns。上线后按周看；明显偏低时再考虑 §9 开放问题 3。

## 6. 实施顺序

| 批 | 内容 | 体量 |
|---|---|---|
| 1 | 提示词记忆段（§4.2）；`memory_save` 描述与 `name`；解除拒写；钩子 400；`progress_update` | 中 |
| 2 | 界面归并折叠行、头行标题、统计单列；IM 统计同步 | 小到中 |
| 3 | 汇报缺失兜底 | 小 |
| 4 | 真机两会话脚本；记录率基线 | 小 |

## 7. 风险

| 风险 | 对策 |
|---|---|
| 记录噪音、重复条目 | 按名更新、同题更新、提示词「一条一事实」、折叠行可见可撤（对 agent 说「忘掉 X」） |
| 日常会话公共层 3000 字硬顶，记录变多更快触发压实 | 目标场景是项目会话（分区文件不限大小）；日常会话靠压实器 |
| 空记忆的新用户没有风格示范 | 提示词带两个示例条目 |
| GLM 不照提示词做 | 每项都是工具调用，记录率可量；不够时先调示例与措辞，再考虑开放问题 3 |
| 示例语言 | 示例随主要用户群给中文，条目本身用用户的语言写 |
| 钩子放大后注入变长 | 50 条 × 400 字封顶，超过走前 50 条 |

## 8. 落地现状（2026-12-02，均在工作区未提交）

| 项 | 状态 |
|---|---|
| 解除拒写、按名更新、钩子 400 | 已落码，测试随改 |
| `progress_update` 及登记、门禁只读档 | 已落码 |
| `memory_save` 描述改写、`name` 参数 | 已落码 |
| 提示词记忆段（§4.2 全部：所有者句、时机、示例、记账静默） | 已落码 |
| 收尾蒸馏放开凭证（仍在 `session.end` 触发） | 已落码 |
| 界面：回合末「记录 N 条 · 移除 K 条 · 台账 +M」折叠行（`RecordRow`，点开列标题）；记忆家族头行带标题，`progress_update` 头行显示各段计数；自动轨回执落 `record` 条目一并计数；回合统计剔出记账、单列「记录 N 条」，IM 摘要条同源 | 已落码 |
| 汇报缺失兜底 | 已落码；7 个循环测试加 1 个辅助函数用例；判据按 §2.1 证据改为看全回合 |
| 会话级计划清单（§4.8）：`todo` 工具与四处登记、提示词 Plans 段、`run_todo`、收口未完成项提醒（常量开关）、回合内计划块 | 已落码；`plan.rs` 4 个单元用例、循环 8 个用例 |
| 记录率基线 | 未量 |
| 真机两会话脚本 | 未做（需真模型） |

## 9. 开放问题

1. ~~**台账合并的密钥脱敏是否一并放开。**~~ 已定（2026-12-02）：**不脱敏**。`status.rs` 合并不再丢弃带密钥特征的条目，合并统计去掉脱敏计数，`progress_update` 回执与本地事件行同步；旧用户级记忆迁移时的同类过滤一并去除（迁移时静默丢条目等于升级后凭空少一条记忆）；密钥特征扫描函数已无使用者，删除。
2. **日常会话里长内容放不下**（公共层单行 ≤80 字）是否要解决。要解决就是「用户级要不要有文件分区」，牵涉 D23 的换制决定，不在本篇。
3. **用户消息检测器要不要做。** 推荐先量记录率；偏低再加，且只加在用户消息那一轮的开头。

## 附录 A · 本轮咨询其余结论（供排期，不在本篇范围）

- **问题 4（长回合中途停止）**：真机现场是三条 8011（鉴权失败、断流、网关不可达）；韧性层五提交已落 master（`3e7ce96` → `4fc0b83`）。未做：静默截断路径（上游干净 EOF 无结束原因 → 网关补 `[DONE]` → 运行时缺省当正常完成）、完成度门与收尾纪律（汇报缺失兜底是其中最小的一项）。
- **地基缺陷**：历史里的工具调用回放给模型时 `arguments` 恒为空串（`to_chat_messages`，子 agent 循环两处同款），tool 消息 id 与 assistant 侧不一致。未修，建议最先修。
- **问题 1（子 agent 少触发）**：提示词无委派段；工具描述要求「回合开头决定」；类型表只有一种。方案：加委派段、描述改成任何时刻适用、拆成只读探查与通用可写两类。待拍板。
- **问题 3（临时文件污染项目）**：项目会话的 [Project] 行只有路径。方案：仓外草稿区登记为可写根，[Project] 行补一句产物分流，收尾列出本轮新建文件。待拍板（仓外还是仓内）。
