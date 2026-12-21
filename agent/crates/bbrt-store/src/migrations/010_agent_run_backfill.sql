-- 010：从 WAL 回填缺失的 run 行（2026-12-18）
--
-- 009 之前的版本把 explorer/general_purpose 派发写 agent_run 时撞 CHECK 失败
-- （错误被 `let _ =` 吞掉），于是 agent_event 里有完整 run_id 流水、agent_run
-- 里却没有行：历史会话的「本会话子任务 N 条」面板、右坞的类型/状态/耗时全空
-- （过程内容本身可读——run.history 直读 agent_event）。
--
-- 这里一次性补齐。口径与限制：
-- - kind 只能记 'probe'：a4d33ff 之前的子 agent 落库口径就恒是 probe，之后才是
--   explorer/general_purpose，历史行无法区分派发类型；def_ref 同口径记 builtin.probe。
-- - status 由 subagent.event 的 phase 推导（done→done / fail→failed）；连终态都
--   没有的（进程被杀、会话中断）记 interrupted——避免补出永远「运行中」的幽灵行。
-- - 时间取该 run 的首末事件；summary/eta 留空（WAL 里没有可靠来源，不臆造）。
-- - 幂等：只补 agent_run 里确实没有的 run_id；会话已删除的不补（外键 + EXISTS 双保险）。
-- - json_valid 兜底：早年的 subagent.spawn 行有过 format! 直拼的坏 JSON。

INSERT INTO agent_run (id, session_id, root_session_id, parent_run_id, parent_call_id,
                       kind, def_ref, status, eta_hint_ms, eta_actual_ms, summary, actor,
                       created_at, started_at, ended_at)
SELECT g.run_id, g.session_id, g.session_id, '', '',
       'probe', 'builtin.probe',
       CASE
         WHEN g.n_done > 0 THEN 'done'
         WHEN g.n_fail > 0 THEN 'failed'
         ELSE 'interrupted'
       END,
       0, 0, '', '',
       g.first_at, g.first_at, g.last_at
FROM (
  SELECT e.run_id                                           AS run_id,
         min(e.session_id)                                  AS session_id,
         min(e.created_at)                                  AS first_at,
         max(e.created_at)                                  AS last_at,
         sum(CASE WHEN e.type = 'subagent.event'
                       AND json_valid(e.payload)
                       AND json_extract(e.payload, '$.phase') = 'done'
                  THEN 1 ELSE 0 END)                        AS n_done,
         sum(CASE WHEN e.type = 'subagent.event'
                       AND json_valid(e.payload)
                       AND json_extract(e.payload, '$.phase') = 'fail'
                  THEN 1 ELSE 0 END)                        AS n_fail
  FROM agent_event e
  WHERE e.run_id <> ''
    AND EXISTS (SELECT 1 FROM agent_session s WHERE s.id = e.session_id)
    AND NOT EXISTS (SELECT 1 FROM agent_run r WHERE r.id = e.run_id)
  GROUP BY e.run_id
) g;
