-- 014_session_origin_backfill_fix：修正 011 / 013 的标题前缀回填（它们一条都没回填到）。
--
-- 坑：SQLite 的 LIKE 不支持 `[..]` 字符类（那是 T-SQL / MySQL 写法），
-- `title LIKE '[[]进化]%'` 在 SQLite 里是按字面量比 "[[ ]进化]" —— 永远是 0 行。
-- 011（回填 project-evolution）与 013（回填 project-lead）都抄了这写法，都空跑：
-- 查实（2026-12-25）`select count(*) from agent_session where title like '[[]进化]%'` = 0，
-- 而 `like '[进化]%'` = 8。后果：`[进化] …` 的负责人会话 origin 恒为 NULL →
-- 应用重启后 revive_session 认不回 Scene（退化成普通 Project 会话：project_* 工具全被
-- 剔掉，模型看不到新加的 project_decision_request，也丢了项目管理场景段）。
--
-- 本脚本用 SQLite 字面量前缀重做；`[` 在 SQLite LIKE 里没有特殊含义，不用转义。
-- `[事项] …` 的事项会话一般已由 origin_mark 落过 project-issue，这里顺手补空值。
-- 重跑安全：WHERE 自带 `origin IS NULL OR origin = ''`。
UPDATE agent_session SET origin = 'project-lead'
 WHERE (origin IS NULL OR origin = '') AND title LIKE '[进化]%';

UPDATE agent_session SET origin = 'project-issue'
 WHERE (origin IS NULL OR origin = '') AND title LIKE '[事项]%';
