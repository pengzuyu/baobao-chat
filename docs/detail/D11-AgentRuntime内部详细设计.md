# D11 - Agent Runtime 内部详细设计（Rust 运行时）

> **2026-12-28 会话清理协议追加（D58）**：§4 消息表追加 `session.storage` → `session.storage.result { items: [{ id, events, bytes }] }`（逐会话事件条数 + payload 字节，`Store::session_storage_stats`）与 `store.vacuum` → `store.vacuum.result { beforeBytes, afterBytes }`（`Store::vacuum`：`VACUUM` + `wal_checkpoint(TRUNCATE)` 把删掉的事件占的空闲页还给文件系统）。两条都是 REQ 型 additive，旧宿主/旧 RT 互不影响。

> **⚠ 2026-12-08 供应商适配层（§2.7 bbrt-aigw 增画像模块；会话层只说意图）**：`bbrt-aigw` 新增 `profile/`——十家画像的声明式数据（`zhipu` / `deepseek` / `qwen` / `kimi` / `doubao` / `siliconflow` / `ollama` / `vllm` / `openai` / `generic` 通用兼容），每个文件只有数据、口径出处写在文件头注释。维度是通用的：思考开关形态 `ThinkingDialect`（`thinking.type` / `enable_thinking` / `reasoning_effort` / `chat_template_kwargs`）、强度参数适用的模型与关不掉思考的模型、历史思考回传 `ReasoningReplay`、流式思考字段名、`<think>` 标签、结束原因别名 `FinishRule`、错误码表 `CodeRule`。三处改动：①`ChatRequest.thinking` 由「智谱形态的裸 JSON」改为意图枚举 `ThinkingIntent`（关 / 低 / 中 / 高），翻译在适配层；低=这家支持的最低档、中=开且用厂商默认强度、高=开且用最高强度，**关与低在关得掉的模型上等价**。②`ProviderEntry.profile`、`ResolvedModel.profile` 带画像；`wire_body`（请求体）、`StreamRules`（流解析）、`classify_*_for`（错误归类）是只读画像的通用引擎，不含厂商名分支；HTTP 路径与流中错误帧都先查画像码表再走措辞与状态码（通义 429 欠费不再当限流重试）。③识别是显式的一步：供应商条目声明的 `profile` 优先 → 按地址主机名识别 → 通用兼容；`model.probe` 请求与回执带 `profile`。现场学 `RequestCompat` 降为通用兼容的兜底：只在 `generic` 画像生效、须上游明确拒收该字段才触发、试通才记住。流解析另改：思考字段按画像顺序取第一个非空、工具调用分片按序号归一（同序号只发一次开始、换 id 算新调用）、未知结束原因按正常结束并记日志（此前直接掐断回合）。会话层 `loop_runner` 删掉写死的智谱映射，辅助调用（压缩摘要、记忆提炼、看图）一律 `Off`，子 agent 与专家跟随会话档位。验证边界：真实上游只核了「识别 + 无效密钥归类」（免密钥路径）；**三档思考与带工具的多轮回传尚未用真实密钥验证**。各家的思考开关与回传口径见各画像文件头注释。 **2026-12-17 补（报修 gpt-6.3-astra 对 `reasoning_effort: "none"` 回 400，压缩摘要退化成机械整理）**：上游点名参数的识别认「does not support」措辞与空格 / 点形态的字段名（`reasoning effort`、`reasoning.effort`）；强度被拒按意图分流——关 / 低档的值被拒 = 该模型关不掉思考，只记「关 / 低不发强度」（`RequestCompat.effort_off_rejected`，开关照旧、中 / 高档的强度不受影响），中 / 高档被拒才整个去掉。

> **⚠ 2026-12-07 停用服务端 AI 网关（§2.7 bbrt-aigw 职责改写）**：`bbrt-aigw` 不再是「ai-gateway SSE 客户端」，改为**直连用户自配供应商的 OpenAI 兼容客户端**：①请求 `<供应商 Base URL>/chat/completions`，`Authorization: Bearer <用户自配 Key>`（不再带 OBO token / `X-BBC-Agent-Session`，不再计量上报）；②供应商清单、密钥与本地默认模型由宿主经 stdin `model.providers` 帧整代下发（`ModelRegistry`），`DEFAULT_MODEL_ALIAS`（bbc-default）退役，`model` 置空=本地默认模型，失效引用回落默认并出 `model.switched`（reason=stale）；③新增错误分类器 `classify.rs`（17 类，含中文报错模式），失败随 `error` 事件带结构化 `detail`（类别、HTTP 状态、上游码与原文、是否可重试）；④上游回 400 点名字段时请求体自适应一次并按（供应商, 模型）记住（`RequestCompat`：`thinking` / `reasoning_content` / `stream_options.include_usage`）；⑤「测试连接」由运行时执行（`model.probe` → `GET {baseUrl}/models`）；⑥等首字期间可取消、流空闲超时放宽到 180 秒（直连后没有网关心跳）。本文其余涉及 ai-gateway / OBO token / 计量上报 / 默认档的表述为历史留档。

> **⚠ 2026-11-26 子 agent 派发显式化修订**：§3 #9/#10 与 §7 的触发方式变更。原「每条用户消息在主请求前先跑一次模型判定要不要分解」（`FastPlanner`；对话单档化后走默认档）退役——判定藏在主请求之前，用户只见「正在处理」，首字平白多等一次完整往返。探查改由主 Agent **自己判断、以一次显式工具调用 `spawn_subagents(tasks[])` 发起**（通用派子 agent 入口：每条任务 `{kind, task}` 自带类型，由主 Agent 从类型登记表 `subagent::SUBAGENT_KINDS` 里选——目前只有 `probe`；「何时判断、什么情况该派、任务怎么写、有哪些类型」全部写在工具描述里，描述由登记表渲染）。影响：①主请求之前不再有任何隐藏模型调用；②派发以工具卡可见，结论作为工具结果回给模型；③状态 #9 仍复用 `subagent_fanout`，`reason` 由 `plan.fanout` 改 `subagent.fanout`；④等待中用户「停止」即返（原整窗阻塞，不响应中断）；⑤超窗转后台时工具结果带上仍在跑的 run id（主 Agent 可 `task.wait` 主动等）；⑥子 Agent 自身工具面剔除 `spawn_subagents`（防嵌套派发）；⑦派发归子 Agent 档（低风险、全档放行），子任务内部的写操作仍各自走完整审批；⑧未知类型/缺字段逐条明说并阻止（不静默丢弃），未知类型时列出可用类型。新增类型=登记表加一行+在派发路径接执行分支。§7 伪代码里的「触发：快模型判定」与状态表 #9 原表述为历史留档。

> **⚠ 2026-11-26 对话档位单档化修订**：协议 `session.start.model_policy`、`model.switch.to`、`model.switched.from/to`、`SessionListItem.model_policy` 与枚举 `ModelPolicy` 退役（前向兼容口径：旧 WAL 行/旧宿主多出的字段被忽略，回放不断裂）；`agent_session.model_policy` 列自建表基线移除（不写增量迁移，存量本地库残留列不再读写）；会话模型只剩「`model` 直达引用 / None=公司默认档 `DEFAULT_MODEL_ALIAS`（bbc-default）」两态；压缩摘要（`chat_text`）、W3 记忆提炼、探查 planner、`FastCompactor`、专家统一走默认档（原固定 bbc-fast）。`model.switched` 的 WAL 载荷去 `from/to`。

> **D19 落地注记（2026-11-10）**：§4 消息表追加 workspace.register/listed、workspace.list/listed、workspace.forget/forgot、session.list/listed 四对（含 golden 契约）；session.start workspace 空串=日常对话；memory.list/delete 增 scope/workspacePath、memory.saved 增 scope/workspaceName。§11 agent_workspace 表已接线：session.start 带目录自动 upsert+回填 workspace_id（修悬空缺口）；工具沙箱根按会话解析（SessionWorkspaces 共享表，修全局 '.' 占位）。


> **⚠ 2026-11 瘦身注记**：文档中心（doc）与 Webhook 机器人（bot）域已移除——本文涉及 doc/bot 的章节（功能项、表结构、事件、错误码、部署组件等）已作废，以代码现状与 14 篇协议注册表的"已废弃"标记为准。生态应用/技能（eco）保留（Agent 运行时供给通道）。删除前快照：git 分支 `backup/full-suite-20261109`。

| 项 | 内容 |
|---|---|
| 文档版本 | v0.1（详细设计阶段） |
| 上游 | [08-Agent总体](../08-AI-Agent总体设计.md) · [09-工具与安全](../09-AI-Agent工具与安全设计.md) · [14-协议](../14-通信协议设计.md) · [D02-服务端工程](D02-服务端模块划分与工程结构.md)（17 篇已随委派域退役删除） |
| 下游 | Runtime 实现仓库（bbrt-* workspace）；UI 侧消费契约见 [D08](D08-Agent工作台模块详细设计.md) |
| 模板说明 | 按 D01 §13 适配：**无页面章**，以 crate 划分 / 内部协议（stdio 全消息表）/ 会话状态机替代；模型章为本地 SQLite 全表 DDL |

---

## 1. 概述与 crate 总览

### 1.1 定位

08 篇定义了 Runtime 的**行为规格**（循环、上下文、检查点、协议语义）；本篇给出**内部实现设计**：进程内 crate 划分（到文件级）、会话状态机全图、stdio JSONL 协议全消息表、上下文引擎与工具管线算法、子 Agent 调度器与统一后台任务、崩溃恢复 WAL 与重放、宿主交互、本地库 DDL。（原「委派适配器内部（bbrt-delegate）」已随委派域退役 2026-11-19。）

硬性约束（继承）：自研不引框架、核心循环 <2k 行；空闲内存 <80MB；单设备活跃会话 ≤3；一切门控在 Rust、不信任模型输出与非用户内容。

### 1.2 crate 依赖总览

```
                    ┌──────────── bbrt（bin，进程入口/装配） ────────────┐
                    │  bbrt-session ──► bbrt-context / bbrt-tools        │
                    │       │             │          │                   │
                    │       │             ▼          ▼                   │
                    │       │        bbrt-sec                            │
                    │       ▼                                          │
                    │  bbrt-aigw   bbrt-store   bbrt-hostapi   bbrt-protocol
                    └────────────────────────────────────────────────────┘
依赖方向（CI cargo-deny 强制，禁止环）：
protocol ← 所有（仅依赖 serde/serde_json）
store ← session/sec/tools（SQLite 唯一写入方）
sec ← tools/session（门控与审计被复用）
context ← session/tools（预算与摘录）
aigw/hostapi ← session（被循环驱动）
session ← tools（工具侧定义门控；run_command 后台化由 session 经 DetachedCommand 接管）
project ← session（D57：会话引擎取进化场景段与模型档位；project 不依赖任何运行时）
```

| crate | 一句话职责 |
|---|---|
| bbrt-protocol | stdio JSONL 编解码、全消息类型、版本协商 |
| bbrt-session | 会话管理、状态机、事件镜像 WAL、崩溃恢复 |
| bbrt-context | token 预算、compaction、关键文件 map、read_file 摘录 |
| bbrt-tools | 工具注册表、执行管线、内置工具实现 |
| bbrt-sec | 权限门控、三级记忆、危险命令规则库、沙箱、审计哈希链、脱敏 |
| bbrt-aigw | ai-gateway SSE 客户端、重试降档、计量上报 |
| bbrt-store | SQLite 封装、迁移、查询 |
| bbrt-hostapi | 与宿主的 stdio 传输、OBO 令牌获取/续签、心跳 |
| bbrt-mcp | MCP client：连接管理（stdio/SSE）、list_tools 动态发现、OBO 注入调用、断连降级（D14 §6） |
| bbrt-project | 项目进化（D57）的项目运行口径：进化场景段（协调者/实施 worker）与执行模型档位——会话引擎从这里取文本，通用会话提示词不含进化措辞 |

## 2. crate 划分（文件级）

### 2.1 bbrt-protocol

职责：宿主↔Runtime 全消息的编解码与类型定义；不含任何业务逻辑；所有消息为 `#[non_exhaustive]`（前向兼容，14 篇 §8）。

```
bbrt-protocol/src/
├─ lib.rs            # 导出
├─ envelope.rs       # Envelope{v,id,reply_to,type,ts,payload}；id 前缀 h-/r-
├─ codec.rs          # 行式 JSONL 编解码（255KB/行上限、BOM/空行容忍、半行缓冲）
├─ version.rs        # PROTOCOL_VERSION=1；协商语义（§10.2）
└─ messages/
   ├─ mod.rs         # enum Message（全类型汇总 + try_from/to_payload）
   ├─ runtime.rs     # initialize / initialize.result / runtime.ready / ping / pong / error
   ├─ session.rs     # session.start/ready/pause/resume/end/ended/state
   ├─ stream.rs      # stream.delta{channel} / stream.done
   ├─ tool.rs        # tool.call / tool.result
   ├─ permission.rs  # permission.request / permission.response
   ├─ checkpoint.rs  # checkpoint.create / checkpoint.created / checkpoint.restore
   ├─ compaction.rs  # compaction.event
   ├─ model.rs       # model.switched
   ├─ subagent.rs    # subagent.spawn / subagent.event / subagent.join
   ├─ host.rs        # user.message / obo.token / obo.renew / tools.reload / checkpoint.create(宿主侧)
   └─ common.rs      # RiskLevel/PermissionMode/GrantScope/Decision 等共享枚举
```

关键类型：`Envelope`、`Message`（enum）、`ProtocolError{code:u32, fatal:bool}`。依赖：serde、serde_json。

### 2.2 bbrt-session

职责：多会话生命周期（活跃 ≤3）、单会话状态机（§3）、核心循环驱动（08 §4.1 伪码的可执行化）、事件镜像 WAL 与崩溃重放、未决权限请求表、暂停/恢复语义。

```
bbrt-session/src/
├─ lib.rs
├─ manager.rs        # SessionManager：session.start 分发、活跃上限、广播路由
├─ session.rs        # Session：状态机结构、迁移函数（全部走 transition() 统一出口）
├─ loop_runner.rs    # agent_loop 编排：组装→路由→流式→工具轮→中断检查
├─ pending.rs        # PendingPermission 表：request_id→(call, deadline=120s, 通知任务)
├─ wal.rs            # 事件镜像 WAL（§9.1 格式；先落盘后执行）
├─ recovery.rs       # 崩溃重放（§9.2）：checkpoint+事件序列→会话重建
├─ emitter.rs        # 出站消息统一出口：协议发送 + WAL 追加 + agent_event 落库（同事务语义）
├─ interrupt.rs      # 暂停/紧急停止/步数与失败计数（MAX_STEPS=50、连续失败>3）
└─ types.rs          # SessionConfig / SessionSnapshot / ReplayReport
```

关键类型：`Session{id, workspace, mode, state, ctx: ContextHandle, budget, counters}`、`Transition{from, to, reason, ts}`。依赖：protocol、context、tools、sec、store、aigw、hostapi。

### 2.3 bbrt-context

职责：上下文组装与预算（08 §4.3）、compaction 状态机、关键文件 map、read_file 摘录与截断分页。

```
bbrt-context/src/
├─ lib.rs
├─ budget.rs         # BudgetTable（§5.1 公式）；estimate（字符≈token 启发式 + 校准表）
├─ assemble.rs       # assemble()：system+技能+项目(AGENTS.md+file_map+git 摘要)+历史+工具结果
├─ compaction.rs     # compact()（§5.2 伪码）；归档段标注 [已压缩摘要]
├─ file_map.rs       # path→(用途一句话, 关键行号)；压缩后常驻；容量上限 64 条 LRU
├─ excerpt.rs        # read_file 摘录（§5.3）：行区间/32KB/二进制/敏感拒读/offset 分页
├─ truncate.rs       # 输出截断：1MB 头尾各 50%、检索 200 条、[truncated, offset=X] 标注
└─ types.rs          # Round / ToolResultRef / ArchiveSummary
```

依赖：protocol（compaction 事件）、sec（敏感判定、脱敏标记 trust）、store（agent_context 持久化）、aigw（快模型摘要调用）。

### 2.4 bbrt-tools

职责：工具注册表（三来源合并：本地内置 + mcp.*（bbrt-mcp 连接期发现，含生态 app.*，D14 §6.1）+ 技能，10 篇 §4.6）、执行管线（§6）、本地内置工具实现（**仅文件/命令/git/检索类本地能力**；公司域工具 kb_query/doc_*/im_send/file_upload 不再硬编码，经 MCP 网关动态供给，09 篇 §3.1 注记）；subagent.adjust / subagent.cancel / task.wait 是薄门面（定义 inputSchema/风险级，执行转交 session 专用路径）。

```
bbrt-tools/src/
├─ lib.rs
├─ registry.rs       # ToolRegistry：注册/热重载(tools.reload)/按需注入(pick_tools)
├─ pipeline.rs       # execute_pipeline()（§6 伪码）
├─ dispatcher.rs     # 只读并行判定（parallel_safe 白名单）与串行化
└─ builtin/
   ├─ fs.rs          # read_file / list_dir / write_file / edit_file
   ├─ search.rs      # glob_files（路径 glob）+ grep_files（内容正则，行号/计数）
   ├─ cmd.rs         # run_command（转 sec.sandbox 执行）
   # （git.rs 已于 2026-11-27 整域退役：git 统一走 run_command，门禁在命令层）
   ├─ http.rs        # http_fetch（内网白名单 GET）
```

依赖：protocol、sec、context（摘录/截断）、store（审计元数据）、hostapi（OBO token 取用）、mcp（网关工具执行转发）。

### 2.5 bbrt-sec

职责：09 篇全部安全机制的内化：门控判定顺序、三级记忆、危险命令规则库、沙箱（路径/网络/资源/进程组）、审计哈希链、脱敏、注入检测。~~沙箱的 **OS 原生实现**（Linux bubblewrap/cgroups、macOS Seatbelt/rlimit、Windows Job Object/Restricted Token）、降级矩阵与逃逸测试套件以 D13 Part B 为权威~~（**2026-11-17 D32 追记：Seatbelt OS 层退场**，sandbox/launcher 收缩为纯进程执行器——超时杀组/输出截断/RSS 看门狗；词法层 path/network 不变；详见 [D32](D32-Agent安全模式重构设计.md)）。

```
bbrt-sec/src/
├─ lib.rs
├─ gate.rs           # permission_gate()：①策略②权限点③矩阵④记忆⑤不可信⑥confirm（09 §4.1）
├─ policy.rs         # 租户策略缓存（GET /agent/policies + agent.policy.updated 失效；缺失按最严档）
├─ memory.rs         # 三级记忆：内存(once/session) + allow.json(permanent)
├─ danger_rules.rs   # 规则正则库（热更）+ 快模型分类兜底（<300ms 目标）
├─ audit.rs          # JSONL 哈希链（prev_hash/hash=sha256 链）、批量上报、锚点校验
├─ masking.rs        # 打码模式库（AK/SK、JWT、password=、私钥块…）+ args_digest
├─ injection.rs      # untrusted 指纹标记/匹配、注入特征库、强制 confirm 规则
└─ sandbox/
   ├─ mod.rs         # SandboxCtx：白名单装载与校验入口
   ├─ path.rs        # realpath ∈ 工作区+例外目录
   ├─ symlink.rs     # 符号链接逃逸检查（openat2/realpath/GetFinalPathNameByHandle）
   ├─ network.rs     # 出站白名单（内网 CIDR+ai-gateway）；越权外联即杀（尽力+监控）
   ├─ resource.rs    # CPU≤2 核/内存≤2GB/并发命令≤4
   └─ os/{linux,macos,windows}.rs   # 09 §7.1 矩阵的平台实现
```

依赖：protocol、store、hostapi（分类用的快模型经 session 转发 aigw）。

### 2.7 bbrt-aigw

职责：ai-gateway 调用（HTTPS+SSE、用户 OBO token、X-BBC-Agent-Session 头）、失败重试与降档（08 §4.6）、用量计量。

```
bbrt-aigw/src/
├─ lib.rs
├─ client.rs         # POST /v1/chat/completions（OpenAI 兼容）；SSE 流解析→stream.delta
├─ retry.rs          # 断流幂等重试≤2；429/5xx 退避 3 次；强→快降档；仍败→8011 暂停
├─ usage.rs          # usage 上报宿主（计量聚合，12 篇）
└─ types.rs          # ChatReq/Chunk/ToolCall/Usage
```

依赖：protocol、hostapi（OBO token）。

### 2.8 bbrt-store

职责：SQLite 唯一封装；WAL 模式；迁移版本化；§11 全表 DDL 的唯一权威。

```
bbrt-store/src/
├─ lib.rs            # 连接管理（agent/ 目录、busy_timeout=5s、foreign_keys=on）
├─ migrations/       # 001_init.sql …（向前滚移，只增不改）
└─ queries/          # session.rs event.rs checkpoint.rs context.rs grant.rs
```

依赖：protocol（事件 payload 类型）。被 session/sec/tools 依赖。

### 2.9 bbrt-hostapi

职责：stdin/stdout 传输层、协议握手与版本协商、OBO 令牌生命周期代理、心跳应答。

```
bbrt-hostapi/src/
├─ lib.rs
├─ stdio.rs          # 行读写、背压（写缓冲 8MB 上限→fatal error）
├─ handshake.rs      # initialize 握手（§10.2）
├─ obo.rs            # OBO 令牌缓存（内存+过期表）；到期前 2min 发 obo.renew（§10.1）
└─ heartbeat.rs      # ping→pong（20s 周期由宿主发起，本侧只应答）
```

依赖：protocol。

### 2.10 bbrt-mcp（2026-11-07 裁决新增，D14 §6）

职责：MCP client——公司域 MCP 网关与个人/外部 MCP server 的连接管理、工具发现与受控调用。

```
bbrt-mcp/src/
├─ lib.rs
├─ transport.rs      # stdio（本地子进程）/ SSE+HTTP（远程网关）；帧式与重连经验复用 aigw/hostapi
├─ conn.rs           # 连接管理：initialize 握手、健康探测、断连重连（指数退避）与降级
├─ discovery.rs      # list_tools → 以 mcp.{server}.{tool} 命名空间注入 bbrt-tools 注册表
│                    # （风险级取 server 清单声明，缺失默认"中"；数量上限并入 10 篇 §4.6 规则）
├─ call.rs           # tools/call：从 hostapi OboCache 取主体令牌**逐请求注入**（sub=用户传播，
│                    # D14 §6.2 三层身份）；连接凭证仅 ① 连接层，由网关/配置代持
└─ policy.rs         # 租户策略缓存（mcp.{server}.* 通配禁用）；断连/未注册 → 注册表标灰，调用拒绝 8002
```

> **2026-12-31 修订（用户报「MCP 短暂不可用 / 新装 phebs 未 SSO 登录就整片不可用」）**：
> 工具面不再以「当下连得上」为装配门槛——`McpClient` 记工具目录缓存（内存 + `{dataDir}/eco/mcp/catalog.json`），
> 发现成功就刷新；断连 / 发现失败时 `list_tools` 回落目录，工具仍留在模型工具面。补连巡查成功即
> `reload_mcp` 自愈（此前连上不重建注册表）；`mcp.test` 探测成功也清退避 + 热重建。调用/未注册报错
> 带最近一次连接失败原因与可行动提示（401/403 → 需先统一身份登录 SSO；超时/不可达 → 自动重连）。

依赖：protocol、hostapi（OBO 令牌）；被 tools 依赖（网关工具执行转发）。**不依赖 session**——连接生命周期与宿主进程一致，非会话级。

**实现顺序（当前排期）**：checkpoint 接线（§4 预留消息落地）→ **bbrt-mcp（本节）** → 技能注入（tools.reload+技能索引）→ 探查子 Agent fanout（§7）→ 专家装配器（D14）。公司域工具（kb_query/doc_*/im_send/file_upload）的供给迁移随本 crate 落地，`builtin/corp.rs` 直连 REST 路线废止（09 篇 §3.1 注记）。

## 3. 会话状态机全图

内部 9 态（+starting）；`session.state` 上报即用此枚举（D11 细化，见 §4 与开放问题 1）：

```
                 session.start
      ┌────────────► starting ──初始化失败(工作区无效/8012)──► error ──┐
      │              │ ready(初始化完成, 发 session.ready)             │
      │              ▼                                               │
      │◄──新输入(user.message)── idle ──┐                             │
      │                               │ 进入循环                      │
      │   ┌────────────────────────── running ◄──────────────────┐   │
      │   │        │        │           │            │           │   │
      │   │ 需确认(permission.request, 120s 计时)                   │   │
      │   │        ▼        │           │            │           │   │
      │   │  waiting_permission         │            │           │   │
      │   │   │允许/拒绝(回填理由)─►running           │           │   │
      │   │   │超时=拒绝(计数+1)─►running             │           │   │
      │   │   │累计≥3 次超时────►paused               │           │   │
      │   │        │ complex 判定→fan-out             │           │   │
      │   │        ▼                                  │           │   │
      │   │  subagent_fanout ──join 汇总完成──►running │           │   │
      │   │        ▼                                  │           │   │
      │   │        │                                  │           │   │
      │   │                                             │         │   │
      │   │ 用户暂停/OBO 续签失败(60s)/8011/步数>50/    │         │   │
      │   │ 连续工具失败>3/休眠>10min/紧急停止          │         │   │
      │   └───────────────► paused ──resume/续签成功/网络恢复──► running│
      │                                                                │   │
      └── 任务完成(模型 stop)◄── running                                │   │
      ── session.end(正常/登出/agent.revoked) ──► ended ◄──(任意态)───────┘
                                   error ──用户重试/恢复成功──► paused→running
```

全迁移表（超时与条件）：

| # | from → to | 触发条件 | 超时/阈值 | 上报 |
|---|---|---|---|---|
| 1 | (new)→starting | session.start | — | session.state(starting) |
| 2 | starting→idle | 工作区加载、上下文恢复完成 | 恢复重放 >30s → error(8012) | session.ready |
| 3 | starting→error | 工作区无效/重放损坏 | — | error(8012, fatal=false) |
| 4 | idle→running | user.message（有效任务文本） | — | session.state(running) |
| 5 | running→idle | 模型 finish=stop（任务完成） | — | stream.done + state(idle) |
| 6 | running→waiting_permission | 门控第⑥步 confirm | 120s/次 | permission.request |
| 7 | waiting_permission→running | 允许/拒绝/单次超时（=拒绝，理由回填） | — | permission.response 镜像 |
| 8 | waiting_permission→paused | 累计 ≥3 次超时（09 §7.4） | — | state(paused) |
| 9 | running→subagent_fanout | 主 Agent 调 `spawn_subagents` 发起子 agent 派发（2026-11-26 起；原=快模型判定 complex） | 并发 ≤10（`PROBE_MAX_CONCURRENCY`，2026-12-14 由 3 调为 10），超出不派 | subagent.spawn×n |
| 10 | subagent_fanout→running | join 汇总（含失败子任务的失败标注） | 单子任务 >15 步自杀 | subagent.join |
> 原 #11-15（委派链：running→delegating / delegating→running|error / running↔waiting_review）已随委派域退役删除（2026-11-19）。

| 16 | running→paused | 用户暂停 / OBO 到期 60s 续不上 / 8011 / 步数>50 / 连续失败>3 / 休眠>10min / 紧急停止 | 紧急停止=未决权限作废 | state(paused) |
| 17 | paused→running | session.resume / 续签成功 / 网络恢复重试 | — | state(running) |
| 18 | running→error | 不可恢复错误（压缩后仍超限 8010 等） | — | error(code) |
| 19 | 任意→ended | session.end（正常/登出/revoked）；OBO 销毁、进程清理 | — | session.ended(summary) |
| 20 | error→paused | 用户选择重试（可续跑错误） | — | state(paused) |

不变量：transition() 是唯一出口，每次迁移同步 WAL（§9.1）与 `session.state` 消息；waiting_permission 期间其余工具调用排队（严格串行）。

## 4. stdio JSONL 全消息表（宿主 ↔ Runtime）

信封（08 §6.1）：`{"v":1,"id":"h-…|r-…","reply_to":"…?","type":"…","ts":…,"payload":{…}}`，UTF-8 每行一条。**ack 语义分三类**：
- `REQ`（请求）：接收方必须回 `reply_to` 指向的成对结果；宿主请求 Runtime 10s 未回 → 宿主重发或判不健康；
- `NTF`（通知）：单方向，无需回执（可靠性由事件镜像+重放保证）；
- `UNT`（上行通知）：Runtime→宿主事件流，宿主转发 UI；无需 ack。

全表（v1；★=D11 细化/新增，其余源自 08 §6.1 / 17 §8）：

| 方向 | type | 语义 | payload 字段 | 触发时机 | ack |
|---|---|---|---|---|---|
| 宿主→RT | initialize | 握手 | protocolVersion, capabilities[], dataDir, proxyConfig | 进程拉起后首条 | REQ→initialize.result |
| RT→宿主 | initialize.result | 握手回执 | runtimeVersion, tools[], capabilities[] | 收 initialize | 回执 |
| RT→宿主 | runtime.ready ★ | 就绪信号 | runtimeVersion, activeSessions=0, walHealthy | 握手后、进入服务态前 | NTF |
| 宿主→RT | session.start | 新建/恢复会话 | sessionId, workspace, mode, modelPolicy, skills[], historyRef(恢复指针), backendHint?, **model?(0023 直达引用 p:\<providerId\>:\<model\>，仅主循环对话模型，planner/压缩等辅助调用恒档位)** | 用户新建/崩溃恢复 | REQ→session.ready |
| RT→宿主 | session.ready ★（=08 session.started 细化） | 会话可用 | sessionId, restored(bool), replayedEvents?, warnings[] | 初始化/重放完成 | 回执 |
| 宿主→RT | user.message | 用户输入 | sessionId, text, attachments[], slash?(/strong…) | 用户发送/斜杠指令 | REQ（回执=接受入队） |
| RT→宿主 | stream.delta | 流式增量 | sessionId, delta, seq, channel(text\|reasoning)★ | SSE chunk 到达 | UNT |
| RT→宿主 | stream.done | 一轮生成结束 | sessionId, finishReason, usage{in,out} | SSE 结束 | UNT |
| RT→宿主 | tool.call | 工具调用展示 | callId, sessionId, tool, args(脱敏), risk, parallel, source(self\|backend)★ | 管线第 0 步（含后端归一化事件） | UNT |
| RT→宿主 | tool.result | 工具结果摘要 | callId, ok, summary, truncated, exitCode?, blocked?{rule,kind}, durationMs★ | 管线第 8 步 | UNT |
| RT→宿主 | permission.request | 权限确认 | requestId, tool, risk, args, reason, preview{kind:command/diff/obo, …}, options[once/session/permanent?] | 门控第⑥步 | UNT（等待下行 response，120s） |
| 宿主→RT | permission.response | 确认回执 | requestId, decision(allow/deny), scope, editedArgs?, acceptedHunks? | 用户 y/n/a | REQ |
| 宿主→RT | checkpoint.create ★ | 手动建检查点 | sessionId, reason=manual | PAG-06 [+手动创建] | REQ→checkpoint.created |
| 宿主→RT | run.cancel ★ | 取消后台 run（统一入口） | sessionId, runId（terminal-/agent- 前缀 run id）, graceful | 用户取消/会话收口 | REQ |
| RT→宿主 | checkpoint.created ★（=08 checkpoint.event 细化） | 检查点已建 | checkpointId, sessionId, filesChanged[], reason(pre-edit/pre-command/manual/pre-restore), gitRef | 修改类工具首次执行前/恢复前/手动 | UNT |
| 宿主→RT | checkpoint.restore ★ | 恢复 | checkpointId | 用户确认恢复 | REQ→checkpoint.restored {ok, newCheckpointId}（恢复前自动建 pre-restore 保护快照；2026-11-07 落地命名） |
| RT→宿主 | checkpoint.restored | 恢复回执 | ok, newCheckpointId, error | 同上 | REQ 成对回执 |
| RT→宿主 | compaction.event | 压缩通知 | sessionId, phase(start/done/cancelled), mode(prune/summarize), freedTokens, keptRounds, degraded, summary（后四项 done 才有；2026-12-06 起） | §5.2 | UNT |
| RT→宿主 | model.switched | 档位切换 | sessionId, from, to, **model?(0023 切换后直达引用，None=档位别名)**, reason(auto/user/降档) | §路由规则 | UNT |
| RT→宿主 | subagent.spawn ★ | 子 Agent 派生 | sessionId, subId, taskDigest, **task（完整任务原文，2026-12-26；旧行缺省空→宿主回落 taskDigest）**, toolSubset | §7 fan-out | UNT |
| RT→宿主 | subagent.event | 子 Agent 事件 | subId, phase(spawn/delta/done/fail), summary | 子循环内 | UNT |
| RT→宿主 | subagent.join ★ | 汇总完成 | sessionId, results[{subId, ok, summary≤2k}] | 全部 join/自杀 | UNT |
| 宿主→RT | session.pause / session.resume | 暂停/恢复 | sessionId | 用户/宿主 | REQ |
| RT→宿主 | session.state | 状态迁移 | sessionId, state(§3 枚举), reason | transition() | UNT |
| 宿主→RT | session.end | 结束 | sessionId, reason(normal/logout/revoked) | 用户/登出/吊销 | REQ |
| RT→宿主 | session.ended | 结束回执 | sessionId, summary | 清理完成 | 回执 |
| 宿主→RT | obo.token | OBO 发放/续签 | token, exp, scopes[] | 宿主主动/应 obo.renew | NTF |
| RT→宿主 | obo.renew | 请求续签 | scopes[], reason(expiring/insufficient) | 到期前 2min / scope 不足 | REQ（回执=obo.token 或 error） |
| 宿主→RT | tools.reload | 工具热重载 | reason(app/skill/policy) | 10 篇通道/策略变更 | REQ |
| 双向 | ping / pong | 健康 | — | 宿主每 20s ping，RT 立即 pong；5s 未回判不健康 | ping=REQ |
| RT→宿主 | error | 协议级错误 | code(8xxx), message, fatal(bool), sessionId? | 任一环节失败 | NTF；fatal=true 时 Runtime 退出前flush WAL |

编解码规则：未知 type → 忽略+计数上报（前向兼容，14 §8）；payload 校验失败 → error(9001, fatal=false)；半行/超长行 → codec 缓冲丢弃并 error。

## 5. 上下文引擎（bbrt-context）

### 5.1 token 预算公式与分配表

```
W      = min(模型窗口, 租户上限)        # 默认 128k
T_out  = 10% × W                        # 输出预留（不占用）
T_ctx  = W − T_out
区块预算（T_ctx 的占比）：
  system 5% | 技能 5% | 项目上下文 10% | 会话历史 40% | 工具结果 30%
软上限：(estimate(history) + 固定部分) × k ≥ 70% × W → 触发 compaction
         # 固定部分 = 系统提示词 + 技能 + 项目 + 记忆索引（各按区块预算截断后）+ 工具 schema 的粗估
         # k = 上游真实 prompt tokens ÷ 同一请求的粗估（2026-12-08 起，见 §5.2 修订记录）
estimate()：启发式（CJK 1字≈1token / ASCII 4字符≈1token）+ 每模型校准表修正
弹性规则：技能/项目块未用满时，余量让渡给历史+工具结果（按 4:3）；任何区块不得挤占 T_out
```

> **2026-12-05 修订（窗口来源与回放计量）**
> - `W` 不再恒取默认 128k，改由**宿主通报**（NTF `model.context_window`，2026-12-05 用户拍板「按模型本身窗口、用 client 预设」）：前端按桌面端上下文注册表解析会话当前模型的真实窗口（`shared/utils/modelContext.ts`：本机覆盖 > 内置预设，与用量条同源，单一事实源），经壳 `agent_model_context_window` 原样转发；runtime 以它为 `W`，**不封顶**——标称 1M 窗口的 glm-5.4 软上限 ≈ 49.5 万 token（2026-12-08 起线在窗口的 70%，1M ≈ 70 万；此前恒按 128k，6 万即压缩=真实窗口的 6%）。宿主没通报的回落 128k。触发点：建会话/切模型回执（会话模型是直达引用时按引用里的模型名，`source=ref`）、每次 `stream.done`（默认档只能用上游回报的实际模型名，`source=upstream`）、打开旧会话读历史（runtime 尚未装载→先进待套用表，装载时套用）、本机覆盖变更。**采信规则**：`ref` 恒采信；`upstream` 只在「最近一次响应出自当前模型」时采信（runtime 内存标记：切模型清、每步响应置；复活/回退会话由 WAL 里最后一条 `assistant.done` 与 `model.switched` 的先后重算）——切过模型还没收到响应时宿主手里是上一个模型的回文名，窗口对新模型不成立。采信结果落 WAL 行 `model.window`（`applied`=live/start/rejected）供排障。
> - assistant 轮的估算计入**思考全文**与工具调用的**原始参数**（`arguments`）——二者都随请求真实回传，不计会让压缩判定与校准系数系统性偏低；`args_digest` 只是展示摘要，不进请求、不计。
> - **回放形态**（修「模型看不到自己的历史」）：assistant 消息带 `reasoning_content`（上游给过的思考原文，逐字节不改）与 `tool_calls[].arguments` 原文；tool 消息的 `tool_call_id` 是裸调用 id，须与 `tool_calls[].id` 逐字相等（严格上游校验）。此前思考不入史、arguments 回放为空串、归属 id 带「工具名:」前缀。主循环、探查子 agent、专家执行体同口径；重启恢复出的轮次带思考（`assistant.thinking` 行）与脱敏后的参数（坏行落 `{}`）。不清理旧轮思考（同 hermes）：尾部按预算保留后已有上界；2026-12-06 重做压缩时回放 5 个真实会话确认「清理旧工具结果」已覆盖 128k 窗口下的绝大多数触发，见 §5.2。

### 5.2 compaction 算法（2026-12-06 重做）

触发与防抖在会话层（loop_runner：⓪ 段先算固定部分，① 段判定）：**整个请求**校准后的估算（历史 + 固定部分）≥ 软上限（窗口 × 70%）即触发；连续 2 次压缩后判定仍为 true（或没有可压的内容）→ 本回合不再重试（请求原样发出，由组装层兜底装填），新回合清零。

越线之后按代价从低到高走（`bbrt-context/src/compaction.rs`）——**能用不调模型的方式解决就不生成摘要**：

```
function compact(cfg, history, overhead, summarizer, k = 真实/粗估校准系数, cancel):
  # overhead = 固定部分的粗估，够用线与超限判定都连同它算（与触发判定同口径）
  # 1) 定尾部：从最新往前按 token 累加，预算 = 软上限 × 20% ÷ k，至少 8 轮；
  #    切点落在工具结果上就前挪到发起它的 assistant（尾部从不以没有归属的 tool 消息开头）
  tail  = history[tail_start..]                # 原文不动
  old   = history[..tail_start]
  if old 为空: return None                      # 没有可压的
  # 2) 清理（不调模型，毫秒级）
  old'  = prune(old):
           工具结果 > ~450 字符 → 留头 200 + 尾 160（按行切），中间换成一行
             「…[older output omitted: N chars — re-run the tool if you need it]」
             （已含占位说明的不再动：幂等，否则每次压缩都改写旧结果、打断缓存前缀）
           内容完全相同、长度 ≥ 200 的旧结果 → 只留最新一份
           assistant 工具调用参数 > 500 字符 → 长字符串值截到 200（保持合法 JSON）
           用户消息 / 助手正文 / 思考 / 短结果 不动
  if k × est(old' + tail + overhead) ≤ 80% × 软上限:
      return Prune(old' + tail)                # 到此为止，不生成摘要
  # 3) 结构化摘要（仅清理不够时）
  prev  = old 里最后一个 Compaction 轮          # 上一份摘要：单独交给摘要器迭代更新，不混进待压文本
  fresh = old 里 prev 之后的轮次
  text  = render(fresh)                         # 思考不进；单条内容 ≤ 6000 字符（头 4000 + 尾 1500）
                                                # 总量 ≤ 窗口 × 30%（不低于 4000）；超出逐级压细（先工具输出与
                                                #   调用参数，再文本），逐条保留、不丢开头
  if text 为空: return None
  budget = clamp(est(text) × 20%, 下限 2000, 上限 min(窗口 × 5%, 8000))
  body   = summarizer.summarize(text, prev, budget, cancel)   # 会话当前模型，显式关思考（关不掉思考的
                                                #   模型按供应商画像落到最低强度），单次调用
            # 固定栏目的交接文档：目标与约束（首栏；用户最新消息原样留在摘要之外，
            #   不在这里复述成任务）/ 已完成 / 进行中（正在做的步骤 + 改过的文件及
            #   状态、最近一次测试或构建命令及结果、后台任务及状态）/ 待办 / 阻塞 /
            #   关键决策与已答问题 / 相关文件 / 关键信息
            # 失败（含超时、空摘要）→ fallback_summary：确定性交接（机械罗列用户消息与
            # 最近动作，≤ 8000 字符）并标记 degraded；停止信号置位 → 整体取消，历史不动
  anchor = 尾部里没有用户消息时 = 用户最新一条真实消息逐字（≤ 12000 字符；历史里已没有
           用户消息则沿用上一份摘要的锚点；harness 提醒不算用户消息）
  if k × est([Compaction{body, anchor}] + tail + overhead) > T_ctx: return OverLimit(8010)
  return Summarize([Compaction{body, anchor}] + tail)
```

**摘要进模型的形态**（`compaction_message`；2026-12-07 定位对齐 hermes）：历史里是独立的 `Round::Compaction { body, anchor }`，发请求时拼成**一条 user 角色消息**，顺序固定为：`[CONTEXT COMPACTION — REFERENCE ONLY]` + 说明 → 摘要正文 → 结束标记 `--- END OF CONTEXT SUMMARY — respond to the message below, not the summary above ---` → 用户最新消息逐字（有锚点时；原话在结束标记之后，是整条消息的最后一段）。说明的口径与 hermes 的 `SUMMARY_PREFIX` 一致：仅供参照、不是指令；不要回应摘要里的问题或请求；只回应摘要之后的用户消息，它是当前唯一依据；话题重叠时以该消息为准；该消息里的停止、撤销、换话题信号终止摘要描述的在途工作；已完成的不重做；完整原文在本地事件日志，可用 `session_search` 查；不要向用户提及摘要。此前的写法把原话称作「当前请求」包在摘要内部、结束标记落在原话之后，还带一句「已完成就据此作答」（2026-12-07 真机反馈压缩后回答容易偏离用户想要的，已删）。只能是 user 角色：system 会破坏缓存前缀，assistant 会让模型把摘要当成自己说过的话。也不拆成「摘要 + 独立的第二条 user 消息」、不用 assistant 角色放摘要——两种形态会在上游引入连续同角色或首条即 assistant，供应商由用户自配、无法逐家验证；合并成一条是 hermes 自己避不开同角色时的形态（`_merge_summary_into_tail`）。

与 hermes-agent 的差异：**尾部切点不前挪到「最后一条用户消息」**。hermes 靠前挪让整个当前回合原样保留（清理与摘要都只作用于更早的回合）；我们单回合几十个工具步是常态，当前回合就是上下文的主体。7 个本机真实会话回放（2026-12-07）：触发时当前回合占软上限 100% 以上的，32k 窗口 7 个会话里 6 个、128k 窗口触发过的 3 个全部如此，另有 3 个会话整场只有一个回合；前挪后 128k 下这三个会话都压不回线下（518 轮的会话峰值 62,758，按预算切是 43,826；整场发送 13,721k 对 8,599k；单回合的会话完全无法压缩）。所以用户最新消息不在尾部时改为逐字接在摘要结束标记之后（尾部里已有它时不重复）。摘要的放置逻辑与措辞同 hermes；它每次压缩必调模型做摘要，我们清理够用即停。

**压缩态落盘**：`compaction.done` 行 payload = `mode`（prune / summarize）、`freed_tokens`、`degraded`、`kept_rounds`（尾部原样保留的轮数）、`summarized_rounds`、`pruned_results`、`summary`（摘要正文）、`anchor`、`elapsed_ms`。摘要方式的行是恢复点（§9.2）；清理方式不落摘要——旧结果原文仍在各自的 `tool.result` 行里，重启后重清一次即可（毫秒级）。

**可停止**：摘要调用跑在辅助线程上，回合线程每 200ms 看一次回合停止信号，置位即放弃本次压缩（`compaction.event` phase=cancelled；不发 done、不落 WAL 行、历史不动），回合按中断收口；辅助线程自行收尾、结果丢弃。等上游首字节最长 330s，不这样做「停止」要干等。

**事件** `compaction.event`：start（仅摘要方式——即将调模型；清理毫秒级、不发 start）/ done（`mode`、`freedTokens`、`keptRounds`、`summary`、`degraded`、`degradedReason`——摘要器失败的原文，2026-12-06 随模型直连线加入、合并压缩重做线时移植到新算法，`CompactionOutcome.degraded_reason` 与 WAL 行同带）/ cancelled。`degraded` 此前被桥接层丢弃，界面直播时永远显示不出。界面灰条按方式显示文案（摘要器失败时带上原因），摘要方式可「查看摘要」展开正文。

**组装层兜底装填**（`assemble.rs` 的 `pack_rounds`；压缩没触发或没压动、估算仍超历史预算时才走到）：按**装填单元**（用户轮 / 压缩摘要轮 / assistant + 它紧随的全部工具结果）自最新向前整体装填，不拆调用组——此前按轮装填，可能把 assistant 挤掉却留下它的工具结果，请求以一条没有归属的 tool 消息开头（严格上游直接拒收）。压缩摘要轮始终保留在最前（装不下就让出更旧的单元，再不行截正文）；最新单元单独超预算时整组按占比就地截断。

**真实数据回放**（2026-12-06，5 个本机真实会话 × 4 档窗口，脚本一次性、未入库）：128k 窗口下合计清理 10 次、摘要 1 次。昨晚的会话（109 轮、9.2 万 token，工具结果占 62%）整场只在 6.2 万 token 处触发一次：清理 30 条旧结果降到 2 万，**零模型调用**；256k / 1M 窗口整场不触发。旧算法在同样位置是把最后 6 轮之前的约 5.5 万 token 压成 ≤300 字并调一次模型。26 万 token 的会话第 7 次压缩才需要摘要（输入约 2.5 万 token，总量封顶前是 3.9 万；当时的封顶是从开头丢条，12-07 晚已改为压细，见修订记录）。32k 窗口下尾部保底 8 轮已占软上限六成，每 2~8 步重新触发——极小窗口的固有形态，与算法无关。

**真实模型回放**（2026-12-07，glm-5.3，7 个本机真实会话、19 个压缩点；探针 `bbrt-session/src/loop_runner_replay_probe.rs`（2026-12-16 已删除：实验脚手架、非回归护栏，结论留在本节；需要重测时重写））：每个点跑「不压缩」与「压缩后」各一步，再与真实会话当时那一步对照。128k 窗口 6 个点全部只靠清理、零模型调用；32k 窗口 13 个点（摘要 9、清理 4）。压缩后的下一步 0 偏离，没有一处向用户提到摘要，模型一律以摘要之后的尾部为准；九份摘要里八份栏目齐全，能核对的动作都对得上。代价：清理模式下读过多次的文件会被重读（6 点里 2 个）、目录列表被截中段后模型照残缺列表猜路径（1 个）；摘要调用 10.7~23.3 秒。只测了压缩后第一步，多步之后的走向未测。

**触发线对比实验**（2026-12-08；起因是用户观察到 zcode 到窗口约八九成才压缩、问 80% 行不行；**只做实验，上面的软上限公式与生产代码未动**，探针加 `BBC_PROBE_TRIGGER_PERCENT` / `BBC_PROBE_K` / `BBC_PROBE_OVERHEAD` 三个环境变量）。①确定性回放（8 个本机真实会话、478 个模型请求点，不调模型）把线分别放到窗口的 47%（现行）、60%、70%、80%：128k 窗口压缩 11 → 7 → 6 → 4 次（系数 1.0）或 18 → 12 → 11 → 8 次（系数 1.41，粗估低估真实用量的上界），整场发送量 +23%~+67%；200k 窗口 4 → 2 → 2 → 1 次或 11 → 6 → 4 → 4 次，+19%~+46%；1M 窗口四档都是零压缩（这些会话最高只到窗口的 37%）。**80% 在现行预算表下够不着**：历史区块连同技能、项目两块让渡的余量最多装窗口的 76.5%，80% 档有 3.6%~8.6% 的请求点（128k：17 或 41 个）在压缩触发之前就已越过这个上限、会被组装阶段先挤掉最旧的单元（200k：7 或 24 个）；70% 档只有 1 个点，60% 档没有。②真实模型（glm-5.3）：按各会话实测的预测式（真实输入 ≈ k × 历史粗估 + 固定开销，k 0.76~1.06、固定开销 3 千~1.3 万 token）取「真实输入首过窗口 80%」的点，五档窗口（128k / 80k / 64k / 48k / 32k）共 19 个（实际 78.7%~88.5%），另有 4 个单步大工具结果冲过头的点（95.7%~109%）。19 个点全部只靠清理、零模型调用；压缩后的下一步 0 偏离（一致 10、等价 9），没有一处向用户提到摘要。4 个冲过头的点都走了摘要（每份 9~15 秒），下一步同样 0 偏离，模型都以尾部为准、没有照摘要里过时的「进行中」重做。代价与症状：19 个点里约 5 个在清理后回头重读内容被截短的文件、或重新摸目录结构（独立复核的提法是「没有偏离不等于没有损失」）；两处临界——不压缩的基准已准备写最终答复、压缩后仍在补读；生产发版前压缩后这一步只查了服务清单、没看工作区状态与待推提交（它声明过先摸清现状再请确认，仍在摸底）。三份只读的独立复核覆盖全部 23 个点：同样 0 偏离（一致 10、等价 13），保留意见是压缩后的下一步普遍比基准收窄或换路径，单步探测看不出后面会不会补回。不压缩的基准在八成体量下有几步思考很长（128k 两点 1,700~1,900 输出 token、31~37 秒；压缩后 50~430 token、1.5~6.6 秒），但同一请求重复调用差别很大（同一基准请求两次 76 与 1,496 token），各一次的样本不足以定量。摘要栏目的语言会漂：5 份摘要里 1 份把八个栏目全写成了中文标题（运行时不解析栏目，功能无碍）。取点口径的更正：第一轮按「真实 = 粗估 × 1.41」取点，1.41 是 32k 小窗口下量出的比值（含固定开销），128k 下实际落在 53%~65%、不是 80%，已作废重跑。局限同上一段：只测压缩后第一步；每档线压的是「当下的真实历史」，不是整场按该线跑出来的历史；小窗口下冲过头很常见（32k 的 7 个点里 3 个）。

**触发线挪到 70%**（2026-12-08 用户拍板「那就挪到 70%」，承接上面的实验）：
- **发现**：旧公式只量历史（`est(history) × k ≥ 75% × (40%+30%) × T_ctx`，≈ 窗口的 47.25%），而校准系数的分母是整个请求的粗估——系统提示词、工具 schema（合计约 8.7k token）在分母里、不在判定里。固定部分被漏算，同一条线在不同窗口下位置并不相同：按各会话的预测式折算，128k / 200k 下真实触发在窗口的 53%~62%，32k 下要到 78%~86%（解析估算，未直接实测）。只把 47.25% 改成 70%、仍然只量历史的话，大窗口实际会到 78% 左右，32k 装不下。
- **现公式**：`(est(history) + 固定部分) × k ≥ 70% × W`。固定部分 = 系统提示词、技能、项目、记忆索引按各自区块预算截断后的估算 + 工具 schema 的估算（loop_runner 新增 ⓪ 段：判定前先算固定部分，② 组装复用同一批）。清理够用线、压缩后的超限判定同口径（整个请求连同固定部分）。触发时历史部分 = 70% − 固定部分占比，落在历史区块的装填上限（窗口的 76.5%）以内，「组装先挤掉最旧单元」的缝基本消失。连带：尾部预算随线变大（70% × 20% × W ÷ k：128k ≈ 1.8 万、1M ≈ 14 万）。
- **新旧对比**（确定性回放，8 个会话、478 个模型请求点，系数 1.0，不调模型；发出量按组装之后的整个请求计，收口同运行时）：

| 窗口 | 压缩次数 旧 → 新 | 平均每次请求 旧 → 新 | 发出总量 | 发出峰值（新） | 被组装挤掉内容的请求 旧 → 新 |
|---|---|---|---|---|---|
| 64k | 28 → 24 | 3.1 万 → 3.1 万 | −1% | 70% | 50 → 0 |
| 80k | 22 → 17 | 3.1 万 → 3.6 万 | +14% | 70% | 0 → 0 |
| 96k | 19 → 11 | 3.5 万 → 4.1 万 | +16% | 70% | 0 → 0 |
| 128k | 11 → 6 | 4.0 万 → 5.3 万 | +33% | 70% | 0 → 0 |
| 200k | 4 → 2 | 5.7 万 → 6.8 万 | +19% | 70% | 0 → 0 |
| 1M | 0 → 0 | — | 0 | 27% | 0 → 0 |

  128k 的 11 次是清理 10、摘要 1，6 次全是清理；系数取 1.41 时 128k 为 18 → 12 次（发出 +17%）、200k 为 11 → 5 次（+25%）。压缩前的体量峰值 128k 为窗口的 77%（一步之内涨上来、压缩之后才发出）。**小窗口**：32k 与 48k 各有 3 个会话尾部带单条超大工具结果，压不回线，连续两次无收效后防抖跳过、请求原样发出（组装层兜底）——两条线下是同样的 3 个会话、同样的位置（32k 各 141 个请求点；48k 旧线 116 个 → 新线 66 个；64k 及以上新线为 0）。系数取 1.41 的压力档下，32k 新线有 3 个会话压缩后整个请求仍超 T_ctx、报 8010（29,075~31,901 > 28,800）；旧线不报，但同样的请求已占窗口的 91%~100%、吃进了输出预留。
- **探针口径更正**（上段实验里受影响的数字）：①压缩函数此前用「虚拟窗口」推出实验线，超限判定与摘要输入上限跟着缩水（47.25% 档的摘要输入上限成了窗口的 20% 而不是 30%）；现改走 `compact_to`（线由调用方给，窗口相关的其余预算按真实窗口），`compact` 是它取 `soft_limit(cfg)` 的封装。②「压完仍越线」探针此前记成「8010 停」并停止重放，运行时实际是防抖跳过；已改成一致。③「发送量」此前只算历史、未按组装截断，现按组装后的整个请求计——128k（系数 1.0）三档线的 +38% / +50% / +55% 是只算历史的口径，整个请求口径为 +30% / +39% / +43%；「超出组装预算的请求点」此前按「整个请求 > 76.5%」近似，按组装实测 80% 档为 128k 13（系数 1.0）/ 33（1.41）、200k 6 / 20，70% 档为 0。各档压缩次数不变。
- **验证**：全量测试在拆出 `compact_to` 之前跑过（`cargo test --workspace --no-fail-fast` 844 过 / 0 败 / 3 忽略）；之后只动了 bbrt-context（拆出 `compact_to` 并加一条单测，该 crate 单测 79 过）与探针（编译通过），未重跑全量。真实模型走生产路径（glm-5.3，停止前完成 7 个点）：128k 三个点全部只靠清理（9 毫秒、零模型调用），触发时真实占用 56%~70%，压缩后输入 2.7 万~3.4 万；64k 四个点三个清理、一个摘要（八个栏目齐全，16 秒），触发时真实占用 65%~85%。探针里的步进循环没有历史用量、校准系数恒为 1，触发时的真实占用随会话的内容比例偏离七成；真实会话里系数由前面的请求校准，会收敛到七成。下一步的偏离只核对了第一个点（128k：不压缩与压缩后都在读同一批控制器文件，方向一致），其余六个点没有核对（用户指示停止测试）。真机未测。

**不做 / 另案**：跨回合清理旧思考（尾部按预算保留后已有上界；GLM 文档要求思考原样回传；hermes 对 OpenAI 兼容供应商也不清理）；探查子 agent 隔离；手动 `/compact`。

> **修订记录**：2026-12-06 前的算法固定保留最后 6 条消息级轮次（≈3 个工具步）、更早的一切压成「≤300 字」、摘要伪装成用户消息插在历史头部（无任何标记，常常是压缩后唯一的用户消息——12-05 真机案例里模型把摘要里编出的待办当成任务，终答跑偏）、下次压缩时上一份摘要被当成对话内容再摘一遍（套娃）、只改内存不落盘（重启后全量还原再压一次）、按条数不按体量、失败时退化为截断。
>
> 2026-12-07 摘要定位对齐 hermes（用户反馈：压缩后回答容易偏离用户想要的）：说明改为纯参照、不回应摘要里的请求、只回应摘要之后的用户消息、最新消息优先、反向信号终止在途工作；结束标记移到用户原话上沿（原话是消息最后一段）；删去「原话是当前请求、已完成就据此作答」；摘要首栏目由「用户请求与意图（最新请求逐字）」改为「目标与约束」（原话已在摘要之外）；「进行中」栏目加实（改过的文件及状态、最近一次测试或构建命令及结果、后台任务及状态）；用户原话上限 2000 → 12000 字符。尾部切点不前挪（回放数据见上）。验证：`cargo test --workspace` 838 过 / 0 败 / 1 忽略；回放触发点不变。摘要质量与「压缩后不重做」仍待真机。
>
> 2026-12-07 摘要输入超限不再丢开头（用户拍板「不要丢掉开头，应该压缩工具的输出」；起因是上面的真实模型回放：九份摘要里四份声明「前面被省略，请求靠推断」）。原先超上限时从最旧一端按条丢弃，而开头正是最早的用户消息——确定性重放里，128k 窗口（系数 1.0）最长会话的首次摘要丢掉了「给对接用户加聊天审计」这条原始需求（输入 38,125、上限 25,600，丢开头 806 行）。改为 `fit_summary_input`：五档裁剪（`INPUT_LEVELS`），缺省档不超上限原样；超了依次降档，1、2 档只压工具输出与调用参数（每条 1200 / 400 字符），3、4 档连文本一并压短（2500 / 800）；任何一档都不整条丢弃，最细一档仍超时照常返回。上限公式当晚未动（窗口 × 20%：32k→6,400、128k→25,600、200k→40,000、1M→64,000；次日起放宽，见下一条）。重放验证：六种窗口与系数组合下被丢的用户消息全部为 0（修前 128k 丢 2/3、200k 丢 2/4、32k 丢 7/9）；上述那次落在第 3 档（38,125 → 22,661）。步数多的开发会话天然压得狠：那个会话被摘要的 232 个工具步里，工具输出占 59%、调用参数占 31%，工具输出平均每条才 386 字符，体量主要来自步数。压细后的摘要质量未用真实模型复验。验证：`cargo test --workspace` 842 过 / 0 败 / 3 忽略。
>
> 2026-12-08 摘要输入上限放宽（用户问「1M 才 6 万多，会不会太低」，拍板按建议改）：上限由 min(窗口 × 20%, 摘要预算 × 8) 改为 **窗口 × 30%**（不低于 4000），不再与摘要预算挂钩——原先窗口 32 万以上不再增长，1M 卡在 64,000（占 6.4%）。依据：触发时旧区最大约占窗口 38%，8 个本机会话首次摘要的材料实际占 14%~30%，20% 卡在常态中间（128k 与 200k 共 5 例里 2 例被迫压细）；摘要调用的耗时主要在输出（glm-5.3 实测每个输出 token 约 12 毫秒，输入占比很小，大输入的耗时是外推）。现值：32k→9,600、128k→38,400、200k→60,000、1M→300,000。重放：128k 与 200k 的首次摘要不再需要压细，32k 那一例由第 3 档降为第 1 档，被丢的用户消息仍为 0。验证：`cargo test --workspace` 842 过 / 0 败 / 3 忽略。
>
> 2026-12-08 触发线挪到窗口的 70%、量整个请求（用户拍板；起因是观察到 zcode 到八九成才压缩，实验结论是 80% 在现行预算表下够不着）：软上限由「历史 × 校准 ≥ 75% × (40%+30%) × T_ctx（≈ 窗口的 47.25%，只量历史）」改为「(历史 + 固定部分) × 校准 ≥ 窗口 × 70%」，`SOFT_LIMIT_PERCENT` 退役、新增 `SOFT_LIMIT_WINDOW_PERCENT` 与 `soft_limit()`；`BudgetReport` 增 `overhead_est` / `request_est`，判定入口改为 `needs_compaction_at(校准)`。`compact()` 增固定部分参数，够用线与超限判定同口径；拆出 `compact_to()`（线由调用方给，窗口相关的其余预算按真实窗口；`compact` 是它的封装）。loop_runner 新增 ⓪ 段：判定前先备好系统提示词、技能、项目、工具清单并算出固定部分，② 组装复用。对比数据、探针口径更正与验证边界见上。真机未测。

### 5.3 read_file 摘录策略实现要点

| 要点 | 实现 |
|---|---|
| 默认区间 | 起始 400 行或 32KB（先到为准）；带行号返回 |
| 超长文件 | 返回 total_lines + 首段 + 提示"可指定行区间再读"；模型带 offset/limit 分页续读（结果标注 [truncated, offset=X]） |
| 二进制/非 UTF-8 | 拒读内容，仅返回元信息（size/mtime/类型嗅探） |
| 敏感文件 | .env*/ *.pem / id_rsa* / *credentials* / .npmrc 默认拒（8026）；显式授权后仍打码（masking 先于进上下文） |
| trust 标记 | 本地工作区文件=trusted；所有进入上下文的段带 trust 标签（§注入防御输入） |
| 大文件写绕过 | 文件类工具结果只回摘要+行数，强制模型再 read_file 摘录（09 §7.4） |

### 5.4 关键文件 map

维护：工具结果中出现的路径（read/edit/search 命中）→ 一句话用途 + 关键行号；LRU ≤64 条；compaction 不清除；随 agent_context 持久化。

## 6. 工具执行管线（bbrt-tools/pipeline.rs）

```
function execute_pipeline(session, call):
  # 0) 展示
  emit(tool.call, callId, tool, args=masking(args), risk)
  # 1) 风险级判定
  risk = registry.risk(tool)（mcp.*/app.* 取 server/生态清单，缺失默认"中"；未注册 → 拒绝 8002）
  # 2) 权限模式矩阵检查（gate①→③）
  d1 = sec.gate.policy(tool)            # 租户禁用 → 8006
  d2 = sec.gate.perm_point(tool)        # run_command/full-auto 权限点 → 8002
  d3 = sec.gate.matrix(mode, tool)      # 09 §4.1.1：A 放行 / X 拒绝 / C 走确认
  # 3) 三级记忆查询（gate④）
  if sec.memory.match(tool, args):      # once/session/permanent（参数模式匹配）
     decision=allow, source=memory      # 审计记 decision_source
  # 4) 需确认 → permission.request
  if need_confirm:
     emit(permission.request, preview(kind: command/diff/obo))
     ans = await(permission.response, timeout=120s)   # 超时=deny；editedArgs/acceptedHunks 生效
     if deny: append(拒绝理由); emit(tool.result, ok=false, blocked=…); return
  # 5) 沙箱校验（09 §4.3 [3][4][5]）
  sandbox.check_paths(args)  ∉ 白名单/符号链接逃逸 → 8020/8024（写 agent_sandbox_violation）
  sandbox.check_network(args) 越白名单 → 8025 + 杀进程
  # 6) 执行（按注册表来源分派）
  result = dispatch_by_source(call)      # builtin.execute（本地工具，沙箱内执行）
                                         # | mcp.call(call, obo)（网关/外部 MCP 工具：OboCache 取主体
                                         #   令牌逐请求注入，连接凭证由 bbrt-mcp 持有，D14 §6.2）
                                         # 超时默认 300s（1–600s）→ 取消（本地 SIGKILL 进程组 8023 / MCP 侧取消请求）
                                         # 输出累计 1MB 截断头尾各 50%；资源超限→杀+8022（本地进程）
  # 7) 结果脱敏
  result = masking(result)               # 打码先于上下文/UI/审计 args_digest
  # 8) 审计 JSONL 追加（哈希链）
  sec.audit.append({ts, session_id, call_id, tool, args_digest, result_digest,
                    decision, decision_source, prev_hash→hash})
  # 9) 回填上下文
  ctx.push_tool_result(truncate(result)) # 单条截断/分页；旧结果降级摘要
  emit(tool.result, ok, summary, truncated, exit_code, durationMs)
```

**用户「停止」时的在途工具**（2026-12-14 用户报修「有工具在执行时会话停不下来」）：此前只有 run_command 看取消旗（2026-12-03），回合线程对其余工具是同步 `tools.execute` 干等——MCP 调用/http_fetch 要等 30s 超时或服务端回包、看图要等模型调用结束，按「停止」只是把旗立起来，回合要等工具自己返回才收口。现在分两层：

- **回合层**（`executor::execute_interruptibly`，主回合与子 agent 工具段同口径）：除 run_command（自带取消，等它杀完进程把 exit 码/部分输出如实入史）外的工具在工作线程执行，回合线程只等——旗置位即不再等，回 `Blocked{8002, "[用户停止] <tool> 已中止（已运行 Ns）；已发出的调用会在后台自然结束，结果不再回填"}`，事件/WAL/历史与 run_command 取消同形，回合按中断收口。被放弃的线程跑完即丢弃结果；**本层只保证回合不等它，已发出的调用（MCP 请求已到服务端、curl 已在跑）会在后台自然结束**——各工具能真中止的自己负责。
- **MCP 层**（`McpClient::call_cancellable`，pipeline 对 `mcp.*` 工具带取消旗）：连接表被别的会话占用时轮询等锁、stdio 等响应按 100ms 切片、HTTP 读响应按 250ms 切片，片间查旗——置位即 `McpError::Cancelled`（stdio 先给 server 发 `notifications/cancelled`，支持的 server 据此停工），释放连接锁、不等 30s 超时；pipeline 把它映射成 `[用户停止] MCP 调用已取消：…`（8002，不喂错误教训连击）。迟到的响应按乱序响应入缓冲，不串到后续请求。

http_fetch（沙箱 curl ≤30s）与 vision_analyze（模型调用）未做真中止——由回合层兜底，后台跑完自然结束。

**回合线程 panic 兜底**（2026-12-14 现场：`bbrt-sec/masking.rs` 私钥块头 80 字节窗口按字节切片，落在中文字符中间 panic——读本文件自身必中；回合线程死亡后 turn.end 永不发出、界面永远「运行中」、按「停止」立的是没人读的旗）：`run_steps` 经 `run_steps_guarded` 包 `catch_unwind`，panic 就地转回合级错误（`SessionEvent::Error` 8027 非致命 + `turn.end` reason=protocol_error + idle），会话可直接继续；发生在工具批中途时悬空的 tool_calls 按 id 补「[被中断] 工具调用未完成」结果（事件/WAL/历史同补，与重启恢复口径一致），工具卡不卡执行中、下一轮请求合法。工具执行内部的 panic 仍在更内层兜（pipeline catch_unwind / execute_interruptibly 工作线程）。切片 bug 本身已修（窗口按字符边界取整）。

只读并行：read_file/list_dir/glob_files/grep_files/kb_query/doc_read 且 parallel_safe → 可交子 Agent（§7）或并行分发；修改类一律主循环串行（08 §4.5）。修改类首次执行前：`git_snapshot()` → checkpoint.created(pre-edit)（同批共用，间隔 >5min 或跨任务再建，08 §4.4）。

## 7. 子 Agent 调度器（session/loop_runner + tools/dispatcher）

```
function fanout(session, subtasks):        # 触发：快模型判定 complex（多目录/多文件/多信息源）
  subs = subtasks.take(PROBE_MAX_CONCURRENCY)   # 并发 ≤10（2026-12-14 由 3 调为 10；探查类，只读子集）
  for s in subs:
     ctx = 独立上下文 = system(只读探查角色) + 任务指令（仅 s，无主历史） 
         + 工具子集 {read_file, list_dir, glob_files, grep_files, kb_query, doc_read}
     emit(subagent.spawn, subId, taskDigest, task, toolSubset)   # task=完整任务原文（右坞过程流顶部用户条目）
     spawn(sub_loop, steps_limit=15, model=快)
  join:                                    # 任一失败不阻塞
     done → summary ≤2k tokens（不回传原文）
     超步自杀(>15) → 返回部分结果 + fail 标注
     emit(subagent.join, results[])
  主 Agent 基于摘要继续规划（失败项自行补查或标注）
```

约束：子 Agent 复用 09 篇权限模型（只读子集天然 A 放行）；子 Agent 事件全部入 WAL 与审计；子 Agent 不产生检查点（无修改）。

## 9. 崩溃恢复（bbrt-session/wal.rs + recovery.rs）

### 9.1 事件镜像 WAL 格式

- 存储：SQLite `agent_event`（§11）+ 同步 JSONL 双写；**写前日志**：每个出站/入站事件先 `INSERT agent_event(seq 单调)` 并 fsync，再执行对应动作（工具先写意图再执行）。
- 记录：`(id, session_id, seq, type, payload, created_at)`；会话启动时记 `session.start`（含 historyRef）、结束时记 `session.ended`（WAL 闭合标记）。
- 每会话检查点 LSN：`agent_checkpoint.last_event_seq`——该检查点建立时的事件序号。

### 9.2 重放协议

```
function recover(sessionId):
  cp = 最后一个 checkpoint（工作区状态基线）
  evts = agent_event where session_id=? and seq > cp.last_event_seq 顺序读取
  1) 完整性校验：seq 连续 + 首事件为 session.start + 末态一致；断裂/缺失 → 8012
  2) 重建：状态迁移事件重放 state 机 → 终态；stream/tool 事件重建时间线与上下文（压缩态从 agent_context 恢复）
> **压缩态恢复（2026-12-06）**：`recover()` 逐行重建历史，遇**带摘要正文**的 `compaction.done` 行时把内存历史替换成「摘要轮 + 尾部」——尾部 = 此行之前已重建出的最后 `kept_rounds` 轮（压缩时原样保留、摘要不覆盖的那段，靠原文续接）。压缩发生在回合第一步时，那条用户消息在 live 历史里算在尾部轮数内、重建流程里还挂在 pending：这里少取一轮，入史后次序与 live 一致。harness 提醒等不入 WAL 的轮次让重建历史略短 → 取到头为止；切点落在工具结果上就前挪到发起它的 assistant。更早的未决工具调用随旧历史作废。没有正文的行（2026-12-03~05 旧行、清理方式）照旧忽略。重启续会话因此保持压缩态，不再全量还原后重压；界面历史仍展示全部原始消息（走 `wal_history` 投影，与此无关）。回退（`session.rollback`）删行后重放：回退点在压缩行之后 → 摘要轮保留；在之前 → 压缩行一并被删，全量重建。
  3) 未决处理（2026-12-24 改口径）：执行中的普通工具调用视为失败并回填理由；**未决的提问/审批不再作废**——WAL 的 `clarify.request` / `permission.request` 行（2026-12-24 起带全文：question/options_json 或 tool/args_masked/preview/…）保留为 `pending_gate`：恢复时把卡片重发给宿主、会话停在 `waiting_clarify` / `waiting_permission`（不降级为 paused），那个门控工具调用也不回填「被中断」。用户作答后 RT 把它补成该工具调用的结果并 `resume_turn` 续跑同一回合；用户不回答直接发新消息→ 门控按 cancelled 收口、历史补工具结果（`[未回答]`）。旧行只有 id 时从 `q-`/`pr-` 前缀剥 call_id。
  3b) 恢复后的会话身份（2026-12-24）：`revive_session` 按 `agent_session.origin` 还原 Scene（project-lead / project-issue / project-worker / project-evolution，迁移 013 回填 origin 为 NULL 的 `[进化]` 会话）——之前不看 origin，重启后负责人会话被还原成普通 Project 场景（project_* 全被剔）、事项会话丢零拦截。
  4) emit(session.ready, restored=true, replayedEvents=n)
  损坏（8012）→ 会话降级只读快照（UI 供用户新建会话续接，08 §9 / 09 §4.6）
```

宿主侧重启策略：pong 超时/进程退出 → 指数退避重启 ≤3 次 → 仍失败停止自动重启并提示（PAG-08）。

## 10. 与宿主交互（bbrt-hostapi）

### 10.1 OBO 令牌获取/续签

| 时机 | 行为 |
|---|---|
| 会话启动 | 需要 OBO 的首个公司域工具调用前，若缓存无有效 token → `obo.renew(scopes)`（REQ）等待 `obo.token` |
| 到期前 2min | 定时器触发 `obo.renew`（静默，UI 无感）；成功则原会话继续 |
| 续签失败/宿主拒绝 | 60s 宽限内重试；仍失败 → 会话 `paused`，UI 提示恢复登录（08 §4.2） |
| scope 收敛 | 续签返回的 scopes 小于所需 → 重算（03 §6.4）：收敛后可继续则继续，否则 permission.request(obo) 重新向用户申请 |
| 令牌边界 | token 仅存 Runtime 进程内存；不过 WebView、不下发子智能体（17 §5.1）、不写日志与审计明文 |

### 10.2 stdio 协议版本协商（v 字段）

initialize 携带 `protocolVersion`（宿主支持集）；Runtime 返回 `initialize.result.runtimeVersion + protocolVersion`；不一致时：大版本不同 → 宿主换发兼容版本 Runtime 包（08 §3.1 独立升级通道）；小版本差异 → 双方按"未知字段忽略、未知 type 跳过并计数"运行。`runtime.ready` 在握手完成后发出，宿主以此为"可接收 session.start"信号。

## 11. 本地 SQLite schema 全表 DDL（bbrt-store/migrations/001_init.sql）

```sql
-- 数据目录：客户端 agent/ 子目录；WAL 模式；busy_timeout=5000
CREATE TABLE agent_workspace (
  id             TEXT PRIMARY KEY,             -- ws-<ulid>
  path           TEXT NOT NULL UNIQUE,         -- realpath
  name           TEXT NOT NULL,
  is_repo        INTEGER NOT NULL DEFAULT 0,   -- git 探测
  trusted        INTEGER NOT NULL DEFAULT 0,   -- 信任确认（08 §4.4）
  extra_dirs     TEXT,                         -- JSON: 例外目录[]
  last_opened_at INTEGER NOT NULL,
  created_at     INTEGER NOT NULL
);

CREATE TABLE agent_session (
  id            TEXT PRIMARY KEY,              -- sess-<ulid>
  workspace_id  TEXT REFERENCES agent_workspace(id),
  title         TEXT NOT NULL DEFAULT '新会话',
  form          TEXT NOT NULL DEFAULT 'workbench' CHECK(form IN('embedded','workbench')),
  mode          TEXT NOT NULL DEFAULT 'ask' CHECK(mode IN('ask','auto-edit','full-auto')),
  model_policy  TEXT NOT NULL DEFAULT 'auto' CHECK(model_policy IN('fast','strong','auto')),
  status        TEXT NOT NULL DEFAULT 'idle',  -- §3 状态机枚举
  share_enabled INTEGER NOT NULL DEFAULT 0,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  ended_at      INTEGER,
  summary       TEXT
);
CREATE INDEX idx_session_status ON agent_session(status, updated_at DESC);

CREATE TABLE agent_event (                     -- 事件镜像 WAL（§9.1）
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id  TEXT NOT NULL REFERENCES agent_session(id),
  seq         INTEGER NOT NULL,                -- 会话内单调
  type        TEXT NOT NULL,
  payload     TEXT NOT NULL,                   -- JSON
  created_at  INTEGER NOT NULL,
  UNIQUE(session_id, seq)
);
CREATE INDEX idx_event_session ON agent_event(session_id, seq);

CREATE TABLE agent_checkpoint (
  id             TEXT PRIMARY KEY,             -- cp-<ulid>
  session_id     TEXT NOT NULL REFERENCES agent_session(id),
  git_ref        TEXT,                         -- refs/bbc-agent/{session}/cp-{n}
  untracked      TEXT,                         -- JSON: 未跟踪文件清单
  files_changed  TEXT NOT NULL,                -- JSON: [{path,add,del}]
  reason         TEXT NOT NULL CHECK(reason IN('pre-edit','pre-command','manual','pre-restore')),
  last_event_seq INTEGER NOT NULL,             -- 重放起点（§9.2）
  created_at     INTEGER NOT NULL
);
CREATE INDEX idx_cp_session ON agent_checkpoint(session_id, created_at DESC);

CREATE TABLE agent_context (                   -- 上下文持久化（压缩态）
  session_id      TEXT PRIMARY KEY REFERENCES agent_session(id),
  history         TEXT NOT NULL,               -- JSON: 近 N 轮
  archive_summary TEXT,                        -- JSON: 归档摘要段
  key_file_map    TEXT,                        -- JSON: path→{usage,lines}
  token_usage     TEXT NOT NULL,               -- JSON: {in,out,by_model}
  updated_at      INTEGER NOT NULL
);

CREATE TABLE agent_tool_grant (                -- 三级记忆（09 §4.2）
  id          TEXT PRIMARY KEY,
  session_id  TEXT,                            -- scope=session 时归属会话
  tool        TEXT NOT NULL,
  pattern     TEXT NOT NULL,                   -- 命令前缀/路径通配/域名
  scope       TEXT NOT NULL CHECK(scope IN('once','session','permanent')),
  granted_at  INTEGER NOT NULL,
  expires_at  INTEGER,                         -- once=立即；session=会话结束
  source_card TEXT                             -- 审批卡摘要（PAG-11 展示）
);
CREATE INDEX idx_grant_tool ON agent_tool_grant(tool, scope);
-- permanent 同步镜像至文件 agent/allow.json（09 §4.2，不上云）

CREATE TABLE agent_audit_meta (                -- 审计 JSONL 索引与链头
  session_id  TEXT PRIMARY KEY REFERENCES agent_session(id),
  file_path   TEXT NOT NULL,                   -- agent/audit/{session}.jsonl
  events      INTEGER NOT NULL DEFAULT 0,
  first_ts    INTEGER, last_ts INTEGER,
  chain_head  TEXT NOT NULL,                   -- 哈希链头（锚定上报）
  anchored_at INTEGER,
  report_mode TEXT NOT NULL DEFAULT 'metadata' CHECK(report_mode IN('off','metadata','full'))
);

CREATE TABLE agent_sandbox_violation (         -- 被阻止操作（09 §5.1）
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id TEXT NOT NULL REFERENCES agent_session(id),
  kind       TEXT NOT NULL CHECK(kind IN('path','network','resource','rule','danger-cmd')),
  detail     TEXT NOT NULL,                    -- 打码后
  code       INTEGER NOT NULL,                 -- 8020-8026
  ts         INTEGER NOT NULL
);
CREATE INDEX idx_violation_session ON agent_sandbox_violation(session_id, ts DESC);


-- D08 的 agent_approval_cache（宿主侧 UI 缓存表）不属 Runtime 库，DDL 见 D08 §6.1
```

## 12. 边界与异常

| 场景 | 机制 |
|---|---|
| 活跃会话 >3 | manager 拒绝 session.start，回 error（提示关闭旧会话） |
| 事件镜像磁盘写失败 | WAL 降级：暂停会话+error（审计不可丢）；恢复后补写 |
| 用户手动改仓库与 checkpoint 基线不一致 | 差异检测后重建基线并提示 |
| 快模型分类不可用 | 危险命令识别保守 confirm（09 §4.4）；compaction 摘要器失败 → 确定性交接并标记 degraded（不截断、不终结回合，§5.2） |
| OBO token 泄漏面 | 仅 Runtime 内存+宿主通道；日志/审计/子进程全链路不可见明文 |
| 休眠/进程挂起 | 恢复后 SSE 按断流重试；>10min 未恢复 → paused |
| 同工作区双会话 | 提示冲突风险（08 §7） |
| 内存预算 | 空闲 <80MB：上下文压缩态存储、事件镜像批量 flush、闲置会话 30min 无活动转 archived（可恢复） |
| 审计哈希链断裂 | 8027 告警（UI 高危横幅），本批不上报，标记待人工核验 |

## 13. 开放问题

1. **session.state 枚举差异**：08 §4.7 为 starting/active/thinking/tool_running/waiting_permission/paused/ended；D11 细化为 §3 的 7+1 态（active/thinking/tool_running 收敛为 running，新增 subagent_fanout/waiting_clarify 等；委派审查两态 waiting_review/delegating 已随委派域退役 2026-11-19）
2. **消息命名回填**：`session.ready`（原 session.started）、`checkpoint.created`（原 checkpoint.event）、新增 `runtime.ready/checkpoint.create/subagent.spawn/subagent.join/run.cancel/stream.delta.channel` 需在 08 §6.1 登记对齐（D08 开放问题 1/2 同源）。
3. token 估算启发式的按模型校准表来源（离线标定 vs 网关返回 usage 回填）——阶段三定。
5. cgroup 不可用（共享开发机）时资源限制自动降级策略的检测与提示（09 §9.5）。
6. WAL 双写（SQLite+JSONL）是否可合并为单写（SQLite WAL 模式性能实测后定）。
