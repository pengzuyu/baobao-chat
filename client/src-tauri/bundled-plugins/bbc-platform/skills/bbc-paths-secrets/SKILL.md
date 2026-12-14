---
name: bbc-paths-secrets
description: 本机目录约定：数据根 u-{uid} 布局、secrets.env 凭据池与插件 data/ 生命周期
---

# BaobaoChat 目录约定与凭据位置

## 数据根（默认 ~/.baobaochat/，可整体迁移；每用户 u-{uid} 隔离）

- runtime.db(-wal/-shm)：RT SQLite（会话/事件/run）
- agent/memory/：记忆引擎根（global/projects/archive）
- eco/skills/：技能生态根（同名技能优先于插件内技能；手动放 <名>/SKILL.md 即生效）
- eco/plugins/<id>/<版本号>/：插件版本目录；<id>/plugin-state.json 安装状态（enabled/activeVersion/bundled）；<id>/data/ 插件运行数据（占位符 PLUGIN_DATA 指向）
- eco/experts/：专家库落点
- eco/secrets.env：用户级凭据与配置同池（KEY=value，权限 0600）
- eco/event-sources.json：事件中心配置（监听地址/源/规则）
- schedules/：tasks.json 任务定义 + runs.jsonl 运行历史
- workspace/：用户任务文件区（默认工作空间）
- asset_grants.json：附件授权清单

## 机器目录（应用数据目录下 agent-runtime/，跨用户共享）

- bbrt.log：RT stderr 与壳日志（排障第一现场）
- workspace-root.json：数据根位置索引（迁移后指向新根）
- schedules/.scheduler-lock：单实例调度锁（180s 心跳，退出残留属预期）
- schedules/calendar-<year>.json：公司日历缓存
- device-id、external-agent-token(.json)：设备标识与外部接入面令牌

## secrets.env 与插件数据

- secret_set / secret_del / secret_list 三工具维护（无 get；读回由 skill 沙箱 env 透传承担）
- 插件 data/：安装时创建、升级不动、卸载 keep_config=true 保留（重装即恢复）；keep_config=false 一并清除
- 卸载不清 secrets.env（键是用户环境事实，重装免重填）
