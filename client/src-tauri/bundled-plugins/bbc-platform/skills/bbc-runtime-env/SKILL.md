---
name: bbc-runtime-env
description: BaobaoChat 平台环境变量总表：BBC_RT_* 各变量的语义、可见进程与缺省值
---

# BaobaoChat 运行时环境变量

桌面客户端（壳）经环境变量驱动运行时（RT，bbrt 进程）；插件子进程继承 RT 的 env。下表为全部运行时变量——服务端部署配置（BBC_DB_DSN 等）不在此列。

## RT 进程（agent 与插件子进程可见）

| 变量 | 语义 | 缺省 |
|---|---|---|
| BBC_RT_DATA_DIR | 用户数据根：runtime.db、agent/memory/、eco/、schedules/、workspace/ 都在其下 | 裸跑时 {TMPDIR}/bbrt |
| BBC_RT_MACHINE_DIR | 机器级目录：bbrt.log、workspace-root.json（跨用户共享），进系统提示的宿主目录行 | 未设则系统提示不出目录行 |
| BBC_RT_DEFAULT_WORKSPACE | 默认用户工作空间（不绑项目的会话沙箱根）；设了即钉死、工作区搬移不可用 | <数据根>/workspace |
| BBC_RT_MCP_SERVERS | MCP server 表：`;` 分隔 `name=target`；`http(s)://` 开头=HTTP 端点，否则 stdio 命令行。壳恒注入 corp=<网关>/mcp/corp | 空=无 MCP |
| BBC_RT_SECRETS_PATH | 用户级凭据文件（eco/secrets.env）；HTTP headers 的占位符凭据逐请求现读 | 未设=无凭据可替换 |
| BBC_MEMORY_ROOT | 覆盖记忆引擎根（联调隔离，防脏记忆进日常 USER.md） | <数据根>/agent/memory |
| BBC_RT_EXPERTS_URL | 专家库远端同步源；生产桌面链路不注入（缺省跳过，沿用本地 eco/experts） | 未设=跳过同步 |

## 壳进程（桌面客户端独占；RT/子进程不读）

| 变量 | 语义 | 缺省 |
|---|---|---|
| BBC_RT_GATEWAY | 服务端网关地址（公司域 MCP 拼接、事件中心选路、票受众） | env > 编译期缺省 > http://127.0.0.1:8080 |
| BBC_RT_TOKEN | 静态接入令牌（dev 联调兜底；正式凭据走登录换票） | 无 |
| BBC_RT_BIN | 指定 bbrt 二进制路径（排障/测试） | exe 同目录 sidecar |
| BBC_RT_SHELL_SNAPSHOT | =0 禁用登录 shell PATH 快照注入（排障） | 未设=启用 |

## 编译期（构建输入，非运行时变量）

- BBC_PUBLIC_URL：出包脚本输入，单一地址定全局——转成编译期网关缺省、前端 API 地址与更新器 endpoints。
- BBC_TARGET_TRIPLE：编译目标三元组；sidecar 命名与插件装配的平台占位符替换用。
