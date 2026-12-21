//! 用户 Agent 定时任务（D35）：纯本地调度。
//!
//! 任务定义/调度/执行/历史全在 Tauri 壳（`{appData}/agent-runtime/`）：
//! - `schedules/.scheduler-lock` 单实例调度锁、`schedules/calendar-<year>.json`
//!   工作日日历缓存（服务端只读同步）——机器级，不随用户切换
//! - `u-{uid}/schedules/tasks.json` 任务定义（原子写）、`u-{uid}/schedules/runs.jsonl`
//!   运行历史（每任务保留最近 50 条）——用户级（D40 按用户分区）：登录时 Store 重绑到
//!   该用户目录，未登录不调度；错过的按既有补跑规则处理（一次性 24h 内补跑、周期记 missed）
//!
//! 到点用现有 `session.start` + `user.message`（source=external，D56 回合级无人值守）驱动本地 Runtime；
//! 权限审批仍走会话内门控弹窗（不超时，2026-11-25 拍板：审批不会发生过期；
//! 原 `approvalTimeoutSecs` 任务窗口已退役，旧 tasks.json 多余字段读时忽略）。

mod calendar;
mod cron;

pub use calendar::{CalendarCache, CalendarDay, CalendarStore};

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Datelike, Local, NaiveDateTime, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use crate::agent_bridge::{AgentHost, UserScope};

const RUNS_KEEP_PER_TASK: usize = 50;
const RUNS_KEEP_TOTAL: usize = 5000;
const ONCE_GRACE_MS: i64 = 24 * 3600 * 1000;
const MISS_LATE_MS: i64 = 60_000;
/// 心跳陈旧阈值：持有者进程死亡（崩溃/被杀，Drop 未跑）后，残留锁经心跳停格
/// 超时回收（兜 pid 复用/旧版锁无边角）。调度线程心跳每轮一次，间隔 = wait_ms
/// （≤60s）+ tick 时长（同步起会话最长 ~15s，REQ_TIMEOUT）——180s 留足余量；
/// 正常退出与 holder pid 已死场景走立即回收，不走本阈值
const LOCK_STALE_MS: i64 = 180_000;
/// 抢锁失败后的重试周期：持锁实例退出后，本实例自动接管调度的最长延迟
const LOCK_RETRY_MS: u64 = 60_000;
/// D40：登出/切换账号时在途 run 的收尾文案（代替「应用重启」口径）
const SWITCH_INTERRUPTED: &str = "用户已登出或切换账号，运行中断（可在历史里立即重跑）";

/// 当前进程 pid（锁持有者标识：holder pid 已死=残留锁，立即回收，不等心跳超时）。
/// pid≤0 视为死：kill 的 pid=0/-1 是「本进程组/全部进程」广播语义，不能当探测用。
/// Windows 无 kill(pid,0)：OpenProcess 成功且 GetExitCodeProcess 非 STILL_ACTIVE=死
#[cfg(not(target_os = "windows"))]
fn process_alive(pid: i32) -> bool {
    pid > 0 && unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(target_os = "windows")]
fn process_alive(pid: i32) -> bool {
    pid > 0 && unsafe {
        use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // OpenProcess 失败=进程不存在（或无权限——同用户进程不会发生）；拿到句柄后
        // GetExitCodeProcess 仍报 STILL_ACTIVE 才算活
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32) {
            Ok(h) => {
                let mut code: u32 = 0;
                let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
                CloseHandle(h);
                alive
            }
            Err(_) => false,
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4())
}

fn local_to_ms(dt: NaiveDateTime) -> Option<i64> {
    Local
        .from_local_datetime(&dt)
        .single()
        .or_else(|| Local.from_local_datetime(&dt).earliest())
        .map(|d| d.timestamp_millis())
}

fn ms_to_local(ms: i64) -> NaiveDateTime {
    Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|d| d.naive_local())
        .unwrap_or_else(|| Local.timestamp_millis_opt(0).unwrap().naive_local())
}

/// 原子写（tmp+rename，无 fsync）：定时任务清单与登录账号记忆等本地 JSON 共用
pub(crate) fn write_atomic(path: &Path, data: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("目录创建失败：{e}"))?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|s| s.to_str()).unwrap_or("json")
    ));
    fs::write(&tmp, data).map_err(|e| format!("写入失败：{e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("落盘失败：{e}"))
}

// ── 数据模型 ────────────────────────────────────────────────────────────────

/// 三种互斥调度类型
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ScheduleType {
    /// 5 字段 cron（分 时 日 月 周）
    Cron { expr: String },
    /// 一次性（epoch ms；执行后 completed）
    Once { at: i64 },
    /// 每个工作日 HH:mm（查本地日历缓存）
    Workday { time: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub workspace: String,
    pub schedule: ScheduleType,
    /// 任务会话模型：None=本地默认模型；Some=直达引用 p:<供应商ID>:<模型>。
    /// 2026-11-26 单档化：原档位字段退役——旧 tasks.json 里的档位键读入即被
    /// 忽略，存量任务一律回落本地默认模型（2026-12-06 前是公司默认档）
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_status")]
    pub status: String, // active | paused | completed | expired
    #[serde(default)]
    pub next_run_at: Option<i64>,
    #[serde(default)]
    pub last_run_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn default_mode() -> String {
    "ask".into()
}
fn default_status() -> String {
    "active".into()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub task_id: String,
    pub planned_at: i64,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub finished_at: Option<i64>,
    pub status: String, // running | success | failed | missed | expired | waiting_approval
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct TaskFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    tasks: Vec<Task>,
}

/// 新建/编辑入参（camelCase 与前端一致）
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInput {
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub workspace: String,
    pub schedule: ScheduleType,
    /// None=本地默认模型；Some=直达引用 p:<供应商ID>:<模型>（单档化后取代原档位入参）
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub mode: String,
}

// ── 存储 ────────────────────────────────────────────────────────────────────

pub struct Store {
    /// 机器级目录：调度锁 `.scheduler-lock`（单实例语义须跨用户）与公司日历缓存
    /// calendar-<year>.json（全员同一份）
    machine_dir: PathBuf,
    /// 当前用户的 schedules 目录（D40 按用户分区）：tasks.json/runs.jsonl 所在；
    /// 未登录 None——内存清单为空、不落盘
    user_dir: RwLock<Option<PathBuf>>,
    /// 当前绑定的用户 uid（D40 归属校验）：tick 快照带 owner，触发/写回前复核未变，
    /// 防「A 的到点任务落进 B 的运行时」
    owner: RwLock<Option<String>>,
    tasks: Mutex<Vec<Task>>,
    runs: Mutex<Vec<Run>>,
    wake: Mutex<Option<mpsc::Sender<()>>>,
    pub calendar: CalendarStore,
}

impl Store {
    /// 打开（机器级目录不存在则创建）。启动时未登录——任务/历史待用户登录后
    /// [`Self::rebind`] 载入；日历缓存立即可用
    pub fn open(dir: PathBuf) -> Result<Arc<Self>, String> {
        fs::create_dir_all(&dir).map_err(|e| format!("schedules 目录创建失败：{e}"))?;
        Ok(Arc::new(Self {
            calendar: CalendarStore::new(dir.clone()),
            machine_dir: dir,
            user_dir: RwLock::new(None),
            owner: RwLock::new(None),
            tasks: Mutex::new(Vec::new()),
            runs: Mutex::new(Vec::new()),
            wake: Mutex::new(None),
        }))
    }

    /// 调度锁目录（机器级：单实例语义跨用户——两个实例登同一用户也只许一个跑）
    pub fn lock_dir(&self) -> PathBuf {
        self.machine_dir.join(".scheduler-lock")
    }

    /// 当前绑定的用户 uid（未登录 None）
    pub fn owner(&self) -> Option<String> {
        self.owner.read().unwrap().clone()
    }

    /// 读用户目录的任务与运行历史（缺失/坏文件按空处理并保留原文件不动）
    fn load_from(user_dir: Option<&Path>) -> (Vec<Task>, Vec<Run>) {
        let Some(dir) = user_dir else {
            return (Vec::new(), Vec::new());
        };
        let tasks = match fs::read_to_string(dir.join("tasks.json")) {
            Ok(raw) => serde_json::from_str::<TaskFile>(&raw)
                .map(|f| f.tasks)
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let mut runs = Vec::new();
        if let Ok(raw) = fs::read_to_string(dir.join("runs.jsonl")) {
            for line in raw.lines() {
                if let Ok(r) = serde_json::from_str::<Run>(line) {
                    runs.push(r);
                }
            }
        }
        if runs.len() > RUNS_KEEP_TOTAL {
            runs = runs.split_off(runs.len() - RUNS_KEEP_TOTAL);
        }
        (tasks, runs)
    }

    /// 用户切换重绑（D40；lib.rs 经 AgentHost::on_user_switch 登记）：换到新用户的
    /// schedules 目录并重载其任务/历史。None=登出：内存清单清空、不落盘（上一个
    /// 用户的数据已在其目录内）
    pub fn rebind(&self, user_dir: Option<PathBuf>, owner: Option<String>) {
        let (tasks, runs) = Self::load_from(user_dir.as_deref());
        {
            // 持写锁原子换「目录+归属+清单」：与 persist 的读锁互斥——并发的 persist
            // 要么整段在换前（旧目录配旧清单），要么整段在换后（新目录配新清单），
            // 不会把旧用户的清单写进新用户的文件
            let mut dir = self.user_dir.write().unwrap();
            *self.owner.write().unwrap() = owner;
            *self.tasks.lock().unwrap() = tasks;
            *self.runs.lock().unwrap() = runs;
            *dir = user_dir;
        }
        self.notify();
    }

    fn persist_tasks(&self) -> Result<(), String> {
        // 读锁跨「取清单快照→写文件」全程（与 rebind 的写锁互斥，见 rebind 注释）
        let dir = self.user_dir.read().unwrap();
        let Some(dir) = dir.as_ref() else {
            return Ok(()); // 未登录：内存清单为空，无落盘目标
        };
        let file = TaskFile {
            version: 1,
            tasks: self.tasks.lock().unwrap().clone(),
        };
        let raw = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
        write_atomic(&dir.join("tasks.json"), &raw)
    }

    fn persist_runs(&self) -> Result<(), String> {
        let dir = self.user_dir.read().unwrap();
        let Some(dir) = dir.as_ref() else {
            return Ok(()); // 未登录：无落盘目标
        };
        let runs = self.runs.lock().unwrap();
        let mut out = String::new();
        for r in runs.iter() {
            if let Ok(line) = serde_json::to_string(r) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        write_atomic(&dir.join("runs.jsonl"), &out)
    }

    pub fn set_wake(&self, tx: mpsc::Sender<()>) {
        *self.wake.lock().unwrap() = Some(tx);
    }

    /// 任务变更唤醒调度线程（发送失败=线程未起，忽略）
    pub fn notify(&self) {
        if let Some(tx) = self.wake.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    pub fn tasks(&self) -> Vec<Task> {
        self.tasks.lock().unwrap().clone()
    }

    pub fn get_task(&self, id: &str) -> Option<Task> {
        self.tasks
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.id == id)
            .cloned()
    }

    pub fn runs_of(&self, task_id: &str, limit: usize) -> Vec<Run> {
        let all = self.runs.lock().unwrap();
        let mut v: Vec<Run> = all
            .iter()
            .filter(|r| r.task_id == task_id)
            .cloned()
            .collect();
        v.sort_by(|a, b| b.planned_at.cmp(&a.planned_at));
        v.truncate(limit);
        v
    }

    fn record_run(&self, run: Run) -> Result<(), String> {
        {
            let mut runs = self.runs.lock().unwrap();
            runs.push(run);
            if runs.len() > RUNS_KEEP_TOTAL {
                let cut = runs.len() - RUNS_KEEP_TOTAL;
                runs.drain(0..cut);
            }
        }
        self.persist_runs()
    }

    fn update_run<F: FnOnce(&mut Run)>(&self, id: &str, f: F) -> Option<Run> {
        let updated = {
            let mut runs = self.runs.lock().unwrap();
            let row = runs.iter_mut().find(|r| r.id == id)?;
            f(row);
            row.clone()
        };
        let _ = self.persist_runs();
        Some(updated)
    }

    fn get_run(&self, id: &str) -> Option<Run> {
        self.runs
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.id == id)
            .cloned()
    }

    fn replace_task(&self, task: Task) -> Result<(), String> {
        {
            let mut tasks = self.tasks.lock().unwrap();
            if let Some(slot) = tasks.iter_mut().find(|t| t.id == task.id) {
                *slot = task;
            }
        }
        self.persist_tasks()?;
        self.notify();
        Ok(())
    }

    fn wait_ms(&self) -> u64 {
        let now = now_ms();
        let next = self
            .tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.status == "active")
            .filter_map(|t| t.next_run_at)
            .min();
        match next {
            Some(ms) => (ms - now).clamp(1_000, 60_000) as u64,
            None => 60_000,
        }
    }

    /// 上次进程退出时遗留的进行中 run → failed（会话映射随进程丢失，无法再收尾）
    fn close_stale_runs(&self, reason: &str) {
        let mut touched = 0;
        {
            let mut runs = self.runs.lock().unwrap();
            for r in runs.iter_mut() {
                if matches!(r.status.as_str(), "running" | "waiting_approval") {
                    r.status = "failed".into();
                    r.finished_at = Some(now_ms());
                    r.error = Some(reason.into());
                    touched += 1;
                }
            }
        }
        if touched > 0 {
            let _ = self.persist_runs();
        }
    }
}

// ── 校验与下一次触发 ────────────────────────────────────────────────────────

fn validate_input(input: &TaskInput) -> Result<(String, Option<String>), String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("任务名称不能为空".into());
    }
    if input.prompt.trim().is_empty() {
        return Err("提示词不能为空".into());
    }
    if input.name.chars().count() > 60 {
        return Err("任务名称 ≤60 字".into());
    }
    let mode = if input.mode.is_empty() {
        "ask".to_string()
    } else {
        input.mode.clone()
    };
    if !matches!(mode.as_str(), "ask" | "auto-edit" | "full-auto") {
        return Err("执行模式非法（ask/auto-edit/full-auto）".into());
    }
    // 模型（2026-11-26 单档化：档位入参退役）：空=本地默认模型；非空=直达引用。
    // 这里只拦格式——供应商此后被删时由运行时在回合开始自愈回落默认模型
    // （2026-12-06 模型直连，不再有网关校验归属）
    let model = match input.model.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(m) => {
            let parts: Vec<&str> = m.splitn(3, ':').collect();
            if parts.len() != 3 || parts[0] != "p" || parts[1].is_empty() || parts[2].is_empty() {
                return Err("模型引用格式非法（p:<供应商ID>:<模型>；留空=默认模型）".into());
            }
            Some(m.to_string())
        }
    };
    match &input.schedule {
        ScheduleType::Cron { expr } => {
            cron::parse(expr)?;
        }
        ScheduleType::Once { at } => {
            if *at <= 0 {
                return Err("一次性时间非法".into());
            }
        }
        ScheduleType::Workday { time } => {
            parse_hhmm(time)?;
        }
    }
    Ok((mode, model))
}

fn parse_hhmm(s: &str) -> Result<NaiveTime, String> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").map_err(|_| "时间格式非法（HH:mm）".to_string())
}

fn compute_next(task: &Task, store: &Store, after_ms: i64) -> Option<i64> {
    match &task.schedule {
        ScheduleType::Once { at } => {
            if *at > after_ms {
                Some(*at)
            } else {
                None
            }
        }
        ScheduleType::Cron { expr } => {
            let c = cron::parse(expr).ok()?;
            let dt = ms_to_local(after_ms);
            let next = c.next_after(dt)?;
            local_to_ms(next)
        }
        ScheduleType::Workday { time } => {
            let t = parse_hhmm(time).ok()?;
            let mut date = ms_to_local(after_ms).date();
            for _ in 0..400 {
                if store.calendar.is_workday(date) {
                    let cand = date.and_time(t);
                    if let Some(ms) = local_to_ms(cand) {
                        if ms > after_ms {
                            return Some(ms);
                        }
                    }
                }
                date = date.succ_opt()?;
            }
            None
        }
    }
}

// ── 运行时（命令 + 引擎 + 事件旁路） ─────────────────────────────────────────

pub struct Runtime {
    store: Arc<Store>,
    sessions: Mutex<HashMap<String, String>>, // session_id → run_id
    app: AppHandle,
    engine_running: AtomicBool,
}

impl Runtime {
    /// 任务列表委托（B3：/mcp/local schedule_list 消费）
    pub fn list_tasks(&self) -> Vec<Task> {
        self.store.tasks()
    }

    pub fn new(app: AppHandle, store: Arc<Store>) -> Arc<Self> {
        Arc::new(Self {
            store,
            sessions: Mutex::new(HashMap::new()),
            app,
            engine_running: AtomicBool::new(false),
        })
    }

    pub fn set_engine_running(&self, on: bool) {
        self.engine_running.store(on, Ordering::SeqCst);
    }

    /// 有未收口的 run（D40 增量：搬移工作空间守卫——运行中任务不许搬库，
    /// 否则进行中状态映射随目录搬移断链）
    pub fn has_active_runs(&self) -> bool {
        !self.sessions.lock().unwrap().is_empty()
    }

    /// 用户切换跟随（D40；lib.rs 经 host.on_user_switch 登记）：清 session→run 映射
    /// （在途 run 属上一个用户的 RT，已随切换停掉）→ Store 重绑到新用户目录 →
    /// 有新用户则收尾其遗留 running/waiting_approval 并做补跑扫描（错过的按既有规则：
    /// 一次性 24h 内补跑、周期任务记 missed）
    pub fn on_user_switch(&self, scope: &UserScope) {
        self.sessions.lock().unwrap().clear();
        let dir = scope.data_dir.clone().map(|d| d.join("schedules"));
        let owner = (!scope.uid.is_empty()).then(|| scope.uid.clone());
        self.store.rebind(dir, owner);
        if !scope.uid.is_empty() {
            self.store.close_stale_runs(SWITCH_INTERRUPTED);
            self.startup_scan();
        }
    }

    /// 归属复核（D40）：owner 仍是当前绑定用户才允许触发/写回
    fn still_owned(&self, owner: &str) -> bool {
        self.store.owner().as_deref() == Some(owner)
    }

    fn emit(&self, kind: &str, payload: Value) {
        let mut body = payload;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("kind".into(), Value::String(kind.into()));
        }
        let _ = self.app.emit("schedule://event", body);
    }

    // ── 任务 CRUD ──

    pub fn create(&self, input: TaskInput) -> Result<Task, String> {
        let (mode, model) = validate_input(&input)?;
        let now = now_ms();
        let mut task = Task {
            id: new_id("sct"),
            name: input.name.trim().to_string(),
            prompt: input.prompt.trim().to_string(),
            workspace: input.workspace.trim().to_string(),
            schedule: input.schedule,
            model,
            mode,
            status: "active".into(),
            next_run_at: None,
            last_run_at: None,
            created_at: now,
            updated_at: now,
        };
        task.next_run_at = compute_next(&task, &self.store, now);
        self.store.tasks.lock().unwrap().push(task.clone());
        self.store.persist_tasks()?;
        self.store.notify();
        self.emit("task_changed", json!({ "task": task }));
        Ok(task)
    }

    pub fn update(&self, id: &str, input: TaskInput) -> Result<Task, String> {
        let (mode, model) = validate_input(&input)?;
        let mut task = self
            .store
            .get_task(id)
            .ok_or_else(|| "任务不存在".to_string())?;
        task.name = input.name.trim().to_string();
        task.prompt = input.prompt.trim().to_string();
        task.workspace = input.workspace.trim().to_string();
        task.schedule = input.schedule;
        task.model = model;
        task.mode = mode;
        task.updated_at = now_ms();
        // 编辑后按当前时间重排下次触发
        task.next_run_at = compute_next(&task, &self.store, now_ms());
        self.store.replace_task(task.clone())?;
        self.emit("task_changed", json!({ "task": task }));
        Ok(task)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        {
            let mut tasks = self.store.tasks.lock().unwrap();
            let before = tasks.len();
            tasks.retain(|t| t.id != id);
            if tasks.len() == before {
                return Err("任务不存在".into());
            }
        }
        self.store.persist_tasks()?;
        self.store.notify();
        self.emit("task_changed", json!({ "deletedId": id }));
        Ok(())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<Task, String> {
        let mut task = self
            .store
            .get_task(id)
            .ok_or_else(|| "任务不存在".to_string())?;
        if enabled {
            task.status = "active".into();
            task.next_run_at = compute_next(&task, &self.store, now_ms());
        } else {
            task.status = "paused".into();
            task.next_run_at = None;
        }
        task.updated_at = now_ms();
        self.store.replace_task(task.clone())?;
        self.emit("task_changed", json!({ "task": task }));
        Ok(task)
    }

    // ── 启动补跑扫描（应用关闭/睡眠错过） ──

    pub fn startup_scan(&self) {
        // 上次进程遗留的 running/waiting_approval → failed（映射已丢）
        self.store
            .close_stale_runs("应用重启，运行中断（可在历史里立即重跑）");
        let now = now_ms();
        let tasks = self.store.tasks();
        for mut t in tasks {
            if t.status != "active" {
                continue;
            }
            match t.schedule.clone() {
                ScheduleType::Once { at } => {
                    if at <= now {
                        if now - at <= ONCE_GRACE_MS {
                            t.next_run_at = Some(at); // 交给 tick 立即补跑
                        } else {
                            t.status = "expired".into();
                            t.next_run_at = None;
                            let _ = self.store.record_run(Run {
                                id: new_id("scr"),
                                task_id: t.id.clone(),
                                planned_at: at,
                                started_at: None,
                                finished_at: Some(now),
                                status: "expired".into(),
                                session_id: None,
                                error: Some("超过 24h 宽限，未补跑".into()),
                                summary: None,
                            });
                        }
                    }
                }
                _ => match t.next_run_at {
                    None => t.next_run_at = compute_next(&t, &self.store, now),
                    Some(next) if next < now - MISS_LATE_MS => {
                        let _ = self.store.record_run(Run {
                            id: new_id("scr"),
                            task_id: t.id.clone(),
                            planned_at: next,
                            started_at: None,
                            finished_at: Some(now),
                            status: "missed".into(),
                            session_id: None,
                            error: Some("应用未运行或用户未登录，已跳过本次".into()),
                            summary: None,
                        });
                        t.next_run_at = compute_next(&t, &self.store, now);
                    }
                    _ => {}
                },
            }
            let _ = self.store.replace_task(t);
        }
    }

    // ── 引擎 tick ──

    pub fn tick(&self, host: &AgentHost) {
        let now = now_ms();
        // D40：快照带归属——遍历期间用户被切换（登出/换账号）即整批作废；未登录不调度
        let Some(owner) = self.store.owner() else {
            return;
        };
        let tasks = self.store.tasks();
        for task in tasks {
            if !self.still_owned(&owner) {
                break;
            }
            if task.status != "active" {
                continue;
            }
            let Some(planned) = task.next_run_at else {
                continue;
            };
            if planned > now {
                continue;
            }
            let late = now - planned;
            // workday 防御：日历在 next_run_at 计算后被改（管理端同步新节假日）——到点再查一次
            if matches!(task.schedule, ScheduleType::Workday { .. })
                && !self.store.calendar.is_workday(ms_to_local(planned).date())
            {
                let _ = self.store.record_run(Run {
                    id: new_id("scr"),
                    task_id: task.id.clone(),
                    planned_at: planned,
                    started_at: None,
                    finished_at: Some(now),
                    status: "missed".into(),
                    session_id: None,
                    error: Some("该日已调整为非工作日，跳过".into()),
                    summary: None,
                });
                let mut t = task.clone();
                t.next_run_at = compute_next(&t, &self.store, now);
                t.updated_at = now;
                let _ = self.store.replace_task(t);
                continue;
            }
            match &task.schedule {
                ScheduleType::Once { at } => {
                    if now - at > ONCE_GRACE_MS {
                        let mut t = task.clone();
                        t.status = "expired".into();
                        t.next_run_at = None;
                        t.updated_at = now;
                        let _ = self.store.replace_task(t);
                        let _ = self.store.record_run(Run {
                            id: new_id("scr"),
                            task_id: task.id.clone(),
                            planned_at: *at,
                            started_at: None,
                            finished_at: Some(now),
                            status: "expired".into(),
                            session_id: None,
                            error: Some("超过 24h 宽限，未补跑".into()),
                            summary: None,
                        });
                        continue;
                    }
                    self.fire(host, &task, planned, &owner);
                }
                _ => {
                    if late > MISS_LATE_MS {
                        // 应用睡眠/卡顿错过：记 missed 并推进
                        let _ = self.store.record_run(Run {
                            id: new_id("scr"),
                            task_id: task.id.clone(),
                            planned_at: planned,
                            started_at: None,
                            finished_at: Some(now),
                            status: "missed".into(),
                            session_id: None,
                            error: Some("错过触发窗口，已跳过本次".into()),
                            summary: None,
                        });
                        let mut t = task.clone();
                        t.next_run_at = compute_next(&t, &self.store, now);
                        t.updated_at = now;
                        let _ = self.store.replace_task(t);
                        continue;
                    }
                    self.fire(host, &task, planned, &owner);
                }
            }
        }
    }

    /// 手动立即执行（调试/补跑；不改调度状态）
    pub fn run_now(&self, host: &AgentHost, id: &str) -> Result<Run, String> {
        let task = self
            .store
            .get_task(id)
            .ok_or_else(|| "任务不存在".to_string())?;
        let owner = self
            .store
            .owner()
            .ok_or_else(|| "未登录：登录后才能运行定时任务".to_string())?;
        self.start_run(host, &task, now_ms(), &owner)
    }

    fn fire(&self, host: &AgentHost, task: &Task, planned_at: i64, owner: &str) {
        if !self.still_owned(owner) {
            return; // D40：到点与触发之间用户被切换，作废
        }
        // start_run 内部已落 run 记录并 emit（先落库再发消息，避免 RT 事件早到丢状态）
        let _ = self.start_run(host, task, planned_at, owner);

        // 推进调度状态（起会话期间用户被切换则不写回——清单已是另一份）
        if !self.still_owned(owner) {
            return;
        }
        let mut t = task.clone();
        t.last_run_at = Some(now_ms());
        t.updated_at = now_ms();
        match &task.schedule {
            ScheduleType::Once { .. } => {
                t.status = "completed".into();
                t.next_run_at = None;
            }
            _ => t.next_run_at = compute_next(&t, &self.store, now_ms()),
        }
        let _ = self.store.replace_task(t);
    }

    /// 起会话并落 run（running 先落库，再发 user.message；失败也留 failed 记录）。
    /// owner=触发时绑定的用户（D40 归属复核）：快照到触发之间被切换即作废，
    /// 且不往另一用户的清单里记任何 run
    fn start_run(
        &self,
        host: &AgentHost,
        task: &Task,
        planned_at: i64,
        owner: &str,
    ) -> Result<Run, String> {
        if !self.still_owned(owner) {
            return Err("用户已切换，本次触发取消".into());
        }
        let title = format!("[定时] {}", task.name);
        // 值守按回合（D56）：首条 user.message 带 source=external 即无人值守，创建时不设
        let sid = match host.start_session(
            &task.workspace,
            &task.mode,
            task.model.as_deref(),
            Some(&title),
            // 定时任务无 IM 来源；workspace 判定场景（空=任务段，非空=项目段）
            None,
            None,
            None,
        ) {
            Ok(sid) => sid,
            Err(e) => {
                if !self.still_owned(owner) {
                    return Err(e); // 归属已变：不往另一用户的清单里记失败
                }
                let run = Run {
                    id: new_id("scr"),
                    task_id: task.id.clone(),
                    planned_at,
                    started_at: Some(now_ms()),
                    finished_at: Some(now_ms()),
                    status: "failed".into(),
                    session_id: None,
                    error: Some(e.clone()),
                    summary: None,
                };
                let _ = self.store.record_run(run.clone());
                self.emit("run_finished", json!({ "run": run }));
                return Err(e);
            }
        };
        if !self.still_owned(owner) {
            // 会话刚起就遇切换：其 RT 已随之停掉，不登记（另一用户清单不该出现这条 run）
            return Err("用户已切换，本次触发取消".into());
        }
        let run = Run {
            id: new_id("scr"),
            task_id: task.id.clone(),
            planned_at,
            started_at: Some(now_ms()),
            finished_at: None,
            status: "running".into(),
            session_id: Some(sid.clone()),
            error: None,
            summary: None,
        };
        self.sessions
            .lock()
            .unwrap()
            .insert(sid.clone(), run.id.clone());
        // 先落库：RT 可能在 user.message 回执前就发 session.state
        let _ = self.store.record_run(run.clone());
        self.emit("run_started", json!({ "run": run }));

        let text = format!("【定时任务·无人值守】{}\n\n{}", task.name, task.prompt);
        // D56：值守按回合——source=external 让本回合无人值守（需审批即拒、ask_user 不可用）；
        // session.start 的 unattended 已退役（RT 忽略）
        let rep = match host.request(
            "user.message",
            json!({ "sessionId": sid, "text": text, "attachments": [], "thinking": Value::Null,
                    "source": "external" }),
        ) {
            Ok(rep) => rep,
            Err(e) => {
                self.sessions.lock().unwrap().remove(&sid);
                let _ = host.fire(
                    "session.end",
                    json!({ "sessionId": sid, "reason": "normal" }),
                );
                self.finish_run(&run.id, "failed", Some(e.clone()));
                return Err(e);
            }
        };
        if rep["type"] == "error" {
            let msg = format!(
                "消息被拒：{}",
                rep["message"].as_str().unwrap_or("runtime error")
            );
            self.sessions.lock().unwrap().remove(&sid);
            let _ = host.fire(
                "session.end",
                json!({ "sessionId": sid, "reason": "normal" }),
            );
            self.finish_run(&run.id, "failed", Some(msg.clone()));
            return Err(msg);
        }
        Ok(run)
    }

    // ── Runtime 事件旁路（会话状态 → run 状态） ──

    /// 定时会话的审批请求注入真实等待窗口（前端据此设倒计时，避免 120s 误判超时）
    pub fn patch_event(&self, payload: &mut Value) {
        if payload["type"].as_str() != Some("permission.request") {
            return;
        }
        let sid = payload["session_id"].as_str().unwrap_or("");
        if sid.is_empty() {
            return;
        }
        if self.sessions.lock().unwrap().get(sid).is_none() {
            return;
        }
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("unattended".into(), json!(true));
        }
    }

    pub fn dispatch(&self, payload: &Value) {
        let ty = payload["type"].as_str().unwrap_or("");
        if ty != "session.state" && ty != "session.ended" {
            return;
        }
        let sid = payload["session_id"].as_str().unwrap_or("");
        if sid.is_empty() {
            return;
        }
        let run_id = {
            let map = self.sessions.lock().unwrap();
            match map.get(sid) {
                Some(v) => v.clone(),
                None => return,
            }
        };
        let state = payload["state"].as_str().unwrap_or("");
        match ty {
            "session.state" => match state {
                "running" => {
                    self.mark_run(&run_id, "running", None);
                }
                "waiting_permission" => {
                    self.mark_run(&run_id, "waiting_approval", None);
                }
                "idle" => {
                    self.finish_run(&run_id, "success", None);
                }
                "error" => {
                    let reason = payload["reason"].as_str().unwrap_or("会话错误");
                    self.finish_run(&run_id, "failed", Some(reason.into()));
                }
                "ended" => {
                    self.finish_run(&run_id, "failed", Some("会话已结束".into()));
                }
                _ => {}
            },
            "session.ended" => {
                let summary = payload["summary"].as_str().unwrap_or("会话已结束");
                self.finish_run(&run_id, "failed", Some(summary.into()));
            }
            _ => {}
        }
    }

    fn mark_run(&self, run_id: &str, status: &str, error: Option<String>) {
        if let Some(run) = self.store.update_run(run_id, |r| {
            // 等审批后回到 running 属正常；success/failed 为终态不覆盖
            if matches!(r.status.as_str(), "running" | "waiting_approval") {
                r.status = status.to_string();
                if error.is_some() {
                    r.error = error;
                }
            }
        }) {
            self.emit("run_changed", json!({ "run": run }));
        }
    }

    fn finish_run(&self, run_id: &str, status: &str, error: Option<String>) {
        let mut finished = false;
        let run = self.store.update_run(run_id, |r| {
            if matches!(r.status.as_str(), "running" | "waiting_approval") {
                r.status = status.to_string();
                r.finished_at = Some(now_ms());
                if error.is_some() {
                    r.error = error;
                }
                finished = true;
            }
        });
        if finished {
            self.sessions.lock().unwrap().retain(|_, rid| rid != run_id);
            if let Some(run) = run {
                self.emit("run_finished", json!({ "run": run }));
            }
        }
    }

    pub fn cancel_run(&self, host: &AgentHost, run_id: &str) -> Result<(), String> {
        let run = self
            .store
            .get_run(run_id)
            .ok_or_else(|| "运行不存在".to_string())?;
        if let Some(sid) = &run.session_id {
            // session.interrupt 是事件回执（session.interrupted），不走 REQ→RES 等待
            let _ = host.fire("session.interrupt", json!({ "sessionId": sid }));
        }
        self.finish_run(run_id, "failed", Some("用户取消".into()));
        Ok(())
    }

    // ── 查询 ──

    pub fn list(&self) -> Value {
        json!({
            "tasks": self.store.tasks(),
            "engineRunning": self.engine_running.load(Ordering::SeqCst),
            "calendar": self.store.calendar.status(),
            "calendarYears": {
                "current": self.store.calendar.has_year(ms_to_local(now_ms()).date().year()),
            }
        })
    }

    /// 日历保存后重算 workday 任务的 next_run_at（保证“下次执行”展示准确）
    pub fn after_calendar_saved(&self) {
        let now = now_ms();
        for mut t in self.store.tasks() {
            if t.status != "active" || !matches!(t.schedule, ScheduleType::Workday { .. }) {
                continue;
            }
            t.next_run_at = compute_next(&t, &self.store, now);
            t.updated_at = now;
            let _ = self.store.replace_task(t);
        }
    }

    pub fn runs(&self, task_id: &str) -> Value {
        json!({ "runs": self.store.runs_of(task_id, RUNS_KEEP_PER_TASK) })
    }
}

// ── 单实例锁（原子目录 + holder pid + 心跳；无第三方依赖） ───────────────────

struct LockGuard {
    dir: PathBuf,
}

impl LockGuard {
    /// 抢锁。目录已存在时：holder pid 可读且进程已死 → 立即回收（覆盖崩溃/强杀，
    /// Drop 未跑、心跳停格但不用等满超时）；否则按心跳陈旧（LOCK_STALE_MS）兜底，
    /// 兜 pid 复用/旧版锁/半写 holder 等边角。都不命中 → 真有活实例，抢锁失败
    fn acquire(dir: PathBuf) -> Option<Self> {
        for _ in 0..2 {
            match fs::create_dir(&dir) {
                Ok(_) => {
                    let guard = Self { dir };
                    // holder pid + 首次心跳一并落盘（同代产物；旧版锁无 holder，走心跳兜底）
                    let _ = fs::write(guard.dir.join("holder"), std::process::id().to_string());
                    guard.heartbeat();
                    return Some(guard);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Self::holder_dead(&dir) {
                        let _ = fs::remove_dir_all(&dir);
                        continue;
                    }
                    let hb = dir.join("heartbeat");
                    let stale = fs::read_to_string(&hb)
                        .ok()
                        .and_then(|s| s.trim().parse::<i64>().ok())
                        .map(|ts| now_ms() - ts > LOCK_STALE_MS)
                        .unwrap_or(true); // 读不到心跳视为陈旧
                    if stale {
                        let _ = fs::remove_dir_all(&dir);
                        continue;
                    }
                    return None;
                }
                Err(_) => return None,
            }
        }
        None
    }

    /// 锁目录持有者是否活着（holder pid 可读且进程存活）。读不到 holder（旧版锁/
    /// 半写状态）返回 false，交由调用方按心跳陈旧兜底，避免误删活实例的锁
    fn holder_dead(dir: &Path) -> bool {
        fs::read_to_string(dir.join("holder"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .map(|pid| !process_alive(pid))
            .unwrap_or(false)
    }

    fn heartbeat(&self) {
        let _ = fs::write(self.dir.join("heartbeat"), now_ms().to_string());
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

// ── 引擎启动 ────────────────────────────────────────────────────────────────

/// 启动调度线程；抢不到单实例锁不放弃——起后台线程每 LOCK_RETRY_MS 重试，
/// 持锁实例退出后本实例自动接管（此前只试一次，横幅常驻且任务停摆须重启）。
/// 返回 false=当前未持锁（重试中），前端显示「等待接管」横幅
pub fn start(rt: Arc<Runtime>, host: Arc<AgentHost>) -> bool {
    let dir = rt.store.lock_dir();
    let Some(lock) = LockGuard::acquire(dir) else {
        rt.set_engine_running(false);
        let retry_rt = rt.clone();
        let retry_host = host.clone();
        let spawned = std::thread::Builder::new()
            .name("bbc-schedule-lock".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(LOCK_RETRY_MS));
                if let Some(lock) = LockGuard::acquire(retry_rt.store.lock_dir()) {
                    crate::hlog!("[bbc-schedule] 持锁实例已退出，本实例接管调度");
                    // 推事件让前端重探：横幅（engineRunning=false）随即消失
                    retry_rt.emit("engine_state", json!({ "engineRunning": true }));
                    run_engine(retry_rt, retry_host, lock);
                    return; // 引擎线程结束=应用退出
                }
            });
        if spawned.is_err() {
            crate::hlog!("[bbc-schedule] 锁重试线程启动失败，本实例不跑定时任务");
        }
        return false;
    };
    run_engine(rt, host, lock);
    true
}

/// 持锁后跑引擎线程：补跑扫描 + tick 循环（每轮开头写心跳）。持锁句柄在线程内，
/// 线程结束（应用退出）锁目录随 Drop 清理；强杀/崩溃残留由 holder pid 或心跳
/// 超时兜底回收（见 acquire）
fn run_engine(rt: Arc<Runtime>, host: Arc<AgentHost>, lock: LockGuard) {
    let (tx, rx) = mpsc::channel::<()>();
    rt.store.set_wake(tx);
    rt.set_engine_running(true);
    let engine_rt = rt.clone();
    let spawned = std::thread::Builder::new()
        .name("bbc-schedule".into())
        .spawn(move || {
            let _lock = lock;
            engine_rt.startup_scan();
            loop {
                _lock.heartbeat();
                engine_rt.tick(&host);
                let wait = engine_rt.store.wait_ms();
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    if spawned.is_err() {
        crate::hlog!("[bbc-schedule] 调度线程启动失败: {}", spawned.unwrap_err());
        rt.set_engine_running(false);
    }
}

// ── 日历同步（服务端只读；内网无外网也只用本地缓存） ────────────────────────

/// 同步指定年份（缺省今年）。失败返回错误文案，不影响已有缓存。
pub fn sync_calendar(host: &AgentHost, year: Option<i32>) -> Result<CalendarCache, String> {
    let y = year.unwrap_or_else(|| ms_to_local(now_ms()).date().year());
    let token = host
        .access_token()
        .ok_or_else(|| "未登录（缺少访问令牌）".to_string())?;
    let url = format!(
        "{}/api/v1/workday-calendar?year={}",
        host.gateway().trim_end_matches('/'),
        y
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let resp: Value = client
        .get(&url)
        .bearer_auth(token)
        .send()
        .map_err(|e| format!("日历同步失败（网络）：{e}"))?
        .json()
        .map_err(|e| format!("日历响应解析失败：{e}"))?;
    if resp["code"].as_i64() != Some(0) {
        return Err(format!(
            "日历同步被拒 (code={} message={})",
            resp["code"], resp["message"]
        ));
    }
    let days: Vec<CalendarDay> = serde_json::from_value(resp["data"]["days"].clone())
        .map_err(|e| format!("日历数据格式不符：{e}"))?;
    let cache = CalendarCache {
        year: y,
        fetched_at: now_ms(),
        days,
    };
    Ok(cache)
}

pub fn save_calendar(store: &Store, cache: CalendarCache) -> Result<(), String> {
    store.calendar.save(cache)
}

// ── Tauri 命令 ──────────────────────────────────────────────────────────────

#[tauri::command(async)]
pub fn schedule_list(rt: State<'_, Arc<Runtime>>) -> Result<Value, String> {
    Ok(rt.list())
}

#[tauri::command(async)]
pub fn schedule_runs(rt: State<'_, Arc<Runtime>>, task_id: String) -> Result<Value, String> {
    Ok(rt.runs(&task_id))
}

#[tauri::command(async)]
pub fn schedule_create(rt: State<'_, Arc<Runtime>>, input: TaskInput) -> Result<Value, String> {
    let task = rt.create(input)?;
    Ok(json!({ "task": task }))
}

#[tauri::command(async)]
pub fn schedule_update(
    rt: State<'_, Arc<Runtime>>,
    id: String,
    input: TaskInput,
) -> Result<Value, String> {
    let task = rt.update(&id, input)?;
    Ok(json!({ "task": task }))
}

#[tauri::command(async)]
pub fn schedule_delete(rt: State<'_, Arc<Runtime>>, id: String) -> Result<Value, String> {
    rt.delete(&id)?;
    Ok(json!({ "ok": true }))
}

#[tauri::command(async)]
pub fn schedule_set_enabled(
    rt: State<'_, Arc<Runtime>>,
    id: String,
    enabled: bool,
) -> Result<Value, String> {
    let task = rt.set_enabled(&id, enabled)?;
    Ok(json!({ "task": task }))
}

#[tauri::command(async)]
pub fn schedule_run_now(
    rt: State<'_, Arc<Runtime>>,
    host: State<'_, Arc<AgentHost>>,
    id: String,
) -> Result<Value, String> {
    let run = rt.run_now(&host, &id)?;
    Ok(json!({ "run": run }))
}

#[tauri::command(async)]
pub fn schedule_cancel_run(
    rt: State<'_, Arc<Runtime>>,
    host: State<'_, Arc<AgentHost>>,
    run_id: String,
) -> Result<Value, String> {
    rt.cancel_run(&host, &run_id)?;
    Ok(json!({ "ok": true }))
}

#[tauri::command(async)]
pub fn schedule_sync_calendar(
    rt: State<'_, Arc<Runtime>>,
    host: State<'_, Arc<AgentHost>>,
    year: Option<i32>,
) -> Result<Value, String> {
    let cache = sync_calendar(&host, year)?;
    let year = cache.year;
    let fetched_at = cache.fetched_at;
    save_calendar(&rt.store, cache)?;
    rt.after_calendar_saved();
    Ok(json!({ "year": year, "fetchedAt": fetched_at }))
}

#[tauri::command(async)]
pub fn schedule_calendar_status(rt: State<'_, Arc<Runtime>>) -> Result<Value, String> {
    Ok(json!({ "years": rt.store.calendar.status() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, Timelike};

    fn tmp_store() -> (Arc<Store>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("bbc-sched-test-{}", uuid::Uuid::new_v4()));
        (Store::open(dir.clone()).unwrap(), dir)
    }

    fn task_with(s: ScheduleType) -> Task {
        Task {
            id: "sct-test".into(),
            name: "t".into(),
            prompt: "p".into(),
            workspace: String::new(),
            schedule: s,
            model: None,
            mode: "ask".into(),
            status: "active".into(),
            next_run_at: None,
            last_run_at: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn workday_next_skips_weekend_without_calendar() {
        let (store, dir) = tmp_store();
        let task = task_with(ScheduleType::Workday {
            time: "09:00".into(),
        });
        // 2026-11-20 周五 10:00 → 下周一 09:00（无日历缓存 → 默认规则）
        let base = local_to_ms(
            NaiveDate::from_ymd_opt(2026, 11, 20)
                .unwrap()
                .and_hms_opt(10, 0, 0)
                .unwrap(),
        )
        .unwrap();
        let next = compute_next(&task, &store, base).unwrap();
        assert_eq!(
            ms_to_local(next),
            NaiveDate::from_ymd_opt(2026, 11, 23)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn workday_uses_calendar_cache() {
        let (store, dir) = tmp_store();
        // 2026-11-23（周一）标为节假日 → 下一个工作日 11-24
        store
            .calendar
            .save(CalendarCache {
                year: 2026,
                fetched_at: 0,
                days: vec![CalendarDay {
                    date: "2026-11-23".into(),
                    day_type: "holiday".into(),
                    name: "测试假".into(),
                }],
            })
            .unwrap();
        let task = task_with(ScheduleType::Workday {
            time: "09:00".into(),
        });
        let base = local_to_ms(
            NaiveDate::from_ymd_opt(2026, 11, 20)
                .unwrap()
                .and_hms_opt(10, 0, 0)
                .unwrap(),
        )
        .unwrap();
        let next = compute_next(&task, &store, base).unwrap();
        assert_eq!(
            ms_to_local(next),
            NaiveDate::from_ymd_opt(2026, 11, 24)
                .unwrap()
                .and_hms_opt(9, 0, 0)
                .unwrap()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cron_next_local() {
        let (store, dir) = tmp_store();
        let task = task_with(ScheduleType::Cron {
            expr: "0 9 * * *".into(),
        });
        let base = local_to_ms(
            NaiveDate::from_ymd_opt(2026, 11, 19)
                .unwrap()
                .and_hms_opt(8, 30, 0)
                .unwrap(),
        )
        .unwrap();
        let next = ms_to_local(compute_next(&task, &store, base).unwrap());
        assert_eq!(next.hour(), 9);
        assert_eq!(next.minute(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    // ── D40：用户切换重绑（任务/历史按用户分区，锁与日历留机器级）──

    #[test]
    fn rebind_loads_per_user_and_logout_clears() {
        let (store, dir) = tmp_store();
        // 未登录：无归属、无落盘目标——写任务也不落盘
        assert!(store.owner().is_none());
        let orphan = task_with(ScheduleType::Cron {
            expr: "0 9 * * *".into(),
        });
        store.tasks.lock().unwrap().push(orphan);
        store.persist_tasks().unwrap();
        assert!(!dir.join("tasks.json").exists(), "未登录不得落盘");

        // 登录 7：任务落 u-7/schedules，机器级目录不得出现用户任务
        let u7 = dir.join("u-7/schedules");
        store.rebind(Some(u7.clone()), Some("7".into()));
        assert_eq!(store.owner().as_deref(), Some("7"));
        assert!(
            store.tasks().is_empty(),
            "未登录期间的内存清单不得带给已登录用户"
        );
        let mut task = task_with(ScheduleType::Cron {
            expr: "0 9 * * *".into(),
        });
        task.id = "sct-a".into();
        store.tasks.lock().unwrap().push(task);
        store.persist_tasks().unwrap();
        assert!(u7.join("tasks.json").exists());
        assert!(!dir.join("tasks.json").exists(), "机器级目录不得落用户任务");

        // 换用户 8：载入另一份清单（空），7 的文件原样
        store.rebind(Some(dir.join("u-8/schedules")), Some("8".into()));
        assert_eq!(store.owner().as_deref(), Some("8"));
        assert!(store.tasks().is_empty());

        // 登出：清单清空、不落盘
        store.rebind(None, None);
        assert!(store.owner().is_none());
        assert!(store.tasks().is_empty());

        // 回到 7：其任务原样回来
        store.rebind(Some(u7.clone()), Some("7".into()));
        assert_eq!(store.tasks().len(), 1);
        assert_eq!(store.tasks()[0].id, "sct-a");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stale_runs_closed_after_rebind() {
        // 上次登出时在途的 run（已随 RT 停掉）→ 重绑回该用户时收尾为 failed
        let (store, dir) = tmp_store();
        let user = dir.join("u-7/schedules");
        fs::create_dir_all(&user).unwrap();
        let running = r#"{"id":"scr-1","taskId":"sct-a","plannedAt":0,"status":"running","sessionId":"sess_x"}"#;
        fs::write(user.join("runs.jsonl"), format!("{running}\n")).unwrap();
        store.rebind(Some(user.clone()), Some("7".into()));
        store.close_stale_runs(SWITCH_INTERRUPTED);
        let runs = store.runs_of("sct-a", 10);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "failed");
        assert!(runs[0].error.as_deref().unwrap().contains("切换"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn once_in_past_has_no_next() {
        let (store, dir) = tmp_store();
        let task = task_with(ScheduleType::Once { at: 1 });
        assert!(compute_next(&task, &store, 1000).is_none());
        let _ = fs::remove_dir_all(dir);
    }

    /// 模型入参（2026-11-26 单档化：档位入参退役）：空=本地默认模型；非空必须是
    /// 直达引用 p:<供应商ID>:<模型>（只拦格式——供应商此后被删时由运行时在回合
    /// 开始自愈回落默认模型，2026-12-06 模型直连后不再有网关校验归属）；
    /// 旧 tasks.json 的档位键读入即被忽略——存量任务回落本地默认模型
    #[test]
    fn model_input_and_legacy_policy_key() {
        let input = |model: &str| TaskInput {
            name: "t".into(),
            prompt: "p".into(),
            workspace: String::new(),
            schedule: ScheduleType::Cron {
                expr: "0 9 * * *".into(),
            },
            model: (!model.is_empty()).then(|| model.to_string()),
            mode: "ask".into(),
        };
        assert_eq!(validate_input(&input("")).unwrap().1, None);
        assert_eq!(
            validate_input(&input(" p:7:glm-4.7 "))
                .unwrap()
                .1
                .as_deref(),
            Some("p:7:glm-4.7")
        );
        for bad in ["glm-4.7", "bbc-default", "p:7", "p::glm", "x:7:glm"] {
            let err = validate_input(&input(bad)).unwrap_err();
            assert!(err.contains("模型引用格式非法"), "{bad}: {err}");
        }

        let legacy: Task = serde_json::from_value(serde_json::json!({
            "id": "sct-old", "name": "t", "prompt": "p",
            "schedule": { "type": "cron", "expr": "0 9 * * *" },
            "modelPolicy": "fast", "model": null,
            "mode": "ask", "status": "active", "createdAt": 0i64, "updatedAt": 0i64
        }))
        .unwrap();
        assert!(legacy.model.is_none(), "旧档位键不得被当成模型引用");
    }

    // ── 单实例锁：holder pid 死活识别 + 心跳陈旧回收（2026-12-09 修复双缺口）──

    fn tmp_lock_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bbc-sched-lock-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir.join(".scheduler-lock")
    }

    /// 持有者进程已死（pid 写一个几乎必不存在的值）→ acquire 立即回收重抢成功，
    /// 不等心跳超时——覆盖崩溃/强杀后残留锁被新实例秒接管的场景
    #[test]
    fn lock_reclaims_when_holder_dead() {
        let dir = tmp_lock_dir();
        let g = LockGuard::acquire(dir.clone()).unwrap();
        let holder = fs::read_to_string(dir.join("holder")).unwrap();
        assert_eq!(holder.trim(), std::process::id().to_string());
        drop(g);
        assert!(!dir.exists(), "Drop 应清锁目录");

        // 残留锁：holder=死 pid、心跳新鲜（模拟强杀现场）
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("holder"), "-1").unwrap();
        fs::write(dir.join("heartbeat"), now_ms().to_string()).unwrap();
        let g = LockGuard::acquire(dir.clone()).unwrap();
        let holder = fs::read_to_string(dir.join("holder")).unwrap();
        assert_eq!(
            holder.trim(),
            std::process::id().to_string(),
            "应换成本进程 pid"
        );
        drop(g);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    /// 持有者活着（holder=本进程 pid）且心跳新鲜 → 抢锁失败，锁不被破坏
    #[test]
    fn lock_respects_live_holder() {
        let dir = tmp_lock_dir();
        let _g = LockGuard::acquire(dir.clone()).unwrap();
        assert!(LockGuard::acquire(dir.clone()).is_none());
        let holder = fs::read_to_string(dir.join("holder")).unwrap();
        assert_eq!(
            holder.trim(),
            std::process::id().to_string(),
            "败者不得改写 holder"
        );

        // 心跳停格超阈值（holder 读不到的旧版锁形态）→ 心跳兜底回收
        fs::write(dir.join("holder"), "").unwrap();
        fs::write(
            dir.join("heartbeat"),
            (now_ms() - LOCK_STALE_MS - 1000).to_string(),
        )
        .unwrap();
        let g = LockGuard::acquire(dir.clone()).unwrap();
        drop(g);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    /// 旧版锁（无 holder 文件、心跳新鲜）：不得误删——真双开时旧实例的锁必须保住，
    /// 由心跳陈旧判断兜底；旧版心跳停格超阈值才回收
    #[test]
    fn lock_legacy_without_holder_uses_heartbeat() {
        let dir = tmp_lock_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("heartbeat"), now_ms().to_string()).unwrap();
        assert!(
            LockGuard::acquire(dir.clone()).is_none(),
            "心跳新鲜=活实例，不得回收"
        );
        fs::write(
            dir.join("heartbeat"),
            (now_ms() - LOCK_STALE_MS - 1000).to_string(),
        )
        .unwrap();
        let g = LockGuard::acquire(dir.clone()).unwrap();
        let holder = fs::read_to_string(dir.join("holder")).unwrap();
        assert_eq!(holder.trim(), std::process::id().to_string());
        drop(g);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }
}
