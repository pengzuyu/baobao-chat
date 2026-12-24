-- 011_session_origin：agent_session 增列 origin（D57 v7 §7.2）。
-- 会话来源标记，决定「进不进工作台列表 / 要不要弹通知 / 要不要进全文索引」：
--   NULL                 用户主动创建的普通会话
--   'project-issue'      D57 v7 事项会话（一事项一会话）——不进列表、不弹通知、
--                        不进 FTS（内容长且自我循环，搜出来只会挤占结果）
--   'project-evolution'  D57 v6 后台轮（quiet round）——同样隐形
-- 回填规则：既有 `[进化]` 标题前缀的会话视为 project-evolution（此前是前端按标题
-- 前缀剔除的，改成列之后判定不再随用户改名失效）。
-- FTS 触发器带 WHEN 子句重写（008 里没有这个条件），存量行按新条件剔除；
-- 重跑安全：先删后建再回填，与 008 同口径（索引是纯派生数据）。
ALTER TABLE agent_session ADD COLUMN origin TEXT;

UPDATE agent_session SET origin = 'project-evolution'
 WHERE origin IS NULL AND title LIKE '[[]进化]%';

DROP TRIGGER IF EXISTS agent_event_fts_ai;
DROP TRIGGER IF EXISTS agent_event_fts_ad;
DROP TRIGGER IF EXISTS agent_event_fts_tri_ai;
DROP TRIGGER IF EXISTS agent_event_fts_tri_ad;
DROP TABLE IF EXISTS agent_event_fts;
DROP TABLE IF EXISTS agent_event_fts_tri;

CREATE VIRTUAL TABLE agent_event_fts USING fts5(text);
CREATE VIRTUAL TABLE agent_event_fts_tri USING fts5(text, tokenize='trigram');

CREATE TRIGGER agent_event_fts_ai AFTER INSERT ON agent_event
WHEN NEW.type IN ('user.text', 'assistant.done', 'tool.call') AND json_valid(NEW.payload)
  AND NOT EXISTS (
    SELECT 1 FROM agent_session s
     WHERE s.id = NEW.session_id
       AND s.origin IN ('project-issue', 'project-evolution'))
BEGIN
  INSERT INTO agent_event_fts(rowid, text) VALUES (NEW.id,
    CASE NEW.type
      WHEN 'tool.call' THEN COALESCE(json_extract(NEW.payload, '$.tool'), '') || ' ' ||
                               COALESCE(json_extract(NEW.payload, '$.args'), '')
      ELSE COALESCE(json_extract(NEW.payload, '$.text'), '')
    END);
END;

CREATE TRIGGER agent_event_fts_ad AFTER DELETE ON agent_event
BEGIN
  DELETE FROM agent_event_fts WHERE rowid = OLD.id;
END;

CREATE TRIGGER agent_event_fts_tri_ai AFTER INSERT ON agent_event
WHEN NEW.type IN ('user.text', 'assistant.done', 'tool.call') AND json_valid(NEW.payload)
  AND NOT EXISTS (
    SELECT 1 FROM agent_session s
     WHERE s.id = NEW.session_id
       AND s.origin IN ('project-issue', 'project-evolution'))
BEGIN
  INSERT INTO agent_event_fts_tri(rowid, text) VALUES (NEW.id,
    CASE NEW.type
      WHEN 'tool.call' THEN COALESCE(json_extract(NEW.payload, '$.tool'), '') || ' ' ||
                               COALESCE(json_extract(NEW.payload, '$.args'), '')
      ELSE COALESCE(json_extract(NEW.payload, '$.text'), '')
    END);
END;

CREATE TRIGGER agent_event_fts_tri_ad AFTER DELETE ON agent_event
BEGIN
  DELETE FROM agent_event_fts_tri WHERE rowid = OLD.id;
END;

INSERT INTO agent_event_fts(rowid, text)
SELECT e.id,
  CASE e.type
    WHEN 'tool.call' THEN COALESCE(json_extract(e.payload, '$.tool'), '') || ' ' ||
                             COALESCE(json_extract(e.payload, '$.args'), '')
    ELSE COALESCE(json_extract(e.payload, '$.text'), '')
  END
FROM agent_event e
JOIN agent_session s ON s.id = e.session_id
WHERE e.type IN ('user.text', 'assistant.done', 'tool.call') AND json_valid(e.payload)
  AND COALESCE(s.origin, '') NOT IN ('project-issue', 'project-evolution');

INSERT INTO agent_event_fts_tri(rowid, text)
SELECT e.id,
  CASE e.type
    WHEN 'tool.call' THEN COALESCE(json_extract(e.payload, '$.tool'), '') || ' ' ||
                             COALESCE(json_extract(e.payload, '$.args'), '')
    ELSE COALESCE(json_extract(e.payload, '$.text'), '')
  END
FROM agent_event e
JOIN agent_session s ON s.id = e.session_id
WHERE e.type IN ('user.text', 'assistant.done', 'tool.call') AND json_valid(e.payload)
  AND COALESCE(s.origin, '') NOT IN ('project-issue', 'project-evolution');
