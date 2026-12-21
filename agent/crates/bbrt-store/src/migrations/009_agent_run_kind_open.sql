-- 009：agent_run.kind 放开为开放词表（2026-12-18）
--
-- 背景：D16 的派发类型从单一 probe 演进成 explorer / general_purpose 之后，
-- 006 的 CHECK(kind IN('probe','expert','terminal')) 开始拒写：subagent 派发的
-- run_start 一律插入失败，而 loop_runner 的实现是 `let _ = store.insert_run(..)`,
-- 错误被吞——run 行静默不落库。表现（2026-12-18 现场）：会话里「本会话子任务 N 条」
-- 面板整块消失（runs.list 空）、子任务行类型退回「探查中」、右坞过程因拿不到
-- status=running 而默认折叠（内容本身还在 agent_event 里，run.history 直读 WAL）。
--
-- 这个枚举已经被 003→004→005→006 重建过四次，每加一种派发类型就得再来一版迁移，
-- 而漏了迁移的代价是「静默丢行」而不是报错。所以词表改由 Rust 单源维护
-- （loop_runner::RUN_KINDS，未知值落日志），schema 侧只保证非空文本；
-- status 的枚举保留（值域稳定，不受派发类型演进影响）。
--
-- 重建表法同 004/005/006（SQLite 不能原位改 CHECK）。

CREATE TABLE agent_run_new (
  id                TEXT PRIMARY KEY,             -- 任务 id（agent-/terminal- 前缀 + 32 hex；存量 r-* 不迁移）
  session_id        TEXT NOT NULL REFERENCES agent_session(id),
  root_session_id   TEXT NOT NULL,                -- 调用链根会话（顶层 run=父会话）
  parent_run_id     TEXT NOT NULL DEFAULT '',     -- 父 run（嵌套子任务用；顶层恒空）
  parent_call_id    TEXT NOT NULL DEFAULT '',     -- 触发 run 的工具调用 id
  kind              TEXT NOT NULL,                -- probe/explorer/general_purpose/expert/terminal（词表单源在 Rust；009 起不再枚举约束）
  def_ref           TEXT NOT NULL DEFAULT '',     -- builtin.probe / {expertId}@{ver} / shell
  status            TEXT NOT NULL CHECK(status IN('running','done','failed','cancelled','interrupted')),
  eta_hint_ms       INTEGER NOT NULL DEFAULT 0,   -- 预估耗时（P1-6 滚动统计）
  eta_actual_ms     INTEGER NOT NULL DEFAULT 0,
  summary           TEXT NOT NULL DEFAULT '',     -- 结果摘要截断快照（terminal=exit+输出尾部）
  actor             TEXT NOT NULL DEFAULT '',     -- OBO subject 快照（鉴权审计）
  created_at        INTEGER NOT NULL,
  started_at        INTEGER NOT NULL,
  ended_at          INTEGER
);
INSERT INTO agent_run_new (id, session_id, root_session_id, parent_run_id, parent_call_id,
                           kind, def_ref, status, eta_hint_ms, eta_actual_ms, summary,
                           actor, created_at, started_at, ended_at)
  SELECT id, session_id, root_session_id, parent_run_id, parent_call_id,
         kind, def_ref, status, eta_hint_ms, eta_actual_ms, summary,
         actor, created_at, started_at, ended_at
  FROM agent_run;
DROP TABLE agent_run;
ALTER TABLE agent_run_new RENAME TO agent_run;
CREATE INDEX idx_run_session ON agent_run(session_id, created_at);
CREATE INDEX idx_run_root ON agent_run(root_session_id);
