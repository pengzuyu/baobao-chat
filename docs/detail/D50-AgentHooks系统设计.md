# D50 · Agent Hooks 系统设计（回合生命周期挂钩）

> 2026-12-14。起因：内网代码记录工具 eb-tracker（`172.16.105.101:3010/claudecode/eb-tracker`，codelog）靠**宿主 hooks**
> 记录每个人的 agent 使用情况——给 Claude Code 注册 SessionStart / UserPromptSubmit / UserPromptExpansion / PostToolUse / Stop
> 五个事件，stdin 读 JSON、本地 JSONL 落盘、Stop 时防抖直推 git；zcode / Cursor / T3 Code 各接一套，Codex / Antigravity 没有
> hook 只能回放会话文件。BaobaoChat 的本地 Agent 运行时目前**没有任何 hook 机制**：D22 §0 决策 5 给插件预留的
> `hooks/hooks.json` 至今「校验合法、执行忽略」（OQ-4），同类记录器接不进来，团队也没法在回合生命周期上做确定性管控
> （拦危险命令、编辑后 lint、收口前自检）。
> 参考：Claude Code hooks 公开契约（事件名 / stdin 字段 / 退出码 / `hookSpecificOutput` JSON 输出 / matcher / `async` / `timeout`）；
> eb-tracker 适配五个宿主踩出来的坑（`docs/best-practices/*.md`：缺脚本不得阻塞宿主、Windows `python3` 不在 PATH、带空格路径
> shellQuote、配置 schema 严格白名单、身份而非路径识别自家 hook、网络不在 hook 同步路径）。
> 口径：**契约对齐 Claude Code hooks、执行面在 Runtime 回合线程内、默认 fail-open、不越过高危确认**。本篇只做设计不实现。
> 范围：**只定平台侧 hooks 契约与执行面**；各记录器 / 工具的适配（如 eb-tracker 接入 BaobaoChat）不在本篇，后续另议（2026-12-14 用户口径）。
> 核对：Claude Code 侧已按官方文档逐条核对（2026-12-14 二修），与本宿主的语义差异只剩 §2.1 末列出的四处。

## 0. 设计决策

| # | 决策 | 理由 | 被否方案 |
|---|---|---|---|
| 1 | **契约对齐 Claude Code hooks**：事件名（PascalCase）、stdin 公共字段（`session_id` / `cwd` / `transcript_path` / `hook_event_name`）、退出码 0 / 2 / 其它、stdout JSON（`hookSpecificOutput.{hookEventName, permissionDecision, permissionDecisionReason, updatedInput, additionalContext}`、`decision`、`reason`）全部沿用；本宿主新增字段一律 `bbc_` 前缀；工具名与顶层参数名经**兼容层**归一成 Claude Code 形态（`edit_file`→`Edit{file_path, old_string, new_string}`、`run_command`→`Bash{command}`、`mcp.s.t`→`mcp__s__t`，别名加键不删键；**单一形态无开关**——`updatedInput` 回写时别名键反向覆盖原生键）| eb-tracker 等现成 hook 脚本零改动接入（它只认 `tool_name` / `tool_input.file_path` / `new_string` / `prompt` / `cwd` / `session_id`）；内网同事已在 Claude Code / zcode / T3 Code 上积累过 hook 写法；匹配器 `Edit\|Write`、参数读 `file_path` 是社区 hook 的通用写法，不归一就全失效 | 自定一套事件名与字段（每接一个记录器都要写适配层）；只给原生工具名（现成 hook 的 matcher 与参数读取全部落空，等于让每家工具各自适配 BaobaoChat）；compat / native 双模式开关（两套行为测两遍；表外工具本就保留原名，开关没有独立价值） |
| 2 | **执行面在 Runtime（bbrt）**：`HookRunner` 挂 `LoopDeps`，决策型事件在回合线程内**同步**等结果；配置由 Runtime 自扫（用户级 `eco/hooks.json` + 插件 `hooks/hooks.json`；项目级 `<workspace>/.bbc/hooks.json` 先不做），每回合入口按 mtime 重扫；壳只写（P1 设置页）对 `eco/hooks.json` 的结构化改写（写前 `.bak` 备份），只做展示（P2 项目级落地时再加信任表 `eco/hooks-trust.json`） | PreToolUse 拒绝、UserPromptSubmit 上下文、Stop 续跑都是步循环热路径上的决策点，必须与回合同进程同语义（停止时一并中止、WAL 顺序对齐）；技能索引已是 Runtime 自扫 `eco/skills` 与 `eco/plugins/*/skills` 的先例（`bbrt/src/main.rs:1296`）；MCP 走壳装配是因为要掺 secrets，hooks 装配期不需要 | 壳侧执行（每个事件点一次协议往返、决策延迟进回合、崩溃恢复时序对不齐）；壳合并后经 `hooks.config` 帧下发（多一帧协议、多一处装配，与技能装配两套口径） |
| 3 | **P0 事件 7 个**：SessionStart / UserPromptSubmit / PreToolUse / PostToolUse / Notification / Stop / SessionEnd；SubagentStop、PreCompact 与 steer 注入触发 UserPromptSubmit 列 P1 | 覆盖 eb-tracker 的四个内容级事件与社区三类最佳实践场景（拦命令、编辑后处理、收口自检）；SubagentStop 要接 `subagent.rs` 步循环、PreCompact 对本宿主只有观察价值（阻断压缩会直接撞 8010），不卡 P0 | 一次上齐 Claude Code 全部事件（PostToolUseFailure / UserPromptExpansion / SubagentStart / PreHookExecution 在本宿主无对应语义） |
| 4 | **默认 fail-open**：exit 2 与 JSON 决策才是阻断；其它非零、超时、缺解释器、stdout 非法 JSON 一律按「非阻断错误」处理（记 WAL + 工作台可见，不喂模型、不影响回合）；超时杀进程树 | eb-tracker ee637d3 的教训：Cursor 把 exit 2 当故意阻断，缺一个核心脚本就冻结 IDE——hook 是旁路不是依赖 | fail-closed（hook 一坏整个 Agent 不可用；企业策略场景另给 per-hook `onError: block` 选项列 P2） |
| 5 | PreToolUse `allow` **不越过高危确认**：效力 = 跳过权限提示（等同用户点一次「允许」，scope=call），消掉 gate Confirm 与 read_access 敏感读审批；danger rules 双重确认不豁免、deny / ask 规则仍评估；`ask` 把 Allow 升为 Confirm，无人值守会话按 `deny`；`deny` 恒 `Blocked{8060}`；`updatedInput` 整体替换输入后**重新脱敏、重新定级、重新过 gate**；`ask_user`（`AskUserQuestion`）须 `allow` + `updatedInput`（答复）同时给才跳过提问 | 与 Claude Code 同口径：其 `"allow"` "skips the permission prompt, except for actions no mode auto-approves"，"Deny and ask rules are still evaluated regardless of what the hook returns"——本宿主 danger 双确认就是「任何模式都不自动批准」那一类；装插件 = 明示放权给它的 MCP server，hook 自动放行若无例外就是隐式提权 | hook `allow` 无例外放行（含 danger 双确认）；`defer`（结束回合等外部答复，本宿主无对应语义） |
| 6 | 同一事件匹配到的 hooks **并行拉起、全部等齐**；决策合并 deny > ask > allow（Claude Code 同序 deny > defer > ask > allow，本宿主无 `defer`）；`updatedInput` 多于一个来源时全部忽略并记冲突；`additionalContext` 按注册序拼接；相同 handler 在多份配置文件里重复只跑一次、**插件副本独立运行**（Claude Code 同规则）；`async: true` 不等、不参与决策 | 串行把延迟叠加（python 起停 ~100ms 级 × N）；去重防同一 handler 在多份配置里双写，插件副本独立是让插件不因用户恰好配了同一条而失效；async 给纯记录型 hook 零等待（eb-tracker 的 PostToolUse / Stop 正是该类型） | 串行执行（顺序可预测，但热路径延迟 × N）；按来源优先级只跑最高一源（团队策略与个人偏好无法叠加）；跨插件也去重（与 Claude Code 不一致，且会让插件 hook 悄悄失效） |
| 7 | Stop 阻断**连续 8 次上限、模型每调一次工具即重置计数**（Claude Code 同值同规则，`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` 同名可调），超出忽略下一次 block 并落 `hook.limit`；续跑形态 = 现有 harness note（push 一条 `HARNESS_NOTE_PREFIX` user 轮 + `continue`） | 防「Stop hook 阻止→模型再跑→再阻止」互触发烧 token；按「调工具重置」而非按回合计——Stop hook 让模型真干了活（调了工具）就不是死循环，不该被截；harness note 是现成的「步界 push user 轮再 continue」机制（计划提醒 / 汇报兜底同款，`loop_runner.rs:1949-1985`） | 无上限（依赖 hook 作者自律）；每回合固定 3 次不重置（hook 合法地连续两三次要求补做也会被截）；新造「续跑回合」协议（D49 归还前续跑是会话级、Stop hook 是回合内，复用步界续跑最省） |
| 8 | 安全面三条硬线：① hook 进程**不进 bbrt-sec 沙箱**、不注入 `secrets.env`（与 stdio MCP server 同级：用户显式配置的可信代码，文档明示）；② **项目级 hooks 先不做**（2026-12-14 拍板；「公司项目要 hooks、个人项目不要」用公司分发的插件 + 脚本按 `git remote` 早退覆盖）——方案与信任表设计留在 §3.1，将来要做时默认不生效、`.bbc/hooks.json` 需用户在工作台确认信任（按内容哈希记 `eco/hooks-trust.json`，变更后重认）；③ **插件 hooks 随插件启用即生效**（2026-12-14 拍板「启用则生效」），安装确认页与详情页逐条披露（事件 × matcher × 命令原文），可在用户级 `disabled` 单关 | 「clone 一个仓库就被执行任意命令」是项目级 hooks 的头号风险；插件进市场有管理员审核（D22 决策 7）+ 披露 + 可关，与 MCP server 的信任模型一致 | 项目级免信任直接跑；插件 hooks 默认关（「装好即用」被打断，且 MCP server 已是更大的权限面，单独卡 hooks 不成比例） |
| 9 | 可观测性进 WAL 与过程区：每次触发落 `hook.run{event, hookId, source, exit, decision, durationMs, timedOut, reason≤2KB}`（stdout 正文不落）；阻断 / 注入 / 改参各落 `hook.blocked` / `hook.context{chars, preview≤200}` / `hook.rewrite`；协议 additive `HookEvent` + `HistoryItem::Hook`，工作台过程区出「hooks」折叠组、工具卡红条「被 hook 阻止 · 8060」 | hook 是用户配置的旁路代码，出错必须看得见（否则「装了没反应」无从排查——D46 语音包同款教训）；prompt 与工具输出已在 `user.text` / `tool.call` 行各有一份，hook 输出再落一遍是放大泄露面 | hook stdout / stderr 全量落 WAL |
| 10 | **所有回合入口同链路**：工作台、IM 嵌入、定时任务、事件唤醒、外部 Agent（MCP `bbc_agent_chat`）触发的回合都跑 hooks（都经 `run_turn_with`）；stdin 带 `bbc_session.origin` 与 `unattended` 供 hook 自判 | eb-tracker 要的是「所有人、所有使用方式」的记录；只跑工作台会话口径残缺 | 仅工作台会话跑 hooks |
| 11 | 新错误码两个：**8060** 工具调用被 hook 阻止（`blocked_code`，`fatal:false`）；**8061** hooks 配置非法（加载期，`fatal:false`，跳过该源并提示） | 8020–8028 已被沙箱域占满；8030–8035 / 8050–8055 退役码位不复用（14 篇 §7 规则）；取整段 806x 便于后续扩展 | 复用 8002（「工具未授权」语义不符，红条文案要区分「用户拒绝」与「hook 阻止」） |

## 1. 现状与缺口

- **运行时没有通用 hook 机制**。全仓 grep `hook / lifecycle / observer / on_event / callback`，唯一命名带 hook 的回调是 `journal_hook`
  （`bbrt-tools/src/builtin/mod.rs:63`，只用于沙箱违规审计，生产装配 `None`）。可借用的现成缝：① `EventLog` trait
  （`bbrt-session/src/loop_runner.rs:198`）——所有生命周期写点都经 `deps.wal.append(...)`，本身就是观察者缝；② 单一事件出口
  `emit()`（`:3779`）；③ harness note——运行时向 `history` 推 `Round::User` 再 `continue` 的三处先例（计划提醒 `:1949`、
  汇报兜底 `:1973`、台账收尾 `:2150`），压缩按 `HARNESS_NOTE_PREFIX` 跳过它们。
- **生命周期锚点**（本篇全部插入点的真值，行号以当前 `loop_runner.rs` / `manager.rs` 为准）：

| 生命周期点 | 位置 | 现有副作用 |
|---|---|---|
| 会话启动 | `SessionManager::start`（`manager.rs:191`），WAL `session.start` `:300` | 崩溃恢复 `bbrt_session::recover`（`bbrt/src/main.rs:427`）→ `restore_history`（`loop_runner.rs:3531`） |
| 回合入口 | `run_turn_with`（`:1146`）：WAL `turn.start` `:1181`、`user.text` `:1196`、`history.push(Round::User)` `:1212` | steer 续跑 `run_turn_steer_continuation` `:1315`（不写 `user.text`） |
| 步界 / 压缩 | `run_steps` `:1345`；`compact(...)` `:1474`，WAL `compaction.done` `:1509` | — |
| 工具调用 | `ToolCall` 事件 + WAL `tool.call` `:2022-2033` → `run_tool` `:3135`（专用分流 `:3144-3165` → gate `tools.check` `:3176` → 审批等待 `:3185-3325` → `execute_allowed` `:3333`）→ 结果三态 emit `ToolResult` `:2082/2098/2113`、WAL `tool.result` `:2131`、`history.push(Round::Tool)` `:2139` | 结果截断由各 builtin 自带上限，无统一 `clamp_summary` |
| 审批 / 提问 | `PermissionRequest` emit `:3202`（WAL `permission.request` `:3217`）；clarify.request `:3437` | 1s 轮询中断旗 |
| ④ 无工具收口 | `:1922-1986`（steer drain `:1937-1945` → 计划提醒 → 汇报兜底 → `break` `:1986`） | 只接 `finish=Stop` 且未中断 |
| 回合收口 | `finish_turn` `:2489`：`TurnStop` 终值 `:2505`、WAL `turn.limit` `:2517` / `turn.truncated` `:2524` / `turn.end` `:2532` | — |
| 会话结束 | `SessionManager::end`（`manager.rs:821`）→ `SessionRunner::end` `:3507`，WAL `session.ended` `:3511` | 之后 `distill_memories` |
| 子 agent | `run_probe`（`subagent.rs:257`）步循环 `'probe` `:359`，结束 WAL `subagent.event` `:627` | 无审批等待，靠 kind 过滤工具面 |

- **插件侧只做了预留**：清单 `hooks` 字段指向 `hooks/hooks.json`，服务端「可解析即通过、不执行」（D22 §1.2 / §2 表 / §3.3-6），
  开放问题 OQ-4「hooks 执行与事件总线 · 阶段二」。注意 hooks ≠ D48 事件总线：事件中心是**外部事件唤醒会话**（入站），
  hooks 是**回合内部生命周期点的出站调用**，两者正交，OQ-4 里「随事件总线立项」的关联不成立，本篇独立收口。
- **参照物 eb-tracker 需要宿主给什么**（`codelog-core/codelog.py`，逐字）：`session` 子命令读 `cwd` / `session_id` / `source` /
  `transcript_path`（只用来找旧 session_id 继承锚定）/ `ts` / `author`；`posttool` 读 `cwd` / `session_id` / `tool_name`（或 `tool`）/
  `tool_input.{file_path, content, new_string, edits[].new_string, old_string, skill, args, command, questions}` /
  `tool_response.{annotations, answers}`；`prompt` 读 `cwd` / `session_id` / `prompt`；`stop` 读 `cwd` / `session_id`。它**从不主动 exit 2**，
  只输出 `hookSpecificOutput.additionalContext`；人 = `~/.claude/codelog/identity.json` > `git config user.name`，项目 = git toplevel；
  token 级用量不走 hook，靠 TokenTracker 被动扫 `~/.claude/projects/<cwd>/<sid>.jsonl` 的 `message.usage` 行。
- **缺口清单**：① 没有 hook 执行器与配置装载；② 没有 Claude Code 形态的 stdin（工具名 / 参数名都不一样）；③ `transcript_path` 无对应物（会话在 SQLite，不落 JSONL；平台侧只留契约占位，§9）；④ 插件 `hooks.json` 不执行；⑤ 记录器需要的「人」身份 RT 侧没有现成出口
  （uid 在数据根目录名里，display_name 在壳）。

## 2. Claude Code hooks 契约的取与舍

### 2.1 逐件对照

| 件 | Claude Code | 本设计 |
|---|---|---|
| 配置来源 | 7 层：用户 `~/.claude/settings.json` / 项目 `.claude/settings.json` / 项目本地 / 托管策略 / 插件 `hooks/hooks.json` / 技能 frontmatter / 子 agent frontmatter；各层**合并**不覆盖；交互会话里所有 settings 层的 hooks 都受**工作区信任闸门**（文件夹未信任前连用户级也不跑） | P0 用户级 + 插件；项目级先不做（已拍板，真做时带信任确认）；托管策略 P2；不做 frontmatter hooks；不设工作区信任闸门（用户级是用户自己的配置，P0/P1 没有「clone 即执行」面） |
| 事件 | 35 个（附录 A）：按会话 SessionStart / SessionEnd；按回合 UserPromptSubmit / Stop / StopFailure / Interrupt；按工具调用 PreToolUse / PostToolUse（另有 PostToolUseFailure / PostToolBatch / PermissionRequest / PermissionDenied / SubagentStart / SubagentStop）；外加压缩前后、模型切换前后、配置 / 目录 / 文件变化、worktree、elicitation 等 | P0 七个同名事件；P1 SubagentStop / PreCompact / PostCompact / Interrupt；其余按附录 A 的「不做 / P2 评估」 |
| hook 类型 | `command` / `http` / `mcp_tool` / `prompt` / `agent` | 只取 `command`（进程外、可审计；prompt / agent 型要再进模型，成本与不可预期性高；http / mcp_tool 型 P2 评估） |
| matcher | 事件下正则匹配 `tool_name`；SessionStart 匹配 `startup\|resume\|clear\|compact`；Notification 匹配通知类型；PreCompact 匹配 `manual\|auto` | 同；Notification 取 `permission_prompt\|clarify_prompt`；SessionStart 取 `startup\|resume` |
| stdin | 公共 `session_id` / `prompt_id` / `transcript_path` / `cwd` / `permission_mode` / `hook_event_name` / `agent_id` / `agent_type` / `effort` / `scratchpad_dir` + 事件专属字段 | 同 + `bbc_*` 扩展；`permission_mode` 映射成 Claude Code 取值（`default` / `acceptEdits` / `bypassPermissions`），原值在 `bbc_permission_mode`；`prompt_id` / `agent_*` 随 P1；`transcript_path` 恒为空串（契约占位，§9） |
| 退出码 | 0 成功 · 2 阻断（stderr 回模型或提示用户，按事件）· 其它非零 = 非阻断错误 | 同（§3.3） |
| JSON 输出 | `decision`（仅 `block`）+ `reason`、`systemMessage`、`continue` / `stopReason`、`terminalSequence`；`hookSpecificOutput.{hookEventName, permissionDecision(allow / deny / ask / defer), permissionDecisionReason, updatedInput, additionalContext, updatedToolOutput, …}` | 同（`systemMessage` → 工作台提示）；不做 `continue:false`（终止整轮——本宿主回合语义由停止钮承担）、`terminalSequence`、`defer`；`updatedToolOutput` P2 评估 |
| 执行 | 同事件多 hook 并行；相同 handler 跨 settings 文件只跑一次、插件副本独立；`async: true` 后台不阻塞、**不 enforce timeout**；`timeout` 秒默认 **600**（UserPromptSubmit / Interrupt / 模型切换前后 30，SessionEnd 共享 1.5s 预算）；`onFailure: continue\|block` | 并行与去重同；`timeout` 默认 **60**、1–600 夹取（差异 ②）；async 并发上限 4、队列 64、硬上限 300s（差异 ③）；`onFailure: block` P2（fail-closed 选项） |
| 环境 | `CLAUDE_PROJECT_DIR` | `BBC_PROJECT_DIR`，同时给 `CLAUDE_PROJECT_DIR` 同值别名 |
| PreToolUse `allow` | 跳过权限提示，**但「任何模式都不自动批准的动作」不跳、deny / ask 规则仍评估**；`updatedInput` 整体替换输入并按新输入重判权限 | 同口径（决策 5）：本宿主 danger 双确认即「任何模式都不自动批准」那一类 |
| Stop | `decision: block` + `reason` 续跑；stdin `stop_hook_active`；**连续 8 次续跑上限、模型调工具即重置**（`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`） | 同（决策 7） |
| shell | `bash`（Windows 走 Git Bash、macOS / Linux 走 `sh`）/ `powershell`；默认 bash，Windows 无 Git Bash 时默认 powershell；另有 `args[]` exec 形态免 shell | 同取值：unix `sh -c`、Windows 默认 `powershell -NoProfile -NonInteractive -Command`；`args[]` exec 形态 P2；Windows `CREATE_NO_WINDOW` |
| 总开关 | `disableAllHooks` | 同 |

与 Claude Code 的全部语义差异只有四处（其余照搬）：① `transcript_path` 恒空串（会话在 SQLite，不落 JSONL）；② `timeout` 默认 60s 而非 600s（桌面端同步 hook 卡 10 分钟不可接受；1–600 可配）；③ async hook 有 300s 硬上限与并发池 4 / 队列 64（Claude Code 不 enforce，桌面端不能无限堆后台进程）；④ PreCompact 不阻断压缩（自动压缩被阻会直接撞 8010）。只做 `command` 型、P0 七事件属分期不属语义。四处都是**宿主默认值 / 资源边界**，不是契约形状——hook 脚本的写法与在 Claude Code 下完全一样，只在「卡住的 hook 多久被杀、后台堆多少、压缩能不能拦、能不能读转录文件」四个边界上体感不同。

> Claude Code 侧口径已按官方 hooks 文档核对（2026-12-14 拉取 code.claude.com/docs/en/hooks，本地留档 `out/research/hooks-docs.md`）：35 个事件、5 种 hook 类型、7 层配置位置；全事件对照见附录 A，逐字定义以官方为准。

### 2.2 最佳实践 → 宿主义务

Claude Code 文档给 hook 作者的最佳实践，一半其实是宿主义务；本设计把它们落到运行时而不是只写进作者指南：

| 最佳实践（作者侧） | 宿主落实（本篇） |
|---|---|
| matcher 要具体、无关输入早退 | 没有匹配 hook 的事件点零开销（不 spawn）；每回合入口才做 mtime 比对 |
| 用结构化 JSON（exit 0 + JSON）而不是 exit 2 做控制流 | JSON 决策优先级高于退出码（§3.3） |
| 把 `tool_input` / `tool_response` 当不可信数据 | stdin 里 `tool_input` 已脱敏（`mask_and_digest` 同口径，secret 类 `••••`）；作者指南明示 |
| 失败要安全、加超时 | 默认 fail-open + 超时杀树 + async 硬上限 |
| 并发 hook 自己加锁、自己去重 | 宿主去重相同命令；每条 `hook.run` 带 `hook_id` + 事件 + `call_id`，作者可据此幂等 |
| 用 `CLAUDE_PROJECT_DIR` 定位项目文件 | cwd = 项目目录；`BBC_PROJECT_DIR` / `CLAUDE_PROJECT_DIR` 都给 |
| `additionalContext` 上限 10,000 字符 | 同上限：单 hook 10,000 字符、单事件合计 20,000，超出截断并标记（Claude Code 超限是落文件 + 2,000 字预览，本宿主截断即可） |
| 不要把不想进转录的敏感数据写进 stdout | stdout 正文不落 WAL；只有 `reason` ≤2KB 进模型与 WAL |
| 插件 hook 要审阅再启用 | 安装确认页逐条披露（决策 8-③） |
| hook 脚本缺失不得阻塞宿主（eb-tracker ee637d3；Claude Code 的缺脚本启发式） | Stop 的 exit 2 若 stdout 为空且 stderr 含 `No such file` / `can't open`（大小写不敏感）→ 按非阻断错误处理（Claude Code 同款） |

## 3. Runtime 设计

### 3.1 配置模型与多源装配（`HookIndex`）

用户级 `eco/hooks.json`（与 `secrets.env`、`event-sources.json` 同级；`eb-tracker init` 一类工具的目标文件）：

```json
{
  "version": 1,
  "disableAllHooks": false,
  "disabled": ["plugin:gitlab-events@1.3.0#PreToolUse[0].hooks[0]"],
  "hooks": {
    "PostToolUse": [
      { "matcher": "Edit|Write|Bash",
        "hooks": [
          { "type": "command",
            "command": "python3 -c \"<launcher>\" \"<pkg>/codelog-core/codelog.py\" posttool --source baobaochat",
            "timeout": 15, "async": true, "statusMessage": "记录代码变更" }
        ] }
    ],
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "python3 \"$BBC_PROJECT_DIR/.bbc/hooks/no_force_push.py\"", "timeout": 10 }] }
    ]
  }
}
```

| 来源 | 位置 | 生效范围 | 装配 |
|---|---|---|---|
| 用户级 | `{数据根}/u-<uid>/eco/hooks.json` | 该用户全部会话 | Runtime 自扫；P1 设置页做结构化改写（写前 `.bak.<iso>`） |
| 项目级（先不做） | `<workspace>/.bbc/hooks.json`（随仓库提交） | workspace 等于该目录的会话 | **用途是这个仓库自己的规则跟着代码走**（例：改了 `server/*.go` 必须 gofmt、改了迁移文件必须跑某个脚本），由维护仓库的人随代码一起评审和演进，新人 clone 下来零安装即生效；「公司项目要 / 个人项目不要」只是它能顺带覆盖的粗分法，那种按归属的切分用插件 + 脚本判 `git remote` 就够。真做时：Runtime 在会话启动时读取，**sha256 查 `eco/hooks-trust.json`**；未信任 → 跳过并 emit `HookEvent{Skipped: untrusted}`，壳出信任提示 |
| 插件 | 清单 `hooks` 字段指向的 `hooks/hooks.json`（D22 §1.2，缺省目录自动发现） | 插件启用期间全部会话 | Runtime `scan_plugins`（`bbrt-session/src/plugins.rs:47`）同一代际读出；`${PLUGIN_ROOT}` 装配期替换（MCP 同款）；启停 / 卸载随插件 |

- **hook 身份**：`hook_id = <source>#<Event>[<组下标>].hooks[<条下标>]`，source ∈ `user` / `project` / `plugin:<id>@<ver>`；可选 `id` 字段覆盖
  （eb-tracker「身份而非路径识别自家 hook」同款——重装 / 迁移目录后 `disabled` 仍指得到）。`disabled` 列表可关任何来源的单条。
- **字段校验**（每源独立，失败即 **8061**：跳过该源、落 `hook.config_error{source, message}`、emit `HookEvent` 提示，不影响其它源）：
  `type` 必须 `command`；`command` 非空 ≤8KB；`matcher` 正则可编译；`timeout` 1–600 夹取、默认 60（差异 ②）；`async` 与 SessionStart / UserPromptSubmit
  组合时允许但标注「仅记录」（上下文注入不可等）；单源 hook 条数 ≤64。
- **快照与重扫**：`run_turn_with` 入口对已启用源做 mtime / size 比对（≤3 次 stat），变更即重扫；回合内配置恒定（与会话内 `skills_gen`
  代际快照同口径）。插件装卸走壳既有 `tools.reload{Plugin}` 顺带重扫；P2 项目级落地时再新增 `ToolsReloadReason::Hook` 给信任表变更用。
- **兼容层**（单一形态，无开关；决策 1）：别名**加键不删键**——`tool_input` 同时含 `path` 与 `file_path`；`updatedInput` 回写时
  别名键反向覆盖原生键（`file_path`→`path`、`old_string`→`old`、`new_string`→`new`），其余键原样。别名表：`edit_file→Edit{path→file_path, old→old_string, new→new_string}` · `write_file→Write{path→file_path}` ·
  `read_file→Read{path→file_path}` · `run_command→Bash` · `glob_files→Glob` · `grep_files→Grep` · `http_fetch→WebFetch{url}` ·
  `todo→TodoWrite` · `ask_user→AskUserQuestion`（嵌套结构不改）· `spawn_subagents→Task` · `skill→Skill` · `mcp.<s>.<t>→mcp__s__t`；
  其余（`secret_*`、`memory_*`、`progress_update`、`task.wait`、`subagent.*` 控制、`list_dir`、`session_search`…）原样。表外新工具默认原生名。
- **hook 进程环境**：继承 Runtime 进程 env + `BBC_PROJECT_DIR`（= 会话 workspace，空 workspace 回落用户工作空间）· `BBC_SESSION_ID` ·
  `BBC_HOOK_EVENT` · `BBC_HOOK_ID` · `BBC_DATA_DIR` · `BBC_HOST=baobaochat` · `BBC_HOST_VERSION` · 插件 hook 另给 `BBC_PLUGIN_ROOT`；
  另给 `CLAUDE_PROJECT_DIR` 同值别名。**不注入 `secrets.env`**（决策 8-①）；cwd = `BBC_PROJECT_DIR`。带空格路径 shellQuote
  （eb-tracker `codelog-hook.js:37-39` 教训）。

### 3.2 事件、触发点与输入输出

stdin 公共字段（所有事件）：`session_id` · `hook_event_name` · `cwd` · `transcript_path`（恒空串，契约占位）· `permission_mode`（映射成 Claude Code 取值：`default` / `acceptEdits` / `bypassPermissions`，原值在 `bbc_permission_mode`）· `prompt_id`（P1）· `agent_id` / `agent_type`（P1 子 agent 范围）· `bbc_host` / `bbc_host_version` · `bbc_hook_id` · `bbc_session{origin: workbench\|embedded\|task\|event\|ext, unattended, workspace}` ·
`bbc_turn{index, step}` · `bbc_user{uid}`（display_name P1 由壳经 `session.start` 透传）。

| 事件 | 触发点 | matcher | 事件专属 stdin | 效果（exit 2 / JSON） | 建议 |
|---|---|---|---|---|---|
| **SessionStart** | `SessionManager::start`，WAL `session.start` 之后、`SessionReady` 之前（`manager.rs:300`） | `startup`（新会话）/ `resume`（崩溃恢复 `restored=true`） | `source`；`bbc_recovery{interrupted_sessions}` | `additionalContext` → 系统提示「hooks 上下文」区（会话级常量，每步随 system 重拼、压缩不丢，合计 ≤8KB）；exit 2 仅提示用户 | 记录型用 `async` |
| **UserPromptSubmit** | `run_turn_with`：WAL `user.text` `:1196` 之后、`history.push(Round::User)` `:1212` 之前 | 无（全部 prompt） | `prompt`；`bbc_attachments{n}`；`bbc_command{name, args}`（斜杠命令展开，P1） | `additionalContext` / exit 0 纯文本 stdout → 紧随用户轮 push 一条 `HARNESS_NOTE_PREFIX` user 轮；exit 2 / `decision: block` → **回合不启动**：系统行「消息未处理：被 hook 阻止 — reason」+ WAL `hook.blocked`，会话保持 idle | — |
| **PreToolUse** | `run_tool` 入口 `:3135`，专用分流之前（`ToolCall` 事件与 WAL `tool.call` 已落，卡片先出） | `tool_name` 正则 | `tool_name` · `tool_input`（脱敏 + 别名）· `tool_use_id` · `bbc_tool{risk, args_masked}` | `permissionDecision: allow` 消 Confirm（§3.5）；`ask` 升 Confirm；`deny` → `Blocked{8060, reason}`；`updatedInput`（整体替换）→ 覆盖 `args_json`、重脱敏重定级重过 gate、WAL `hook.rewrite`；`ask_user` 须 `allow` + `updatedInput`（答复）同时给才跳过提问；exit 2 = deny | 同步；matcher 要具体 |
| **PostToolUse** | `run_tool` 返回后 `:2042`、`ToolResult` emit `:2082` 与 WAL `tool.result` `:2131` 之前 | `tool_name` 正则 | `tool_name` · `tool_input`（最终参数）· `tool_use_id` · `tool_response`（回填给模型的文本）· `bbc_tool_result{ok, executed, exit_code, duration_ms, truncated, blocked_code}` | exit 2 / `block` / `additionalContext` → 追加到回填文本尾部 `[hook: <id>] …`（≤2KB/条，WAL `tool.result` 带 `hookNotes`）；工具已执行，不可撤销；PreToolUse deny 掉的调用不触发 | 记录型用 `async` |
| **Notification** | `PermissionRequest` emit `:3202`；clarify.request `:3437`——即时触发（Claude Code 的 `permission_prompt` 是空闲约 6s 的延迟通知，本宿主无输入空闲判定） | `permission_prompt` / `clarify_prompt` | `message`；`bbc_tool{name, args_masked, request_id}` | 无决策语义（输出只记 WAL）；恒异步不等 | 恒 async |
| **Stop** | ④ 无工具收口段 `:1922-1986`：steer drain（有补充则续跑、不触发）之后、`break` `:1986` 之前；只接 `finish=Stop` 且未中断 | 无 | `stop_hook_active`；`bbc_turn{steps, duration_ms, usage}`；`last_assistant_message` | `decision: block` + `reason` / exit 2 → push `HARNESS_NOTE_PREFIX` user 轮「继续：reason」+ `continue`（连续计次，上限 8、调工具重置；缺脚本启发式见 §3.3）；`additionalContext` 同形态 | 记录型用 `async` |
| Interrupt（P1） | 用户停止收口：`finish_turn`（`report.stop == Interrupted`） | `user` / `system` | `bbc_tool{name, args_masked}`（被中止的在途工具） | 无决策语义（输出与退出码忽略）；恒异步不等 | 恒 async |
| **SessionEnd** | `SessionRunner::end` `:3507`，WAL `session.ended` `:3511` 之后 | `source` = 会话 origin（`workbench` / `embedded` / `task` / `event` / `ext`） | `reason`（`explicit` / `delete`）；`bbc_turns`；`bbc_usage{in, out, cached, calls}`；`duration_ms` | 无决策语义；exit 2 仅提示用户。进程被杀不发 SessionEnd（下次启动 SessionStart 的 `bbc_recovery` 兜底） | 记录型用 `async` |
| SubagentStop（P1） | `run_probe` 结束、`clamp_summary` / `spill_summary` 之前（`subagent.rs:624`） | 无 | `bbc_subagent{run_id, kind, task, steps}` | `additionalContext` 追加到回填报告；block 不做 | — |
| PreCompact（P1） | `compact()` `:1474` 之前 | `manual\|auto`（本宿主恒 `auto`） | `bbc_budget{tokens, limit}` | 仅记录；阻断压缩不做（会直接撞 8010；差异 ④） | 恒 async |
| PostCompact（P1） | `Compaction{done}` emit `:1491`、WAL `compaction.done` `:1509` 之后 | `manual\|auto`（恒 `auto`） | `bbc_compaction{freed_tokens, kept_rounds}` | 仅记录 | 恒 async |

要点说明：

- **PreToolUse 与 gate 的顺序**：hook 在 gate **之前**跑，`updatedInput` 改写后的参数才是 gate 看到的——改写不能绕过审批；`allow` 只是
  把 Confirm 判定按「用户已允许（scope=call）」处理，gate 结果需结构化区分 danger 双确认（`CheckOutcome::NeedConfirm` 加
  `double_confirm: bool`，additive），带该标记的 Confirm 不被 `allow` 消掉。用户按停止时在跑的 PreToolUse hook 一并被杀，
  结果按中断处理（`Blocked{8002}`），不采信半截输出。
- **UserPromptSubmit 的上下文进历史、不进聊天记录**：harness note 是模型可见的 user 轮，UI 不渲染为用户气泡，过程区出 `hook.context` 行
  （预览 ≤200 字）；压缩按 `HARNESS_NOTE_PREFIX` 跳过——hook 上下文只服务当前回合，不污染「最新真实用户消息」判定。
- **Stop 的位置**：放在 ④ 段而不是 `finish_turn`，因为续跑靠 `continue` 回 `'turn` 循环；`finish_turn` 只在真正 `break` 后收口，
  `turn.end` payload 新增 `stop_hook_blocks`。`stop_hook_active=true` 时 hook 作者应自行早退（Claude Code 同约定）；上限对齐 Claude Code：**连续 8 次**续跑后忽略下一次 block（`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` 同名环境变量可调），模型每调一次工具即重置——Stop hook 让模型真干了活的不算死循环；走到上限意味着 hook 条件不可满足或脚本有 bug。
- **无人值守会话**（定时任务 / 事件唤醒）：`ask` 按 `deny`（8060，reason「hook 要求确认但会话无人值守」）；`UserPromptSubmit` 阻断照常生效
  （任务 prompt 被 hook 拒 = 该次运行不启动，`task.run` 记失败原因）。

### 3.3 执行器（`HookRunner`）

```
run(event, input) -> HookOutcome:
  matched = index.match(event, tool_name?)  → 去重（配置文件层相同 handler；插件副本独立）
  sync 组：每条 spawn → 并行等齐（每条独立 timeout）；async 组：投入 AsyncHookPool 立即返回
  单条：`sh -c`（Windows 默认 powershell）拉起，stdin 写 JSON 后关闭；stdout/stderr 各读至 64KB 截断；
        等待 = 100ms 切片轮询（可被 interrupted 旗打断，与 execute_interruptibly 同款）；
        超时 / 中断 → SIGTERM 宽限 1s → SIGKILL 进程组（bbrt-sec launcher 杀树口径 launcher.rs:288 同款）
  解析：stdout 空 → 无决策；可解析 JSON → hookSpecificOutput（hookEventName 不符则忽略）> decision/reason > additionalContext；
        不可解析且 exit 0 → UserPromptSubmit / SessionStart 当纯文本 additionalContext，其它事件只记录；
        systemMessage → 工作台提示；缺脚本启发式：exit 2 且 stdout 为空、stderr 含 No such file / can't open → 按非阻断错误处理
  决策优先级：JSON 决策 > exit 2（stderr 或 reason）> exit 0 文本
  合并：deny > ask > allow；updatedInput 来源 >1 → 全忽略 + hook.conflict；block 任一即 block（reason 以「; 」合并）
```

- `HookOutcome{exit, timed_out, interrupted, decision, reason, additional_context, updated_input, duration_ms}`；每条完成落 `hook.run`。
- `AsyncHookPool`：并发 4、队列 64（满则丢弃并落 `hook.dropped{reason: queue_full}`）、单条硬上限 300s；完成由池线程直接
  `wal.append(session_id, "hook.run", …)`（`EventLog` 是 `Arc`，会话已结束也能落）。
- 输出上限：`reason` / 反馈文本进模型 ≤2KB 一条；`additionalContext` 单 hook ≤10,000 字符（Claude Code 同上限）、单事件合计 20,000（超出截断 + `truncated: true`）。
- 成本口径：无匹配 hook 的事件点零开销；同步 hook 的延迟 = 最慢一条；PreToolUse 同步 hook 建议 matcher 收窄，纯记录一律 `async`。

### 3.4 WAL / 回放 / 崩溃恢复

| 行 | 时刻 | 内容 |
|---|---|---|
| `hook.run` | 每条 hook 结束（含 async） | `event, hookId, source, exit, decision, durationMs, timedOut, interrupted, truncated, reason?`（≤2KB；无 stdout 正文） |
| `hook.config_error` | 装载期 8061 | `source, message` |
| `hook.context` | 上下文注入 | `event, hookId, target: system\|turn\|tool, chars, preview`（≤200） |
| `hook.rewrite` | PreToolUse 改参 | `callId, hookId, argsMasked`（重脱敏后） |
| `hook.blocked` | UserPromptSubmit 阻断 | `hookId, reason` |
| `hook.limit` | Stop 阻断连续超 8 次（调工具重置后仍累计到上限） | `count` |
| `hook.dropped` / `hook.conflict` | async 队列满 / 改参冲突 | `hookId, reason` |

- 回放：`session.history` 投影新增 `HistoryItem::Hook{event, hookId, source, decision, durationMs, summary}`，进过程区；崩溃时在途 hook 丢失，
  已落的 `hook.run` 照常回放。`tool.result` payload 的 `hookNotes` 随既有工具项回放。
- 压缩：hook 上下文轮带 `HARNESS_NOTE_PREFIX`，`compaction.rs` 的「最新真实用户消息」查找自动跳过（现有测试
  `harness_notes_carry_the_prefix_compaction_skips` 覆盖）。

### 3.5 与门控 / 子 agent / 停止 / steer / 事件唤醒的关系

- **门控**：PreToolUse 在 gate 前；`allow` 覆盖 gate Confirm 与 read_access `NeedsApproval`，不覆盖 danger 双确认（Claude Code："Deny and ask rules are still evaluated regardless of what the hook returns"）；`ask` 把 Allow 升 Confirm
  （审批卡 reason 前缀「hook 要求确认：<hookId>」）；改参后一切照常重算。
- **子 agent**：P0 hooks 只在主循环触发（`spawn_subagents` 这次调用本身在主循环照常触发 Pre/PostToolUse）；`run_probe` 步内不触发；P1 SubagentStop
  + hook 级 `scope: "subagent"` 开关。
- **停止 / 中断**：在途同步 hook 被杀、结果不采信；async hook 不受停止影响（已脱离回合）。
- **steer（D49）**：P0 补充指令不触发 UserPromptSubmit；P1 在 `drain_steers` `:1256` 触发（`bbc_steer: true`，阻断 = 丢弃该条 + 系统行，走 D49 决策 5 的可见丢弃口径）。
- **事件中心（D48）**：正交——事件规则唤醒会话后，该回合照常跑 hooks。
- **harness note / 语音提醒 / 审批卡**：Stop 续跑复用 harness note；`Notification` hook 与 D46 语音提醒并行不互斥。

### 3.6 协议与错误码（全部 additive）

| 件 | 变更 |
|---|---|
| `SessionEvent` | 新增 `HookEvent(HookEvt)`；`HookEvt{session_id, event, hook_id, source, phase: started\|finished\|skipped, decision?, exit?, duration_ms?, timed_out, message?}` |
| `RuntimeToHost` | 新增 `HookEvent`（`bridge.rs map_event` 直通）；`TurnEndInfo` 加 `stop_hook_blocks: u8`（`#[serde(default)]`） |
| `HistoryItem` | 新增 `Hook{…}`（`session.history` 投影） |
| `HostToRuntime` | `ToolsReloadReason` 新增 `Hook`（P2，信任表变更用）；`SessionStart` 参数加 `display_name?`（P1，供 `bbc_user`） |
| 壳侧命令 | P1：`hooks_list` / `hooks_set_disabled`（设置页）；P2：`hooks_trust_project{path}`（写 `eco/hooks-trust.json` + `tools.reload{Hook}`） |
| 错误码 | **8060** 工具调用被 hook 阻止（`ToolOutcome::Blocked`，`fatal:false`，reason 带 hook id 与原因）；**8061** hooks 配置非法（加载期，`fatal:false`，跳过该源）——须先登记 14 篇 §7 的 8xxx 行 |

## 4. 插件清单声明（`hooks/hooks.json`）

- 文件格式 = §3.1 的 `hooks` 对象（与 Claude Code 插件 `hooks/hooks.json` 同形 `{"hooks": {"Event": [{"matcher": "...", "hooks": [...]}]}}`），
  清单字段 `hooks` 已预留（D22 §1.2），`${PLUGIN_ROOT}` 装配期替换，claude / zcode 生态包里的 hooks 白拿。
- 服务端校验升级（D22 §3.3 第 6 条「可解析」→ 结构校验，`plugin_validate.go`）：事件名 ∈ P0 集 ∪ P1 集、`matcher` 正则可编译、
  `hooks` 数组非空、`type == command`、`command` 非空 ≤8KB、`timeout` 1–600、条数 ≤64；`hooks` 仍不算「至少一类组件」。
- 披露：安装确认页与详情页列出「挂钩子 N 条：事件 × matcher × 命令原文」（D39 README 渲染处并列）；插件详情页 P1 加「hooks」开关组
  （写用户级 `disabled`）。D22 OQ-4 落 P1 时改注「→ D50」。

## 5. 工作台客户端

- 过程区「hooks」折叠组：每条一行——事件图标、`hook_id`、来源徽标（用户 / 项目 / 插件名）、耗时、结果（通过 / 已阻止 / 已注入上下文 / 已改参 / 失败 / 超时 / 未信任跳过）；默认折叠，只有本会话跑过 hook 才出现。
- 工具卡：PreToolUse deny → 红条「被 hook 阻止 · 8060 · <reason 摘要>」（复用 `blockedCode` 红条）；改参 → 卡头「已改参」徽标，hover 看 `hook.rewrite` 的脱敏后参数。
- 审批卡：hook `ask` 时 reason 前缀「hook 要求确认：<hookId>」；hook `allow` 不出卡。
- 系统行：UserPromptSubmit 阻断 → 「消息未处理：被 hook 阻止 — <reason>」；Stop 续跑 → 过程区「Stop hook 阻止收口（连续第 n/8 次）」；hook JSON 的 `systemMessage` → 顶部 `message.warning` 一次。
- 项目级信任（P2，随项目级 hooks）：会话头 Alert「本项目包含 agent hooks（N 条）· 查看 / 信任并启用 / 忽略」，信任后下一回合生效；内容变更后重新提示。
- 设置页（P1）：「Hooks」卡列用户级与插件 hooks 与启停、「打开配置文件」（P2 项目级落地时并入）；hook 失败 / 超时 / 8061 顶部 `message.warning` 一次（静态 `message`，勿用 `App.useApp()`）。
- IM 嵌入会话：hook 信息只进过程区，不落 IM 卡；语音提醒不因 hook 触发。

## 6. 端到端场景

1. **记录器接入（适配层示例，不在本篇范围）**：eb-tracker / codelog 一类工具只需向用户级 `eco/hooks.json` 写四条——SessionStart
   （`matcher: startup|resume`）、UserPromptSubmit、PostToolUse（`async`）、Stop（`async`），命令形如 `python3 -c "<launcher>" codelog.py <sub>`。
   平台侧保证它读到的字段与在 Claude Code 下同形：`cwd` / `session_id` / `prompt`；`tool_name` 为 `Edit` / `Write` / `Bash` /
   `AskUserQuestion`；`tool_input.file_path` / `new_string`；`tool_response` 答复文本；Stop / SessionEnd 的 `bbc_usage` 汇总。
2. **拦危险命令（公司项目策略）**：公司分发的插件（或用户级配置）PreToolUse `matcher: Bash` → 脚本先查 `git -C "$BBC_PROJECT_DIR" remote get-url origin`，
   不是公司 GitLab 就 exit 0（个人项目自然不生效），是则对 `git push --force` / `rm -rf` 输出
   `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"..."}}
   → 工具卡红条、模型收到 reason 改走普通 push。
3. **编辑后自动 lint**：PostToolUse `matcher: Edit|Write` 同步 → 对改动的 `.rs` 跑 `rustfmt --check`，失败 exit 2 + stderr → 反馈文本追加到工具结果，模型下一步修格式。
4. **需求锚定上下文**：UserPromptSubmit 读 `$BBC_PROJECT_DIR/.codelog/storyid`（或任意项目内锚文件）→ `additionalContext`「当前需求 ID …」→ 进 harness note，模型每步可见。
5. **收口前自检**：Stop hook 检查本回合有 `Edit` 且未跑 `cargo test` → `decision: block`「先跑测试」→ 续跑（模型调了工具，计数重置）；连续 8 次收口都被阻止才 `hook.limit` 收口。
6. **审批提醒外发**：Notification `matcher: permission_prompt` async → 企业微信机器人 / 桌面通知，不进模型。
7. **未信任项目（P2，项目级 hooks 落地时）**：clone 陌生仓库含 `.bbc/hooks.json` → 会话头提示、hooks 不执行；点「信任并启用」后下一回合生效。

## 7. 测试

**Rust**（`bbrt-session` 新增 `hooks.rs` + `hook_runner.rs` 单测，`loop_tests` 集成）：① 配置解析 / 校验（8061 单源隔离）/ 两源合并（P2 三源）/ 去重 / `disabled` /
`disableAllHooks` / mtime 重扫 / `${PLUGIN_ROOT}`；② 兼容层别名表（加键不删键、`mcp.` 改名、表外工具原名、`updatedInput` 反向别名）；③ 执行器假脚本：exit 0 / 2 / 其它、
JSON 决策、非法 JSON、超时杀树、中断杀、async 不等与池上限（4 / 64）、输出截断；④ 集成：PreToolUse deny→8060 且模型可见、allow 消 Confirm 但 danger
双确认仍弹、ask→Confirm、无人值守 ask→deny、`updatedInput` 重脱敏重定级重过 gate（改写成 `rm -rf` 必被双确认）、`ask_user` 仅 allow 无 `updatedInput` 不跳过提问、UserPromptSubmit block 回合不启动、
`additionalContext` 进 harness note 且压缩跳过、PostToolUse 反馈追加与 PreToolUse-deny 不触发、Stop block 续跑、连续 8 次上限与调工具重置、缺脚本启发式（Stop exit 2 + `No such file` 不阻断）、Notification 不阻塞、
SessionStart / End 触发与 `source` matcher、插件 hook 随卸载消失、相同 handler 跨配置文件去重而插件副本独立；⑤ 回放：`hook.run` → `HistoryItem::Hook`。
**客户端**（harness-hooks，headless Chrome）：过程区组 / 红条 / 审批前缀 / 信任 Alert；HEAD worktree 对照确认非假绿。
**真机走查**（沙箱无 GUI）：Windows powershell hook、带空格路径、超长输出截断、Stop 续跑观感、过程区折叠组。

## 8. 落地分期

| 期 | 内容 |
|---|---|
| **P0 Runtime + 用户级** | `HookIndex`（用户级源 + 校验 + mtime 重扫 + 兼容层）+ `HookRunner` / `AsyncHookPool` + 七事件插入点（§3.2）+ gate `double_confirm` 结构化与 allow / ask 合流 + 七条 WAL 行 + `HookEvent` / `HistoryItem::Hook` / `TurnEndInfo.stop_hook_blocks` + 8060 / 8061 登记 14 篇 + 工作台过程区组 / 红条 / 系统行 + 作者指南（`docs/` 新篇：契约、字段、最佳实践、安全提示）+ Rust / TS 测试 |
| **P1 插件 + 补事件** | 服务端 `hooks.json` 结构校验 + 安装确认页 / 详情页披露与开关组 + 插件 hook 随 `scan_plugins` 装配 + SubagentStop / PreCompact / PostCompact / Interrupt + steer 触发 UserPromptSubmit + 斜杠命令 `bbc_command` + `display_name` / `prompt_id` / `agent_*` 透传 + 设置页「Hooks」卡 + 文档同步（08 / 14 篇、D11 §9 事件登记、D22 OQ-4 → D50、09 §6.4 错误码） |
| **P2 按需** | 项目级 `.bbc/hooks.json` + 信任表与 `hooks_trust_project`（已拍板先不做；团队真有「仓库自己的规则」需求时再启用）、托管策略源（管理员下发、不可禁用）、`args[]` exec 形态（免 shell）、per-hook `onFailure: block`（fail-closed 选项）、`if` 过滤、子 agent 步内 hook（`scope: subagent`）、`PermissionRequest` 决策型 / `PostToolBatch` / `StopFailure` / `SubagentStart` / 模型切换前后 / `ConfigChange` / `updatedToolOutput`（附录 A 评估项）、hooks 调试面板（事件日志 / 重放最近输入） |

## 9. 不做清单

- 不做进程内 hook API（JS / wasm）——D22 决策 2 同口径，hooks = 外部命令。
- 不做 compat / native 双模式——兼容层单一形态（决策 1）。
- 不做 transcript JSONL 导出：Claude Code 的 `transcript_path` 是它会话文件本来就落 JSONL 的副产品；本宿主会话在 SQLite，hook 要的数据都在 stdin，`transcript_path` 只是契约占位。被动解析转录属记录器适配层（2026-12-14 用户口径：平台侧只定 hooks，适配后议），需要时另立项。
- 不做 PostToolUseFailure / PostToolBatch 独立事件（失败并入 PostToolUse 的 `bbc_tool_result.ok=false`；本宿主批内串行无「批后」价值）、MessageDisplay / TeammateIdle / CwdChanged / DirectoryAdded / FileChanged / Worktree* / Elicitation* / Setup / PreSkillShellCommand / PermissionDenied（本宿主无对应语义，附录 A）。
- 不做 `defer`、`continue:false`（终止整轮——本宿主回合语义由停止钮承担）、`terminalSequence`；`type: http` / `mcp_tool` / `prompt` / `agent` 与技能 / 子 agent frontmatter hooks 不做；`updatedToolOutput` / `updatedMCPToolOutput` P2 评估。
- 不设工作区信任闸门（Claude Code 对所有 settings 层 hooks 都按文件夹信任）：本宿主 P0 / P1 只有用户自己的配置与经市场审核的插件，没有「clone 即执行」面；项目级 hooks 若将来落地再随信任表一起做。
- 项目级 hooks 先不做（2026-12-14 拍板「先不做项目级」；决策 8-②，方案与信任表设计留 §3.1，团队真有「仓库自己的规则」需求时再启用）。
- 不做 hook 沙箱与网络白名单、不向 hook 注入 `secrets.env`（决策 8-①；显式 `env: {KEY: "${SECRET:k}"}` 映射列 P2 评估）。
- 不做默认 fail-closed、不做 Stop 无限续跑、不做阻断压缩。
- 不建 usage 汇总表（`bbc_usage` 只透传，持久仍在 `assistant.done` 行）、不替代 D48 事件中心与 harness note。
- 不翻译嵌套参数结构（如 `ask_user` 的 `questions` 形态）——别名只到顶层。

## 10. 待拍板与开放问题

| # | 问题 | 建议 |
|---|---|---|
| ~~Q1~~ | ~~插件 hooks 随插件启用即生效还是默认关~~ | **已拍板（2026-12-14）**：启用则生效 + 安装 / 详情页披露 + 可单关（决策 8-③） |
| ~~Q2~~ | ~~兼容层默认 `claude` 还是 `native`~~ | **已收口（2026-12-14）**：完全按 Claude Code 形态，去掉 `native` 开关（决策 1） |
| ~~Q3~~ | ~~Stop 阻断上限 3 次（决策 7）是否合适~~ | **已收口（2026-12-14 二修）**：对齐 Claude Code——连续 8 次、模型调工具即重置、`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` 可调 |
| ~~Q4~~ | ~~transcript JSONL 导出是否需要~~ | **已收口（2026-12-14）**：平台侧不做，属记录器适配层（§9） |
| ~~Q5~~ | ~~项目级 hooks（随仓库走的团队策略，§3.1）是否 P1 就要~~ | **已拍板（2026-12-14）「先不做项目级」**：方案留 §3.1；公司项目与个人项目的区分用插件 + 脚本按 `git remote` 早退 |
| Q6 | 错误码 8060 / 8061 登记 14 篇 §7 | 实施前登记 |
| Q7 | 与 Claude Code 的四处宿主差异（§2.1 末）是否全部保留：① `transcript_path` 空串 ② `timeout` 默认 60s ③ async 300s 硬上限 + 并发池 ④ PreCompact 不阻断 | 建议全部保留（①已拍板；②③是桌面端资源卫生；④防撞 8010） |

## 11. 修订：2026-12-14 用户拍板与答疑后收口

- **Q1 拍板「启用则生效」**：插件 hooks 随插件启用即生效（决策 8-③），披露与可关不变。
- **Q2 去 `native`**：兼容层单一形态——hook 只看 Claude Code 的工具词汇与参数名，表外工具保留原名不是「模式」；`updatedInput` 回写走反向别名（决策 1、§3.1）。
- **Q3 解释**：Stop 上限 3 不是预期会发生 3 次——「Stop hook 阻止收口 → 模型续跑 → 再收口再阻止」每循环一次至少一次模型调用，条件不可满足或脚本有 bug 时才会走到 3，正常 0–1 次；上限值待拍板。
- **Q4 平台侧不做 transcript JSONL**：`transcript_path` 只是契约占位，hook 要的数据都在 stdin；被动解析转录属记录器适配层，移出分期（§9）。
- **Q5 解释**：项目级 hooks = 放在仓库里、随代码走、只对在该仓库工作的会话生效的团队策略（Claude Code 的项目 `settings.json` 同位），与用户级（个人、全项目）、插件级（市场分发、全项目）互补；因「clone 即执行」风险需信任确认。是否 P1 待拍板。
- 范围收窄：本篇只定平台侧契约与执行面，各记录器 / 工具的适配（eb-tracker 接入等）后续另议；§6 场景 1 改标「适配层示例」。

## 12. 修订：2026-12-14 二修（官方文档核对 + 用户答疑）

- **官方文档核对**：拉取 code.claude.com/docs/en/hooks 逐条核对——Claude Code 现有 **35 个事件** / 5 种 hook 类型（`command` / `http` / `mcp_tool` / `prompt` / `agent`）/ 7 层配置位置；首稿「新增四事件」与 `PreHookExecution` 是记忆错误已删，全事件对照见附录 A。
- **Q3 对齐 Claude Code**：Stop 连续续跑上限 8、模型调工具即重置、`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` 可调（首稿拟每回合 3 次不重置）。
- **Q5 顺延 P2**：项目级 hooks 不进 P0 / P1（用户：避免过度设计）；「公司项目要 hooks、个人项目不要」先用公司分发的插件 + 脚本按 `git remote` 早退覆盖，真做时带信任确认。→ **同日再拍板「先不做项目级」**：不进任何期，方案留 §3.1。
- **口径修正**：`allow` 并非「绕过权限系统」——Claude Code 自身也不跳过「任何模式都不自动批准的动作」且 deny / ask 规则仍评估，本宿主 danger 双确认即该类（决策 5 改写）；去重对齐（配置文件层去重、插件副本独立）；`onFailure: block` / `args[]` exec 采用 Claude Code 同名字段；`permission_mode` 映射成 Claude Code 取值；`systemMessage` 进工作台提示；缺脚本启发式照搬；unix shell 对齐 `sh -c`；默认 `timeout` 600 → 本宿主 60（差异 ②）。语义差异收敛为 §2.1 末四处（Q7 待拍板）。

## 附录 A · Claude Code hooks 全事件对照（35 事件，2026-12-14 官方文档）

| 事件 | 触发时机（一句） | 本宿主 | 期 |
|---|---|---|---|
| SessionStart | 会话开始或恢复（source：startup / resume / clear / compact / fork） | 同名（startup / resume） | P0 |
| SessionEnd | 会话终止（reason：clear / resume / logout / prompt_input_exit / other；共享 1.5s 预算） | 同名（source = 会话 origin） | P0 |
| UserPromptSubmit | 提交 prompt 后、处理前（含宿主自发回合） | 同名 | P0 |
| Stop | 主 agent 回合完成（不含用户中断 / API 错误） | 同名 | P0 |
| PreToolUse | 工具执行前 | 同名 | P0 |
| PostToolUse | 工具成功后 | 同名（含失败，见下行） | P0 |
| Notification | 宿主发通知（permission_prompt 为空闲 ~6s 延迟通知） | 同名（即时） | P0 |
| Interrupt | 用户中断结束回合（输出忽略） | 有对应（`finish_turn` Interrupted） | P1 |
| PreCompact / PostCompact | 压缩前（可阻断）/ 后 | 有对应（`compact()` / `compaction.done`）；只记录不阻断 | P1 |
| SubagentStop | 子 agent 结束 | 有对应（`run_probe` 结束） | P1 |
| PostToolUseFailure | 工具执行后失败 | 并入 PostToolUse（`bbc_tool_result.ok=false`） | 不做独立事件 |
| UserPromptExpansion | 用户输入的命令展开成 prompt 前 | 并入 UserPromptSubmit（`bbc_command` 字段） | P1 字段 |
| SubagentStart | 子 agent 派生 | 有对应（`subagent.spawn`） | P2 评估 |
| PermissionRequest | 即将弹权限确认时，可代用户 allow / deny | 有对应（审批点 `loop_runner.rs:3185`）；P0 以 Notification 通知 | P2 评估 |
| PermissionDenied | auto 模式分类器拒绝 | 无对应（本宿主无分类器） | 不做 |
| PostToolBatch | 一批工具调用全部结束、下次模型调用前 | 本宿主批内串行，无「批后」价值 | P2 评估 |
| StopFailure | API 错误导致回合结束 | 有对应（`fail_turn`） | P2 评估 |
| TaskCreated / TaskCompleted | 后台任务创建 / 完成 | 有对应（terminal 后台命令 run_start / run_end） | P2 评估 |
| PreModelSwitch / PostModelSwitch | 模型切换前（可阻断）/ 后 | 有对应（`ModelSwitch` / `model.switched`） | P2 评估 |
| ConfigChange | 配置文件变更 | 有对应（mtime 重扫 / `tools.reload`） | P2 评估 |
| InstructionsLoaded | CLAUDE.md / rules 加载进上下文 | 有对应（AGENTS.md / 项目记忆注入） | P2 评估 |
| Setup | `--init-only` 等一次性准备 | 无对应 | 不做 |
| PreSkillShellCommand | 技能注入的 shell 命令执行前 | 无对应（本宿主技能无注入命令） | 不做 |
| MessageDisplay | 助手文本流式显示时 | 无对应 | 不做 |
| TeammateIdle | agent team 队友空闲 | 无对应 | 不做 |
| CwdChanged / DirectoryAdded | 工作目录变化 / 会话中途加目录 | 无对应（会话 workspace 固定） | 不做 |
| FileChanged | 监视文件变化（matcher 指定文件名） | 无对应 | 不做 |
| WorktreeCreate / WorktreeRemove | git worktree 创建 / 删除 | 无对应 | 不做 |
| Elicitation / ElicitationResult | MCP server 请求用户输入 / 用户答复后 | 无对应（本宿主 MCP 无 elicitation；向用户提问的 `ask_user` 走 PreToolUse） | 不做 |

> 另两处 Claude Code 能力本宿主不做：技能 frontmatter / 子 agent frontmatter 里的 hooks；`type: http` / `mcp_tool` / `prompt` / `agent` 四种 hook 类型。


## 13. 实现注记（2026-12-14 编码落地）

- **Runtime 全量**：`hooks.rs`（配置模型/两源装载/兼容层/HookSys）+ `hook_runner.rs`（执行器/async 池/事件编排）+ loop_runner 十一事件插入点 + manager.start SessionStart/8061 提示 + subagent 探针内 scope 触发 + gate `double_confirm` 结构化；commits b351c95/796701b/84b0e5d/84a88d6/97931a9。
- **协议**：`SessionEvent/RuntimeToHost::HookEvent`（hook.event）+ `HistoryItem::Hook`（回放投影）+ `TurnEndInfo.stop_hook_blocks` + `ToolsReloadReason::Hook` + `SessionStart.display_name`；bridge/recovery/roundtrip 同步。
- **壳/前端**：`local_manifest` hooksList 披露（disclose_hooks_local 与 Runtime 语义同源锁定）+ types/tauri/store 三处 hook 事件接入（过程区系统行 + antd 静态 message 顶部提示 + 回放 hookRowText）。
- **服务端**：plugin_validate hooks.json 结构校验（事件白名单/matcher 可编译/命令 ≤8KB/timeout 1-600/≤64 条，失败整包拒）。
- **测试**：hooks 单测 10 + hook_runner 11 + hooks_loop_test 11（真 sh 进程真 HookSys 全链）+ roundtrip 3；session 17 套件 / workspace 53 套件 1036 用例全绿；eco service 4 新例。
- **待后续（下一批）**：~~设置页「Hooks」卡~~（✅ 9861e16：壳 hooks_list 两源枚举 id 同源推导 + hooks_set_disabled disabled 全量替换 .bak 备份 + HooksSection 卡挂设置·通用）~~PluginPage 披露 UI~~（✅ fa878fb：确认弹窗逐条披露 + PackageSummary.hooksDisclosures 前端解包解析；服务端快照 HooksList 4ca2bb6）、项目级信任（已拍板先不做）、托管策略源、`args[]` exec 形态、`onFailure: block`、真机走查（eb-tracker 真接 + Windows powershell hook）。
