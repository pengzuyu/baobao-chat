# D48 · 事件接入与事件驱动 Agent 设计

> **⚠ 2026-12-17 下线注记**：事件中心整体移除——壳侧 webhook 监听（event_ingress / event_commands）、事件中心页与二级导航「事件」、插件清单 `bbc.ext.events` 自动注册、示例插件 gitlab-events 均已删除。外部系统 → 人的通知改由服务端 D54（系统通知源）承担，不再提供「事件唤醒 agent」。本文仅作历史设计留档。

> 2026-12-26。起因：内网 GitLab/Jenkins/运维平台要接入 BaobaoChat——「有人邀请我检视 MR，agent
> 自动按我的流程做检视、结果可追问、满意了点同意」这类**事件唤醒 agent** 的场景。现状缺口：
> 插件只能注册「agent 拉」的工具，没有「平台推」的入站事件面。
> 拍板：**宿主建管道（接入/规则/分派），插件带目录（适配器声明），用户在事件中心调档位**。

## 0. 设计决策

| # | 决策 | 理由 | 被否方案 |
|---|---|---|---|
| 1 | 四段管道：**Ingress 接入 → 归一化信封 → 规则路由 → 分派** | webhook 只是运输通道（各家 payload/鉴权/重试全不同）；Argo Events/Alertmanager 同骨架——归一化解耦后新系统接入只多适配器，管道零改动 | 每系统一个端点各写各的（点状，无法扩展） |
| 2 | 处理深度分**四档 L0-L4**；**L3/L4 = 唤醒会话的权限档位**（ask / full-auto） | 「哪些事件让 agent 处理」不是二选一，是深度光谱；L3「分析自由、写操作弹卡等人点同意」= ask 档天然语义，L4 自主 = full-auto——**不新造确认机制，审批卡即「点同意」** | 为「检视完等人确认」新造行动卡/确认流（重复建设） |
| 3 | **适配器声明在插件**（`bbc.ext.events` 清单块，bbc.ext 透传链），管道在宿主 | 「市场只管最关键的，其余客户端自己做」同路线（D46 先例）；装 GitLab 插件=适配器+skill+工具+推荐规则整套场景包 | 适配器全宿主内置（每系统都发壳版本） |
| 4 | 规则配置在**事件中心**（独立页面）；插件页只放入口+状态徽标 | 事件规则是横切关注点（「几个系统在发事件、分别怎么处理」），收件箱天然属中心；先例：语音包配置在设置→通知（D46）、视图开在左栏/右坞（D45）——插件贡献能力，宿主消费面出配置 | 配置散在各插件详情页（无统一视图） |
| 5 | 未匹配规则默认 **L1 通知**；L0 归档仅显式配置 | 宁可多告知，不默默丢 | 默认归档（漏事件无人知） |
| 6 | 未知系统兜底：事件中心手建**自定义源**，字段用 JSONPath **从首事件取样**配置 | 没见过的系统不可能预知类型；首事件进收件箱永不丢，之后就地成规则 | 要求所有系统都有适配器才能接入 |
| 7 | webhook 监听器**独立 bind 内网地址/端口**，与 `/mcp/local`（本机+轮换 token）物理分离 | ExtHub 现只监听 127.0.0.1（本机外部 agent 用）；收 GitLab 推送必须内网可达——local_token 面绝不对外 | 复用 ExtHub 端口加路径（本机 token 面暴露风险） |
| 8 | 唤醒会话**复用定时任务会话链路**（schedule Runtime 起会话+通知+未读） | 定时任务已是「无用户输入自动起会话」的现成先例，触发源从 cron 换成 webhook 即可 | 新造一套事件会话生命周期（重复） |

## 1. 事件信封（归一化模型）

路由与分派**只认信封不认厂商**：

```json
{
  "id": "evt_01HXYZ…",              // 宿主生成（幂等键另见 dedup_key）
  "source": "gitlab",                // 事件源 id（适配器声明 / 自定义源名）
  "type": "mr.review_requested",     // 适配器枚举的自定义源 type=raw
  "subject": "MR !195 登录页改造",    // 人读主题（适配器 fields.subject 映射）
  "summary": "张三请你检视 feature/login → main",  // 一句话摘要（L1 通知文案）
  "dedup_key": "gitlab:mr:195:review_requested",   // 幂等（GitLab 会重推）
  "payload": { …原始 JSON… },        // 归档保留，取样配置器/深度处理用
  "received_at": 1797052800
}
```

## 2. 管道四段

### 2.1 Ingress（接入）

- 端点：`POST /webhook/<source>`（source 未配置 → 404 默认拒绝）
- 鉴权：按适配器声明 `verify.type` —— `header-token`（GitLab `X-Gitlab-Token` 明文比对）/ `hmac-sha256`（GitHub 式签名）/ `bearer`
- 幂等：`dedup_key` 去重窗口（同 key 24h 内只处理一次，重复计数落收件箱）
- 监听：独立内网地址:端口（设置页可配，默认仅内网段）；与 `/mcp/local` 分离（决策 7）
- 并列入口（预留，不做）：邮件入站、轮询采集器——进管道后同样走 ②③④

### 2.2 归一化（适配器 / 通用映射）

- 有适配器：按声明 `types[].match` 判定 type，`fields` 映射 subject/summary
- 无适配器（自定义源）：`type=raw`，用户在收件箱取样后配 JSONPath 映射

### 2.3 规则路由（事件中心配置，`eco/event-rules.json`）

```json
[
  { "match": { "source": "gitlab", "type": "mr.review_requested", "reviewer": "$me" },
    "action": "agent-prepare", "skill": "mr-review", "mode": "ask" },
  { "match": { "source": "jenkins", "type": "build.finished", "result": "FAILURE",
               "consecutive": 1, "cause_hint": "flaky" },
    "action": "agent-auto", "skill": "ci-retry", "mode": "full-auto" },
  { "match": { "source": "gitlab", "type": "mr.merged" }, "action": "archive" }
]
```

- **首匹配**生效；match 维度可逐步加：type / payload 字段值 / 上下文（连续失败数）/ 时段（免打扰期全部降 L1）
- `$me` = 当前登录用户在事件中心的身份映射（如 GitLab 用户名，配置于源详情）

### 2.4 分派（四档）

| 档 | 行为 | 机制映射 |
|---|---|---|
| L0 归档 | 只进收件箱 | 落 `eco/events/`（SQLite 或 JSONL） |
| L1 通知 | IM 消息 + 提示音（现有 message 音） | 复用 IM 系统消息/通知链 |
| L2 摘要 | 轻量总结一句附在通知里 | 轻量模型调用（压缩器同族） |
| L3 预处理 | 起 agent 会话按 skill 跑；**写操作弹审批卡** | 定时任务会话链路 + **ask 档** |
| L4 自主 | agent 直接处理完，事后 IM 报告 | 同上 + **full-auto 档** + 事后报告 |

L3/L4 会话出现在工作台会话列表（标题=事件 subject），提示音+未读——用户随时打开追问（普通对话）。

## 3. 适配器声明（`bbc.ext.events` 清单块）

```json
"bbc": {
  "events": {
    "source": "gitlab",
    "verify": { "type": "header-token", "header": "X-Gitlab-Token" },
    "identity": { "map": "$.user.username" },       // $me 匹配用
    "types": [
      { "id": "mr.review_requested", "label": "请求检视",
        "match": "$.object_attributes.action == 'update' && $.reviewers[*].username contains $me",
        "fields": { "subject": "$.object_attributes.title",
                    "summary": "$.user.name 请你检视 " },
        "default": "agent-prepare", "skill": "mr-review" },
      { "id": "pipeline.failed", "label": "流水线失败",
        "match": "$.object_attributes.status == 'failed'",
        "default": "summarize" },
      { "id": "mr.merged", "label": "MR 合并", "match": "$.object_attributes.action == 'merge'", "default": "archive" }
    ]
  }
}
```

| 字段 | 说明 |
|---|---|
| `source` | 事件源 id（webhook URL 段、secret 键名、规则引用） |
| `verify` | 鉴权方式声明 |
| `identity.map` | payload 中「事件主体用户」位置——`$me` 过滤的依据 |
| `types[].match` | 类型判定表达式（JSONPath 取值 + 比较/包含） |
| `types[].fields` | subject/summary 的 JSONPath 映射 |
| `types[].default` + `skill` | 推荐档位与关联 skill——安装导入时预填规则，用户可改 |

服务端照例不解析 `bbc.ext.events` 语义（bbc.ext 透传链同款；示例：examples/plugins/gitlab-events）。

## 4. 事件中心（信息架构）

```
事件中心（左栏导航项）
├─ 事件源
│   ├─ gitlab   ● 已连接（最近事件 2h 前）
│   │    ├─ Webhook 地址  http://<内网IP>:<端口>/webhook/gitlab [复制]
│   │    ├─ Secret        ••••••  [重新生成]
│   │    └─ 规则（按 types 目录逐条）
│   │         请求检视 mr.review_requested  [L3 预处理 ▾] skill: mr-review
│   │         流水线失败 pipeline.failed     [L2 摘要 ▾]
│   │         MR 合并     mr.merged          [L0 归档 ▾]
│   ├─ jenkins  ○ 适配器在，secret 未配置
│   └─ ＋ 新增自定义源（通用 JSONPath）
└─ 事件收件箱（全部事件可回看：时间/来源/类型/档位/处理结果；raw 取样入口）
```

- 装带 `bbc.ext.events` 的插件 → 事件源**自动出现**（2026-12-26 已实现，导入式：装机 finalize 钩子读清单导入源+默认规则，幂等——重装/升级不重复不覆盖用户改动；secret 缺失才生成、明文仅装机弹卡显示一次；卸载/禁用插件→源自动停用、规则保留，重装/启用自动恢复；自定义源「起名即出 secret」一步到位，「新增事件源」实际简化为「确认自动出现的源」）
- 插件页详情：显示「声明了事件源 gitlab（3 种事件）」+ 配置状态徽标 + 「去事件中心配置」深链
- 插件卸载/禁用 → 源标灰、规则保留、事件降级 L1「无适配器，按原样告知」
- Webhook 地址页面**自动拼真实地址**（2026-12-26 补，用户报「要人自己找 IP 体验不好」）：壳侧枚举本机 IPv4 候选——**不开任何 socket**（UDP 探测法在 Windows 防火墙/macOS 应用防火墙下会被当作监听入站弹授权，用户点取消还生成拦截规则连累 webhook 监听），各平台走原生接口：unix getifaddrs（libc 在依赖树，按 IFF_UP/IFF_LOOPBACK 常量过滤、取 ifa_netmask）/ Windows GetAdaptersAddresses（OperStatus Up、跳过 SoftwareLoopback、DadState Preferred/Deprecated、OnLinkPrefixLength 换掩码）；按**真实掩码**判「与编译期注入的 BBC 服务端同网段」；**发往服务端的路由出口网卡**为默认候选（读系统路由表最长前缀匹配：macOS sysctl NET_RT_DUMP / Linux /proc/net/route / Windows GetBestInterfaceEx，同样不开 socket——服务端不在本机任何网段、经路由器转发时，如本机只有 10.1.x 与 192.168.111.x 而服务端在 172.16 段，同网段判不出来，路由判到经 192.168.111.254 转发的那张网卡），页面明示「服务端不在本机网段，经该地址路由可达」；候选带网卡名（Windows 虚拟网卡多——WSL/Hyper-V/VMWare，靠 FriendlyName 区分）；末位恒补 127.0.0.1「仅本机」（GitLab/Jenkins 跑本机的场景）。多网卡出下拉；监听模式三分——回环（只本机可达→警示+改地址输入）/ 0.0.0.0 全部网卡 / 绑定单 IP（只有该地址可达；该 IP 已不在本机网卡上→警示「监听起不来」）。监听线程空闲 1s 轮询配置 listen，变更即关旧监听重绑（改地址即时生效不必重启，防火墙授权框在这一刻弹、因果可见）；首次监听内网地址提示放行系统防火墙授权。**意图化改版（2026-12-26 二次，用户拍板「默认内网共享」）**：裸地址/输入框换成「接收范围」二选一——仅本机（127.0.0.1）/ 内网共享（0.0.0.0），**默认 listen 从 127.0.0.1:8791 改为 0.0.0.0:8791**（推翻本稿初版安全默认：门槛本就在 per-source secret——未注册 404、密钥错 401，开箱即可收内网推送；旧配置不迁移，legacy 绑定单 IP 失效时引导切共享）；共享模式地址默认选「发往服务端出口网卡」，Secret 弹卡与装机注册卡均带完整 Webhook URL 一站式复制（壳 `webhook_base` 同口径）。**切换反馈（2026-12-27 补，用户报「点击仅本机/内网切换没有任何反应、一点提醒都没有」）**：根因=页面用了 `App.useApp()` 而应用树没有 antd `<App>` provider——`message` 是空对象，`message.success` 直接抛 TypeError 被同函数 catch 住再抛，`save` 整体 reject、后续刷新被跳过，Segmented 停在旧档、toast 一个不出（配置其实已写、监听线程也已重绑）；改用全仓惯例的静态 `message`。切换后不再靠「数秒内生效」静态文案：壳侧 EventCenter 记监听线程**实际绑定地址/最近 bind 失败的（地址,原因）**（`event_listen_status` → `{configured, bound, error}`，替代 `event_listen_addr`），前端切换即写配置并进「正在切换到 0.0.0.0:8791…」（Segmented 禁用 + Alert 图标转 Spin），500ms 轮询到 bound===目标 → toast「已生效：监听 …（内网其它机器可以推送）」；目标地址 bind 失败 → Alert 转 error 显示原因（30s 自动重试）+ toast；30s 未绑上（防火墙授权框没人点）→ warning 提示、页面每秒自跟到绑上为止。打开页面同样展示实际绑定地址，启动时 bind 失败不再只有日志

## 5. 配置与凭据

| 凭据 | 方向 | 谁生成 | 用户动作 |
|---|---|---|---|
| API Token（`glpat-…`） | 出站：插件调平台 API | **平台**（GitLab Preferences → Access Tokens，勾 `api`） | 复制 → `secret_set("GITLAB_TOKEN", …)`（审批卡确认） |
| Webhook Secret | 入站：验平台推送 | **BaobaoChat**（事件中心「重新生成」，密码学随机） | 复制 → 粘到平台 webhook 配置的 Secret token 栏 |
| 地址/用户名/身份映射 | — | 用户的環境信息 | `secret_set`（GITLAB_URL/GITLAB_USER）+ 源详情 identity |

- 每 source 一个独立 secret（隔离：一处泄露不通吃；独立轮换）
- 全部存 `secrets.env`（`GITLAB_WEBHOOK_SECRET` 等），事件中心引用——与 D47 凭据体系统一
- **首次配置 agent 引导**（不做事门向导 UI）：skill 内写「首次使用检查」——`secret_list` 查凭据齐不齐 → 缺则向用户要 → `secret_set` → 调只读 API 验证 token → 打印 webhook 配置指引（URL+secret 抄过去）
- `secret_set` 审批卡参数**掩码显示**（值 `••••`，只显键名）——实现管道时一并做

## 6. 安全面

| 项 | 口径 |
|---|---|
| 监听隔离 | webhook 监听器独立 bind（默认仅内网段），`/mcp/local` 本机面绝不对外 |
| 鉴权 | 每 source 一 secret；支持 header-token / hmac / bearer；未配置 source 404 |
| 幂等 | dedup_key 24h 去重窗口，重复计数不重复处理 |
| 触发面 | L3/L4 起会话按档位走门控——写操作审批卡恒在（L3）；L4 仅用户显式启用（full-auto 语义） |
| 前提 | 个人工作站需内网固定地址（DHCP 漂移 webhook 打到别人）；不适用公网场景 |

| L3/L4 模式选择 UX | 事件中心档位下拉即模式选择：L3=ask、L4=full-auto；L4 需二次确认（「agent 将自主执行写操作」警示） |
|---|---|

## 7. 端到端场景（GitLab MR 检视）

```
张三在 GitLab 把 MR !195 的 reviewer 指给你
  → GitLab webhook → POST /webhook/gitlab（X-Gitlab-Token 校验通过）
  → 适配器判型 mr.review_requested，identity.map 匹配 $me
  → 规则命中：agent-prepare + skill mr-review + ask
  → 起会话（标题「检视 MR !195 登录页改造」）：首条消息=事件摘要+「按 mr-review skill 执行」
  → agent 跑 skill：gitlab_mr_diff → 按清单分析 → 检视意见出在会话正文
  → agent 调 gitlab_submit_review 写工具 → 审批卡「提交检视意见到 MR !195」
  → 你收到提示音+未读 → 看结果 → 追问（普通对话）→ 点「同意」→ 提交
```

## 8. 落地分期

| 期 | 内容 |
|---|---|
| **P0 管道骨架** | Ingress 端点（独立监听+鉴权+幂等）+ 事件信封 + 规则引擎（首匹配）+ L1/L3 分派（复用 IM 通知与定时任务会话链路）+ 事件中心页（源列表/规则档位/收件箱骨架）+ secret_set 审批卡掩码 |
| **P1 GitLab 场景包** | GitLab 插件：适配器声明 + gitlab 工具（mr_diff/mr_submit_review 等）+ mr-review skill + 推荐规则；端到端跑通 §7 |
| **P2 Jenkins + 收件箱完整** | Jenkins 适配器 + L2 摘要 + L4 自主档（ci-retry 场景）+ 事件收件箱（回看/raw 取样） |
| **P3 扩展** | 自定义源 JSONPath 取样配置器 + 插件贡献适配器校验 + 上下文/时段维度规则 |

## 9. 不做清单

- 不做服务端事件中转（个人工作站场景，客户端收推即可；「其余客户端自己来做」）
- 不为「等人确认」新造行动卡/确认流——审批卡即确认（决策 2）
- 不做规则脚本/DSL（首匹配 + JSONPath 取值比较够用；复杂判定交给 agent skill）
- 初期不做邮件入站/轮询采集器（管道入口预留）
- 不做多设备事件分发/事件总线服务端化
- 不做事件源市场（适配器随插件分发即可）
