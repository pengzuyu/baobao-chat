-- 012_invisible_session_fts：隐形会话的全文索引按 `project-*` 前缀统一排除。
--
-- 011 只排除了 'project-issue' / 'project-evolution' 两种 origin，但进化的
-- **助手会话**（lead 轮）origin 是 'project-lead'——它是三处 origin 里最活跃的一个，
-- 于是进化对话与事项会话的 tool.call 仍然进全局检索（搜出来挤占结果，且那是
-- 项目进化独有的上下文）。
--
-- 判据改成前缀「project-」：以后再加 project-* 来源不必再改触发器。
-- 重写方式与 011 同口径（索引是纯派生数据：先删后建再回填），重跑安全。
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
       AND COALESCE(s.origin, '') LIKE 'project-%')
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
       AND COALESCE(s.origin, '') LIKE 'project-%')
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

-- 存量回填（排除隐形会话）
INSERT INTO agent_event_fts(rowid, text)
SELECT e.id,
       CASE e.type
         WHEN 'tool.call' THEN COALESCE(json_extract(e.payload, '$.tool'), '') || ' ' ||
                                COALESCE(json_extract(e.payload, '$.args'), '')
         ELSE COALESCE(json_extract(e.payload, '$.text'), '')
       END
  FROM agent_event e
  JOIN agent_session s ON s.id = e.session_id
 WHERE e.type IN ('user.text', 'assistant.done', 'tool.call')
   AND json_valid(e.payload)
   AND COALESCE(s.origin, '') NOT LIKE 'project-%';

INSERT INTO agent_event_fts_tri(rowid, text)
SELECT e.id,
       CASE e.type
         WHEN 'tool.call' THEN COALESCE(json_extract(e.payload, '$.tool'), '') || ' ' ||
                                COALESCE(json_extract(e.payload, '$.args'), '')
         ELSE COALESCE(json_extract(e.payload, '$.text'), '')
       END
  FROM agent_event e
  JOIN agent_session s ON s.id = e.session_id
 WHERE e.type IN ('user.text', 'assistant.done', 'tool.call')
   AND json_valid(e.payload)
   AND COALESCE(s.origin, '') NOT LIKE 'project-%';
