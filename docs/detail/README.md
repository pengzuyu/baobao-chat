# 详细设计文档库（D 系列）

> **⚠ 2026-11 瘦身二阶段注记**：音视频通话（rtc/LiveKit）、会议（meeting）域与文件分享外链（/s/{code}）已移除——本文涉及 rtc.*/meeting.*/call_card/通话卡片/会议/分享外链的章节已作废，错误码 4010-4012 与 5xxx 段废弃不复用。删除前快照：git 分支 `backup/full-suite-20261109`。

对应概要设计（`docs/` 00–22 篇；17 篇已随委派域退役删除，2026-11-19）的**详细设计阶段**：页面（区块级线框）、交互（事件级）、接口（字段级）、模型（DDL 级）、响应（四档断点 + 六态 + 性能反馈）、模块划分（文件级目录树）。

## 公共规范（所有模块篇必须遵守）

- 设计系统 / 断点 / 六态 / 快捷键 / 前端工程结构 / 篇章模板：**[D01](D01-客户端总体详细设计.md)**
- 服务端模块划分 / 依赖规则 / 事件总线 / 中间件链：**[D02](D02-服务端模块划分与工程结构.md)**
- 协议（信封/事件/错误码/REST 约定）：**[14-通信协议设计](../14-通信协议设计.md)**

## 文档索引

| # | 文档 | 对应概要篇 | 覆盖模块 |
|---|---|---|---|
| D01 | [客户端总体详细设计](D01-客户端总体详细设计.md) | 00/01/02 | 窗口/路由/布局/令牌/六态/反馈/快捷键/工程结构 |
| D02 | [服务端模块划分与工程结构](D02-服务端模块划分与工程结构.md) | 02/13/14 | Go 模块/依赖规则/事件总线/中间件/测试 |
| D03 | IM 模块详细设计 | 04 | 会话列表/消息流/群管理/搜索/通知中心 |
| D06 | 文件与图片模块详细设计 | 07 | 传输管理器/查看器/发送预览/我的文件/外链 |
| D07 | 知识库模块详细设计 | 11 | 三级空间/检索/摄入/授权/敏感治理 |
| D08 | Agent 工作台模块详细设计 | 08/09 | 会话视图/审批卡/检查点/运行详情（委派卡与后端管理已退役） |
| D09 | 生态应用与技能模块详细设计 | 10 | 发布向导/灰度/技能市场/安装管理 |
| D10 | 管理后台模块详细设计 | 12 | 仪表盘/组织/用户/角色/策略/审计/用量 |
| D11 | Agent Runtime 内部详细设计 | 08/09 | crate 划分/状态机/stdio 协议/上下文引擎/沙箱管线（bbrt-delegate 已退役） |
| D12 | 身份与组织域详细设计 | 03/12 | **多租户隔离与生命周期/权限判定引擎/权限点全字典/认证页面族/通讯录/账号安全/设备管理**；管理端组织·用户·角色页面外壳见 D10，领域机制与 API/模型在本篇 |
| D13 | 变更控制模式与沙箱执行详细设计 | 09/D11 | **A**：三档模式（变更前确认/自主/完全控制）能力矩阵·配置层级·升降级交互；**B**：无 Docker 沙箱（bwrap/Seatbelt/JobObject 分层防御·降级矩阵·逃逸测试） |
| D14 | 专家 Agent 设计 | 08/10/D11 | 专家 Persona 定义（工具/技能/MCP 绑定）·公司库+个人库两级分发·单专家按需调用（FastPicker 选角）·MCP 客户端/服务端两期方案·对 dsh 的采纳决策记录（原 Team Graph 协作图/会诊已退役，2026-11-19） |
| D15 | Agent 记忆双轨与日报详细设计 | 08/09/D11/D08 | **主动轨**：知识记忆（ZCode 式 memory/*.md+MEMORY.md，工具/规则/会话提炼三写入路径，召回注入）；**被动轨**：活动日志→确定性日报（journal JSONL→reports/YYYY-MM-DD，幂等+回补）；与 09 篇权限三级记忆正交 |
| D16 | [子 Agent 三形态与 Run 记录模型设计](D16-子Agent三形态与Run记录模型设计.md) | 08/D11/D14 | **最终口径**：通用子 agent（同主 prompt 全工具）/专家（建议配置+本地覆写）+terminal 后台命令；**run 记录**：agent_run 统一审计行+调用链字段+事件挂 run_id；同步等待窗 120s+超窗转后台+无时长上限（原「本机 CLI 委派」形态已退役，2026-11-19） |
| D18 | [IM 内嵌 Agent 卡详细设计](D18-IM内嵌Agent卡详细设计.md) | 08/D03/D08/09 | **(用户,会话) 一会话**·完整过程透明卡（思考/工具/结论，推翻 D08 轻量口径）·审批弹框聊天页（推翻 OQ-B08 白名单）·分阶段更新落流（agent_card+PATCH 通道）·升级=文本注入；安全五层纵深登记阶段二（v0.1 复用 agent 既有能力）；bbrt/协议零改动 |
| D19 | [Agent 项目/日常双区与记忆分级详细设计](D19-Agent项目与日常对话及记忆分级详细设计.md) | 08/D08/D09/D11/D13/D15/D18 | **双区模型**：session.start workspace 空串=日常/非空=项目（realpath 归一+agent_workspace 接线+workspace_id 回填）·**沙箱按会话路由**（修全局 "." 占位缺口：项目会话各自沙箱根、日常 workspace 类工具 8020 拒绝）·**记忆分级**（memory/projects/<目录名-哈希> 分区+类型驱动路由+两段召回）·session.list 持久恢复+workspace 三 REQ·工作台过程显示对齐 change-my-life（思考卡流式展开/工具组汇总条/自动折叠） |
| D20 | [ask-user 提问卡详细设计](D20-ask-user提问卡详细设计.md) | 08/D08/D11/D18/09 | **ZCode 式澄清机制**：ask_user 工具（loop_runner 拦截不走 pipeline）·clarify.request/response 协议对（camelCase 键，**无超时**——等用户或「停止」中断收口 cancelled）·WaitingClarify 状态（#6b/#7b）·三端提问卡（工作台 ClarifyCard/聊天页 Modal/落流卡内嵌条，ClarifyForm 共用）·答案进工具结果（结构化回给模型）·完全镜像 permission 阻塞机制 |
| D21 | [自动更新与官网发布链详细设计](D21-自动更新与官网发布链详细设计.md) | 16/15/D01 | **发布工程**：单变量 BBC_PUBLIC_URL 三链注入（前端 env/壳编译期网关/updater 端点）·v0.1 统一 http 拍板（证书口径澄清与转 https 三步走）·updater 全链（minisign 密钥/静默 6h 检查/关于页更新卡/requireSignedVersion 拒降级）·nginx 80 主入口全路由（补 /v1/ /mcp/ bbrt 生产链路）·update-src/website 落地 bind 卷·gen-manifest/publish 脚本族·官网工程（运行时拉 release-info 自动跟进版本） |
| D22 | [插件系统详细设计](D22-插件系统详细设计.md) | 09/D08/D11/D14 | **插件市场**：Claude Code 插件格式超集（.bbc-plugin 主/三目录名都认）·五类组件一包（skills/工具=MCP/命令/专家/hooks 只读不执行）·`bbc.ext` 客户端扩展块透传（2026-12-24：新插件类型不再改服务端，D46）·工具一律 MCP（进程内不做/dsh 兼容否决）·市场三表+包体 bytea+发布双端校验（zip slip）·PluginPage 市场/已安装/配置表单（SkillTab 并入删除）·落盘多版本+activeVersion 回滚·`mcp.config`/`auth.push`/`config.push` 宿主协议（MCP 装配从 env 走向动态下发）·三变量族身份注入（`${BBC_USER_TOKEN}` HTTP-only/`${CONFIG:*}` 钥匙串/`${PLUGIN_ROOT}`） |
| D23 | [Agent 记忆系统升级详细设计](D23-Agent记忆系统升级详细设计.md) | 08/09/D11/D15/D19 | **公共层换制**（D15 文件族+LRU→journal+USER.md 压实视图）：预算 3000/2400/单条 80 字·十类硬枚举+硬度轴（禁止/授权硬·压实不可删只能显式解除·目标时敏）·压实漏斗（规则→仅软条目进 bbc-fast→硬条目程序拼回→校验失败宁旧勿错）·view=缓存/journal=真相+启动 reconcile·更正=forget+write 零 LLM（条目粒度防同名误伤）·provenance 只进 journal·项目层沿用收口（LRU 废除/hook ≤40 限长/last_used/蒸馏纪律 P1）·不做身份键（人轴外包 OS）·状态类延后·BBC_MEMORY_ROOT 联调隔离·插件 MCP 信任边界（记忆目录不进插件 fs 授权） |

| D24 | [知识库博客化详细设计](D24-知识库博客化详细设计.md) | 11/19/D10/D06 | **两维度轻量博客**（11 篇/D07 重型 RAG 冻结，重型走 D22 插件）：公司知识库+我的笔记两维度·「空间」产品概念消失（多空间/成员制后置）·纯阅读+检索+榜单（无写入 UI，API 留给 AI/OBO）·目录=专栏·保存/投稿分离·浏览量日去重+作者不计·三列榜单（最新/最热窗口/作者榜）只收公共维度·检索三态降级（ILIKE→RRF→rerank）·嵌入切换 epoch 渐进重建·aigw 补 /v1/rerank+真实 Embed+registry 放开两档 |
| D25 | [对象存储与预签名直传设计](D25-对象存储与预签名直传设计.md) | 07/D06/13/16 | **MinIO 替换本地盘**（双副本 404 治本）：aws-sdk-go-v2·双实现回落（BBC_S3_ENDPOINT 空=Local 开发零负担）·仅 >8MB 分片预签名直传（≤8MB 中转保留，07 全量预签名修订）·part_size 4→8MB（S3 ≥5MiB 硬限）·对外端点 nginx 443 `/oss/` 路径代理（strip+Host 透传+签名按去前缀路径算、URL 拼回）·complete=CompleteMultipart+流式 sha 校验+CopyObject(>5GB UploadPartCopy 环)·ticket=预签名 GET 120s+variant(240/720 JPEG 缩略同批，webp 弃)·mc mirror 迁移脚本 file 表零改 |
| D26 | [全站 UI 组件库切换 Ant Design 详细设计](D26-全站UI组件库切换AntDesign详细设计.md) | D01/D24 | **antd 5 换制（除 IM 气泡全量）**：--bbc-* 令牌全量灌 theme 零漂移·表单控件层替换（不强推 Form）·24 处 confirm→Modal.confirm·Button/Skeleton 包装化过渡·15+ 弹窗→Modal/Drawer·kb-tabs/树→Tabs/Tree·toast 统一 message·global.css 10384→≈3000·IM 气泡族/MarkdownText/ctx-menu/Splitter/StateView 保留 |
| D26 | [个人 MCP 接入面设计](D26-个人MCP接入面设计.md) | 09/D11/D14/D16/D22 | **D16 P1-5 补账**（zcode 同款用户自配 MCP）：仅个人自配面·纯客户端本地存储（personal.json+钥匙串真值不落盘，同插件 config 制）·装配第三源 corp>插件>个人（同名跳过防劫持）·变量族 D22 子集（TOKEN HTTP-only 不变）·bbrt-mcp 手写 HTTP 补 https/TLS（rustls ring+webpki-roots）·测试连接走 RT 真实链路（McpTest 协议对+一次性 McpClient）·新 server 重启会话生效（注册表快照限制沿用插件口径） |
| D27 | [主题机制与色彩规范](D27-主题机制与色彩规范.md) | D26/D01 | **黑白反色主题+取色单源机制**（用户拍板「主题色黑」+去毛坯修正）：themeConstants 唯一色源（antdThemeFrom→ConfigProvider / cssVarsFrom→注入 --bbc-* 双轨同源）·分层黑（布局 #0a0a0a/容器 #141414/浮层 #1c1c1c）·灰阶 10 阶中性化·语义色按底调亮度·默认暗色+防闪烁三处同步·开发守则（禁止硬编码色值/新增颜色四步流程/白名单）·验收清单 |
| D28 | [OIDC 统一认证与生态接入面设计](D28-OIDC统一认证与生态接入面设计.md) | 03/14/D22 | **bbc auth 对外做标准 OP**：嵌 zitadel/oidc v3·一期只生态面·ES256+jwks·授权码+PKCE·web 兜底=IdP 浏览器会话 7 天滑动·6 位确认码深链点头像（bbc://）·per-app access=JWT refresh=opaque 轮换重放拒·授权管理/撤销面·MCP 三类信任域 |
| D29 | [对象存储后端切换 RustFS 设计](D29-对象存储后端切换RustFS设计.md) | D25/01/16 | **MinIO 移除换 RustFS**（AGPL 禁入风险+开源版 2026-02 归档无补丁双触发）：Apache-2.0·Ceph s3tests 兼容矩阵背书·SeaweedFS 因桶版本化不完整落选·Go/前端零协议改动（D25 aws-sdk-go-v2 红利）·mc→aws-cli init 全标准 S3 API·BBC_TEST_S3_ADDR 门控集成测试落地（清偿 D25 §10 遗留） |
| D30 | [外部智能体接入面设计](D30-外部智能体接入面设计.md) | D14/09/18(G12) | **打开中的桌面壳长出本机回环 A2A server 面**（兑现 G12 二期预留）：127.0.0.1:8791 单监听器两张脸——A2A 正身（agent card+message/send+tasks/get，task.id=sessionId 续聊天然）+MCP 方言脸 /mcp（bbc_agent_chat）；bbc ask CLI 第三客户端；宿主=打开中的 App（D14 不破·身份/知识库按同事本人）·本机 token 鉴权（授权卡发放/撤销）·防环=外部会话禁 delegate（命令层拦）·审批卡照弹 App 内人工点 |
| D31 | [品牌白标与构建期注入设计](D31-品牌白标与构建期注入设计.md) | 00/16/D21/D28 | **换名换标单源化**（开源适配：内网自部署方改 `brand/` 一处即出自己的包）：brand.json+logo.svg/icon.png 固定目录·gen.mjs 生成 tauri.conf 域/前端 brand.ts/壳 brand.rs/图标全套·深链 scheme 四处定义收敛单源·服务端三 env（BBC_BRAND_NAME/BBC_DEEP_LINK_SCHEME/BBC_MAIL_DOMAIN——2026-11-18 由 BOOTSTRAP 改名通用化）·前端 11 触点收敛·拍板=品牌可变身份不变（identifier/scheme/keyring/存储前缀锁定）·运行时下发不做·LICENSE 挂账另拍 |
| D32 | [Agent 安全模式重构设计](D32-Agent安全模式重构设计.md) | 09/17/D11/D13/D19 | **权限矩阵放宽对齐 ZCode+Seatbelt 退场**（前提=bbrt 跑每人本机）：任意命令 full-auto✅·网络出站/git push auto-edit+✅·高危三档双确认保留（委派档已随委派域退役）·**CorpWrite 唯一保留三档🔶+Session 记忆**（效果落他人不可撤）；删 sandbox A 层（SandboxLevel/detect/DegradedInfo）留 B 进程生命周期+C 词法（launcher unix-only 编不过 Windows 是删的直接动因）；白名单语义收紧=构建工具直调专属（执行文件形态/shell 包装形态落任意命令）；**暗墙三件（敏感拒读/内容脱敏/env strip）用户否决缓议**（agent 需拿 token 办事），已知情风险+存档方案在 §6/§9；推翻 D13-A2「永不全自动清单」部分（网络/push/委派移出） |
| D33 | [工作台 Agent 消息流渲染设计](D33-工作台Agent消息流渲染设计.md) | D08/D18/D19/D16/D22/D26 | **zcode 式平铺流**：弃回合卡片·类型化块（思考/工具族细分：读/写/编辑红绿diff/终端/搜索/git/MCP 徽标/记忆/内部/兜底）·用户消息也平铺·收口过程折叠一行统计（总耗时）·skill 显式工具（Claude Code 同款，结果=正文注入，隐式触发词退役）·subagent.trace 过程事件+run.history 回放（子 agent 侧栏=右栏 Tabs 运行详情，AgentStreamView 与中栏共用）·WAL tool.call 补 args_masked（重启保真）·args 字符串归一化修真机终端卡存量坑·IM 卡不动（修订「两处同一实现」拍板） |
| D35 | [Agent 定时任务与工作日日历设计](D35-Agent定时任务与工作日日历设计.md) | D08/D11/D32/D33/D10/12/14 | **纯本地调度**：任务/调度/执行/历史全在 Tauri 壳（tasks.json/runs.jsonl/calendar 缓存），服务端不存任务不推送；三类型互斥 cron/once/workday（无通用跳过顺延）；权限复用三档模式，审批在会话内 D33 内嵌卡（通知+任务页跳转）；`session.start` 增 unattended/approvalTimeoutSecs，ask_user 三层禁用；服务端只做工作日日历域（默认规则+例外覆盖、租户级、12 月管理页、内网 JSON 导入+外网脚本） |
| D36 | [Agent 用量与上下文显示设计](D36-Agent用量与上下文显示设计.md) | D08/D11/D19/D33 | **输入框状态条**：上下文消耗/占比/缓存命中率；**上限知识完全放桌面端**（内置知名模型预设 + 本机覆盖 + K/M 智能单位，服务端零改动，新增模型只更新桌面应用）；占比仅在上限可知时显示，否则只显示已用+缓存；SSE 解析上游 model/cached → `stream.done.usage` → WAL → `session.history.lastUsage` 重启恢复 |
| D37 | [项目进度台账设计](D37-项目进度台账设计.md) | D15/D19/D23 | **记忆形态的状态扩展**（兑现 D23 #10 状态类扩展位）：进度=一条普通项目记忆条目（`MemoryType::Status`/`项目进度台账.md`，复用 KnowledgeStore::save+memory.saved 回执，零新存储/协议/UI）·完全扁平五段（待办/已做/阻塞/决策/坑，无目标无线程无 thread_id）·仅会话结束 W3 自动写（对象 payload memories+progress 双产出/数组兜底/转录保首条）·注入为 [记忆] 第三段 [项目进度]（probe 继承/assemble 截断兜底）·加法合并（归一化去重+todo→done 对账+脱敏丢条+拒识不覆盖+跨 clone 共享锁）·**D15 单条 4KB 上限废除**（项目记忆与状态不限大小，拍板 2026-11-19）·memory_save 拒绝 status |

| D38 | [统一身份票据与生态MCP验签设计](D38-统一身份票据与生态MCP验签设计.md) | 03/D22/D26/D28/10 | **agent 票 ES256 单票制**（统一单票/内部 HS256 票退役 corp·aigw 逻辑受众 bbc-corp·bbc-aigw 收编）：aud=目的地（生态=MCP 端点 URL 零登记、公开 jwks+本地验签+60s 容差+alg 白名单）·换票装配驱动（没装就没票·四触发点事件驱动·票据代齐进齐出·运行时纯内存查取零网络）·scope 默认用户全量（x-bbc-auth.scope 可收窄）·url 只许打包写死（BBC_SERVER_URL 部署变量与管理员改 url 永久否决·禁 CONFIG）·主令牌回落删除（换票失败不发票 401）·kid 改公钥指纹·stdio 永不需要令牌·旧 `${BBC_USER_TOKEN}` 写法装配器归一·零新表零新 env 零迁移 |
| D39 | [插件README与市场统计元数据设计](D39-插件README与市场统计元数据设计.md) | D22/D34/D38 | **插件市场说明文档+统计信号补全**：README.md 双位置识别（包根优先→命中清单目录内，只认大写，≤64KB 超限拒，CRLF 归一）·**插件级元数据随最新上传对齐**（与 name/description 同组非版本快照，版本行不存）·仅 detail 口返回（列表不背长文，repo 单查 GetPluginReadme）·装机数=COUNT GROUP BY 当前装机口径（每用户一行天然去重/卸载即减，不做累计计数器）·个人插件前端隐藏装机数·readme 远程图片一律拦截（MarkdownText 加 blockRemoteImages prop 防 beacon，文本链接保留）·updated_at 顺带透出·管理端 v0 只加装机数列 |
| D40 | [本地数据按用户分区详细设计](D40-本地数据按用户分区详细设计.md) | D19/D22/D23/D28/D30/D35 | **桌面端本地状态按登录用户隔离**：机器级根 `{appData}/agent-runtime/` 下加 `u-{uid}/` 一层（runtime.db/记忆/插件/个人 MCP/定时任务/附件授权）+ 默认工作区 `~/.baobaochat/u-{uid}/workspace`·bbrt 零改动（env BBC_RT_DATA_DIR/BBC_RT_DEFAULT_WORKSPACE 注入）·`switch_user` 唯一切换入口（持 spawn_lock 停旧 RT→清缓存→通知跟随模块重绑·泵代际防旧泵清掉新 RT 句柄·请求归属复核）·未登录拒绝会话命令与外部接入面·定时任务仅登录期间调度·前端登录先等 `auth_switch_user`·登出=遮罩→按序清理→整页重载·用户级偏好键带 uid·**存量零迁移作废**·顺修 keyring 裸依赖=内存 mock（refresh token/密钥从未落盘，按平台开 feature+启动自检） |
| D42 | [Agent 记录习惯设计](D42-Agent记录习惯设计.md) | D15/D19/D23/D37/D08/D18 | **模型自记（记忆+台账）**：主路径=提示词驱动的同步自记（单一判据「用户是否还得再说一遍」·时机=事情发生的当下·条目带 Why/How to apply 与示例·记账静默、最终消息即汇报）·通道低摩擦（解除密钥拒写/按名更新/索引钩子 40→400/`progress_update` 台账增量工具走 merge_status）·凭证作普通内容不单列·不做回合末提醒与后台整理（先量记录率）·harness 只补界面归并折叠行+统计单列与汇报缺失兜底·诊断：收尾蒸馏实际只在点「停止」时触发 |
| D43 | [工作台会话动态入口设计](D43-工作台会话动态入口设计.md) | D33/D42/D27/D36 | **「会话现在的状态」的固定落点**：工作台头部右上角摘要 chip（计划=当前目标 / 子任务），类级通用容器 `SessionLiveChips`+可注册分区 `LiveSection`·有内容才出现、内容区零占用·点击弹浮层（封顶 30vh/260px、右对齐向左展开）·计划取全会话流最后一次被接受的 todo（跳过 Blocked）·回合内计划块转收口后记录·头部「历史子任务」下拉并入子任务分区·头部紧张时当前项段先省略号（antd Button 多子节点包裹层坑） |
| D44 | [工作台左栏项目层级与右键菜单设计](D44-工作台左栏项目层级与右键菜单设计.md) | D19/D26/D27/D33/D43 | **项目/会话一眼分层**：项目行=路径哈希定色字母块+行左常驻「+ 新会话」+行右「⋯」·会话行 12px 次级色阶+树形引导线挂字母块中心·右键菜单（会话：打开/重命名/复制 ID/去往工作目录/详情/删除；项目：访达打开/新建会话/复制路径/详情/移除登记）=MsgContextMenu 骨架提炼 RowContextMenu·删除类操作只进菜单·会话/项目详情 Modal 零协议新增·行内旧钮退役 |
| D46 | [插件语音包设计](D46-插件语音包设计.md) | D22/D45/D12 | **bbc.ext 透传机制+首个消费方**（2026-12-24 拍板「市场只管最关键的，其余客户端自己来」）：服务端不按插件类型加白名单——`bbc.ext.<kind>` 任意扩展块原样透传快照（kind 合法标识+值须对象+≤8 块/64KB+assets 放宽体积档）·目录检索 component=<kind> 自动命中（不枚举）·语音包=`bbc.ext.voice` 四事件音（message/permission/clarify/done→ui/sounds/*.mp3，缺 key 回落内置默认音）·播放全链客户端（bbc-plugin:// 直出音频 MIME+800ms 去重+播放失败静默回落）·设置→通知语音卡（enabled 开关+语音包下拉+逐事件试听，localStorage 设备级）·市场「语音包」页签+ext 徽标·示例包 voice-pack-chime·以后新插件类型只改客户端，服务端零改动 |
| D47 | [插件工具运行时选型与用户级凭据设计](D47-插件工具运行时选型与用户级凭据设计.md) | D22/D38/D40/09 | **凭据用户级共享 + 工具运行时只走 stdio**（2026-12-25 拍板）：`eco/secrets.env` 明文可接受、不按插件隔离、卸载不清（与 Claude Code 同路线）·注入 env/`${SECRET:KEY}` 不进上下文·`secret_set/del/list` 三工具固定双确认无 get·stdio env 快照用精确 diff 只重启相关 server·运行数据 `eco/plugins/<id>/data/` 版本无关·**Rust stdio 首选**（3-5 MB+OS 隔离+能力无上限，`bin/<target>/` 按平台分发+`${BBC_TARGET}` 占位符）/ Python·TS stdio 兜底·QuickJS 与 UI iframe 工具注册评估后撤销（多维护一套机制不值）·stdio 固有弱点 P2 逐项修（timeout/连接池/熔断/env_clear）·分期 P0 凭据+数据目录 → P1 精确 diff → P2 stdio 弱点 |
| D41 | [插件应用界面与统一代理设计](D41-插件应用界面与统一代理设计.md) | D22/D28/D38/D39/D27 | **插件应用界面（设计待拍板，未编码；界面/清单/桥/导航 2026-12-07 起由 D45 接管）**：服务端应用代理 `/api/v1/ext/{pluginId}/*`（**2026-12-08 起不做：D45 决策 11 改为壳本地转发**）+管理员导航策略；§9 三平台实测沙箱 iframe 调不到 Tauri IPC（红线=`sandbox` 永不含 allow-same-origin） |
| D45 | [插件视图贡献点设计](D45-插件视图贡献点设计.md) | D22/D27/D33/D38/D40/D41/D43 | **VS Code 式视图贡献（2026-12-08 全链落码：服务端/壳/前端/示例与指南，未提交；剩迁移 0009 真库执行与真机走查）**：清单 `bbc.ui.views[]` 声明视图与落位（`nav`=左栏主导航→内容区整页 / `dock`=工作台右坞 tab，工作台级跨会话保留）·两种外壳同一个沙箱容器 `PluginView`·桥对齐 MCP Apps+`bbc/*` 扩展方法·视图注册表单源（`plugin_list_local`+`plugin://changed`）·栏内插件入口合计≤3·协议响应 CORS 头改 `*`·页面出站请求由壳本地转发（决策 11，2026-12-08 拍板） |

## 模板（D01 §13）

概述与范围 → 页面与路由 → 页面详细设计（线框+六态） → 交互详细设计（INT 事件表+状态机） → 接口详细设计（全参数+示例 JSON） → 模型设计（DDL+TS 类型） → 响应式适配（四档断点） → 模块划分（目录树） → 边界与异常 → 开放问题。
