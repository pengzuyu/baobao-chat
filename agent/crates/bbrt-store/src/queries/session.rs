//! 会话生命周期持久化（agent_session，D11 §11 / 状态机 §3）。
//!
//! status 取值为 D11 §3 状态机枚举；ended/error 为终态，
//! 进入终态时补写 ended_at（已有值保留首次结束时间，重试结束不覆盖）。

use rusqlite::{params, OptionalExtension, Row};

use crate::{now_ms, Store, StoreError};

/// agent_session 行。workspace_id/ended_at/summary 可空。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")] // 嵌套 struct 自带 rename_all（历史 bug 教训）
pub struct SessionRow {
    /// sess-<ulid>
    pub id: String,
    pub workspace_id: Option<String>,
    pub title: String,
    /// embedded | workbench
    pub form: String,
    /// ask | auto-edit | full-auto
    pub mode: String,
    /// 会话级模型直达引用（0023 多供应商；p:<provider_id>:<model>）。
    /// NULL=本地默认模型（2026-12-06 模型直连后无公司默认档；2026-11-26 单档化：档位列 model_policy 退役——
    /// 001 基线直改不迁移，存量库残留列带 DEFAULT 'auto'，本模块不再读写）；
    /// 仅作用于主循环对话模型（002 迁移增列）。
    pub model_override: Option<String>,
    /// D11 §3 状态机枚举
    pub status: String,
    /// IM embedded 会话的来源聊天 ID（007 迁移增列；NULL=非 embedded）。
    /// 场景提示词参数——im_history 工具 conv_id、场景段注入；复活还原用
    pub conv_id: Option<String>,
    /// 会话来源标记（011 迁移增列；NULL=用户主动创建）。隐形会话靠它判定：
    /// project-issue（D57 v7 事项会话）/ project-evolution（后台轮）不进列表、
    /// 不弹通知、不进 FTS
    pub origin: Option<String>,
    pub share_enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub ended_at: Option<i64>,
    pub summary: Option<String>,
}

/// SELECT 列清单（顺序与 from_row 一致）
const COLS: &str = "id, workspace_id, title, form, mode, model_override, status, \
                    share_enabled, conv_id, origin, created_at, updated_at, ended_at, summary";

fn from_row(row: &Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        title: row.get(2)?,
        form: row.get(3)?,
        mode: row.get(4)?,
        model_override: row.get(5)?,
        status: row.get(6)?,
        share_enabled: row.get::<_, i64>(7)? != 0,
        conv_id: row.get(8)?,
        origin: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        ended_at: row.get(12)?,
        summary: row.get(13)?,
    })
}

impl Store {
    /// 新会话登记（id 主键冲突由约束兜底报 Sqlite 错）。
    pub fn insert_session(&self, s: &SessionRow) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO agent_session
                 (id, workspace_id, title, form, mode, model_override, status,
                  share_enabled, conv_id, origin, created_at, updated_at, ended_at, summary)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                s.id,
                s.workspace_id,
                s.title,
                s.form,
                s.mode,
                s.model_override,
                s.status,
                s.share_enabled,
                s.conv_id,
                s.origin,
                s.created_at,
                s.updated_at,
                s.ended_at,
                s.summary
            ],
        )?;
        Ok(())
    }

    /// 更新会话状态与摘要（updated_at 刷新为 now）；
    /// status 进入终态（ended/error）时补 ended_at，非终态不动它。
    pub fn update_session(
        &self,
        id: &str,
        status: &str,
        summary: Option<&str>,
    ) -> Result<(), StoreError> {
        let now = now_ms();
        self.conn.execute(
            "UPDATE agent_session
             SET status     = ?2,
                 summary    = ?3,
                 updated_at = ?4,
                 ended_at   = CASE WHEN ?2 IN ('ended','error')
                                   THEN COALESCE(ended_at, ?4)
                                   ELSE ended_at END
             WHERE id = ?1",
            params![id, status, summary, now],
        )?;
        Ok(())
    }

    /// 只回写状态不碰摘要（2026-12-29）：回合收口落库终态用——历史已由 WAL
    /// 镜像，无需重复写 summary；ended_at 留给 update_session（session.end）维护，
    /// 收口终态（idle/paused/waiting_*）都不是终态行
    pub fn update_session_status(&self, id: &str, status: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE agent_session SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, status, now_ms()],
        )?;
        Ok(())
    }

    /// 会话行活动打点（2026-12-02 排序口径）：只刷 updated_at 不动 status——
    /// status 落库口径维持 create/restore/end 维护（运行态不写库行，崩溃后由
    /// 启动清扫收口，不残留 running 假象）。列表查询按 updated_at 倒序，回合
    /// 开始/收口各打一次，活跃会话重启后才与运行期动态顺序一致。
    /// 返回受影响行数（0=会话不存在）。
    pub fn touch_session_updated(&self, id: &str) -> Result<u32, StoreError> {
        let n = self.conn.execute(
            "UPDATE agent_session SET updated_at = ?2 WHERE id = ?1",
            params![id, now_ms()],
        )?;
        Ok(n as u32)
    }

    /// 模型选择回写（model.switch 持久化；override None=清直达引用回本地默认模型）。
    /// 不触碰已退役的档位列（存量库残留 NOT NULL DEFAULT 'auto'，不写即沿用缺省）。
    pub fn update_session_model(
        &self,
        id: &str,
        model_override: Option<&str>,
    ) -> Result<(), StoreError> {
        let now = now_ms();
        self.conn.execute(
            "UPDATE agent_session
             SET model_override = ?2,
                 updated_at     = ?3
             WHERE id = ?1",
            params![id, model_override, now],
        )?;
        Ok(())
    }

    /// 权限模式回写（session.set_mode 持久化——复活/重启按新档恢复）。
    pub fn update_session_mode(&self, id: &str, mode: &str) -> Result<(), StoreError> {
        let now = now_ms();
        self.conn.execute(
            "UPDATE agent_session SET mode = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, mode, now],
        )?;
        Ok(())
    }

    /// 会话重命名（2026-11-11：标题派生/手动改名；updated_at 随之刷新）。
    /// 空白标题返回 Err 不落库；返回受影响行数（0=会话不存在）。
    pub fn rename_session(&self, id: &str, title: &str) -> Result<u32, StoreError> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Err(StoreError::InvalidInput(format!("空标题: {id}")));
        }
        let title = if trimmed.chars().count() > 60 {
            let mut cut: String = trimmed.chars().take(60).collect();
            cut.push('…');
            cut
        } else {
            trimmed.to_string()
        };
        let n = self.conn.execute(
            "UPDATE agent_session SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, title, now_ms()],
        )?;
        Ok(n as u32)
    }

    /// 按 id 精确查会话。
    pub fn get_session(&self, id: &str) -> Result<Option<SessionRow>, StoreError> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {COLS} FROM agent_session WHERE id = ?1"))?;
        let row = stmt
            .query_row(params![id], from_row)
            .optional()
            .map_err(StoreError::from)?;
        Ok(row)
    }

    /// 会话列表：可按状态过滤，updated_at 倒序（最近活动在前），limit 截断。
    pub fn list_sessions(
        &self,
        status: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SessionRow>, StoreError> {
        match status {
            Some(st) => {
                let mut stmt = self.conn.prepare(&format!(
                    "SELECT {COLS} FROM agent_session WHERE status = ?1 \
                     ORDER BY updated_at DESC LIMIT ?2"
                ))?;
                let rows = stmt.query_map(params![st, limit as i64], from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            }
            None => {
                let mut stmt = self.conn.prepare(&format!(
                    "SELECT {COLS} FROM agent_session ORDER BY updated_at DESC LIMIT ?1"
                ))?;
                let rows = stmt.query_map(params![limit as i64], from_row)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            }
        }
    }

    /// 每会话存储占用（2026-12-28「会话清理」推荐）：事件条数 + payload 字节。
    /// LEFT JOIN 保证无事件的空会话同样出行（0/0）——空会话本身也是清理候选。
    /// 只算 agent_event 正文（不含 FTS/索引开销，供排序与释放估算）
    pub fn session_storage_stats(&self) -> Result<Vec<SessionStorageRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, COUNT(e.id), COALESCE(SUM(length(e.payload)), 0) \
             FROM agent_session s LEFT JOIN agent_event e ON e.session_id = s.id \
             GROUP BY s.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionStorageRow {
                id: r.get(0)?,
                events: r.get::<_, i64>(1)? as u32,
                bytes: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 回收空闲页（「会话清理」删完会话后调用）：VACUUM 重建库文件 + 截断 WAL，
    /// 返回（前, 后）字节（page_count × page_size）。同步阻塞，耗时随库大小增长
    /// （数百 MB 约数秒）——调用方是用户显式触发的清理命令
    pub fn vacuum(&self) -> Result<(i64, i64), StoreError> {
        let size = || -> Result<i64, StoreError> {
            let page_count: i64 = self.conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
            let page_size: i64 = self.conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
            Ok(page_count * page_size)
        };
        let before = size()?;
        self.conn.execute("VACUUM", [])?;
        // WAL 模式下 VACUUM 的重写先进 WAL——截断后主库文件才真正变小
        // （忙/有读者时 SQLite 回一行 busy 状态而非报错，忽略即可）
        let _ = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let after = size()?;
        Ok((before, after))
    }

    /// 启动清扫（2026-11-10 内嵌卡真机事故）：进程刚起=一切进行中状态都是
    /// 上个进程的遗物（running/waiting_*/paused/starting → error；
    /// 另含已退役的 waiting_review/delegating——存量库残留行仍须收口）。
    /// 否则死会话永远占 UI 与「活跃≤3」名额，且 input/stop 均 NotFound 无法收口。
    /// 返回清扫行数（idle/ended/error 不动）。
    pub fn sweep_interrupted_on_boot(&self) -> Result<u32, StoreError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let n = self.conn.execute(
            "UPDATE agent_session SET status='error', ended_at=?1, updated_at=?1 \
             WHERE status IN ('starting','running','waiting_permission',\
             'waiting_review','subagent_fanout','delegating','paused')",
            params![now],
        )?;
        Ok(n as u32)
    }

    /// 活跃会话数：status 不在终态（ended/error）即活跃（首页红点/恢复提示用）。
    pub fn count_active_sessions(&self) -> Result<u32, StoreError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM agent_session WHERE status NOT IN ('ended','error')",
            [],
            |row| row.get(0),
        )?;
        Ok(n as u32)
    }

    /// 会话持久列表 × 工作区路径（D19 session.list 数据源）：
    /// LEFT JOIN agent_workspace，未关联（日常/历史行）workspace=""。
    /// form/conv_id（2026-12-01 贯通）：左栏日常/任务二分权威源——此前前端只靠
    /// IndexedDB embedded 映射二分，登出 localClearAll 清库后映射恒空，日常会话
    /// 全部落错「任务」区（库列随 u-{uid} 目录存活，登出无损）。
    /// updated_at 倒序，limit 截断，offset 分页（2026-12-25：壳按页取全量——只用
    /// limit 时进化内部会话（project-lead/project-issue）也占窗口，会把用户历史
    /// 会话挤出列表）。
    pub fn list_sessions_with_workspace(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<SessionListRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.title, COALESCE(w.path, ''), s.mode, s.model_override, \
                    s.status, s.created_at, s.updated_at, s.ended_at, s.summary, \
                    s.form, s.conv_id, s.origin
             FROM agent_session s
             LEFT JOIN agent_workspace w ON w.id = s.workspace_id
             ORDER BY s.updated_at DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], |row| {
            Ok(SessionListRow {
                id: row.get(0)?,
                title: row.get(1)?,
                workspace: row.get(2)?,
                mode: row.get(3)?,
                model_override: row.get(4)?,
                status: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
                ended_at: row.get(8)?,
                summary: row.get(9)?,
                form: row.get(10)?,
                conv_id: row.get(11)?,
                origin: row.get(12)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 回填会话工作区归属（D19：session.start 带目录时挂 workspace_id）
    pub fn set_session_workspace(
        &self,
        id: &str,
        workspace_id: Option<&str>,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE agent_session SET workspace_id = ?2 WHERE id = ?1",
            params![id, workspace_id],
        )?;
        Ok(())
    }

    /// 会话整体删除（2026-11-24 session.delete）：单事务先清全部子表再删主表
    /// （外键 NO ACTION 无级联，顺序反了会被 FK 拒）；agent_tool_grant 只清
    /// scope=session 的行（permanent 是用户级资产，session_id 为 NULL 不受影响）。
    /// 返回 `None`=会话不存在（幂等判据，不报错）；`Some(audit_path)`=已删除，
    /// 内层是 agent_audit_meta 的审计 JSONL 路径，供调用方删文件（无审计记录时
    /// 为 None——2026-12-21 修正：旧实现对「删成功且无审计文件」也回 None，
    /// 调用方把成功当成了会话不存在）
    pub fn delete_session(&self, session_id: &str) -> Result<Option<Option<String>>, StoreError> {
        let audit_path: Option<String> = self
            .conn
            .query_row(
                "SELECT file_path FROM agent_audit_meta WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        let existed = self
            .conn
            .query_row(
                "SELECT 1 FROM agent_session WHERE id = ?1",
                params![session_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !existed {
            return Ok(None);
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM agent_event WHERE session_id = ?1", params![session_id])?;
        tx.execute("DELETE FROM agent_context WHERE session_id = ?1", params![session_id])?;
        tx.execute(
            "DELETE FROM agent_tool_grant WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM agent_audit_meta WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM agent_sandbox_violation WHERE session_id = ?1",
            params![session_id],
        )?;
        // run 双挂（session_id=归属 / root_session_id=调用链根）两侧都清，
        // 防根会话删除后残留指向已删会话的 run 行
        tx.execute(
            "DELETE FROM agent_run WHERE session_id = ?1 OR root_session_id = ?1",
            params![session_id],
        )?;
        tx.execute("DELETE FROM agent_session WHERE id = ?1", params![session_id])?;
        tx.commit()?;
        Ok(Some(audit_path))
    }

    /// 消息回退（2026-12-03 session.rollback）：物理删除 `seq >= before_seq` 的
    /// 事件行，及其引用的本会话 run 子表行（子 agent 过程流随所属回合一并清除）。
    /// FTS 由 008_event_fts.sql 的 AFTER DELETE 触发器自动同步；recover/wal_history
    /// 等读路径均为从 0 全量重放，删除后天然一致。返回删除的事件行数
    /// （0=回退点起无事件——调用方据此判「目标不存在」）。
    /// seq 复用窗口：删除后 next_event_seq=max+1 回落——manager 层回退前置
    /// cancel_session 缓解被取消后台任务的晚写；与 session.delete 同口径取舍
    pub fn rollback_events_from(
        &self,
        session_id: &str,
        before_seq: i64,
    ) -> Result<usize, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let run_ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT run_id FROM agent_event
                 WHERE session_id = ?1 AND seq >= ?2 AND run_id != ''",
            )?;
            let rows =
                stmt.query_map(params![session_id, before_seq], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let deleted = tx.execute(
            "DELETE FROM agent_event WHERE session_id = ?1 AND seq >= ?2",
            params![session_id, before_seq],
        )?;
        for id in &run_ids {
            tx.execute(
                "DELETE FROM agent_run WHERE id = ?1 AND session_id = ?2",
                params![id, session_id],
            )?;
        }
        tx.commit()?;
        Ok(deleted)
    }
}

/// session.list 协议行（D19；agent_session JOIN agent_workspace 投影，
/// 字段口径对齐 bbrt_protocol::SessionListItem——本结构即其数据源）
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListRow {
    pub id: String,
    pub title: String,
    /// 工作目录（""=日常/未关联）
    pub workspace: String,
    pub mode: String,
    pub model_override: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub ended_at: Option<i64>,
    pub summary: Option<String>,
    /// 场景形态（embedded=IM 日常对话 / workbench=工作台任务·项目）
    pub form: String,
    /// embedded 会话来源聊天 ID（NULL=非 embedded）
    pub conv_id: Option<String>,
    /// 会话来源标记（NULL=用户主动创建）；前端按它过滤隐形会话
    pub origin: Option<String>,
}

/// 会话存储占用行（「会话清理」推荐用，2026-12-28）：事件条数 + payload 字节
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStorageRow {
    pub id: String,
    /// 会话事件条数（agent_event 行数；空会话 0）
    pub events: u32,
    /// 事件 payload 字节合计（不含 FTS/索引开销）
    pub bytes: i64,
}

#[cfg(test)]
mod tests {
    use crate::testutil;

    /// 会话存储占用（2026-12-28「会话清理」）：逐会话统计事件条数与 payload 字节；
    /// 空会话也在册（0/0）；VACUUM 回收删掉会话后的空闲页（库文件变小）且不伤邻居行
    #[test]
    fn session_storage_stats_and_vacuum_reclaims_pages() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-st1");
        testutil::seed_session(&store, "sess-st2"); // 空会话：不出事件也要出行
        let blob = "x".repeat(2048);
        let payload = format!(r#"{{"text":"{blob}"}}"#);
        for seq in 1..=24 {
            store
                .append_event("sess-st1", seq, "user.text", &payload)
                .unwrap();
        }

        let stats = store.session_storage_stats().unwrap();
        let st1 = stats.iter().find(|r| r.id == "sess-st1").expect("sess-st1 应出行");
        assert_eq!(st1.events, 24);
        assert_eq!(st1.bytes as usize, payload.len() * 24);
        let st2 = stats.iter().find(|r| r.id == "sess-st2").expect("空会话也应出行");
        assert_eq!((st2.events, st2.bytes), (0, 0));

        // 删掉带数据的会话 → VACUUM 回收空闲页（前后字节差 > 0）
        store.delete_session("sess-st1").unwrap();
        let (before, after) = store.vacuum().unwrap();
        assert!(
            after < before,
            "VACUUM 应让库文件变小（before={before} after={after}）"
        );
        // 邻居会话行仍在，占用统计回到只有一行
        assert!(store.get_session("sess-st2").unwrap().is_some());
        let stats = store.session_storage_stats().unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].id, "sess-st2");
    }

    /// 会话整体删除（2026-11-24 session.delete）：子表（事件 WAL）随删——外键
    /// NO ACTION 下验证清除顺序不撞 FK；邻居会话行不受波及；再删幂等（不存在
    /// 不报错，返回 None）
    #[test]
    fn delete_session_cascades_and_is_idempotent() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-d1");
        store.append_event("sess-d1", 1, "turn.start", "{}").unwrap();
        store
            .append_event("sess-d1", 2, "user.text", r#"{"text":"hi"}"#)
            .unwrap();
        // 邻居：另一会话带自己的事件，删除不得波及
        testutil::seed_session(&store, "sess-d2");
        store.append_event("sess-d2", 1, "turn.start", "{}").unwrap();

        assert_eq!(
            store.delete_session("sess-d1").unwrap(),
            Some(None),
            "首删回 Some（已删）；本用例无审计文件，内层 None"
        );
        assert!(store.get_session("sess-d1").unwrap().is_none());
        assert!(store.events_after("sess-d1", 0, 100).unwrap().is_empty());
        // 幂等：会话已不存在，再删返回 None 不报错
        assert!(store.delete_session("sess-d1").unwrap().is_none());
        // 邻居完好（行与事件俱在）
        assert!(store.get_session("sess-d2").unwrap().is_some());
        assert_eq!(store.events_after("sess-d2", 0, 100).unwrap().len(), 1);
    }

    /// 消息回退（2026-12-03 session.rollback）：物理删除 `seq >= before_seq`
    /// 尾部事件——返回删除行数；保留区间与邻居会话不受波及；FTS 由触发器
    /// 同步（被删文本不再命中）；删除后 next_event_seq 回落到 max+1（新回合
    /// 从空档处续写，无 Incremental 游标消费方故安全）
    #[test]
    fn rollback_events_deletes_tail_and_syncs_fts() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-rb1");
        store
            .append_event("sess-rb1", 1, "turn.start", "{}")
            .unwrap();
        store
            .append_event("sess-rb1", 2, "user.text", r#"{"text":"量子纠缠唯一词"}"#)
            .unwrap();
        store
            .append_event("sess-rb1", 3, "assistant.done", r#"{"text":"回退靶文本"}"#)
            .unwrap();
        store
            .append_event("sess-rb1", 4, "tool.call", r#"{"tool":"grep_files"}"#)
            .unwrap();
        store
            .append_event("sess-rb1", 5, "turn.end", "{}")
            .unwrap();
        // 邻居：另一会话自己的事件，回退不得波及
        testutil::seed_session(&store, "sess-rb2");
        store.append_event("sess-rb2", 1, "turn.start", "{}").unwrap();

        let fts_hits = |q: &str| -> usize {
            store
                .conn
                .query_row(
                    "SELECT count(*) FROM agent_event_fts WHERE agent_event_fts MATCH ?1",
                    [q],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap() as usize
        };
        assert_eq!(fts_hits("回退靶文本"), 1);

        // 从 seq 3 起回退：删 3 行（assistant.done/tool.call/turn.end）
        assert_eq!(store.rollback_events_from("sess-rb1", 3).unwrap(), 3);
        let left = store.events_after("sess-rb1", 0, 100).unwrap();
        assert_eq!(left.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
        // FTS 触发器同步：被删文本不再命中，保留文本照常命中
        assert_eq!(fts_hits("回退靶文本"), 0);
        assert_eq!(fts_hits("量子纠缠唯一词"), 1);
        // seq 回落：下一事件从 3 续写
        assert_eq!(store.next_event_seq("sess-rb1").unwrap(), 3);
        // 邻居完好
        assert_eq!(store.events_after("sess-rb2", 0, 100).unwrap().len(), 1);
        // 回退点超界（无任何事件）：0 行，不报错
        assert_eq!(store.rollback_events_from("sess-rb1", 99).unwrap(), 0);
    }

    /// 消息回退的 run 子表清理：被删事件行引用的 run（本会话归属）随删；
    /// 回退点之前事件的 run 与其它会话的 run 保留
    #[test]
    fn rollback_events_cleans_referenced_runs_only() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-rb1");
        let run_row = |id: &str, session: &str| crate::RunRow {
            id: id.to_string(),
            session_id: session.to_string(),
            root_session_id: session.to_string(),
            parent_run_id: String::new(),
            parent_call_id: String::new(),
            kind: "probe".to_string(),
            def_ref: "builtin.probe".to_string(),
            status: "running".to_string(), // insert_run 强制 running，此值不落库
            eta_hint_ms: 0,
            eta_actual_ms: 0,
            summary: String::new(),
            actor: String::new(),
            created_at: 0,
            started_at: 0,
            ended_at: None,
        };
        // 保留 run：事件在回退点之前（seq 2）
        store.insert_run(&run_row("agent-keep", "sess-rb1")).unwrap();
        store
            .append_event_with_run("sess-rb1", 1, "turn.start", "{}", "")
            .unwrap();
        store
            .append_event_with_run("sess-rb1", 2, "subagent.spawn", "{}", "agent-keep")
            .unwrap();
        // 回退靶 run：事件在回退点及其后（seq 3/4）
        store.insert_run(&run_row("agent-drop", "sess-rb1")).unwrap();
        store
            .append_event_with_run("sess-rb1", 3, "subagent.trace", "{}", "agent-drop")
            .unwrap();
        store
            .append_event_with_run("sess-rb1", 4, "subagent.input", "{}", "agent-drop")
            .unwrap();
        // 其它会话的 run：不随本会话回退清除
        testutil::seed_session(&store, "sess-rb2");
        store.insert_run(&run_row("agent-other", "sess-rb2")).unwrap();

        assert_eq!(store.rollback_events_from("sess-rb1", 3).unwrap(), 2);
        assert!(
            store.run_by_id("agent-drop").unwrap().is_none(),
            "被删事件引用的 run 应随删"
        );
        assert!(
            store.run_by_id("agent-keep").unwrap().is_some(),
            "回退点之前的 run 保留"
        );
        assert!(
            store.run_by_id("agent-other").unwrap().is_some(),
            "其它会话的 run 保留"
        );
    }

    /// 重命名：正常改名 / 截断超长 / 空白拒绝 / 不存在返回 0（2026-11-11）
    #[test]
    fn rename_session_rules() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-r1");
        assert_eq!(store.rename_session("sess-r1", "与张三的对话").unwrap(), 1);
        assert_eq!(
            store.get_session("sess-r1").unwrap().unwrap().title,
            "与张三的对话"
        );
        // 超长截断到 60 字符 + 省略号
        let long = "长".repeat(80);
        assert_eq!(store.rename_session("sess-r1", &long).unwrap(), 1);
        let got = store.get_session("sess-r1").unwrap().unwrap().title;
        assert_eq!(got.chars().count(), 61, "60 字 + 省略号");
        assert!(got.ends_with('…'));
        // 空白拒绝
        assert!(store.rename_session("sess-r1", "   ").is_err());
        // 不存在：0 行受影响不报错
        assert_eq!(store.rename_session("sess-无", "新名").unwrap(), 0);
    }

    /// 插入后按 id 取回，13 个字段全量一致（含可空字段与外键归属）。
    #[test]
    fn insert_and_get_roundtrip() {
        let (_dir, store) = testutil::open_store();
        // workspace_id 有外键：先登记工作区再挂会话
        store
            .upsert_workspace(&crate::Workspace {
                id: "ws-1".to_string(),
                path: "/repo/a".to_string(),
                name: "项目".to_string(),
                is_repo: true,
                trusted: true,
                extra_dirs: None,
                last_opened_at: 1000,
                created_at: 1000,
            })
            .unwrap();
        let mut s = testutil::sample_session("sess-1");
        s.workspace_id = Some("ws-1".to_string());
        s.share_enabled = true;
        s.summary = Some("干了点活".to_string());
        store.insert_session(&s).unwrap();

        let got = store.get_session("sess-1").unwrap().expect("应查到");
        assert_eq!(got, s);
        assert!(store.get_session("sess-不存在").unwrap().is_none());
    }

    /// 只回写状态不碰摘要：update_session_status 语义锁定（summary/ended_at 不动）
    #[test]
    fn update_session_status_touches_only_status() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-1");
        store
            .update_session("sess-1", "ended", Some("任务完成"))
            .unwrap();
        let before = store.get_session("sess-1").unwrap().unwrap();

        store.update_session_status("sess-1", "waiting_clarify").unwrap();
        let got = store.get_session("sess-1").unwrap().unwrap();
        assert_eq!(got.status, "waiting_clarify");
        assert_eq!(got.summary.as_deref(), Some("任务完成"), "摘要不应被动");
        assert_eq!(got.ended_at, before.ended_at, "ended_at 不应被动");
        assert!(got.updated_at >= before.updated_at, "updated_at 应刷新");
    }

    /// 启动清扫：进行中七态全收口 error，idle/ended 不动；幂等（2026-11-10 内嵌卡事故）
    #[test]
    fn sweep_interrupted_on_boot_collects_only_active_states() {
        let (_dir, store) = testutil::open_store();
        for (id, status) in [
            ("s-run", "running"),
            ("s-wait", "waiting_permission"),
            ("s-pause", "paused"),
            ("s-idle", "idle"),
            ("s-end", "ended"),
        ] {
            testutil::seed_session(&store, id);
            store.update_session(id, status, None).unwrap();
        }
        assert_eq!(store.sweep_interrupted_on_boot().unwrap(), 3);
        for id in ["s-run", "s-wait", "s-pause"] {
            assert_eq!(
                store.get_session(id).unwrap().unwrap().status,
                "error",
                "{id} 应收口"
            );
        }
        assert_eq!(store.get_session("s-idle").unwrap().unwrap().status, "idle");
        assert_eq!(store.get_session("s-end").unwrap().unwrap().status, "ended");
        assert_eq!(
            store.sweep_interrupted_on_boot().unwrap(),
            0,
            "二次清扫幂等"
        );
    }

    /// 状态机走 idle → running → ended：ended_at 只在终态补写且不覆盖。
    #[test]
    fn update_session_lifecycle_sets_ended_at() {
        let (_dir, store) = testutil::open_store();
        testutil::seed_session(&store, "sess-1");

        // 非终态更新：ended_at 保持 NULL，status/summary 生效
        store.update_session("sess-1", "running", None).unwrap();
        let got = store.get_session("sess-1").unwrap().unwrap();
        assert_eq!(got.status, "running");
        assert!(got.ended_at.is_none(), "非终态不应写 ended_at");

        // 终态：补 ended_at + summary
        store
            .update_session("sess-1", "ended", Some("任务完成"))
            .unwrap();
        let ended = store.get_session("sess-1").unwrap().unwrap();
        assert_eq!(ended.status, "ended");
        assert_eq!(ended.summary.as_deref(), Some("任务完成"));
        assert!(ended.ended_at.is_some(), "终态应写 ended_at");

        // 再次终态更新（error）：ended_at 保留首次结束时间
        let first_end = ended.ended_at;
        store.update_session("sess-1", "error", None).unwrap();
        let failed = store.get_session("sess-1").unwrap().unwrap();
        assert_eq!(failed.status, "error");
        assert_eq!(failed.ended_at, first_end, "ended_at 不被二次结束覆盖");
    }

    /// 列表：状态过滤 + updated_at 倒序 + limit。
    #[test]
    fn list_sessions_filters_orders_and_limits() {
        let (_dir, store) = testutil::open_store();
        for (id, status, updated) in [
            ("sess-a", "idle", 1000),
            ("sess-b", "idle", 3000),
            ("sess-c", "idle", 2000),
            ("sess-d", "ended", 4000),
        ] {
            let mut s = testutil::sample_session(id);
            s.status = status.to_string();
            s.updated_at = updated;
            store.insert_session(&s).unwrap();
        }

        // 全量：updated_at 倒序
        let all = store.list_sessions(None, 10).unwrap();
        let ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["sess-d", "sess-b", "sess-c", "sess-a"]);

        // 过滤 idle：ended 不出现
        let idle = store.list_sessions(Some("idle"), 10).unwrap();
        let ids: Vec<&str> = idle.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["sess-b", "sess-c", "sess-a"]);

        // limit 截断
        let top = store.list_sessions(Some("idle"), 2).unwrap();
        let ids: Vec<&str> = top.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["sess-b", "sess-c"]);
    }

    /// 活动打点（2026-12-02 排序口径）：只刷 updated_at 不动 status/ended_at；
    /// 打点后活跃会话在列表查询里上浮到最前；不存在返回 0 不报错。
    #[test]
    fn touch_session_updated_promotes_without_touching_status() {
        let (_dir, store) = testutil::open_store();
        for (id, status, updated) in [
            ("sess-old", "idle", 1000),
            ("sess-new", "idle", 3000),
            ("sess-end", "ended", 2000),
        ] {
            let mut s = testutil::sample_session(id);
            s.status = status.to_string();
            s.updated_at = updated;
            s.ended_at = if status == "ended" { Some(2000) } else { None };
            store.insert_session(&s).unwrap();
        }

        // 老会话打点：updated_at 跳到 now，列表序从末位上浮到首位
        assert_eq!(store.touch_session_updated("sess-old").unwrap(), 1);
        let before = store.get_session("sess-old").unwrap().unwrap();
        assert!(before.updated_at > 3000, "打点时间应晚于全部种子行");
        assert_eq!(before.status, "idle", "status 不动（运行态不写库行）");
        assert_eq!(before.ended_at, None, "ended_at 不动");
        let all = store.list_sessions(None, 10).unwrap();
        let ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["sess-old", "sess-new", "sess-end"]);

        // ended 行打点也只动时间（收口时间保留）
        assert_eq!(store.touch_session_updated("sess-end").unwrap(), 1);
        let ended = store.get_session("sess-end").unwrap().unwrap();
        assert_eq!(ended.status, "ended");
        assert_eq!(ended.ended_at, Some(2000), "首次结束时间不被覆盖");

        // 不存在：0 行受影响不报错
        assert_eq!(store.touch_session_updated("sess-无").unwrap(), 0);
    }

    /// 活跃计数：终态（ended/error）不计入。
    #[test]
    fn count_active_sessions_excludes_terminal() {
        let (_dir, store) = testutil::open_store();
        for (id, status) in [
            ("sess-a", "idle"),
            ("sess-b", "running"),
            ("sess-c", "ended"),
            ("sess-d", "error"),
        ] {
            let mut s = testutil::sample_session(id);
            s.status = status.to_string();
            store.insert_session(&s).unwrap();
        }
        assert_eq!(store.count_active_sessions().unwrap(), 2);

        // error → 恢复活跃
        store.update_session("sess-d", "paused", None).unwrap();
        assert_eq!(store.count_active_sessions().unwrap(), 3);
    }

    /// D19 持久列表 × 工作区 JOIN：关联行带路径、未关联（日常）workspace=""。
    #[test]
    fn list_sessions_with_workspace_joins_and_falls_back_empty() {
        let (_dir, store) = testutil::open_store();
        store
            .upsert_workspace(&crate::Workspace {
                id: "ws-1".to_string(),
                path: "/repo/proj".to_string(),
                name: "proj".to_string(),
                is_repo: true,
                trusted: true,
                extra_dirs: None,
                last_opened_at: 1000,
                created_at: 1000,
            })
            .unwrap();
        let mut proj = testutil::sample_session("sess-proj");
        proj.workspace_id = Some("ws-1".to_string());
        proj.updated_at = 2000;
        store.insert_session(&proj).unwrap();
        let mut daily = testutil::sample_session("sess-daily");
        daily.updated_at = 1000;
        store.insert_session(&daily).unwrap();

        let rows = store.list_sessions_with_workspace(10, 0).unwrap();
        assert_eq!(rows.len(), 2);
        // updated_at 倒序：proj 在前
        assert_eq!(rows[0].id, "sess-proj");
        assert_eq!(rows[0].workspace, "/repo/proj");
        assert_eq!(rows[1].id, "sess-daily");
        assert_eq!(rows[1].workspace, "", "未关联工作区（日常）应为空串");

        // set_session_workspace 回填/解除
        store
            .set_session_workspace("sess-daily", Some("ws-1"))
            .unwrap();
        let again = store.list_sessions_with_workspace(10, 0).unwrap();
        assert!(again.iter().all(|r| r.workspace == "/repo/proj"));
        store.set_session_workspace("sess-daily", None).unwrap();
        let back = store.list_sessions_with_workspace(10, 0).unwrap();
        assert_eq!(
            back.iter()
                .find(|r| r.id == "sess-daily")
                .unwrap()
                .workspace,
            ""
        );
    }

    /// 2026-12-25：`session.list` 分页（limit+offset）——壳按页取全量，旧实现只用
    /// limit 截断时进化内部会话会把用户历史会话挤出列表。
    #[test]
    fn list_sessions_with_workspace_pages_by_offset() {
        let (_dir, store) = testutil::open_store();
        for (id, updated) in [("sess-a", 3000), ("sess-b", 2000), ("sess-c", 1000)] {
            let mut s = testutil::sample_session(id);
            s.updated_at = updated;
            store.insert_session(&s).unwrap();
        }
        // 第一页：最近 2 条
        let p1 = store.list_sessions_with_workspace(2, 0).unwrap();
        assert_eq!(
            p1.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["sess-a", "sess-b"]
        );
        // 第二页：剩余 1 条（不足一页=到底）
        let p2 = store.list_sessions_with_workspace(2, 2).unwrap();
        assert_eq!(
            p2.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["sess-c"]
        );
        // 越界偏移：空
        assert!(store
            .list_sessions_with_workspace(2, 99)
            .unwrap()
            .is_empty());
    }
}
