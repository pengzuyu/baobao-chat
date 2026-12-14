---
name: bbc-skill-authoring
description: 如何编写新技能：frontmatter 规范、结构模板、常见坑与验收清单
---

# 编写 BaobaoChat 技能（SKILL.md）

## Overview

技能 = 一份 SKILL.md（frontmatter 元数据 + 正文指令），存放在用户级技能生态根
`{dataDir}/eco/skills/<name>/SKILL.md`。用户让你「把这套流程存成技能 / 沉淀为技能」时，
用 `skill_manage` 工具创建——这是唯一合法通道：write_file 写不进生态根（沙箱 8020），
写到工作区的 SKILL.md 不会进扫描（死文件）。本技能教你写出结构与措辞达标的技能。

## 何时使用

- 用户要求沉淀 / 保存一个可复用流程为技能
- 用户要求修改或删除既有用户级技能
- 不适用：一次性任务直接做即可，不需要技能化；平台知识查询用对应平台技能

## 硬性规范（skill_manage 会校验）

- 文件以 `---` 首行开头（frontmatter 围栏），围栏内必含 `description:` 一行——它是技能
  目录区里模型唯一能看到的一行，**≤40 字符、含触发场景关键词**（「调试构建失败时」「需要
  发周报时」）。超出 40 字符会被截断，尾部关键词丢失。
- `name:` 可省略（默认取目录名 = 参数 name）；写了则必须与参数完全一致，否则被拒。
- 目录名 / 技能名：`[a-z0-9]` 开头，仅小写字母数字与 `_` `-`，≤64 字符。
- 全文 ≤256KB（技能是指令文本不是文件存储；好的技能 5-15k 字符）。
- 只有一层目录：`eco/skills/<name>/SKILL.md`——扫描器不认更深的嵌套（没有 category 分类层）。
- frontmatter 其余可选字段：`triggers`（历史字段，已不参与注入）、`allowedTools`（随正文
  提示模型）、`risk`。保持简洁即可。

## 推荐结构

```
# <标题>
## Overview        一两段：做什么、为什么
## When to Use     触发场景清单 + 「不适用」反例
## <步骤 / 主题段>  精确命令、速查表、平台特有路径
## Common Pitfalls  编号列表：错误做法 → 正确做法
## Verification Checklist  事后核对清单
```

Overview + When to Use + 可执行正文 + pitfalls 是最低配置。

## 写作要点

- description 写「触发类别」不是「单个任务」：『调试构建失败时』优于『修 build 错误』。
- 正文给精确命令与真实路径（数据根 `~/.baobaochat/u-<uid>/`、机器目录、eco/secrets.env 等，
  详见技能 bbc-paths-secrets 与 bbc-runtime-env；插件变量族见 bbc-plugin-vars）。
- 一次只教一件事：技能太小不值一条目录行，太大吃上下文预算；超 15k 字符考虑拆成两个技能。

## Common Pitfalls

1. 用 write_file 建技能——写生态根被沙箱拒（8020），写工作区永不生效。必须用 skill_manage。
2. description 写成任务名而非触发场景——技能不会被调起（模型靠这行决定何时加载）。
3. 正文只写概念不给命令 / 步骤——没有可执行性的技能没有价值。
4. 期望当前会话目录区立刻刷新——正文即写即生效（skill 工具取实时索引）；但 name/description
   没变时目录区不重渲染（保护会话缓存前缀），改名 / 改描述后下一轮可见。
5. 与插件技能重名没意识到——用户级技能优先于插件 / 内置技能（生态根先到先得），工具会提示；
   确认这是你想要的覆盖。
6. 建完不验证——用 skill 工具按名取一次，确认正文完整。

## Verification Checklist

- [ ] skill_manage 返回成功且无遮蔽警告（有则确认是刻意的覆盖）
- [ ] skill 工具按名能取回完整正文
- [ ] description ≤40 字符、含触发关键词
- [ ] 正文含可执行命令 / 步骤，不是概念描述
- [ ] 目录名与技能名一致（小写连字符风格）
