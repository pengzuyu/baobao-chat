---
name: bbc-plugin-vars
description: 写插件清单或 .mcp.json 时查装配占位符用法：PLUGIN_ROOT、PLUGIN_DATA、CONFIG 与 SECRET 的生效位置
---

# 插件装配占位符与配置契约

清单（.bbc-plugin/plugin.json）与 .mcp.json 里可用的占位符，由壳在装配期统一替换（HTTP 凭据除外——逐请求替换）。

## 占位符表

| 占位符 | 值 | 允许位置 |
|---|---|---|
| ${PLUGIN_ROOT} | 插件当前版本目录绝对路径 | stdio command/args/env、HTTP headers；url 禁止 |
| ${CLAUDE_PLUGIN_ROOT} | 同 PLUGIN_ROOT（Claude Code 包规范别名） | 同上 |
| ${PLUGIN_DATA} | 插件数据目录 data/（版本无关，升级保留） | 同上 |
| ${BBC_USER_ID} / ${BBC_USER_NAME} | 当前登录用户 uid / 姓名（换账号触发装配重推） | 同上 |
| ${BBC_TARGET} | 编译目标三元组（如 x86_64-pc-windows-msvc）——Rust 插件按平台分发 bin/<三元组>/ | 同上 |
| ${CONFIG:key} | 清单 bbc.config[].key 声明的键值（与凭据同住用户级 secrets.env） | 同上；缺键保留原文 |
| ${SECRET:KEY} | 用户级凭据 | stdio=装配期替换进子进程 env；HTTP headers=保留占位，RT 逐请求现读（改凭据即时生效、零重启） |
| ${BBC_USER_TOKEN} | 统一身份旧写法（HTTP headers 按受众现取 OBO 票） | 仅 HTTP headers；stdio 声明一律剥空（令牌不进子进程） |

## 硬规则

- url 任何占位符都不替换（壳侧与发布校验双重禁止）——MCP 服务地址必须是字面量。
- stdio server 声明统一身份（headers 引用户令牌或 x-bbc-auth）→ 拒装；HTTP 才能用 x-bbc-auth {"type":"obo"}。
- **认证声明只是默认值**：用户在插件配置页可以按 server 改成「自定义请求头 / 不认证」（选择写 plugin-state.json 的 mcpAuth，装配期覆盖作者的凭据类 header——值引 ${BBC_USER_TOKEN}/${SECRET:} 或头名为 Authorization/Private-Token/X-Api-Key 等），所以别把凭据写死成字面量（会退化成必须让用户重填）；拿不准就用 x-bbc-auth 或 headers 引 ${SECRET:key}。
- bbc.config[].key 撞保留名（BBC_ 前缀、PATH/HOME/TMPDIR/USER/SHELL）或其它已装插件同源键 → 安装被拒并列出占用方。
- 键值统一写用户级 secrets.env（配置页保存或 secret_set 工具）；bbc.config 的 type:"secret" 只是 UI 掩码，存储无差别。
- skill 沙箱对 secrets.env 全量透传：skill 里直接读环境变量即可拿到配置与凭据。

## 写法示例

stdio：command=node，args=["${PLUGIN_ROOT}/s.js", "--token", "${CONFIG:api_key}"]
HTTP：url=https://x.example/mcp，headers = {"X-Api-Key": "k-${CONFIG:api_key}", "Private-Token": "${SECRET:TOKEN}"}
