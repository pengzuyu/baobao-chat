-- 013_project_lead_origin：项目进化助手（负责人）会话补 origin='project-lead'。
--
-- 011 把当时存量的 `[进化]` 标题前缀会话回填成 'project-evolution'。此后新建的助手
-- 会话本该由 Scene::origin_mark() 落 origin，但 2026-12-24 前 origin_mark 只覆盖
-- Evolution / Issue 两种场景，负责人会话（Scene::ProjectLead）一直落 NULL：
--   ① 隐形只是碰巧有效（前端按 project-* 前缀过滤，NULL 不算）
--   ② revive_session 认不回场景——应用重启后负责人会话被还原成普通 Project 会话，
--      project_* 工具全被剔、场景段也变了，醒过来什么也干不了
--   ③ 它们的 tool.call / user.text 进了全局 FTS（触发器排除条件按 origin 前缀）
-- 只补 origin IS NULL 的行；011 已回填的 project-evolution 不动（同为隐形，
-- 不影响行为，交给 revive 的 from_origin 兼容）。重跑安全：WHERE 自带条件。
UPDATE agent_session
   SET origin = 'project-lead'
 WHERE origin IS NULL AND title LIKE '[[]进化]%';
