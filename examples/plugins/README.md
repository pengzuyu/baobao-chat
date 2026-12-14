# BaobaoChat 插件开发指南

> 一个插件包 = 一组 Agent 能力的分发单元：**技能 / 工具 / 命令 / 专家 / 界面视图** 五类组件按需携带，
> 用户安装后即时生效（工具进 `mcp.<插件名>.*` 命名空间、技能按触发词注入、命令 `/` 渲染、专家可被选中使用、
界面视图进左栏与工作台右坞——见下文「⑤ 视图 ui/」）。
> 设计全貌见 [D22-插件系统详细设计](../../docs/detail/D22-插件系统详细设计.md)与
> [D45-插件视图贡献点设计](../../docs/detail/D45-插件视图贡献点设计.md)；本文面向插件作者。

## 快速开始（5 分钟）

```bash
# 1. 拷示例包改名（示例包含四类组件全量写法 + 零依赖 MCP server）
cp -r examples/plugins/hello-baobao examples/plugins/my-plugin
cd examples/plugins/my-plugin
#    改 .bbc-plugin/plugin.json 的 name/description（name 即全局唯一 id）

# 2. 本地自测 stdio 工具（可选；行协议=每行一个 JSON）
node server.mjs   # 粘贴一行 initialize 看应答，Ctrl-C 退出

# 3. 打包上传（任选其一）
zip -qr my-plugin.zip my-plugin -x "*.DS_Store"
#    · 个人上传：桌面端 → 工作台 → 插件 → 「上传插件」（draft 仅自己可见可装，随时迭代）
#    · 公共发布：管理员 → 管理台 → 插件 → 上传公共插件 → 版本线 → 发布进公共市场

# 4. 安装验证：插件页点安装 → 会话里说触发词 / 敲 / 命令 / 让模型调 mcp.<插件名>.* 工具
```

**带界面（视图）**：拷 `examples/plugins/hello-app`（零构建原生 JS，主题色板 + 七项桥方法逐个演示），
或插件页「从本地目录加载」直接指向一个含 `.bbc-plugin/plugin.json` 与 `ui/` 的目录免打包调试
（只有这一模式放行 `127.0.0.1` 这类本机后端地址，见「⑤ 视图 ui/」）。

**语音包**：拷 `examples/plugins/voice-pack-chime`——在清单里声明 `bbc.ext.voice` 块（四种事件音 → `ui/sounds/*.mp3`）。服务端不解析这个块（透传进快照），播放/试听全在
客户端：安装后到 设置→通知→语音提醒 里选用；缺某个事件的音回落内置默认提示音。
> 声明格式与事件口径详见 [D46-插件语音包设计](../../docs/detail/D46-插件语音包设计.md)。

**事件适配器**：拷 `examples/plugins/gitlab-events`——在清单里声明 `bbc.ext.events` 块（`source` + `types[].match/action`）。装机时壳侧自动把事件源与默认规则导入事件中心并生成 Secret（明文只弹一次），卸载插件源自动停用、规则保留。服务端不解析这个块（bbc.ext 透传同款）；阈值判定/归一化精细映射（`fields`）随 P1 后续。

## 包结构

```
my-plugin/
├── .bbc-plugin/plugin.json   # 清单（也认 .claude-plugin/ 与 .zcode-plugin/——Claude/ZCode 生态包可直装）
├── skills/<名>/SKILL.md      # ① 技能：知识/流程，按触发词注入会话
├── commands/<名>.md          # ② 命令：提示词模板，输入框 / 唤起
├── agents/<名>.md            # ③ 专家：受限子会话人格
├── .mcp.json                 # ④ 工具：MCP server 定义（stdio 子进程或远程 HTTP）
├── ui/                       # ⑤ 视图：插件界面（静态产物；manifest bbc.ui.views 声明）
│   └── <视图>/index.html     #    入口（≤256KB；产物相对路径引用，自带 <base> 会被拒）
├── server.mjs                #    （stdio 形态时）server 实现，任意语言均可
├── bin/<三元组>/server       #    （原生二进制形态时）按平台分目录的可执行文件（Windows 为 server.exe），落盘自动 0755
├── hooks/hooks.json          #    预留：校验合法性，当前不执行
```

zip 打包时**顶层允许套一层目录**（`my-plugin/...` 或直接根内容均可，服务端自动识别）。

## plugin.json 字段

```jsonc
{
  "name": "my-plugin",          // 必填：全局唯一 id。小写字母数字与 . _ -，字母数字开头，≤64
  "version": "1.0.0",           // 必填：语义化 x.y.z；同号重传会被拒（版本递增才可更新）
  "description": "一句话说明",    // 必填：≤200 字，市场检索语料
  "author": { "name": "你的团队" },
  "skills": "./skills",         // 组件目录（缺省自动发现同名默认目录，一般不用写）
  "commands": "./commands",
  "agents": "./agents",
  "mcpServers": "./.mcp.json",  // 或直接内联对象：{"mcpServers": {...}}
  "bbc": {                      // BaobaoChat 扩展块（Claude/ZCode 兼容包可无此块）
    "risk": "low",              // low|medium|high：插件级默认风险（工具级 x-bbc-risk 优先）
    "category": "devops",       // 市场分类
    "netAllow": ["*.corp.internal"], // 网络访问声明（v0.1 安装确认页展示，强制执行阶段二）
    "config": [                 // 用户配置项：详情页渲染表单
      { "key": "api_token", "label": "API Token", "type": "secret", "required": true },
      { "key": "base_url",  "label": "服务地址",   "type": "string" }
    ]
  }
}
```

## 组件写法（五类）

### ① 技能 skills/*/SKILL.md

```markdown
---
name: my-skill
description: 一句话描述（进「技能索引区」供模型知晓存在）
triggers: [发版, 上线]     # 可省：省略时兜底以 name 作触发词
allowedTools: [read_file]  # 可省：命中时收紧工具面到并集
risk: medium               # 可省，缺省 low
---
（正文 = 触发后注入会话的指令/知识。命中注入 ≤3 条，写精不写多）
```

### ② 工具 .mcp.json（核心组件）

工具一律以 MCP server 形态提供（语言无关）。两种形态：

```jsonc
{
  "mcpServers": {
    // 形态一：stdio 子进程（自包含，推荐）
    "my-plugin": {
      "command": "node",
      "args": ["${PLUGIN_ROOT}/server.mjs"],   // ${PLUGIN_ROOT} = 安装后的版本目录绝对路径（生态别名 ${CLAUDE_PLUGIN_ROOT} 同义）
      "env": { "MY_TOKEN": "${CONFIG:api_token}" }  // 配置项注入（见变量族）
    },
    // 形态二：远程 HTTP（内网服务/网关；secret 型鉴权头走这里）
    "my-remote": {
      "url": "https://bbc.corp.internal/mcp/kb",
      "headers": { "Authorization": "Bearer ${BBC_USER_TOKEN}" }
    }
  }
}
```

- server 名（`my-plugin`/`my-remote`）= 工具命名空间段：模型侧工具全名 `mcp.<server名>.<工具名>`；**不能叫 `corp`**（系统级保留）
- `command` 直接写裸名（`node`/`python` 等）即可：宿主拉起 Agent 运行时前会用登录 shell 解析一次 PATH 注入子进程（macOS 打包版从 Dock 启动也能找到 homebrew/nvm 的 node；排障逃生口 `BBC_RT_SHELL_SNAPSHOT=0` 禁用回退）。与两家生态同款口径——Claude Code 官方包也全用裸 `npx`/`uvx`，不需要插件作者管运行时定位
- stdio 行协议与最小实现：**直接抄 `hello-baobao/server.mjs`**（~100 行零依赖，initialize/tools/list/tools/call 四方法注释齐全）
- 原生二进制（Rust 等）server 不走 `node`：`command` 写 `${PLUGIN_ROOT}/bin/${BBC_TARGET}/server`，二进制按平台分目录放 `bin/`——见下文「Rust / 原生二进制插件」
- 工具风险标注：tools/list 的 `annotations["x-bbc-risk"] = "low|medium|high"`（缺省承插件 bbc.risk，再缺省 medium）；所有工具与内置工具走同一审批门控，无特权
- **只读声明（必填，影响子 agent 可见性）**：tools/list 的 `annotations["readOnlyHint"] = true/false`（MCP 标准字段）——声明 `true` 的工具不修改任何状态（查询、检索、读取类），会进入**只读调查子 agent（explorer）**的工具面；未声明或 `false` 的工具对 explorer 不可见（主 agent 与通用子 agent 不受影响）。规范口径这是 server 的自述提示，不是安全边界——审批档位仍由 `x-bbc-risk` / 内置治理表决定。**只读工具请务必声明，否则主 agent 派调查任务时用不到你的插件**
- 业务失败请返回 `isError: true` 的**结果**（模型可自行处置），JSON-RPC error 只用于协议错误

### ③ 命令 commands/*.md

```markdown
---
name: release            # 必须单词（/name args 解析依赖）
description: 发布检查单
---
（正文 = 提示词模板。占位符：$ARGUMENTS=全部参数拼接，$1..$9=位置参数。
 用户敲 /release 生产环境 12:00 → 模板中 $ARGUMENTS→"生产环境 12:00"、$1→"生产环境"）
```

### ④ 专家 agents/*.md

```markdown
---
name: release-verifier
description: 发布验收专家
tools: read_file, mcp.my-plugin.check_status   # 可省=全量；mcp.* 进 MCP 白名单，其余进内置白名单
model: fast                                     # fast|strong（缺省 strong）
---
（正文 = 专家人格 system prompt；运行时是受限子会话：独立上下文、步数/预算受控）
```

### ⑤ 视图 ui/（插件界面）

清单 `bbc.ui.views` 声明视图，界面是**纯静态前端**（任意框架构建出的 HTML/JS/CSS），装进包的 `ui/` 目录，
在隔离环境（sandbox iframe，无宿主 IPC、无登录凭证）里运行：

```jsonc
"bbc": {
  "ui": {
    "views": [
      // 左栏整页：固定项之后的导航项，点开内容区整页
      { "id": "expense", "title": "报销", "icon": "ui/icons/expense.svg",
        "placement": "nav",  "entry": "ui/expense/index.html", "nav": "auto" },
      // 工作台右坞 tab：切会话保留；defaultVisible=false 则装完不自动开
      { "id": "todo",    "title": "我的待办", "icon": "ui/icons/todo.svg",
        "placement": "dock", "entry": "ui/todo/index.html", "order": 10, "defaultVisible": false }
    ],
    // 可选：页面出站的目的地。声明后页面才能经桥发请求（见「视图接口」），
    // 请求由用户电脑直达该地址并自动附带本人身份票据，页面本身拿不到任何凭证
    "api":    { "baseUrl": "http://oa.internal:8080/api", "allowedPaths": ["/v1/"] },
    // 可选：允许页面经宿主访问哪些 bbc 接口路径前缀（/auth /admin /setup /ext 恒不可声明）
    "bbcApi": { "allow": ["/directory/"] }
  }
}
```

字段规则（发布校验强制，安装前客户端复跑）：

| 字段 | 规则 |
|---|---|
| `views[]` | 1–8 项；`id` 全小写 `^[a-z0-9][a-z0-9-]{0,31}$`（进 URL，发布后不要改）；同插件内唯一 |
| `title` | 非空 ≤40 字；左栏项建议 ≤4 字（导航栏一行放得下） |
| `placement` | `nav`（左栏整页）\| `dock`（右坞 tab）；写了别的值直接拒 |
| `entry` | 包内存在、`.html`、≤256KB、位于 `ui/` 下、**不得含 `<base>` 标签**（宿主注入） |
| `icon` | 可选；svg/png ≤64KB、位于 `ui/` 下；svg 跟随文字色（用 `currentColor` 画） |
| `order` | −100…100 同落位内升序；`nav` 缺省 auto（上栏）/hidden（只在「应用」面板）；`defaultVisible` 只对 dock 有意义 |

构建约束（沙箱实测出来的红线，违反即不可用）：

- 路由只能用 **`location.hash` 赋值**或内存路由：`history.pushState/replaceState` 在沙箱里抛 SecurityError
  （React Router / Vue Router 的 hash 模式内部走 pushState，**也用不了**）——用 `sdk/plugin-sdk` 的 `createHashHistory`
- 产物**相对路径**引用（Vite `base: './'`）；不要自带 `<base>`
- 不依赖 localStorage / IndexedDB / cookie / Service Worker（不透明源下抛 SecurityError）——数据走 `bbc/storage.*`
- Worker 只能用经典形态（`new Worker(URL.createObjectURL(...))`）；不能嵌 iframe、不能开新窗口、不能提交原生表单；
  外链走 `ui/open-link`
- 入口同目录及包内的数据文件可以直接 `fetch`（CSP 只放行包内源，外联一律被拦）

界面主题、视觉规范与七项接口见下面三章；完整示例 **`examples/plugins/hello-app`**（零构建、可拷走改）。

## 界面主题（三档）

| 档 | 页面怎么做 | 效果 |
|---|---|---|
| 零成本 | 什么都不写 | 深色方案下是深底浅字、深色原生控件（宿主注入 `color-scheme`）；但用的不是 bbc 色板 |
| **用变量（规范要求）** | 样式只写变量，不写死颜色 | 颜色/字号/圆角与 bbc 一致，切方案即时跟随 |
| 写死颜色 | `background: #fff` | 宿主管不了——深色下一块白。禁止；上传体检会统计处数并在市场详情提示 |

宿主在首帧就把两套变量注入页面（无 JS 也可用）：官方 MCP Apps 变量（`--color-*` / `--font-*` / `--border-*` /
`--shadow-*`，可移植到别的 MCP Apps 宿主）与 bbc 原生变量（全部 `--bbc-*`：主色 `--bbc-primary`、语义色、
`--bbc-space-*` 间距、`--bbc-radius-*` 圆角等）。两个坑：

- **不要用 `@media (prefers-color-scheme: dark)`**——它反映操作系统明暗，不是用户在 bbc 里选的方案
- 组件库页面（antd 等）：算法跟 `hostContext.theme` 选 `darkAlgorithm/defaultAlgorithm`，令牌颜色从变量取当前值

## 界面视觉与交互规范（约定档：评审看这些，不机器强制）

| 方面 | 约定 |
|---|---|
| 颜色 | 只用主题变量，不写死（唯一能机器检查的一项，上传体检统计写死颜色处数） |
| 字号 | 正文 14（`--font-text-md-size`）、列表项 13、辅助 12、区块标题 16；字重 400/500/600 |
| 间距 | 4 的倍数：4/8/12/16/24/32/48（`--bbc-space-1/2/3/4/6/8/12`） |
| 圆角 | 控件 6、卡片 10（`--border-radius-sm/lg`）；不要胶囊形，也不要直角 |
| 控件高度 | 32（紧凑处 24），与 bbc 输入框/按钮一致 |
| 图标 | 线性、`currentColor` 跟随文字色；页内 14–16px |
| 页头 | **不要**重复页头标题——整页视图的标题条、右坞的 tab 名由宿主渲染 |
| 适配 | 右坞视图在 280–760px 宽都要能用；整页视图按 900px 起算 |
| 路由 | hash 赋值或内存路由；地址用 `bbc/navigate` 同步给宿主（前进后退才通） |
| 外链/提示 | 外链 `ui/open-link`、提示 `bbc/toast`；不自绘弹窗与提示条 |
| 三态 | 加载、空、错误都要有，错误态带重试 |

## 视图接口（七项桥方法）

JSON-RPC over postMessage，与官方 MCP Apps SDK 同线——已有官方作品可直接用官方 SDK，
`app.request({ method: 'bbc/…' })` 即可；用 `@baobaochat/plugin-sdk` 则是 `connect()` 后的友好函数。

| 方法（bbc SDK） | 入参 | 返回 | 边界 |
|---|---|---|---|
| `getContext()` | — | `{ user: {uid,name,avatarUrl?}, locale, plugin, view }` | **无令牌**、不含任何会话内容 |
| `request(method, path, …)` | path 相对清单 `ui.api.baseUrl`（含 `/v1/` 前缀约束） | `{status, headers, body, bodyBase64}` | 壳转发：路径出 `allowedPaths` 拒；页面自带 `authorization/cookie` 拒；3xx 原样回不跟随；60s 超时；并发 ≤8；体 ≤8MB/回 ≤32MB |
| `bbc(method, path, …)` | path 相对 `/api/v1` | 同上 | 只放行清单 `bbcApi.allow` 前缀；`/auth /admin /setup /ext` 恒拒；认证头由宿主注入，页面指定即拒 |
| `storage.get/set/delete/keys` | key/value 均字符串 | 值 / 键清单 | 单值 ≤64KB、单插件合计 ≤512KB；按「用户+插件」隔离，换账号互不可见 |
| `navigate(path, replace?)` | `/` 开头 | — | nav 同步宿主地址（刷新/深链/前进后退可还原）；dock 记在 tab 上，重挂还原 |
| `setTitle(title)` | ≤80 字 | — | dock=tab 标题；nav=标题条 |
| `openLink(url)` | http(s) | — | 经系统浏览器；其它 scheme 拒 |
| `toast(text, level?)` | ≤200 字 | — | info/success/warning/error |

宿主还会发三条通知（SDK 已封装成回调）：主题/语言/尺寸变化（`onThemeChange`，页面重写变量即可跟随）、
宿主侧路由变化（`onRoute`）、连接状态（`onConnection`）；销毁前有 ≤2 秒的 `onTeardown` 存状态窗口。
首版不支持（回 -32601）：工具调用、资源读取、`ui/message`、模型上下文、显示模式切换、文件导出。

## 变量族（.mcp.json 中可用）

| 变量 | 值 | 替换时机 |
|---|---|---|
| `${PLUGIN_ROOT}` | 安装后的版本目录绝对路径 | 宿主装配时（静态） |
| `${CLAUDE_PLUGIN_ROOT}` | **同上（生态别名）**：Claude Code / zcode 插件规范的标准变量名，与 `${PLUGIN_ROOT}` 完全同义、可混用 | 宿主装配时（静态） |
| `${BBC_USER_TOKEN}` | 当前登录用户 JWT | **仅 HTTP headers**，Runtime 每次请求动态替换（15 分钟轮换不失效）；stdio env 中会置空——**同生态身份一律走 HTTP 形态** |
| `${BBC_USER_ID}` / `${BBC_USER_NAME}` | 工号 / 姓名 | 宿主装配时（换账号自动重推） |
| `${BBC_TARGET}` | 当前平台三元组（`aarch64-apple-darwin` / `x86_64-apple-darwin` / `x86_64-pc-windows-msvc` 等，= 客户端安装包的编译目标） | 宿主装配时（静态）；原生二进制插件选 `bin/<三元组>/` 目录用 |
| `${CONFIG:<key>}` | 用户在详情页配置的值（secret 型存系统钥匙串，不落盘） | 宿主装配时；未配置保留占位符（外部系统 401 比伪值诚实），**保存配置即自动重推装配** |
| `${SECRET:<KEY>}` | 用户级凭据库 `eco/secrets.env` 中的值（所有插件共享） | HTTP headers：Runtime 每次请求现读（改凭据零重启）；stdio env：装配期替换+**全部凭据键自动并入** env（显式 env 同键优先）；缺键保留占位符（外部 401 诚实） |
| `${PLUGIN_DATA}` | 插件数据目录 `eco/plugins/<id>/data/` 绝对路径（**版本无关**：升级保留、卸载跟随「保留配置」） | 宿主装配时（静态） |

> `BBC_*`/`CONFIG:*`/`PLUGIN_DATA` 这些 BaobaoChat 特有能力，Claude Code / zcode 没有对应机制——
> 用了它们的包就只在 bbc 内完整工作（见下节「生态互通」）。

## 凭据与持久数据（最佳实践，D47）

**token / 账号密码怎么放**：让 agent 调 `secret_set(key, value)` 工具写入用户级凭据库
`eco/secrets.env`（高危审批卡确认后落盘）——一个文件管所有插件的凭据，**卸载插件不清除**
（凭据是用户的不是插件的）。`secret_list` 可查已有键名；插件 `.mcp.json` 里按名引用：

```json
{ "my-api": {
  "url": "https://internal.example.com/mcp",
  "headers": { "X-Api-Token": "${SECRET:MY_API_TOKEN}" }
}}
```

skill 正文**只写变量名**，不写凭据本体：例「token 已在环境变量 `MY_API_TOKEN` 中，curl 时用
`-H "X-Api-Token: $MY_API_TOKEN"`」。不要教模型去读凭据文件（`cat .env` 会触发高危确认；
`eco/` 目录本就在沙箱写白名单外）——值走 env 注入，不进对话上下文才是规范姿势。

**插件自产数据（任务记录/缓存/登录态）怎么放**：一律写 `${PLUGIN_DATA}` 指向的数据目录，
**不要写在版本目录内**（升级时旧版本目录会被清理，写进去必丢）。推荐由插件自带的 stdio
server 用代码读写（env 里拿 `PLUGIN_DATA=${PLUGIN_DATA}`），模型只调工具、不接触路径：

```json
{ "command": "node", "args": ["${CLAUDE_PLUGIN_ROOT}/server.mjs"],
  "env": { "PLUGIN_DATA": "${PLUGIN_DATA}", "API_TOKEN": "${SECRET:MY_API_TOKEN}" } }
```

生命周期：升级/禁用不动；卸载勾「保留配置」时保留（重装即恢复），清除时连 data 一并删。

**运行时选型一句话**：能用 **Rust** 就用 Rust 写 stdio server（内存 3-5 MB、启动 <10ms）；
复用现成 npm/pip 生态或快速原型用 **Node/Python**（各 60-80/30-40 MB，量入为出）。详见
[D47-插件工具运行时选型与用户级凭据设计](../../docs/detail/D47-插件工具运行时选型与用户级凭据设计.md)。

## Rust / 原生二进制插件（D47 §3.3）

stdio server 不一定是脚本：**Rust 编译出的原生二进制**冷启动 <10ms、内存 3-5 MB、用户机零依赖
（不用装 node/python）。宿主不区分语言，`.mcp.json` 写法只差 `command` 指向包内二进制。

**布局**：二进制按目标三元组分目录放 `bin/` 下，`.mcp.json` 用 `${BBC_TARGET}` 让宿主装配时选当前平台：

```
my-native/
├── .bbc-plugin/plugin.json
├── .mcp.json
└── bin/
    ├── aarch64-apple-darwin/server          # mac arm64（Apple Silicon）
    ├── x86_64-apple-darwin/server           # mac Intel
    └── x86_64-pc-windows-msvc/server.exe    # Windows（文件名带 .exe，command 不带）
```

```jsonc
{ "mcpServers": {
  "my-native": {
    "command": "${PLUGIN_ROOT}/bin/${BBC_TARGET}/server",   // 装配时 ${BBC_TARGET} 替换为当前三元组
    "args": ["--data=${PLUGIN_DATA}"],
    "env": { "PLUGIN_DATA": "${PLUGIN_DATA}" }
  }
}}
```

- **`bin/` 下的文件安装时自动置可执行位（0755）**：zip 不保留 mode，宿主按目录约定判——二进制只放 `bin/` 下，
  散在包根的不会置位、装上起不来（EACCES）
- 三元组 = 客户端安装包的编译目标：`aarch64-apple-darwin`（mac arm64）/ `x86_64-apple-darwin`（mac Intel）/
  `x86_64-pc-windows-msvc`（Windows）/ `x86_64-unknown-linux-gnu`（Linux）。只放要支持的平台即可；当前平台
  目录缺失时 server 起不来，`bbrt.log` 里是「MCP server 启动失败」
- Windows：装的是 `server.exe`，`command` 仍写无扩展名的 `server`——Rust 拉起子进程时对带目录的无扩展名路径
  自动补 `.exe`（按 std 源码口径；Windows 实机验证进行中，若不成立由宿主装配层补，作者写法不变）
- **交叉编译**：Windows 产物在 Windows 机器 / CI runner 上 `cargo build --release --target x86_64-pc-windows-msvc`
  （仓库客户端 Windows 包即同款 runner 出），mac arm64 本地 `cargo build --release`；SDK 用官方 `rmcp`
- **体积**：单文件 ≤ 8MB（非 UI 档）。服务端小档对超限单文件不拒只截断，超了要到客户端安装时才报
  「单文件超限」——别越线。zip 对二进制约压到 1/3，三个平台各 3MB 的包压后 3-4MB。Rust 侧 `[profile.release]`
  开 `opt-level = "z"` + `lto = true` + `codegen-units = 1` + `strip = true`，rmcp stdio server 控在 3MB 内没问题
- 服务端发布校验不看扩展名、不区分语言，不用额外声明

## 生态互通（Claude Code / zcode）

 bbc 是 Claude 插件格式的**超集**，兼容主动权在包的写法上：

**进的方向（生态包 → bbc）**：`.claude-plugin/` 或 `.zcode-plugin/` 清单的包**零修改直装**——
组件目录（skills/commands/agents）、`.mcp.json` 格式同源；stdio server 用生态标准变量
`${CLAUDE_PLUGIN_ROOT}` 定位脚本**已支持展开**；两家的扩展字段（zcode 的 `type`/`cwd`/
`isolation`/`ui.surfaces` 等）安全忽略；hooks 合法即过（bbc 不执行 hooks）。

**出的方向（一份包三家用）**：按 Claude 兼容形态写即可 bbc / Claude Code / zcode 通装——

| 写法项 | 三家通吃的写法 | 说明 |
|---|---|---|
| 清单目录 | `.claude-plugin/` + `.zcode-plugin/` **各放一份同内容 plugin.json** | bbc 按优先级读先命中的 `.claude-plugin`；Claude Code 只认 `.claude-plugin`；zcode 规范用 `.zcode-plugin`（`.claude-plugin` 在 zcode 未实证，双清单目录是稳妥解，成本只是多复制一个文件） |
| 根路径变量 | `${CLAUDE_PLUGIN_ROOT}` | bbc 与两家都展开 |
| 占位符 | **不用** `${CONFIG:*}`/`${BBC_USER_*}` | 两家无对应机制（未配置值会原样透传）；配置改走用户自设环境变量 |
| `bbc` 扩展块 | 可留可不留 | 两家忽略未知字段，无副作用 |
| 专家 `tools:` 白名单 | 建议**不写**（=继承全量） | 工具命名空间三家不同（bbc `mcp.名.工具` / Claude Code `mcp__名__工具` / zcode 四段 `mcp__插件__名__工具`），写了白名单在另外两家匹配不上 → 专家失工具 |
| 专家 `model:` | 建议不写 | `fast`/`strong` 是 bbc 档位，两家模型名体系不同 |
| hooks | 不带 | bbc 不执行；Claude Code/zcode 会**真执行**（bbc 上架不审 hooks 内容，出生态包带 hooks = 把执行权交给内容） |

> `hello-baobao` 示例故意保持 bbc 原生写法（`.bbc-plugin/` + `${PLUGIN_ROOT}` +
> `${CONFIG:}`/`${BBC_USER_ID}` 全用上）——它示范的是 bbc 全能力；**出生态参考
> [`hello-eco/`](hello-eco/)**：按上表写的三家通装示例包（双清单目录 +
> `${CLAUDE_PLUGIN_ROOT}`，含三家的安装指引），本目录根的 `marketplace.json`
> 即为 Claude Code / zcode 添加本地市场用的测试清单。

## 发布校验清单（过审要点）

服务端发布时全部强制，客户端安装前复跑：

1. zip ≤ 10MB / 单文件 ≤ 8MB（原生二进制放宽档，见「Rust / 原生二进制插件」）；**带视图的包放宽一档**：zip ≤ 32MB / 单文件 ≤ 16MB / 解压总量 ≤ 128MB / `ui/` 下文件 ≤ 2000
1b. `bbc.ui.views` 逐条按上表校验（id/title/placement/entry/icon/order）；`ui.api.baseUrl` 必须是 http(s)、有 host、
    无变量，且**拒环回/链路本地/云元数据地址**（`127.0.0.1` 等只给「从本地目录加载」的调试模式）
2. 清单存在且可解析（三目录名任一）
3. `name`/`version` 格式合法；**空插件拒**（至少一类组件）
4. 全部条目无路径穿越（`../`、绝对路径、反斜杠）
5. `.mcp.json` 可解析；每个 server 有 `command`（stdio）或 `url`（HTTP，http(s)://）
6. 声明的组件目录存在且非空；hooks.json 合法 JSON（不执行）

## 生命周期与调试

| 操作 | 行为 |
|---|---|
| 安装 | 下载 → 校验 → 落盘 `{dataDir}/eco/plugins/<id>/<版本>/` → 即时装配（进行中会话下一轮生效） |
| 更新 | 新版本落新目录，激活切换；失败自动回滚旧版（旧版保留一份） |
| 禁用/启用 | 只改装配，不删文件 |
| 卸载 | 删目录；**用户配置与钥匙串默认保留**（重装即复用） |

调试入口：
- 安装目录：`~/Library/Application Support/com.baobaochat.client/agent-runtime/eco/plugins/<id>/`（`plugin-state.json` = 启用态+激活版本）
- MCP 连接日志：同目录上级的 `bbrt.log`（`grep '懒补连\|连接降级'`——stdio server 启动失败/坏协议会在这里现形）
- stdio server 单测：`node server.mjs` 手工粘贴 JSON 行（stdout 是协议通道，**日志必须走 stderr**）
- 装完没生效？确认插件页「已安装」开关开着，新开会话再试（`mcp.config` 在宿主重启后也会重推，重启桌面端可兜底）

## 分发渠道

| 渠道 | 入口 | 可见性 |
|---|---|---|
| 个人上传（自用沙盒） | 桌面端·插件页·「上传插件」 | 仅本人，draft 即可装，随时迭代 |
| 公共市场 | 管理台·插件·上传→版本线→「发布进公共市场」 | 全员（管理员审核）；三档策略：force=全员推发免确认 / recommend=置顶推荐 / optional=自愿 |

---

**下一步建议**：通读 `hello-baobao/`（Agent 组件）与 **`hello-app/`**（界面视图：主题色板 + 七项桥方法逐个
演示，每个文件都有注释讲清规则）；界面想省事用 `sdk/plugin-sdk`（`connect()` + hash 路由适配器，见其 README）。
调试：插件页「从本地目录加载」指向目录免打包，改完文件重新进入视图即生效。
