//! Agent 宿主桥（08 篇 §3.1「Agent 管理器」/D11 §3 宿主侧）：
//! 拉起 bbrt 子进程（stdio JSONL 信封）+ REQ↔RES 关联（reply_to）+ 事件泵
//! （UNT → emit 回调）+ 会话缓存（session_list 数据源——协议无查询消息，D08 §6 口径）。
//!
//! 与 tauri 解耦（emit 闭包注入）：examples/agent_smoke.rs 可脱离窗口做端到端冒烟。
//!
//! 协议口径（bbrt-protocol/envelope.rs）：
//! - 信封 {v,id,reply_to?,type,payload}；payload 字段 **camelCase**
//! - REQ 回执靠 reply_to 指回请求 id（session.start→session.ready、user.message→session.state…）
//! - obo.token 是 token 唯一下行通道；RT 侧 obo.renew REQ 由宿主应答
//! - 握手硬约束：首条必须 initialize（10s 窗口）→ initialize.result → runtime.ready
//!
//! 已知协议缺口（登记）：emergency_stop=杀进程（D09 §4.6）。旧
//! session.pause/resume 用户通道已随 2026-11-11「停止=中断当前轮」口径移除
//! （session.interrupt 取代，收口 idle）；agent_set_mode 原缺口（仅宿主本地
//! 记录）已由 session.set_mode 协议消息补齐（中途切档即时生效）。
//!
//! 本地数据按用户分区（D40，2026-11-27）：机器级根 data_dir 只留外部接入面端口/
//! 令牌与 bbrt.log；一切用户数据（runtime.db/记忆/插件/个人 MCP/定时任务/附件授权）
//! 落 data_dir/u-{uid}，经 env BBC_RT_DATA_DIR / BBC_RT_DEFAULT_WORKSPACE 注入 RT
//! （RT 零改动）。uid 随 auth_set_token 进来，换用户走 switch_user（持 spawn_lock
//! 停旧 RT → 清缓存 → 通知跟随模块重绑）；未登录时会话类命令一律拒绝。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

const REQ_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 模型供应商测试连接的回执等待上限（2026-12-06 模型直连）：运行时探测连不上时
/// 要等满 30s 连接超时 + 30s 等响应头，地址不对还要再试一次「加或去掉 /v1」的
/// 候选——缺省 REQ_TIMEOUT 15s 不够用，超时只会让用户看到一个笼统的「无响应」
const PROBE_TIMEOUT: Duration = Duration::from_secs(75);
/// 超时后允许重试一次的幂等 REQ（重复执行无副作用：登记是 upsert、列表是只读）
const IDEMPOTENT_REQ: [&str; 2] = ["workspace.register", "workspace.list"];
/// D40 未登录统一拒绝文案（会话/装配类命令）
const NOT_LOGGED_IN: &str = "未登录：登录后才能使用 Agent 运行时";
/// D40 请求在途期间用户被切换的作废文案
const USER_SWITCHED: &str = "用户已切换，本次请求作废（请重试）";

/// UNT 事件回执（已键名转 snake + risk 归一），宿主粘合层注入 app.emit
pub type EventSink = Arc<dyn Fn(Value) + Send + Sync>;

/// 会话缓存行（agent_session 镜像子集；宿主重启后为空，阶段二演进为壳侧 SQLite）
#[derive(Clone)]
pub struct SessionCache {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub mode: String,
    pub model_override: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// 场景形态（2026-12-01 贯通 session.list）：embedded=IM 日常对话——FE 左栏
    /// 日常/任务二分权威源（登出清 IndexedDB 映射后前端曾全落错「任务」区）；
    /// 持久行经 RT session.list 同名键回补，重启后由库行接管
    pub form: String,
    /// embedded 来源聊天 ID（「回到聊天」按钮兜底；None=非 embedded）
    pub conv_id: Option<String>,
    /// 会话来源标记（011 迁移列同口径；None=用户主动创建）。隐形会话
    /// （project-evolution / project-issue）照常进列表行，由前端按它剔除
    pub origin: Option<String>,
}

impl SessionCache {
    fn to_row(&self) -> Value {
        json!({
            "id": self.id, "title": self.title, "workspace": self.workspace,
            "mode": self.mode, "model_override": self.model_override, "status": self.status,
            "created_at": self.created_at, "updated_at": self.updated_at,
            "form": self.form, "conv_id": self.conv_id, "origin": self.origin,
        })
    }
}

/// OBO 下发 exp 余量（D28 批0）：服务端 OBOTTL=15min，按 now+14min 交付（RT 提前调度续签）
const OBO_EXP_MARGIN: u64 = 840;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// REQ 回执载荷（读泵投递给等待方前调用）：信封层 type 回填进 payload 副本。
/// 等待方只拿 payload，而 `Envelope::wrap` 把 type 提升到信封层（payload 内无
/// type）——不回填则各调用点 `rep["type"] == "error"` 恒假：RT 的拒绝回执（如
/// 8001 活跃会话超限）被当成功，宿主留下库里不存在的幽灵会话，之后每条消息都
/// 被异步 8001「会话不存在（库中无行）」拒（2026-11-24 用户报修根因）
fn reply_payload(env: &Value) -> Value {
    let mut payload = env["payload"].clone();
    if let Some(msg_type) = env["type"].as_str() {
        if payload.is_null() {
            payload = json!({});
        }
        if let Some(map) = payload.as_object_mut() {
            map.insert("type".into(), Value::String(msg_type.to_string()));
        }
    }
    payload
}

struct ProcState {
    child: Option<Child>,
    /// 写给 RT 的 stdin 队列（独立线程独占管道写入）：2026-12-15
    /// RT 主循环被装配/扫描拖住时管道会写满，原先持 proc 锁 `write_all`
    /// 阻塞不释放——泵线程的 `complete_req` 也要这把锁，回执全投不出去，
    /// 一条超时恶化成全部超时。现在调用方只投队列
    stdin: Option<mpsc::Sender<Vec<u8>>>,
    /// REQ id → 回执投递通道
    pending: HashMap<String, mpsc::Sender<Value>>,
    ready: bool,
    /// 进程代际（D40）：每次拉起/杀停自增——泵线程据此辨认自己服务的是哪一代 RT。
    /// 换用户时新旧进程交接密集，旧泵迟到的 EOF 回调若不设防会清掉新 RT 的句柄
    gen: u64,
}

/// 宿主与读线程共享态（读线程持有 Arc，与 AgentHost 同寿）
struct Shared {
    proc: Mutex<ProcState>,
    sessions: Mutex<Vec<SessionCache>>,
    /// (token, exp unix 秒)——auth_set_token 缓存，obo.renew 应答源
    token: Mutex<Option<(String, u64)>>,
    /// OBO 签发上下文（D28 批0/Q0-2）：did=agent_session_id 归因前缀；
    /// obo_scopes=用户权限集（/auth/obo/token 子集校验用）；gateway=auth 端点基址
    did: Mutex<String>,
    obo_scopes: Mutex<Vec<String>>,
    gateway: String,
    /// 当前登录用户（uid, 姓名）——插件装配器静态替换 ${BBC_USER_ID}/${BBC_USER_NAME}
    /// 用（D22 §6.1/L4；换账号=switch_user 后重推装配，stdio env 是 spawn 快照）。
    /// uid 同时是本地数据分区键（D40）：空串=未登录，用户级数据目录不可得
    user: Mutex<(String, String)>,
    /// 初始化互斥（2026-11-23 命令并发化修复）：命令声明 (async) 后不再被主线程
    /// 天然串行——auth_set_token 与 session_list 可同时 ensure_running，原 TOCTOU
    /// 检查会双 spawn 且后者覆盖 stdin 令前者泄漏成孤儿；持锁全程初始化，
    /// 并发方排队等握手完成后走双检查直接返回。锁序恒 spawn_lock→proc，无反向
    spawn_lock: Mutex<()>,
    /// 紧急停止后抑制惰性重启（下一次显式命令重新拉起）
    halted: AtomicBool,
    /// 统一身份受众集合（D38 批5）：最近一次装配的全部 (audience, scope)——
    /// 批量换票请求源；装配重推时更新（没装就没受众，票根本不存在）
    audiences: Mutex<Vec<(String, Vec<String>)>>,
    /// 最近一次装配下发的 MCP server wire 全量（push_mcp_assembly 存这里）——
    /// 插件 MCP 连通性探测（plugin_mcp_probe）直接取用，不重算装配（重算会轮换
    /// 本地工具面 token，把已下发的 local server 打失效）
    assembled_servers: Mutex<Vec<Value>>,
    /// 页面车道（D45 决策 11）的票：audience（= 插件清单的 ui.api.baseUrl）→ (票, exp)。
    /// 单独一批换、不并入 MCP 那一批（一批失败只影响页面，不连坐 MCP）；只在换票时
    /// 落这里，不下发给 RT。plugin_ticket_lock 让并发的首请求只换一次
    plugin_tickets: Mutex<HashMap<String, (String, u64)>>,
    plugin_ticket_lock: Mutex<()>,
}

impl Shared {
    fn complete_req(&self, reply_to: &str, payload: Value) -> bool {
        let mut p = self.proc.lock().unwrap();
        match p.pending.remove(reply_to) {
            Some(tx) => {
                let _ = tx.send(payload);
                true
            }
            None => false,
        }
    }

    fn mark_ready(&self, gen: u64) {
        let mut p = self.proc.lock().unwrap();
        if p.gen != gen {
            return; // 旧代泵迟到事件：句柄已属新 RT
        }
        p.ready = true;
    }

    fn mark_down(&self, gen: u64) {
        let mut p = self.proc.lock().unwrap();
        if p.gen != gen {
            return; // 本泵服务的进程已被杀停替换（换用户/紧急停止）：当前句柄属新 RT，不动
        }
        p.child = None;
        p.stdin = None;
        p.ready = false;
        for (_, tx) in p.pending.drain() {
            // 通道 drop 即让等待方收到 Disconnected
            drop(tx);
        }
    }

    /// 泵线程逐行自检：false=本泵服务的那一代 RT 已被杀停替换，应立即退出
    /// （不再喂缓存/不再 emit——旧用户的尾部事件不得写进新用户的界面）
    fn is_current_gen(&self, gen: u64) -> bool {
        self.proc.lock().unwrap().gen == gen
    }

    /// 杀停当前 RT 并清空在途 REQ（D40 自 ensure_running 残留清理块抽出：换用户/
    /// 紧急停止/握手失败残留同走此路）。调用方须持有 spawn_lock；代际自增——旧泵
    /// 此后读到的一切都不再属于当前代。返回是否确有进程被杀
    fn kill_child(&self) -> bool {
        let mut p = self.proc.lock().unwrap();
        p.gen += 1;
        p.ready = false;
        let killed = if let Some(mut c) = p.child.take() {
            let _ = c.kill();
            let _ = c.wait();
            true
        } else {
            false
        };
        p.stdin = None;
        for (_, tx) in p.pending.drain() {
            drop(tx);
        }
        killed
    }

    /// RT 侧 obo.renew 应答（D38 拍板 9/6：票据代整代全量重签；失败**不发票不回落**——
    /// 主令牌绝不进 MCP 请求头，续签失败 → 票自然过期 → 调用 401 诚实降级）。
    /// HTTP 走独立线程——事件泵绝不被 5s 超时卡住
    fn answer_renew(self: &Arc<Self>, reply_to: String) {
        let token = self.token.lock().unwrap().clone();
        let Some((access, _)) = token else {
            return; // 无 token 可续（未登录/已登出）：RT 侧 needs_renew 空缓存不请求，理论不达
        };
        let shared = Arc::clone(self);
        std::thread::spawn(move || {
            let (tokens, exp) = match shared.issue_agent_tickets(&access) {
                Ok(t) => t,
                Err(e) => {
                    // D38 拍板 6：降级为不发票（旧「回落主 access」是凭证外泄通道，已删）
                    crate::hlog!("[bbc-bridge] agent 票续签失败，降级不发票（调用将 401）: {e}");
                    return;
                }
            };
            let _ = exp;
            {
                let auds: Vec<&str> = tokens
                    .as_array()
                    .map(|a| a.iter().filter_map(|t| t["audience"].as_str()).collect())
                    .unwrap_or_default();
                crate::hlog!(
                    "[bbc-bridge] agent 票续签完成 {} 张 auds={auds:?}",
                    auds.len()
                );
            }
            let mut env = json!({
                "v": 1, "id": "h-renew", "type": "obo.token",
                "payload": { "tokens": tokens }
            });
            env["reply_to"] = Value::String(reply_to);
            {
                let p = shared.proc.lock().unwrap();
                if let Some(tx) = p.stdin.as_ref() {
                    let mut line = env.to_string();
                    line.push('\n');
                    let _ = tx.send(line.into_bytes());
                }
            }
        });
    }

    /// 批量签发 agent 票（D38 §3.3）：POST /api/v1/auth/obo/token——
    /// agent_session_id=desktop-{did} 归因前缀；audiences=系统级常驻
    /// （bbc-corp——公司域 MCP 网关不走 MCP 装配但要用票，漏常驻则 bbrt 按受众
    /// 取票 miss）∪ 装配受众集合（{aud, scope}——scope 空数组=服务端按用户
    /// 全量签）；一次往返换整代。
    /// 2026-12-06 模型直连：常驻受众去掉 bbc-aigw——模型通道不再经公司 AI 网关、
    /// 不走 agent 票（供应商密钥由用户自配，经 model.providers 帧下发）。服务端的
    /// AudAigw 常量与放行仍保留给现网旧客户端，这里只是新客户端不再申领
    /// → 返回 obo.token 载荷 tokens 数组与统一 exp（unix 秒）
    fn issue_agent_tickets(&self, access: &str) -> Result<(Value, u64), String> {
        let mut audiences: Vec<Value> = {
            let a = self.audiences.lock().unwrap();
            a.iter()
                .map(|(aud, scope)| json!({ "aud": aud, "scope": scope }))
                .collect()
        };
        // 常驻兜底（服务端对重复 audience 1015 拒签 → 先去重再入）
        let resident = "bbc-corp";
        if !audiences
            .iter()
            .any(|a| a["aud"].as_str() == Some(resident))
        {
            audiences.push(json!({ "aud": resident, "scope": [] }));
        }
        let tickets = self.post_obo(access, audiences)?;
        let exp = tickets
            .first()
            .and_then(|t| t["exp"].as_u64())
            .unwrap_or_else(|| now_secs() + OBO_EXP_MARGIN);
        Ok((json!(tickets), exp))
    }

    /// 向 /api/v1/auth/obo/token 换一批票（MCP 批与页面批共用）：agent_session_id=
    /// desktop-{did}；audiences 为 {aud, scope}（scope 空数组=服务端按用户全量签）。
    /// reqwest::blocking 的内部 runtime 不能在 tokio async 上下文创建/销毁
    /// （6408f71 命令 async 化后 auth_set_token 等跑在 async_runtime 线程池——
    /// 直接调会 panic "Cannot drop a runtime in a context where blocking is
    /// not allowed"）→ 独立 OS 线程执行 + mpsc 回传（命令线程最多阻塞 5s 超时窗）
    /// → tickets 数组
    fn post_obo(&self, access: &str, audiences: Vec<Value>) -> Result<Vec<Value>, String> {
        let did = self.did.lock().unwrap().clone();
        let url = format!(
            "{}/api/v1/auth/obo/token",
            self.gateway.trim_end_matches('/')
        );
        let access = access.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| -> Result<Vec<Value>, String> {
                let client = reqwest::blocking::Client::builder()
                    .timeout(std::time::Duration::from_secs(5))
                    .build()
                    .map_err(|e| e.to_string())?;
                let resp: Value = client
                    .post(&url)
                    .bearer_auth(&access)
                    .json(&json!({
                        "agent_session_id": format!("desktop-{did}"),
                        "audiences": audiences,
                    }))
                    .send()
                    .map_err(|e| format!("agent 票端点不可达: {e}"))?
                    .json()
                    .map_err(|e| format!("agent 票响应解析失败: {e}"))?;
                if resp["code"].as_i64() != Some(0) {
                    return Err(format!(
                        "agent 票签发被拒 (code={} message={})",
                        resp["code"], resp["message"]
                    ));
                }
                resp["data"]["tokens"]
                    .as_array()
                    .ok_or_else(|| "agent 票响应缺 tokens".to_string())
                    .cloned()
            })();
            let _ = tx.send(result);
        });
        rx.recv()
            .map_err(|_| "agent 票换签线程异常退出".to_string())?
    }

    /// UNT 事件喂会话缓存（camel 原始 payload 取字段；pre=转换前，post=转换后）
    fn apply_session_event(&self, msg_type: &str, pre: &Value) {
        let sid = pre["sessionId"].as_str().unwrap_or("").to_string();
        if sid.is_empty() {
            return;
        }
        let now = now_ms();
        let mut sessions = self.sessions.lock().unwrap();
        let Some(row) = sessions.iter_mut().find(|s| s.id == sid) else {
            return;
        };
        row.updated_at = now;
        match msg_type {
            "session.state" => {
                if let Some(st) = pre["state"].as_str() {
                    row.status = st.to_string();
                }
            }
            // RT 建会话即 Idle、只发 session.ready（无 starting→idle 迁移事件）：
            // 缓存须在此翻 idle，否则列表永久"启动中"（mock 桥自补 idle 曾掩盖此缺口）
            "session.ready" => {
                row.status = "idle".into();
            }
            // 2026-11-26 单档化：切换只在「直达引用 / 本地默认模型」两态间（model
            // 缺席/null=默认模型）；RT 事件不再带 from/to 档位
            "model.switched" => {
                row.model_override = pre["model"].as_str().map(str::to_string);
            }
            "session.ended" => {
                row.status = "ended".into();
            }
            _ => {}
        }
    }
}

/// 用户作用域（D40）：switch_user 实际切换后通知跟随模块的重绑依据
#[derive(Clone, Debug)]
pub struct UserScope {
    /// 当前用户 uid（未登录空串）
    pub uid: String,
    /// 用户级数据目录（未登录 None）
    pub data_dir: Option<PathBuf>,
}

type UserSwitchHook = Arc<dyn Fn(&UserScope) + Send + Sync>;

/// bbrt 宿主
pub struct AgentHost {
    shared: Arc<Shared>,
    bin: PathBuf,
    /// 固定总入口根（~/.baobaochat，2026-11-27 三次收正）：外部接入面端口/令牌、
    /// bbrt.log、调度锁、公司日历、地址索引与默认数据根兜底（data/）所在；
    /// appData 不再存放任何业务数据。用户数据一律走 [`AgentHost::user_data_dir`]（D40）
    data_dir: PathBuf,
    gateway: String,
    static_token: Option<String>,
    emit: EventSink,
    seq: AtomicU64,
    seq_session: AtomicU64,
    /// B3：本地工具面 hub（attach_ext_hub 注入；push_mcp_assembly 时轮换
    /// local token 并供给 /mcp/local——schedule_* 壳本地工具）
    ext_hub: Mutex<Option<std::sync::Arc<crate::ext_agent::ExtHub>>>,
    /// D40 用户切换跟随者（on_user_switch 登记的回调，switch_user 实际切换后逐个通知）
    user_hooks: Mutex<Vec<UserSwitchHook>>,
}

impl AgentHost {
    pub fn new(data_dir: PathBuf, emit: EventSink) -> Self {
        let bin = resolve_bbrt_bin();
        // 网关缺省链（D21）：进程 env BBC_RT_GATEWAY（dev/手工覆盖）>
        // 编译期注入 BBC_DEFAULT_GATEWAY（发布打包由 BBC_PUBLIC_URL 带 build.rs 注入，
        // 打包应用无 env 可设）> 本地服务端默认口 127.0.0.1:8080（与 config.go
        // HTTPAddr 同源；旧 8090 是「独立网关进程」时代口径，网关并入单体后失配）。
        let gateway = std::env::var("BBC_RT_GATEWAY")
            .ok()
            .filter(|g| !g.is_empty())
            .or_else(|| option_env!("BBC_DEFAULT_GATEWAY").map(str::to_string))
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let static_token = std::env::var("BBC_RT_TOKEN").ok().filter(|t| !t.is_empty());
        Self {
            ext_hub: Mutex::new(None),
            user_hooks: Mutex::new(Vec::new()),
            shared: Arc::new(Shared {
                proc: Mutex::new(ProcState {
                    child: None,
                    stdin: None,
                    pending: HashMap::new(),
                    ready: false,
                    gen: 0,
                }),
                sessions: Mutex::new(Vec::new()),
                token: Mutex::new(None),
                did: Mutex::new(String::new()),
                obo_scopes: Mutex::new(Vec::new()),
                gateway: gateway.clone(),
                user: Mutex::new((String::new(), String::new())),
                spawn_lock: Mutex::new(()),
                halted: AtomicBool::new(false),
                audiences: Mutex::new(Vec::new()),
                assembled_servers: Mutex::new(Vec::new()),
                plugin_tickets: Mutex::new(HashMap::new()),
                plugin_ticket_lock: Mutex::new(()),
            }),
            bin,
            data_dir,
            gateway,
            static_token,
            emit,
            seq: AtomicU64::new(0),
            seq_session: AtomicU64::new(0),
        }
    }

    /// 固定总入口根（~/.baobaochat，2026-11-27 三次收正）：设备号/外部接入面端口与
    /// 令牌/bbrt.log/调度锁/公司日历/地址索引所在；`data/` 子目录是未初始化时的
    /// 默认数据根父目录。用户数据一律走 [`Self::user_data_dir`]（D40）
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// 用户级数据根（D40）= `<根工作空间>/u-{uid}`：runtime.db、记忆、插件/技能/专家、
    /// 个人 MCP、定时任务、附件授权等一切用户数据的落盘点——换账号互不可见。
    /// 根工作空间解析（四次收正）：规范目录地址索引命中=自选位置；缺失=未初始化，
    /// 回落默认 `~/.baobaochat`（启动向导一次性初始化，headless 期间兜底可用）。
    /// 未登录 Err（登出即 RT 已停，会话类命令无从谈起）
    pub fn user_data_dir(&self) -> Result<PathBuf, String> {
        let (uid, _) = self.current_user();
        Self::user_dir_full(&self.data_dir, &uid)
    }

    /// 用户目录解析单源：根工作空间（规范目录索引）+ uid。user_data_dir/user_scope
    /// /relocate 共用，保证多处看到同一位置
    fn user_dir_full(machine_root: &Path, uid: &str) -> Result<PathBuf, String> {
        let name = user_dir_name(uid)?;
        Ok(crate::workspace_root::resolve_root(machine_root).join(name))
    }

    /// 当前用户作用域（D40；跟随模块重绑的依据）
    pub fn user_scope(&self) -> UserScope {
        let (uid, _) = self.current_user();
        let data_dir = Self::user_dir_full(&self.data_dir, &uid).ok();
        UserScope { uid, data_dir }
    }

    /// 当前用户的默认工作空间（与 RT 的 default_user_workspace 同源——RT 侧经
    /// env BBC_RT_DEFAULT_WORKSPACE 拿到同一路径）：进程 env 已设则原样透传
    /// （测试/联调逃生口，不分区也不随搬移）；否则恒=`<用户数据根>/workspace`
    /// （三次收正：不再分居 ~/.baobaochat，工作区随数据根整体搬移）
    pub fn user_workspace(&self) -> Result<PathBuf, String> {
        if let Some(p) = std::env::var("BBC_RT_DEFAULT_WORKSPACE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(PathBuf::from(p));
        }
        Ok(self.user_data_dir()?.join("workspace"))
    }

    /// 工作区是否为进程 env 逃生口钉死（钉死=不可搬移，get/set 命令据此降级）
    pub fn workspace_env_pinned(&self) -> bool {
        std::env::var("BBC_RT_DEFAULT_WORKSPACE")
            .ok()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// 运行中会话数（搬移守卫：有在跑会话不许搬库）
    pub fn running_session_count(&self) -> usize {
        self.shared
            .sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.status == "running" || s.status.starts_with("waiting"))
            .count()
    }

    /// 挪动**根工作空间**到新位置（四次收正：启动向导初始化 / 设置页整体迁移动 /
    /// 回默认位置=new_root 传 `~/.baobaochat`，索引指向默认而非清除——清除会被判定
    /// 为未初始化重新触发向导）。**不分用户**：所有 `u-{uid}` 一起搬（大家一起迁移）。
    ///
    /// 流程：杀 RT（持 sqlite/日志句柄，Windows 文件锁须先于搬文件）→ 搬旧根下全部
    /// `u-{uid}` 用户目录到新根 → 写规范目录索引 → 通知跟随者按当前作用域重绑
    /// （定时任务/附件授权/外部任务表，与 switch_user 同一条 hooks 链；未登录时作用
    /// 域为空=纯解绑，登录用户启动向导场景天然安全）。
    /// 搬移失败时旧目录保持完整（拷贝阶段不动源），RT 由下条命令在旧位置惰性重拉，
    /// 索引未写=解析仍指旧位置，状态一致。
    /// 幂等初始化：未初始化（索引缺失）且目标=当前解析位置（即启动向导选「使用默认
    /// 位置」）→ 跳过搬移只写索引+回调，不报「目标位置与当前相同」。
    pub fn relocate_workspace_root(&self, new_root: &Path) -> Result<(), String> {
        let old_root = crate::workspace_root::resolve_root(&self.data_dir);
        let uninitialized = !crate::workspace_root::is_initialized(&self.data_dir);
        let old_canon = std::fs::canonicalize(&old_root).unwrap_or_else(|_| old_root.clone());
        let new_canon = std::fs::canonicalize(new_root).unwrap_or_else(|_| new_root.to_path_buf());
        if old_canon == new_canon {
            if uninitialized {
                // 启动向导选了默认位置：目录已在兜底处，仅落索引完成初始化
                crate::workspace_root::write_root_index(&self.data_dir, new_root)?;
                let scope = self.user_scope();
                let hooks = self.user_hooks.lock().unwrap().clone();
                for hook in hooks {
                    hook(&scope);
                }
                return Ok(());
            }
            return Err("目标位置与当前相同".into());
        }
        // 杀 RT 先于搬文件
        self.shared.kill_child();
        self.shared.sessions.lock().unwrap().clear();
        // 搬全部用户目录（u-* 前缀命名空间；非 u-* 的陌生条目留在原地不拖走）
        if old_root.exists() {
            std::fs::create_dir_all(new_root).map_err(|e| format!("目标目录创建失败: {e}"))?;
            let mut moved = 0usize;
            for entry in std::fs::read_dir(&old_root).map_err(|e| format!("旧根读取失败: {e}"))?
            {
                let entry = entry.map_err(|e| format!("旧根遍历失败: {e}"))?;
                let name = entry.file_name();
                if !name.to_string_lossy().starts_with("u-") || !entry.path().is_dir() {
                    continue;
                }
                crate::workspace_root::move_dir(&entry.path(), &new_root.join(&name))?;
                moved += 1;
            }
            if moved == 0 {
                let _ = std::fs::remove_dir(new_root); // 空根迁移：清掉刚建的目标目录
            }
        } else {
            std::fs::create_dir_all(new_root).map_err(|e| format!("目标目录创建失败: {e}"))?;
        }
        crate::workspace_root::write_root_index(&self.data_dir, new_root)?;
        // 通知跟随者按当前作用域重绑（同 switch_user 一条链）
        let scope = self.user_scope();
        let hooks = self.user_hooks.lock().unwrap().clone();
        for hook in hooks {
            hook(&scope);
        }
        Ok(())
    }

    /// 登记用户切换跟随者（D40；lib.rs setup 装配期调用）：switch_user 每次实际
    /// 切换后按新作用域回调——定时任务 Store 重绑、附件授权清单重载、外部任务表清空
    pub fn on_user_switch(&self, hook: UserSwitchHook) {
        self.user_hooks.lock().unwrap().push(hook);
    }

    /// 请求归属令牌（D40）：进入命令时的 uid；写 RT 前复核未变——排队等 RT 期间
    /// 用户被切换则作废，旧用户的请求不得落进新用户的 RT
    fn request_scope(&self) -> Result<String, String> {
        let (uid, _) = self.current_user();
        if uid.is_empty() {
            Err(NOT_LOGGED_IN.into())
        } else {
            Ok(uid)
        }
    }

    fn scope_valid(&self, scope: &str) -> bool {
        self.current_user().0 == scope
    }

    fn check_scope(&self, scope: &str) -> Result<(), String> {
        if self.scope_valid(scope) {
            Ok(())
        } else {
            Err(USER_SWITCHED.into())
        }
    }

    /// D35：日历同步用——当前 access token（未登录 None）
    pub fn access_token(&self) -> Option<String> {
        self.shared
            .token
            .lock()
            .unwrap()
            .as_ref()
            .map(|(t, _)| t.clone())
    }

    /// D35：日历同步用——网关基址（不含 /api/v1）
    pub fn gateway(&self) -> &str {
        &self.gateway
    }

    /// 会话列表快照（updated_at 倒序；FE 期望 snake_case 行）。
    /// D19 起数据源=RT 持久列表（session.list，agent_session JOIN agent_workspace，
    /// 宿主重启可恢复）+ 宿主缓存叠加（活跃状态/本地模型切换最新）；
    /// RT 拉起失败/请求失败回落纯缓存（旧行为）。
    pub fn list_sessions(&self) -> Vec<Value> {
        let cache_rows: Vec<Value> = self
            .shared
            .sessions
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.to_row())
            .collect();
        // 持久列表（camelCase → snake_case 归一供 FE mapSession）
        let durable: Vec<Value> = self
            .list_all_sessions_raw()
            .iter()
            .map(camel_to_snake_session)
            .collect();
        // 缓存行优先；持久行只补缓存没有的（历史会话）
        let cache_ids: Vec<String> = cache_rows
            .iter()
            .filter_map(|r| r["id"].as_str().map(str::to_string))
            .collect();
        let mut rows = cache_rows;
        rows.extend(durable.into_iter().filter(|r| {
            r["id"]
                .as_str()
                .map_or(true, |id| !cache_ids.contains(&id.to_string()))
        }));
        rows.sort_by(|a, b| b["updated_at"].as_i64().cmp(&a["updated_at"].as_i64()));
        rows
    }

    /// RT 持久会话行全量（`session.list` 分页取到不足一页为止；camelCase 原样）。
    /// 2026-12-25 真机「任务会话只剩两个」：项目进化的事项会话 / 负责人会话同样落
    /// agent_session 并和用户会话抢窗口——一次性 `limit=200` 截断时 149 条
    /// project-issue + 8 条 project-lead 占了 200 槽的 157 个，无工作目录的 25 条
    /// 「任务」会话只剩 2 条落在窗口内（第 3 新的排 203 名）。隐形行由前端按 origin
    /// 过滤，这里负责把持久会话全部取回来，不再有截断窗口。
    /// RT 不可用/请求失败返回空（调用方回落纯缓存）。
    pub fn list_all_sessions_raw(&self) -> Vec<Value> {
        const PAGE: u32 = 200;
        let mut rows: Vec<Value> = Vec::new();
        if self.ensure_running().is_err() {
            return rows;
        }
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut offset: u32 = 0;
        loop {
            let Ok(rep) = self.request("session.list", json!({ "limit": PAGE, "offset": offset }))
            else {
                break;
            };
            let items = rep["items"].as_array().cloned().unwrap_or_default();
            let got = items.len() as u32;
            for r in items {
                // 翻页期间有会话在更新时 updated_at 漂移，同一行可能被给两次
                let dup = r["id"]
                    .as_str()
                    .map_or(false, |id| !seen.insert(id.to_string()));
                if !dup {
                    rows.push(r);
                }
            }
            if got < PAGE {
                break;
            }
            offset += got;
        }
        rows
    }

    /// D19 项目登记（workspace.register → workspace.registered）
    pub fn register_workspace(&self, path: &str, name: Option<&str>) -> Result<Value, String> {
        self.ensure_running()?;
        let rep = self.request("workspace.register", json!({ "path": path, "name": name }))?;
        Ok(rep["item"].clone())
    }

    /// D19 项目列表（workspace.list → workspace.listed）
    pub fn list_workspaces(&self) -> Result<Vec<Value>, String> {
        self.ensure_running()?;
        let rep = self.request("workspace.list", json!({}))?;
        Ok(rep["items"].as_array().cloned().unwrap_or_default())
    }

    /// D19 项目移除登记（workspace.forget → workspace.forgot{ok}）
    pub fn forget_workspace(&self, id: &str) -> Result<bool, String> {
        self.ensure_running()?;
        let rep = self.request("workspace.forget", json!({ "id": id }))?;
        Ok(rep["ok"].as_bool().unwrap_or(false))
    }

    /// 登录/刷新成功后下发 agent 票（D38 批5）：缓存主 access（续签源）→
    /// 按当前装配受众集合批量换票 → obo.token{tokens[]} 整代下发。
    /// **失败降级为不发票**（D38 拍板 6：主令牌绝不进 MCP 请求头；RT 侧票缓存
    /// 空/过期 → 调用 401 诚实反馈，等下次登录/装配重推/续签窗口重试）
    pub fn set_access_token(&self, token: String, exp_ms: i64) -> Result<(), String> {
        *self.shared.token.lock().unwrap() = Some((token.clone(), (exp_ms / 1000).max(0) as u64));
        // 受众先于换票（根因见 recompute_audiences）：此前直接换票，受众集合
        // 在冷启动/换账号时为空，签出的常驻名一代晚于含插件的一代落地并覆盖之
        self.recompute_audiences();
        self.refresh_agent_tickets();
        Ok(())
    }

    /// 按受众集合批量换票并下发整代（D38 §3.2 触发点 1/2/4 共用）：
    /// 未登录静默跳过；失败仅告警不发票（拍板 6）。
    /// 无「装配空即跳过」——bbc-corp 常驻受众保证纯对话场景也有票可换
    /// （2026-11-24 真机 1004 修复：原跳过使常驻受众永远拿不到票）
    fn refresh_agent_tickets(&self) {
        let Some((access, _)) = self.shared.token.lock().unwrap().clone() else {
            return;
        };
        match self.shared.issue_agent_tickets(&access) {
            Ok((tokens, _exp)) => {
                // 受众清单落日志（2026-12-04 phebs 断连排障教训：此前换票成功
                // 静默，「签了哪几张票」任何地方都看不到，少一张插件票要靠对照
                // 抓包才能发现）。audience 可能含内网地址，不落 token 本体
                let auds: Vec<&str> = tokens
                    .as_array()
                    .map(|a| a.iter().filter_map(|t| t["audience"].as_str()).collect())
                    .unwrap_or_default();
                crate::hlog!(
                    "[bbc-bridge] agent 票已下发 {} 张 auds={auds:?}",
                    auds.len()
                );
                if let Err(e) = self.fire("obo.token", json!({ "tokens": tokens })) {
                    crate::hlog!("[bbc-bridge] agent 票下发失败（RT 未起？ready 重推兜底）: {e}");
                }
            }
            Err(e) => {
                crate::hlog!("[bbc-bridge] agent 票换签失败，降级不发票（调用将 401）: {e}");
            }
        }
    }

    /// OBO 签发上下文注入（did=归因前缀，perms=权限集）——须先于 set_access_token
    pub fn set_device(&self, did: &str, perms: &[String]) {
        *self.shared.did.lock().unwrap() = did.to_string();
        *self.shared.obo_scopes.lock().unwrap() = perms.to_vec();
    }

    /// 页面车道取票（D45 §6.7）：有票且剩余寿命够就直接给；否则**现算**盘上的页面
    /// 受众（已装启用且声明了 ui.api 的插件）单独换一批。单飞：并发首请求排队，只换
    /// 一次。未登录 / 换票失败 → Err——不发无票请求（后端只会回 401，错误更清楚）。
    /// 受众每次现算，所以装 / 卸 / 启禁后不用另挂重算；卸载后剩下的票随下一代换票被清
    pub fn plugin_ticket(&self, aud: &str) -> Result<String, String> {
        if let Some(tok) = self.cached_plugin_ticket(aud) {
            return Ok(tok);
        }
        let (access, _) = self
            .shared
            .token
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| format!("{}: 未登录", crate::plugin_http::E_NOAUTH))?;
        let _single = self
            .shared
            .plugin_ticket_lock
            .lock()
            .map_err(|_| "换票锁不可用".to_string())?;
        if let Some(tok) = self.cached_plugin_ticket(aud) {
            return Ok(tok); // 排队等锁期间别的请求已换到
        }
        let uid_at_start = self.current_user().0;
        let user_dir = self.user_data_dir()?;
        let audiences: Vec<Value> = crate::plugin_http::api_targets(&user_dir)
            .into_iter()
            .map(|(a, s)| json!({ "aud": a, "scope": s }))
            .collect();
        if audiences.is_empty() {
            return Err(format!(
                "{}: 没有可换票的后端地址（插件未装、已停用或未声明 ui.api）",
                crate::plugin_http::E_NOAUTH
            ));
        }
        let aud_names: Vec<String> = audiences
            .iter()
            .map(|a| a["aud"].as_str().unwrap_or("").to_string())
            .collect();
        let tickets = self.shared.post_obo(&access, audiences)?;
        if self.current_user().0 != uid_at_start {
            // 换票途中换了账号：这批是上一位用户的身份，不能留给下一位
            return Err(format!(
                "{}: 换票途中切换了账号",
                crate::plugin_http::E_NOAUTH
            ));
        }
        let mut mine = None;
        {
            let mut t = self.shared.plugin_tickets.lock().unwrap();
            // 现算的受众之外的旧票一并清掉
            t.retain(|k, _| aud_names.iter().any(|a| a == k));
            for tk in &tickets {
                let (Some(a), Some(tok), exp) = (
                    tk["audience"].as_str(),
                    tk["token"].as_str(),
                    tk["exp"].as_u64().unwrap_or(0),
                ) else {
                    continue;
                };
                t.insert(a.to_string(), (tok.to_string(), exp));
                if a == aud {
                    mine = Some(tok.to_string());
                }
            }
        }
        match mine {
            Some(tok) => {
                crate::hlog!(
                    "[bbc-bridge] 页面车道换票 {} 张 auds={:?}",
                    tickets.len(),
                    aud_names
                );
                Ok(tok)
            }
            None => Err(format!(
                "{}: 未取得该后端地址的身份票（aud={aud}）",
                crate::plugin_http::E_NOAUTH
            )),
        }
    }

    /// 页面车道的缓存票：剩余寿命不足 30s 的视为没有（不在一次请求中途过期）
    fn cached_plugin_ticket(&self, aud: &str) -> Option<String> {
        self.shared
            .plugin_tickets
            .lock()
            .unwrap()
            .get(aud)
            .filter(|(_, exp)| *exp > now_secs() + 30)
            .map(|(tok, _)| tok.clone())
    }

    /// 登出清缓存（D28 批0/Q0-3）：token 归零 + 切到空用户。
    /// D40 起登出即停 RT（持 spawn_lock 杀停——上一个用户的票/会话句柄随之作废，
    /// 不再靠 ≤15min 自然过期）、清会话缓存、通知定时任务解绑等
    pub fn clear_token(&self) {
        *self.shared.token.lock().unwrap() = None;
        self.switch_user("", "");
    }

    /// 登录用户信息（D22/L4）：装配器替换 ${BBC_USER_ID}/${BBC_USER_NAME} 用；
    /// 更新后重推装配（换账号 → stdio env 随新 spawn 生效；HTTP 的 TOKEN 是
    /// RT 动态替换不受影响）。失败仅告警（装配重推自愈）
    pub fn set_user(&self, user_id: &str, user_name: &str) -> Result<(), String> {
        let (old_id, old_name) = self.current_user();
        let switched = self.switch_user(user_id, user_name);
        if !switched && old_id == user_id && old_name == user_name {
            return Ok(()); // 未变不重推
        }
        if let Err(e) = self.push_mcp_assembly() {
            crate::hlog!("[bbc-bridge] 用户变更装配重推失败（降级）: {e}");
        }
        Ok(())
    }

    /// 用户切换唯一入口（D40 按用户分区）。返回是否发生了切换：
    /// - uid 未变（含仅姓名变化）：false，只同步姓名，无切换语义
    /// - uid 变化：持 `spawn_lock` 杀停旧 RT → 清会话缓存与受众集合 → 写入新用户，
    ///   锁外通知跟随模块按新作用域重绑（定时任务/附件授权/外部任务表）
    ///
    /// 不拉起新 RT——登录链路只等这一步（毫秒级），RT 由后续首个命令惰性拉起。
    /// **须先于一切会话类命令**：前端登录时 await `auth_switch_user` 返回后才落
    /// 登录态，保证随后的命令恒落新用户目录。空 uid=登出（作用域 data_dir=None）
    pub fn switch_user(&self, user_id: &str, user_name: &str) -> bool {
        {
            let mut u = self.shared.user.lock().unwrap();
            if u.0 == user_id {
                u.1 = user_name.to_string();
                return false;
            }
        }
        let guard = self.shared.spawn_lock.lock().unwrap();
        let switched = {
            let mut u = self.shared.user.lock().unwrap();
            if u.0 == user_id {
                false // 排队等锁期间别的线程已切到同一用户
            } else {
                self.shared.kill_child();
                self.shared.sessions.lock().unwrap().clear();
                self.shared.audiences.lock().unwrap().clear();
                self.shared.plugin_tickets.lock().unwrap().clear();
                *u = (user_id.to_string(), user_name.to_string());
                true
            }
        };
        drop(guard);
        if switched {
            let scope = self.user_scope();
            let hooks = self.user_hooks.lock().unwrap().clone();
            for hook in hooks {
                hook(&scope);
            }
        }
        switched
    }

    /// 当前登录用户（工号/姓名；未登录空串）
    pub fn current_user(&self) -> (String, String) {
        self.shared.user.lock().unwrap().clone()
    }

    // ---- 生命周期 ----

    /// 惰性拉起：清理上次半死进程 → spawn → initialize（必须首条）→ runtime.ready → 置位；
    /// 紧急停止后由下一次显式命令重新拉起。快路径无锁读 ready；初始化全程持
    /// spawn_lock（双检查防重入——命令并发化后登录/列表可同瞬到达，见 Shared 注释）
    pub fn ensure_running(&self) -> Result<(), String> {
        {
            let p = self.shared.proc.lock().unwrap();
            if p.ready && p.child.is_some() {
                return Ok(());
            }
        }
        let _guard = self.shared.spawn_lock.lock().unwrap();
        {
            // 双检查：排队等锁期间别的线程已完成初始化
            let p = self.shared.proc.lock().unwrap();
            if p.ready && p.child.is_some() {
                return Ok(());
            }
        }
        // D40：数据目录在锁内取值——排队等锁期间用户可能已被 switch_user 换掉，
        // 锁外取值会把旧用户的目录配给新用户。未登录在此拒绝
        let user_dir = self.user_data_dir()?;
        // 平台内置插件对账安装（bundled_plugins.rs）：必须在 spawn 前——RT 启动时
        // skill_roots 直接扫到；失败内部告警不阻断登录
        crate::bundled_plugins::ensure_bundled_plugins(&user_dir);
        // 上次握手失败的残留进程：先清（bbrt 等首条 initialize 有 10s 窗口，超时自杀）
        self.shared.kill_child();
        let ready_rx = self.spawn_child(&user_dir)?;
        // initialize 必须是首条（协议硬约束）；dataDir 字段与 env 双通道（RT 当前只认 env）
        let init = json!({ "protocolVersion": 1, "capabilities": ["session", "tools", "memory", "reports"], "dataDir": user_dir.display().to_string() });
        self.request_inner("initialize", init)?;
        // 静态 token 兜底（dev-token 联调；正式 token 经 auth_set_token → obo.token）
        if let Some(t) = &self.static_token {
            let _ = self.fire_inner("obo.token", json!({ "token": t, "exp": 0, "scopes": [] }));
        }
        match ready_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
            Ok(()) => {
                self.shared.proc.lock().unwrap().ready = true;
                // 模型供应商清单首推（2026-12-06 模型直连）：运行时启动时注册表为空，
                // 不推则第一条消息以 8013「尚未配置模型供应商」失败。先于 MCP 装配
                // ——任何会话命令之前运行时就已拿到地址与密钥
                if let Err(e) = self.push_model_providers_inner() {
                    crate::hlog!("[bbc-bridge] 模型供应商清单首推失败（降级）: {e}");
                }
                // MCP 装配持久性（D22 §5.3/L3）：spawn 后重推全量（系统级 corp
                // env 已注入，插件级/个人级必须经 mcp.config——RT 重启不丢）。
                // 失败仅告警不阻断（插件/个人降级标灰，corp 链路不受影响）
                if let Err(e) = self.push_mcp_assembly_inner() {
                    crate::hlog!("[bbc-bridge] MCP 装配推送失败（降级）: {e}");
                }
                Ok(())
            }
            Err(_) => Err("bbrt 握手超时（未收到 runtime.ready）".into()),
        }
    }

    /// B3：注入外部接入 hub（lib.rs setup 调用，hub 先于 host 构造故 setter 注入）
    pub fn attach_ext_hub(&self, hub: std::sync::Arc<crate::ext_agent::ExtHub>) {
        *self.ext_hub.lock().unwrap() = Some(hub);
    }

    /// MCP 装配推送（对外入口：ensure_running 前置）——装配变更后调用
    /// （D26：三源全量=corp+插件+个人，插件/个人命令层共用）
    pub fn push_mcp_assembly(&self) -> Result<(), String> {
        self.ensure_running()?;
        self.push_mcp_assembly_inner()
    }

    /// 全量装配 → mcp.config（NTF）+ tools.reload{plugin}（skills 多根重扫）。
    /// 插件/个人两源读当前用户目录（D40）——另一账号装的对本账号不可见
    /// 受众集合单源（2026-12-04 phebs 断连根因修复）：装配产物 → Shared.audiences。
    /// 换票请求的受众清单只认这里——登录换票前必须先调 recompute_audiences，
    /// 否则签出的票可能缺插件受众（见该函数注释）
    fn store_audiences(&self, servers: &[Value]) {
        let auds = collect_audiences(servers);
        *self.shared.audiences.lock().unwrap() = auds;
    }

    /// 最近一次装配的 MCP server wire 快照（插件 MCP 连通性探测用）
    pub fn mcp_servers_snapshot(&self) -> Vec<Value> {
        self.shared.assembled_servers.lock().unwrap().clone()
    }

    /// 登录/刷新换票前的受众重算：只读盘（插件/个人 MCP 清单），不碰 RT。
    /// 根因（真机 2026-12-03 phebs 多人 401 + 端到端复现）：set_access_token 的
    /// 换票走 fire()，fire 第一行 ensure_running 会拉起 RT 并在 push_mcp_assembly_inner
    /// 里同步完成「填受众 → 签出含插件的一代 → 下发」；随后外层登录换票才把
    /// 「受众集合为空时签出的常驻名一代」写进 stdin。RT set_generation 整代覆盖，
    /// 最后落地的是缺插件的那代 → phebs 查票 miss → 不带 Authorization → 401，
    /// 且到首次续签（≈13min）前不自愈。先重算受众再换票，两代内容相同，覆盖无害
    fn recompute_audiences(&self) {
        match self.assemble_with_local() {
            Ok(servers) => self.store_audiences(&servers),
            Err(_) => {} // 未登录等：换票侧同样会跳过，无需处理
        }
    }

    /// 全量装配（含壳本地工具面 token 轮换）
    fn assemble_with_local(&self) -> Result<Vec<Value>, String> {
        let user = self.current_user();
        let user_dir = self.user_data_dir()?;
        // B3：本地工具面——每次装配轮换 token（旧 runtime 已死，新 runtime 独占）
        let mut local = None;
        if let Some(hub) = self.ext_hub.lock().unwrap().as_ref() {
            if hub.is_online() {
                let token = format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                );
                hub.set_local_token(token.clone());
                local = Some((hub.bound_port(), token));
            }
        }
        Ok(assemble_mcp_servers(&user_dir, &self.gateway, &user, local))
    }

    fn push_mcp_assembly_inner(&self) -> Result<(), String> {
        let servers = self.assemble_with_local()?;
        // 受众集合随装配更新（D38 §3.1：没装就没受众；卸载/禁用即消失）
        self.store_audiences(&servers);
        // 装配快照（连通性探测用）
        *self.shared.assembled_servers.lock().unwrap() = servers.clone();
        // 票据先于装配下发（D38 §3.2 触发点 2/4）：RT 的 OboToken 分支收到票即
        // 后台热重建注册表（corp 启动期无票降级，票到齐的重发现是其工具面唯一
        // 可靠时点）；若 mcp.config 先发，RT 重发现跑在换票前，corp 仍无票白跑。
        // 未登录跳过（无票 → 调用 401，重发现空手而回无害）
        self.refresh_agent_tickets();
        self.fire_inner("mcp.config", json!({ "servers": servers }))?;
        self.fire_inner("tools.reload", json!({ "reason": "plugin" }))?;
        Ok(())
    }

    /// 模型供应商清单 → `model.providers`（NTF，整代下发；2026-12-06 模型直连）。
    /// 对外入口：设置页增删改后调用（ai_provider_commands）
    pub fn push_model_providers(&self) -> Result<(), String> {
        self.ensure_running()?;
        self.push_model_providers_inner()
    }

    /// 读当前用户的 ai-providers.json 组帧下发（调用方须确认 RT 已 ready）。
    /// ⚠帧内容含密钥明文：不打日志，只记条数
    fn push_model_providers_inner(&self) -> Result<(), String> {
        let user_dir = self.user_data_dir()?;
        let registry = crate::ai_provider_commands::registry_wire(&user_dir)?;
        let count = registry["providers"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        self.fire_inner("model.providers", registry)?;
        crate::hlog!("[bbc-bridge] 模型供应商清单已下发：{count} 个供应商");
        Ok(())
    }

    /// 模型供应商测试连接（REQ model.probe → model.probe.result）：探测由运行时
    /// 执行，壳只转发——与真实调用共用传输、证书与错误分类。等待窗见 PROBE_TIMEOUT。
    /// `profile`=用户声明的接口习惯（画像标识；空 = 按地址识别）。⚠键名与
    /// bbrt-protocol `ModelProbe` 的金样逐字对齐（camelCase）
    pub fn probe_model(
        &self,
        base_url: &str,
        api_key: &str,
        profile: &str,
    ) -> Result<Value, String> {
        self.request_with_timeout(
            "model.probe",
            json!({ "baseUrl": base_url, "apiKey": api_key, "profile": profile }),
            PROBE_TIMEOUT,
        )
    }

    /// 拉起 RT（调用方持 spawn_lock 且已取好用户目录）。`user_dir`=当前用户的
    /// 数据根（D40）：runtime.db/记忆/技能/专家全在其下，经 env 注入，RT 零改动
    fn spawn_child(&self, user_dir: &Path) -> Result<mpsc::Receiver<()>, String> {
        if self.shared.halted.load(Ordering::SeqCst) {
            // 紧急停止后的首次命令=显式恢复
            self.shared.halted.store(false, Ordering::SeqCst);
        }
        std::fs::create_dir_all(user_dir).map_err(|e| format!("数据目录创建失败: {e}"))?;
        if !self.bin.exists() {
            return Err(format!(
                "bbrt 二进制不存在（{}）；先 cargo build -p bbrt 或设 BBC_RT_BIN",
                self.bin.display()
            ));
        }
        // 默认用户工作空间同批注入（D40）：RT 侧 default_user_workspace 认同一 env，
        // 日常/任务/定时会话的沙箱根与落盘目录随用户走
        let workspace = self.user_workspace()?;
        let (uid, _) = self.current_user();
        std::fs::create_dir_all(&self.data_dir).ok();
        // stderr 落盘（append）：Runtime 告警/panic 可观测（2026-11-10 内嵌卡
        // 卡死排查——inherit 在桌面形态无处可看；stdout 是协议通道不能动）。
        // 日志留机器级根（跨用户连续，排障不必换目录翻）
        let mut err_log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.data_dir.join("bbrt.log"));
        // 落一行装配快照：网关打错口这类失配桌面形态无处可看（2026-11-23
        // 8090/8080 失配排查的根因就是看不到实际注入值），bbrt.log 即观测点
        if let Ok(ref mut f) = err_log {
            use std::io::Write as _;
            let _ = writeln!(
                f,
                "── spawn: gateway={} bin={} uid={} data={} workspace={}",
                self.gateway,
                self.bin.display(),
                uid,
                user_dir.display(),
                workspace.display()
            );
        }
        let mut child = Command::new(&self.bin);
        child
            .env("BBC_RT_DATA_DIR", user_dir)
            .env("BBC_RT_DEFAULT_WORKSPACE", &workspace)
            // 机器级目录（2026-12-02）：bbrt.log/地址索引所在，RT 只拿去拼 [Environment]
            // 的宿主目录行——agent 被问「日志/数据在哪」时直接报实际路径，不必去读
            // appData 下的地址索引（那是工作区外读，自主档会弹审批卡）
            .env("BBC_RT_MACHINE_DIR", &self.data_dir)
            // BBC_RT_GATEWAY 不再注入：2026-12-06 模型直连后运行时不读它（模型
            // 供应商经 model.providers 帧下发）；公司域 MCP 的地址走 mcp.config 装配
            // 公司域 MCP 网关（D18 §3.5：agent 经 im_history 自读会话上下文等
            // 公司域能力；命名 corp → 工具命名空间 mcp.corp.*）
            .env(
                "BBC_RT_MCP_SERVERS",
                format!("corp={}/mcp/corp", self.gateway.trim_end_matches('/')),
            )
            // D47 §1.3：用户级凭据路径——RT HTTP MCP headers ${SECRET:key} 逐请求
            // 现读（改 secrets 零重启生效）
            .env(
                "BBC_RT_SECRETS_PATH",
                user_dir.join("eco/secrets.env"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(match err_log {
                Ok(f) => Stdio::from(f),
                Err(_) => Stdio::inherit(),
            });
        // 登录 shell PATH 注入（模块注释详背景）：Finder/Dock 启动的壳 PATH
        // 缺 homebrew/nvm 等，stdio 插件的裸 `node` 断链；Windows 继承系统
        // PATH 无此问题（下方 cfg(windows) 块同款分支先例）
        #[cfg(unix)]
        shell_env::apply(&mut child);
        // Windows：GUI 父进程（windows_subsystem）启动控制台子进程，系统默认给
        // 子进程新开一个控制台窗口——登录即拉起 RT 后桌面会弹「bbrt.exe shell」
        // （2026-11-24 用户报修）。bbrt 三路 IO 全接管（stdin/stdout JSONL 管道 +
        // stderr 落 bbrt.log），窗口纯属多余——CREATE_NO_WINDOW 显式压掉
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            child.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = child.spawn().map_err(|e| format!("bbrt 启动失败: {e}"))?;
        let stdin = child.stdin.take().ok_or("stdin 不可用")?;
        let stdout = child.stdout.take().ok_or("stdout 不可用")?;
        let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>();
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let gen;
        {
            let mut p = self.shared.proc.lock().unwrap();
            // 新代（D40）：此前若有旧泵未退，其 gen 已因 kill_child/本次自增而过期
            p.gen += 1;
            p.child = Some(child);
            p.stdin = Some(write_tx);
            p.ready = false;
            gen = p.gen;
        }
        // stdin 写线程（2026-12-15）：调用方只投队列，管道写满只会堵住本线程
        // （RT 读不走时不牵连泵线程与所有等回执的调用）；管道断=进程不可用，
        // 走与 EOF 相同的 mark_down，等待方报「Runtime 已退出」而不是干等超时
        {
            let write_shared = self.shared.clone();
            let _ = std::thread::Builder::new()
                .name(format!("rt-stdin-{gen}"))
                .spawn(move || {
                    let mut out = stdin;
                    while let Ok(bytes) = write_rx.recv() {
                        if let Err(e) = out.write_all(&bytes).and_then(|_| out.flush()) {
                            crate::hlog!("[bbc-bridge] 写入 Runtime 失败: {e}");
                            write_shared.mark_down(gen);
                            return;
                        }
                    }
                    // 队列发送端全部 drop（进程换代/退出）→ 关管道
                });
        }
        // 事件泵：行读 → obo.renew 应答 / reply_to 关联 / UNT → 键名归一 → 会话缓存 → emit。
        // stream.delta 合批（2026-11-11 卡顿修复）：每 token 一条 delta emit 进
        // WebView ≈100 次/s——IPC 风暴致主线程饱和（点击无响应）且事件过载丢帧
        // （回复不完整）。同 (session, channel) 拼接文本，80ms 窗口合并 emit；
        // 非 delta 事件先 flush 保序（stream.done 后于该会话全部 delta）。
        let shared = self.shared.clone();
        let emit = self.emit.clone();
        std::thread::spawn(move || {
            const DELAY_BATCH_MS: u64 = 80;
            let mut pending: Vec<(String, String, String, u64)> = vec![]; // (sid, channel, text, seq)
            let mut last_flush = std::time::Instant::now();
            macro_rules! flush_deltas {
                () => {
                    if !pending.is_empty() {
                        pending.sort_by_key(|(_, _, _, seq)| *seq);
                        let flushed = pending.len(); // TEMP 排错：flush 计数
                        for (sid, ch, text, seq) in pending.drain(..) {
                            emit(normalize_event(
                                "stream.delta",
                                json!({ "sessionId": sid, "delta": text, "seq": seq, "channel": ch }),
                            ));
                        }
                        eprintln!("[pump] flush {flushed}"); // TEMP 排错（验收后移除；高频，不进 bbrt.log）
                        last_flush = std::time::Instant::now();
                    }
                };
            }
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                // D40 代际自检：本泵服务的 RT 已被杀停替换即退出（防旧用户尾部事件
                // 写进新用户的缓存/界面，也防 EOF 收尾清掉新 RT 的句柄）
                if !shared.is_current_gen(gen) {
                    crate::hlog!("[pump] EXIT stale-gen {gen}"); // TEMP 排错（验收后移除）
                    return;
                }
                let line = match line {
                    Ok(l) => l,
                    Err(e) => {
                        // TEMP 排错（泵静默死亡排查，验收后移除）：读错误此前静默 break
                        crate::hlog!("[pump] EXIT read-err {e}");
                        break;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                let env: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue, // 非 JSON 行（RT 侧异常输出）忽略
                };
                let msg_type = env["type"].as_str().unwrap_or("").to_string();
                // TEMP 排错：泵逐事件日志（非 delta）——泵若卡死/死亡此处停止打印
                // （高频，不进 bbrt.log，仅 dev stderr）
                if !msg_type.is_empty() && msg_type != "stream.delta" {
                    eprintln!("[pump] evt {msg_type}");
                }
                if msg_type == "runtime.ready" {
                    shared.mark_ready(gen);
                    let _ = ready_tx.send(());
                }
                if msg_type == "obo.renew" {
                    shared.answer_renew(env["id"].as_str().unwrap_or("").to_string());
                    continue;
                }
                if let Some(reply_to) = env["reply_to"].as_str() {
                    // type 在信封层——回填后等待方才判得出 RT 拒绝（见 reply_payload）
                    if shared.complete_req(reply_to, reply_payload(&env)) {
                        continue; // REQ 回执已投递
                    }
                }
                if msg_type == "stream.delta" {
                    let p = &env["payload"];
                    let sid = p["sessionId"].as_str().unwrap_or("").to_string();
                    let ch = p["channel"].as_str().unwrap_or("text").to_string();
                    let seq = p["seq"].as_u64().unwrap_or(0);
                    let text = p["delta"].as_str().unwrap_or("").to_string();
                    if let Some(slot) = pending
                        .iter_mut()
                        .find(|(s, c, _, _)| *s == sid && *c == ch)
                    {
                        slot.2.push_str(&text);
                        slot.3 = seq;
                    } else {
                        pending.push((sid, ch, text, seq));
                    }
                    if last_flush.elapsed().as_millis() as u64 >= DELAY_BATCH_MS {
                        flush_deltas!();
                    }
                    continue;
                }
                // 非 delta 事件：先冲刷缓冲保序，再喂缓存与 emit
                flush_deltas!();
                shared.apply_session_event(&msg_type, &env["payload"]);
                emit(normalize_event(&msg_type, env["payload"].clone()));
            }
            crate::hlog!("[pump] EXIT eof（bbrt stdout 关闭）"); // TEMP 排错
            if !shared.is_current_gen(gen) {
                return; // 已被新一代替换：收尾交给新泵/切换方
            }
            flush_deltas!();
            // EOF：Runtime 退出——标记 down + 壳自产 runtime.state（前端未知类型忽略）
            shared.mark_down(gen);
            emit(
                json!({ "type": "runtime.state", "session_id": null, "state": "down", "reason": "process-exited" }),
            );
        });
        Ok(ready_rx) // runtime.ready 由 ensure_running 在 initialize 发出后等待
    }

    /// REQ：ensure 运行 + 写 stdin + 等 reply_to 回执（同步阻塞——调用方均为
    /// 声明 (async) 的 Tauri 命令，跑在 async_runtime 线程池，不占主线程）。
    /// D40 归属复核：排队等 RT 期间用户被切换则作废（见 request_scope）
    ///
    /// 幂等 REQ（[`IDEMPOTENT_REQ`]）超时重试一次（2026-12-15）：RT 主循环偶发被
    /// 装配/扫描拖住时，一次性抖动不该直接变成用户可见的「操作失败」
    pub fn request(&self, msg_type: &str, payload: Value) -> Result<Value, String> {
        let scope = self.request_scope()?;
        self.ensure_running()?;
        self.check_scope(&scope)?;
        match self.request_inner(msg_type, payload.clone()) {
            Err(e) if e.contains("响应超时") && IDEMPOTENT_REQ.contains(&msg_type) => {
                self.check_scope(&scope)?;
                self.request_inner(msg_type, payload)
            }
            other => other,
        }
    }

    fn request_inner(&self, msg_type: &str, payload: Value) -> Result<Value, String> {
        self.request_with_timeout(msg_type, payload, REQ_TIMEOUT)
    }

    /// 指定回执等待上限的 REQ（运行时侧耗时可控且可能超过 REQ_TIMEOUT 的请求用，
    /// 如 model.probe）
    pub fn request_with_timeout(
        &self,
        msg_type: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = format!("h-{}", self.seq.fetch_add(1, Ordering::SeqCst) + 1);
        let (tx, rx): (mpsc::Sender<Value>, Receiver<Value>) = mpsc::channel();
        self.shared
            .proc
            .lock()
            .unwrap()
            .pending
            .insert(id.clone(), tx);
        if let Err(e) = self.write_envelope(&id, msg_type, &payload) {
            self.shared.proc.lock().unwrap().pending.remove(&id);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(payload) => Ok(payload),
            Err(RecvTimeoutError::Timeout) => {
                self.shared.proc.lock().unwrap().pending.remove(&id);
                Err(format!("Runtime 响应超时: {msg_type}"))
            }
            Err(RecvTimeoutError::Disconnected) => Err("Runtime 已退出".into()),
        }
    }

    /// fire-and-forget（model.switch 等无成对回执）；归属复核同 request（D40）
    pub fn fire(&self, msg_type: &str, payload: Value) -> Result<(), String> {
        let scope = self.request_scope()?;
        self.ensure_running()?;
        self.check_scope(&scope)?;
        self.fire_inner(msg_type, payload)
    }

    fn fire_inner(&self, msg_type: &str, payload: Value) -> Result<(), String> {
        let id = format!("h-{}", self.seq.fetch_add(1, Ordering::SeqCst) + 1);
        self.write_envelope(&id, msg_type, &payload)
    }

    fn write_envelope(&self, id: &str, msg_type: &str, payload: &Value) -> Result<(), String> {
        let env = json!({ "v": 1, "id": id, "type": msg_type, "payload": payload });
        let mut line = serde_json::to_string(&env).map_err(|e| e.to_string())?;
        line.push('\n');
        // 只投队列、不持锁写管道（见 spawn_child 的 rt-stdin 线程说明）
        let tx = {
            let p = self.shared.proc.lock().unwrap();
            p.stdin.clone()
        };
        match tx {
            Some(tx) => tx
                .send(line.into_bytes())
                .map_err(|_| "Runtime 未运行".to_string()),
            None => Err("Runtime 未运行".into()),
        }
    }

    /// 新建会话（协议口径：sessionId 由宿主生成传入）。title 可选初始标题，
    /// 缺省=「会话 {n}」占位（前端首条用户消息后 rename 派生真标题）。
    /// origin/conv_id/conv_type（2026-11-23 场景提示词）：embedded 会话带
    /// "embedded"+聊天来源，runtime 按 scene 在 SYSTEM_PROMPT 末尾注入场景段
    pub fn start_session(
        &self,
        workspace: &str,
        mode: &str,
        model: Option<&str>,
        title: Option<&str>,
        origin: Option<&str>,
        conv_id: Option<&str>,
        conv_type: Option<&str>,
    ) -> Result<String, String> {
        self.ensure_running()?;
        let n = self.seq_session.fetch_add(1, Ordering::SeqCst) + 1;
        // ID 口径对齐 zcode（2026-11-20 用户拍板）：sess_ + UUID v4（复用 D28 设备号
        // 已引入的 uuid 依赖）；进程内 seq 只留给默认标题「会话 {n}」占位编号
        let sid = format!("sess_{}", uuid::Uuid::new_v4());
        let now = now_ms();
        // workspace 与 RT 同口径归一（std::fs::canonicalize + 失败回落原串，
        // 对齐 bbrt-session manager::start）：缓存行若存对话框原始路径，而
        // session.list「缓存行优先」，FE 会拿到原始串 ≠ workspace.list 的
        // realpath → 左栏同项目裂成「目录名+绝对路径」两组（2026-11-23
        // 用户报修）。RT 端幂等 canonicalize，改传归一串不改变其行为。
        let workspace_norm = if workspace.is_empty() {
            workspace.to_string()
        } else {
            std::fs::canonicalize(workspace)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| workspace.to_string())
        };
        self.shared.sessions.lock().unwrap().push(SessionCache {
            id: sid.clone(),
            title: title
                .filter(|t| !t.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("会话 {n}")),
            workspace: workspace_norm.clone(),
            mode: mode.to_string(),
            model_override: model.map(str::to_string),
            status: "starting".into(),
            created_at: now,
            updated_at: now,
            // form 场景口径对齐 RT manager.start：origin=embedded=IM 日常对话
            form: if origin == Some("embedded") {
                "embedded".into()
            } else {
                "workbench".into()
            },
            conv_id: conv_id.map(str::to_string),
            origin: origin.map(str::to_string),
        });
        // D50 hooks：stdin bbc_user.name（记录器做身份归属；登出/空=hook 侧回落
        // git config user.name）
        let display_name_opt: Option<String> = {
            let name = self.current_user().1;
            if name.is_empty() { None } else { Some(name) }
        };
        let payload = json!({
            "sessionId": sid, "workspace": workspace_norm, "mode": mode,
            // model=直达引用 p:<供应商ID>:<模型>；None=本地默认模型（2026-12-06
            // 模型直连后无公司默认档；2026-11-26 单档化：档位载荷退役）
            "model": model, "skills": [],
            "title": title,
            // 场景来源（2026-11-23）：embedded=IM 唤起（conv_id/conv_type 常驻
            // 场景段）；任务/项目缺省（workspace 判定）
            "origin": origin,
            "convId": conv_id,
            "convType": conv_type,
            // D50 hooks：stdin bbc_user.name（记录器做身份归属；登出/空=hook 侧
            // 回落 git config user.name）
            "displayName": display_name_opt,
        });
        // REQ 失败（超时/握手）或 RT 错误回执（type=error，如 8001 活跃会话超限）
        // 都须回滚缓存行——否则列表留永久 starting 幽灵行且白占 RT 名额
        let rep = match self.request("session.start", payload) {
            Ok(v) => v,
            Err(e) => {
                self.shared.sessions.lock().unwrap().retain(|s| s.id != sid);
                return Err(e);
            }
        };
        if rep["type"] == "error" {
            self.shared.sessions.lock().unwrap().retain(|s| s.id != sid);
            let msg = rep["message"].as_str().unwrap_or("runtime error");
            return Err(format!("会话创建失败：{msg}"));
        }
        // 回执即 session.ready——RT 会话已就绪（Idle）。同步翻缓存行（与泵的
        // UNT session.ready 幂等双路径），避免并发 session_list 读到 starting
        {
            let mut sessions = self.shared.sessions.lock().unwrap();
            if let Some(row) = sessions.iter_mut().find(|s| s.id == sid) {
                row.status = "idle".into();
                row.updated_at = now_ms();
            }
        }
        Ok(sid)
    }

    /// 会话重命名（session.rename REQ 落库 + 宿主缓存行同步——
    /// list_sessions 缓存行优先，不同步会盖掉库内新标题）
    pub fn rename_session(&self, session_id: &str, title: &str) -> Result<Value, String> {
        let rep = self.request(
            "session.rename",
            json!({ "sessionId": session_id, "title": title }),
        )?;
        if rep["type"] == "error" {
            let msg = rep["message"].as_str().unwrap_or("runtime error");
            return Err(format!("重命名失败：{msg}"));
        }
        let final_title = rep["title"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| title.trim().to_string());
        let now = now_ms();
        if let Some(row) = self
            .shared
            .sessions
            .lock()
            .unwrap()
            .iter_mut()
            .find(|s| s.id == session_id)
        {
            row.title = final_title.clone();
            row.updated_at = now;
        }
        Ok(json!({ "ok": true, "title": final_title }))
    }

    /// 会话删除（2026-11-24 工作台需求）：session.delete REQ + 宿主缓存行移除
    /// （list_sessions 缓存行优先于持久列表——不清则重启前列表仍见该行）
    pub fn delete_session(&self, session_id: &str) -> Result<(), String> {
        let rep = self.request("session.delete", json!({ "sessionId": session_id }))?;
        if rep["type"] == "error" {
            let msg = rep["message"].as_str().unwrap_or("runtime error");
            return Err(format!("删除失败：{msg}"));
        }
        self.shared
            .sessions
            .lock()
            .unwrap()
            .retain(|s| s.id != session_id);
        Ok(())
    }

    /// 会话存储占用统计（2026-12-28「会话清理」推荐）：session.storage REQ →
    /// session.storage.result。逐会话事件条数 + payload 字节（壳侧清理面板据此
    /// 挑候选、排序与估释放量；点开面板才拉，不进会话列表常驻）
    pub fn session_storage(&self) -> Result<Value, String> {
        let rep = self.request("session.storage", json!({}))?;
        if rep["type"] == "error" {
            let msg = rep["message"].as_str().unwrap_or("runtime error");
            return Err(format!("读取会话占用失败：{msg}"));
        }
        Ok(rep)
    }

    /// 回收库空闲页（2026-12-28「会话清理」）：store.vacuum REQ → store.vacuum.result。
    /// 会话删除后调用，VACUUM 同步阻塞、耗时随库大小增长——独立给 120s 上限
    pub fn vacuum_store(&self) -> Result<Value, String> {
        let scope = self.request_scope()?;
        self.ensure_running()?;
        self.check_scope(&scope)?;
        let rep = self.request_with_timeout("store.vacuum", json!({}), Duration::from_secs(120))?;
        if rep["type"] == "error" {
            let msg = rep["message"].as_str().unwrap_or("runtime error");
            return Err(format!("整理数据库失败：{msg}"));
        }
        Ok(rep)
    }

    /// 权限模式切换：本地会话行即时更新（UI 一致性）+ session.set_mode 下发
    /// runtime（补协议缺口——此前只本地记录，门控恒按 session.start 时的模式，
    /// 中途切档不生效）。mode 先校验，非法值不落本地也不下发
    pub fn set_mode(&self, session_id: &str, mode: &str) -> Result<(), String> {
        if !matches!(mode, "ask" | "auto-edit" | "full-auto") {
            return Err(format!("未知权限模式: {mode}"));
        }
        let now = now_ms();
        if let Some(row) = self
            .shared
            .sessions
            .lock()
            .unwrap()
            .iter_mut()
            .find(|s| s.id == session_id)
        {
            row.mode = mode.to_string();
            row.updated_at = now;
        }
        self.fire(
            "session.set_mode",
            json!({ "sessionId": session_id, "mode": mode }),
        )
    }

    /// 紧急停止：杀 Runtime + 未决 REQ 全部失败（D09 §4.6）。持 spawn_lock——
    /// 不与正在握手的 ensure_running 抢同一进程句柄
    pub fn emergency_stop(&self) -> Value {
        let _guard = self.shared.spawn_lock.lock().unwrap();
        let cancelled = self.shared.proc.lock().unwrap().pending.len() as u64;
        let killed = if self.shared.kill_child() { 1u64 } else { 0u64 };
        self.shared.halted.store(true, Ordering::SeqCst);
        json!({ "killed_pids": killed, "cancelled_requests": cancelled })
    }
}

/// 用户目录名（D40）：`u-{uid}`。uid 即服务端 users.id（2026-11-30 起为 UUIDv7
/// 字符串，36 字符带连字符；旧版为十进制序号串，存量安装老目录属 D40 零迁移语义
/// 不再读取）；仍做白名单校验防异常值进路径——分隔符/控制字符/盘符冒号等一律拒
/// （调用方按未登录处理，不落盘）。空 uid=未登录
fn user_dir_name(uid: &str) -> Result<String, String> {
    if uid.is_empty() {
        return Err(NOT_LOGGED_IN.into());
    }
    let legal = uid.len() <= 64
        && uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if legal {
        Ok(format!("u-{uid}"))
    } else {
        Err(format!(
            "用户标识非法，无法定位数据目录（长度 {}）",
            uid.len()
        ))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// D19 session.list 持久行 camelCase → FE snake_case（mapSession 口径）：
/// modelOverride→model_override 等五个复合键重命名，其余原样透传
/// （form 同名直达；convId→conv_id 2026-12-01 场景贯通新增）
fn camel_to_snake_session(row: &Value) -> Value {
    let mut out = row.clone();
    for (from, to) in [
        ("modelOverride", "model_override"),
        ("createdAt", "created_at"),
        ("updatedAt", "updated_at"),
        ("endedAt", "ended_at"),
        ("convId", "conv_id"),
    ] {
        if let Some(v) = row.get(from) {
            out[to] = v.clone();
        }
        out.as_object_mut().map(|m| m.remove(from));
    }
    out
}

/// bbrt 二进制解析：BBC_RT_BIN → 生产 exe 同目录 sidecar（externalBin 命名
/// bbrt-<target-triple>[.exe]）→ workspace 内 target/{debug,release} → bundle binaries/
fn resolve_bbrt_bin() -> PathBuf {
    if let Ok(p) = std::env::var("BBC_RT_BIN") {
        return PathBuf::from(p);
    }
    // 生产：Tauri externalBin 把 sidecar 随 main exe 同目录分发。NSIS 安装落名
    // 剥 triple（实测 E:\BaobaoChat\bbrt.exe），带 triple 名兜底（.app bundle 等）；
    // 都没有再走 dev 路径，由 exists 检查给出引导
    if let Ok(exe) = std::env::current_exe() {
        let exe_ext = if cfg!(windows) { ".exe" } else { "" };
        let dir = exe.parent().unwrap_or(Path::new("."));
        let plain = dir.join(format!("bbrt{exe_ext}"));
        if plain.exists() {
            return plain;
        }
        let sidecar = dir.join(sidecar_file_name());
        if sidecar.exists() {
            return sidecar;
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")); // client/src-tauri
                                                              // Windows 产物带 .exe（与 sidecar_file_name 同规则）；不补后缀 exists 恒 false，
                                                              // Windows 移植后 dev 路径实际可用，漏后缀会误报「二进制不存在」
    let exe_ext = if cfg!(windows) { ".exe" } else { "" };
    for rel in [
        "../../agent/target/debug/bbrt",
        "../../agent/target/release/bbrt",
        "binaries/bbrt",
    ] {
        let p = manifest.join(format!("{rel}{exe_ext}"));
        if p.exists() {
            return p;
        }
    }
    manifest.join(format!("../../agent/target/debug/bbrt{exe_ext}"))
}

/// externalBin 打包产物名（build.rs 注入 triple；Windows 再补 .exe 后缀）
fn sidecar_file_name() -> String {
    let ext = if cfg!(windows) { ".exe" } else { "" };
    format!("bbrt-{}{}", env!("BBC_TARGET_TRIPLE"), ext)
}

/// UNT payload 键名归一（协议 camelCase → FE agent://event 期望 snake_case；
/// risk wire 枚举 low|medium|high → FE low|mid|high）。type 顶层补挂。
pub fn normalize_event(msg_type: &str, payload: Value) -> Value {
    let mut out = snake_keys(payload);
    if let Some(obj) = out.as_object_mut() {
        obj.insert("type".into(), Value::String(msg_type.to_string()));
        if let Some(risk) = obj.get_mut("risk") {
            if risk.as_str() == Some("medium") {
                *risk = Value::String("mid".into());
            }
        }
    }
    out
}

/// 递归 camelCase → snake_case（sessionId→session_id/filesChanged→files_changed）
pub fn snake_keys(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                out.insert(camel_to_snake(&k), snake_keys(val));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(snake_keys).collect()),
        other => other,
    }
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

// ── MCP 装配器（D22 §5.3 / L3 + D26 §4 个人第三源）──
//
// 三源合并产出 mcp.config 全量 wire（camelCase，与协议 McpServerWire 对齐）：
//   1. 系统级：corp（HTTP 网关，env 同源口径——RT 启动 env 兜底，本装配覆盖）；
//   2. 插件级：各启用插件 activeVersion 目录的 .mcp.json（或 plugin.json 内联
//      mcpServers——string 路径/内联对象双形态，与服务端 Go 校验器同口径）；
//   3. 个人级（D26）：用户自配 eco/mcp/personal.json（stdio/HTTP 双形态，
//      secret 值钥匙串合并——mcp_commands::read_personal_servers）。
// `${PLUGIN_ROOT}`（及生态别名 `${CLAUDE_PLUGIN_ROOT}`）替换为版本目录绝对
// 路径（装配时静态替换）；身份变量
// （${BBC_USER_TOKEN}/${CONFIG:*}）随 L4 在 RT 调用层动态注入——HTTP
// headers 本层暂丢弃（TransportConfig::Http 尚无自定义头，登记 L4）。
// server 名冲突：系统级 > 插件级 > 个人级，同名跳过（防劫持 corp 命名空间、
// 防个人顶替插件）。

/// 受众集合提取 + 合法性预检（与服务端 agentjwt::ValidAudience 同规则：保留名
/// bbc-corp/bbc-aigw + 带 host 的 http(s) URL。bbc-aigw 自 2026-12-06 起不再是
/// 新客户端的常驻受众——模型通道不走票；保留名仍合法是给显式声明它的旧插件留的
/// 口子）。防御性过滤的必要性：服务端 IssueOBO 对 audiences 整批校验齐进齐出，
/// 单个非法 aud 会 1015 拒整签——常驻 bbc-corp 一起失票，公司域 MCP 全部 401
/// （2026-11-26 phebs 0.2.0 真机事故：x-bbc-auth 未声明 audience，装配按
/// 「受众=server url」注入目的地地址，彼时 http:// 被格式闸拒）。过滤后坏目的
/// 地个体失票（调用诚实 401），不再毒化整批；非法不静默，stderr 点名来源。
/// 2026-11-26 拍板修订：http 放行（内网明文目的地为主流形态，主 token 同走
/// 明文 http，原「票不可明文出站」仅拦 agent 票属威胁模型错位）；暂不限私网，
/// 未来收紧时与服务端同批改。
fn collect_audiences(servers: &[Value]) -> Vec<(String, Vec<String>)> {
    let mut auds = Vec::new();
    for srv in servers {
        let (Some(aud), Some(scope)) = (
            srv["transport"]["auth"]["audience"].as_str(),
            srv["transport"]["auth"]["scope"].as_array(),
        ) else {
            continue; // 无 auth 声明的 server 不进受众集合
        };
        let url_ok = (aud.starts_with("https://") && aud.len() > 8)
            || (aud.starts_with("http://") && aud.len() > 7);
        let legal = aud == "bbc-corp" || aud == "bbc-aigw" || url_ok;
        if !legal {
            let who = srv["meta"]["pluginId"]
                .as_str()
                .or_else(|| srv["name"].as_str())
                .unwrap_or("?");
            crate::hlog!(
                "[bbc-bridge] 受众 '{aud}' 非法（{who}）：服务端仅签 http(s):// URL 与保留名 bbc-corp/bbc-aigw，已从换票清单剔除（该目的地调用将 401，不影响其它受众）"
            );
            continue;
        }
        let sc: Vec<String> = scope
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect();
        auds.push((aud.to_string(), sc));
    }
    auds
}

fn assemble_mcp_servers(
    data_dir: &std::path::Path,
    gateway: &str,
    user: &(String, String),
    local: Option<(u16, String)>,
) -> Vec<Value> {
    let mut out = vec![json!({
        "name": "corp",
        "transport": {
            "kind": "http",
            "baseUrl": format!("{}/mcp/corp", gateway.trim_end_matches('/')),
            // D38 单票制：corp 收编保留逻辑受众（与服务端 platform/agentjwt 同值）
            "auth": { "type": "obo", "audience": "bbc-corp", "scope": [] }
        },
        "meta": { "source": "corp" }
    })];
    let mut taken: Vec<String> = vec!["corp".into()];
    // B3：系统级第二位=壳本地工具面（/mcp/local，schedule_*）；token 每次
    // 装配轮换，独立于 D30 外部 token——插件/个人不得顶替 local 命名空间
    if let Some((port, token)) = local {
        out.push(json!({
            "name": "local",
            "transport": {
                "kind": "http",
                "baseUrl": format!("http://127.0.0.1:{port}/mcp/local"),
                "headers": { "Authorization": format!("Bearer {token}") }
            },
            "meta": { "source": "local" }
        }));
        taken.push("local".into());
    }

    let plugins_dir = data_dir.join("eco/plugins");
    // D47 §1：用户级凭据——本源读一次，stdio 全量并入 + ${SECRET:key} 替换共用
    let secrets = read_secrets_env(&data_dir.join("eco/secrets.env"));
    let Ok(rd) = std::fs::read_dir(&plugins_dir) else {
        append_personal(data_dir, &mut out, &mut taken, user, &secrets);
        return out;
    };
    let mut ids: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    ids.sort();
    for id in ids {
        let base = plugins_dir.join(&id);
        let Ok(state) = std::fs::read_to_string(base.join("plugin-state.json")) else {
            continue;
        };
        let Ok(sv) = serde_json::from_str::<Value>(&state) else {
            continue;
        };
        if !sv.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            continue;
        }
        let Some(ver) = sv.get("activeVersion").and_then(Value::as_str) else {
            continue;
        };
        if ver.is_empty() {
            continue;
        }
        let ver_dir = base.join(ver);
        let Some(mcp_doc) = read_plugin_mcp_doc(&ver_dir) else {
            continue;
        };
        let Some(servers) = mcp_doc.get("mcpServers").and_then(Value::as_object) else {
            continue;
        };
        let root = ver_dir.display().to_string();
        for (name, def) in servers {
            if taken.contains(name) {
                crate::hlog!(
                    "[bbc-bridge] 插件 {id} MCP server 名 '{name}' 与系统级/先到冲突，跳过"
                );
                continue;
            }
            match mcp_server_wire(
                name,
                def,
                &root,
                &base.join("data").display().to_string(),
                user,
                &secrets,
            ) {
                Some(mut w) => {
                    taken.push(name.clone());
                    // 来源元数据（list_plugins 自省面：agent 据此答"装了什么插件"）
                    w["meta"] = json!({
                        "source": "plugin",
                        "pluginId": id,
                        "pluginName": read_plugin_display_name(&ver_dir).unwrap_or_else(|| id.clone()),
                        "version": ver,
                    });
                    // MCP 认证（2026-12-27 用户拍板）：作者声明只当默认值——每个 HTTP
                    // server 的认证方式由用户在配置页显式选择（identity=注入统一身份
                    // 票据 / header=自定义请求头引用 secrets.env / none=不认证）。
                    // 只有用户显式配置过（plugin-state.json 的 mcpAuth）才覆盖作者声明；
                    // 没配过一律保持 mcp_server_wire 原样（不伤存量插件），旧插件级开关
                    // useIdentity 继续作兼容。受众随全量装配进 Shared.audiences → 换票链自动覆盖
                    let use_identity = sv
                        .get("useIdentity")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let configured = sv.get("mcpAuth").and_then(|m| m.get(name));
                    if configured.is_some() {
                        let auth = effective_mcp_auth(&auth_probe(def), configured, false);
                        apply_mcp_auth(&mut w, &auth);
                    } else if use_identity
                        && w["transport"]["kind"] == "http"
                        && w["transport"]["auth"].is_null()
                    {
                        if let Some(url) = w["transport"]["baseUrl"].as_str() {
                            w["transport"]["auth"] =
                                json!({ "type": "obo", "audience": url, "scope": [] });
                        }
                    }
                    out.push(w);
                }
                None => crate::hlog!(
                    "[bbc-bridge] 插件 {id} MCP server '{name}' 定义非法（缺 command/url），跳过"
                ),
            }
        }
    }
    append_personal(data_dir, &mut out, &mut taken, user, &secrets);
    out
}

/// 个人第三源（D26 §4）：启用的自配 server 追加（corp>插件>个人——同名
/// 跳过防顶替）；`${BBC_USER_ID/NAME}` 经 mcp_server_wire 照常静态替换、
/// TOKEN 留 RT 动态（无 PLUGIN_ROOT/PLUGIN_DATA 语义——个人面不使用；${CONFIG:} 与 ${SECRET:} 同池解析 secrets.env；
/// D47：secrets env 全量并入与 ${SECRET:key} 替换同插件面）
fn append_personal(
    data_dir: &std::path::Path,
    out: &mut Vec<Value>,
    taken: &mut Vec<String>,
    user: &(String, String),
    secrets: &[(String, String)],
) {
    // 钥匙串账号带 uid 前缀（D40）：secret 合并按当前用户查
    for (name, def) in crate::mcp_commands::read_personal_servers(data_dir, &user.0) {
        if taken.contains(&name) {
            crate::hlog!("[bbc-bridge] 个人 MCP server 名 '{name}' 与系统级/插件级冲突，跳过");
            continue;
        }
        match mcp_server_wire(&name, &def, "", "", user, secrets) {
            Some(mut w) => {
                taken.push(name.clone());
                w["meta"] = json!({ "source": "personal" });
                out.push(w);
            }
            None => {
                crate::hlog!(
                    "[bbc-bridge] 个人 MCP server '{name}' 定义非法（缺 command/url），跳过"
                )
            }
        }
    }
}

/// 插件展示名（bbc.displayName 优先——中文人类可读名；缺省回落 plugin.json
/// 三目录名规范的 name 字段；list_plugins 自省面用）
fn read_plugin_display_name(ver_dir: &std::path::Path) -> Option<String> {
    for dir in [".bbc-plugin", ".claude-plugin", ".zcode-plugin"] {
        let Ok(text) = std::fs::read_to_string(ver_dir.join(dir).join("plugin.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(dn) = v
            .get("bbc")
            .and_then(|b| b.get("displayName"))
            .and_then(Value::as_str)
        {
            if !dn.trim().is_empty() {
                return Some(dn.trim().to_string());
            }
        }
        if let Some(name) = v.get("name").and_then(Value::as_str) {
            if !name.trim().is_empty() {
                return Some(name.trim().to_string());
            }
        }
    }
    None
}

/// 插件 MCP 定义读取：.mcp.json 文件优先；缺省回落 plugin.json（三目录名）
/// 的 mcpServers 字段（string=路径 → 读该文件；object=内联——包一层
/// {"mcpServers": ...} 归一）。pub(crate)：plugin_local_state 配置项发现复用
pub(crate) fn read_plugin_mcp_doc(ver_dir: &std::path::Path) -> Option<Value> {
    if let Ok(text) = std::fs::read_to_string(ver_dir.join(".mcp.json")) {
        return serde_json::from_str(&text).ok();
    }
    for dir in [".bbc-plugin", ".claude-plugin", ".zcode-plugin"] {
        let Ok(text) = std::fs::read_to_string(ver_dir.join(dir).join("plugin.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        match v.get("mcpServers") {
            Some(Value::String(rel)) => {
                let p = ver_dir.join(rel.trim_start_matches("./"));
                if let Ok(t) = std::fs::read_to_string(&p) {
                    return serde_json::from_str(&t).ok();
                }
            }
            Some(obj @ Value::Object(_)) => return Some(json!({ "mcpServers": obj })),
            _ => {}
        }
    }
    None
}

/// 用户级凭据读取（D47 §1）——壳侧内联实现（壳不依赖 agent crates，sidecar
/// 独立构建）。语义与 agent/crates/bbrt-sec/src/secrets.rs::load **同源锁定**：
/// `.env` 标准（KEY=value、# 整行注释、export 前缀、单双引号剥除、失败行跳过、
/// 行内 # 不截断）。两实现改动必须同步。
pub(crate) fn read_secrets_env(path: &std::path::Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let body = t.strip_prefix("export ").unwrap_or(t);
        let Some(eq) = body.find('=') else {
            continue;
        };
        let key = body[..eq].trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let mut value = body[eq + 1..].trim().to_string();
        if value.len() >= 2 {
            let b = value.as_bytes();
            if (b[0] == b'"' && b[b.len() - 1] == b'"')
                || (b[0] == b'\'' && b[b.len() - 1] == b'\'')
            {
                value = value[1..value.len() - 1].to_string();
            }
        }
        out.push((key.to_string(), value));
    }
    out
}

/// 单 server 定义 → wire（D22 §6.1/L4 变量族——装配层静态替换：
/// `${PLUGIN_ROOT}` 版本目录（生态别名 `${CLAUDE_PLUGIN_ROOT}` 同义——
/// Claude Code/zcode 包按规范用它定位脚本）/ `${PLUGIN_DATA}` 插件数据目录
/// （D47 §2：`eco/plugins/<id>/data`，版本无关）/ `${BBC_USER_ID}`·`${BBC_USER_NAME}`
/// 当前登录用户 / `${CONFIG:key}` 声明键值（与 SECRET 同池——secrets.env）/
/// `${SECRET:key}` 用户级凭据（D47 §1：stdio 装配期替换；HTTP headers 保留占位——
/// RT 调用层逐请求替换，secrets 变更零重启）。stdio env 另**全量并入** secrets
/// （用户显式 env 同键优先——显式声明覆盖隐式全量）。
/// **统一身份（D38 §5）**：`x-bbc-auth:{type:"obo"[,scope]}` 声明 → wire 带
/// auth（audience=该 server url，宿主显式填、RT 不推导）；**旧写法归一**（拍板 12）：
/// headers 含 `${BBC_USER_TOKEN}` 等价统一身份（headers 路径 CONFIG 替换后保留
/// 占位——配置值填平台凭证经 `${CONFIG:key}` 引用同样触发归一，组合链 2026-11-26
/// 打通；RT 调用层按受众票替换该占位，效果与自动 Bearer 等价）。**stdio 声明统一身份 → 拒装**
/// （拍板 8：管道内无验证方，令牌不进子进程）。个人面（D26 §6）复用：
/// plugin_root/plugin_data 传空串）
pub(crate) fn mcp_server_wire(
    name: &str,
    def: &Value,
    plugin_root: &str,
    plugin_data: &str,
    user: &(String, String),
    secrets: &[(String, String)],
) -> Option<Value> {
    // keep_token：HTTP headers 路径替换 CONFIG 后保留 ${BBC_USER_TOKEN} 与
    // ${SECRET:key} 占位（RT 调用层逐请求动态替换——凭据轮换零重启）——配置值填
    // 平台凭证经 ${CONFIG:key} 引用进 header 的组合链在此打通；stdio
    // （command/args/env）TOKEN 剥空（拍板 8：令牌不进子进程）、SECRET 现替换
    // （凭据进子进程 env 是 D47 的设计本体）
    let subst_static = |s: &str, keep_token: bool| -> String {
        // 根路径变量两写法同义：bbc 原生 ${PLUGIN_ROOT} + 生态标准
        // ${CLAUDE_PLUGIN_ROOT}（Claude Code/zcode 插件规范变量名——生态包
        // stdio server 以它定位脚本，不补认则字面量路径传入 server 起不来）
        let mut out = s.replace("${PLUGIN_ROOT}", plugin_root);
        out = out.replace("${CLAUDE_PLUGIN_ROOT}", plugin_root);
        out = out.replace("${PLUGIN_DATA}", plugin_data);
        out = out.replace("${BBC_USER_ID}", &user.0);
        out = out.replace("${BBC_USER_NAME}", &user.1);
        // D47 §3.3：Rust 原生二进制按 bin/<target-triple>/ 分目录分发，装配期替换为
        // 当前三元组（build.rs 注入 cargo TARGET——与 sidecar bbrt-<triple> 同源）
        out = out.replace("${BBC_TARGET}", env!("BBC_TARGET_TRIPLE"));
        // CONFIG:key——声明键值与 SECRET 同池（2026-12-27 收敛：配置页写
        // secrets.env），查同一张表（缺键保留占位符——外部系统收到 401 比伪值诚实）
        if out.contains("${CONFIG:") {
            let mut replaced = out.clone();
            for (k, v) in secrets {
                let pat = format!("${{CONFIG:{k}}}");
                replaced = replaced.replace(&pat, v);
            }
            out = replaced;
        }
        // SECRET 变量族现替换（占位形态见下方替换循环）；HTTP headers 保留占位（逐请求替换）。
        // 缺键保留占位原文——外部系统收到 401 比伪值诚实（同 CONFIG 口径）
        if !keep_token && out.contains("${SECRET:") {
            for (k, v) in secrets {
                let pat = format!("${{SECRET:{k}}}");
                out = out.replace(&pat, v);
            }
        }
        if keep_token {
            out
        } else {
            // stdio 约定：TOKEN 不进子进程 env（HTTP-only）
            out.replace("${BBC_USER_TOKEN}", "")
        }
    };
    // D38 拍板 8：stdio 永不需要令牌——声明统一身份直接拒装（发布校验双保险，
    // 装配器为最后一道）
    if def.get("command").is_some() && def.get("x-bbc-auth").is_some() {
        crate::hlog!(
            "[bbc-bridge] MCP server '{name}' 为 stdio 形态却声明 x-bbc-auth（D38：stdio 永不需要令牌），拒装"
        );
        return None;
    }
    if let Some(cmd) = def.get("command").and_then(Value::as_str) {
        let args: Vec<String> = def
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| subst_static(s, false))
                    .collect()
            })
            .unwrap_or_default();
        let env = match def.get("env").and_then(Value::as_object) {
            Some(m) => m
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        Value::String(subst_static(&v.to_string().trim_matches('"'), false)),
                    )
                })
                .collect::<serde_json::Map<String, Value>>(),
            None => serde_json::Map::new(),
        };
        // D47 §1.3：secrets 全量并入 stdio env——先放凭据、后放用户声明
        // （Map insert 覆盖同名=显式声明优先于隐式全量）
        let mut env_final: serde_json::Map<String, Value> = secrets
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        for (k, v) in env {
            env_final.insert(k, v);
        }
        return Some(json!({
            "name": name,
            "transport": { "kind": "stdio", "command": subst_static(cmd, false), "args": args, "env": env_final }
        }));
    }
    if let Some(url) = def.get("url").and_then(Value::as_str) {
        // url 恒取清单值（2026-12-27 拍板：MCP 定义包定死，用户侧覆盖废止——
        // secrets.env 里遗留的 bbc.urlOverride.* 键不再生效；D38 禁变量不变）
        // headers：CONFIG 静态替换，${BBC_USER_TOKEN} 恒保留（RT 调用层动态替换）
        // ——含占位符的原文不再跳过 CONFIG 替换（混写与配置值引用组合链都通）
        let headers = match def.get("headers").and_then(Value::as_object) {
            Some(m) => m
                .iter()
                .map(|(k, v)| {
                    let raw = v.to_string().trim_matches('"').to_string();
                    (k.clone(), Value::String(subst_static(&raw, true)))
                })
                .collect::<serde_json::Map<String, Value>>(),
            None => serde_json::Map::new(),
        };
        // 统一身份（D38 §5）：显式 x-bbc-auth 优先；旧 headers TOKEN 写法归一（拍板 12）。
        // 受众=该 server url（目的地即受众）；scope 声明透传（空=服务端按用户全量签）
        let legacy = headers.values().any(|v| {
            v.as_str()
                .map_or(false, |s| s.contains("${BBC_USER_TOKEN}"))
        });
        let auth = def.get("x-bbc-auth").map(|a| {
            let scope = a
                .get("scope")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            json!({ "type": "obo", "audience": url, "scope": scope })
        });
        let auth = match auth {
            Some(a) => Some(a),
            None if legacy => {
                // 拍板 12 归一：旧插件零修改升级（headers 原样保留——RT 按受众票替换占位）
                Some(json!({ "type": "obo", "audience": url, "scope": [] }))
            }
            None => None,
        };
        let mut transport = json!({ "kind": "http", "baseUrl": url, "headers": headers });
        if let Some(a) = auth {
            transport["auth"] = a;
        }
        return Some(json!({
            "name": name,
            "transport": transport
        }));
    }
    None
}

/// 凭据位请求头（精确名单，避免把 `X-Base: ${CONFIG:url}` 这类普通头误判）
const AUTH_HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "private-token",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-access-token",
    "x-token",
];

/// 凭据类请求头判定（MCP 认证三态）：值引用平台令牌/用户凭据，或头名本身
/// 就是凭据位。用户改了认证方式要覆盖作者声明时，据此挑出被换掉的那些
pub(crate) fn is_auth_header(name: &str, value: &str) -> bool {
    value.contains("${BBC_USER_TOKEN}")
        || value.contains("${SECRET:")
        || AUTH_HEADER_NAMES.contains(&name.to_ascii_lowercase().as_str())
}

/// 取占位符键名（首个匹配；prefix 含 `${` 与结尾冒号，如 `"${SECRET:"`）
fn placeholder_key(value: &str, prefix: &str) -> Option<String> {
    let start = value.find(prefix)? + prefix.len();
    let rest = &value[start..];
    let end = rest.find('}')?;
    let key = &rest[..end];
    (!key.is_empty()).then(|| key.to_string())
}

/// 某 server 的有效认证态：用户配置优先，未配置则按作者声明/旧开关推导。
/// 返回 `{mode, headerName?, envKey?, custom?}`——配置页渲染与装配同一判据
/// （identity=统一身份票据，header=自定义请求头引用 secrets.env，none=不认证）
pub(crate) fn effective_mcp_auth(
    w: &Value,
    configured: Option<&Value>,
    use_identity: bool,
) -> Value {
    if w["transport"]["kind"] != "http" {
        return json!({ "mode": "none" });
    }
    if let Some(c) = configured {
        let mode = c.get("mode").and_then(Value::as_str).unwrap_or("");
        if matches!(mode, "identity" | "header" | "none") {
            let mut out = json!({ "mode": mode, "custom": true });
            if mode == "header" {
                out["headerName"] = json!(c
                    .get("headerName")
                    .and_then(Value::as_str)
                    .unwrap_or("Authorization"));
                out["envKey"] = json!(c.get("envKey").and_then(Value::as_str).unwrap_or(""));
                // 值来源（配置页回填用）：config=选了已有配置项，literal=直接填
                out["valueFrom"] = json!(if c.get("valueFrom").and_then(Value::as_str) == Some("literal") {
                    "literal"
                } else {
                    "config"
                });
            }
            return out;
        }
    }
    // 作者声明（装配期已归一成 transport.auth）→ 统一身份
    if !w["transport"]["auth"].is_null() {
        return json!({ "mode": "identity" });
    }
    if let Some(headers) = w["transport"]["headers"].as_object() {
        for (name, v) in headers {
            let Some(val) = v.as_str() else { continue };
            if val.contains("${BBC_USER_TOKEN}") {
                return json!({ "mode": "identity" });
            }
            if is_auth_header(name, val) {
                // 凭据引用键（SECRET 优先，其次 CONFIG）；作者写死字面量时为空——
                // UI 据此让用户重新指定值来源（保存前必选项）
                let key = placeholder_key(val, "${SECRET:")
                    .or_else(|| placeholder_key(val, "${CONFIG:"))
                    .unwrap_or_default();
                return json!({ "mode": "header", "headerName": name, "envKey": key, "valueFrom": "config" });
            }
        }
    }
    if use_identity {
        return json!({ "mode": "identity" });
    }
    json!({ "mode": "none" })
}

/// 原始 mcp 定义 → effective_mcp_auth 认的 wire 形状（占位符原样不替换：
/// 推导只看占位形态不看值——装配后 CONFIG 已被换掉就看不出是凭据引用）
pub(crate) fn auth_probe(def: &Value) -> Value {
    let kind = if def.get("url").is_some() { "http" } else { "stdio" };
    json!({ "transport": {
        "kind": kind,
        "baseUrl": def.get("url").cloned().unwrap_or(Value::Null),
        "headers": def.get("headers").cloned().unwrap_or_else(|| json!({})),
        "auth": if def.get("x-bbc-auth").is_some() {
            json!({ "type": "obo" })
        } else {
            Value::Null
        },
    } })
}

/// 把认证态落到 HTTP wire：先清掉作者写的凭据类 header（用户选择是覆盖不是
/// 追加），再按 mode 生成——identity 走 transport.auth（RT 逐请求注入 Bearer），
/// header 走 `${SECRET:key}`（RT 逐请求现读 secrets.env，改值即时生效）
pub(crate) fn apply_mcp_auth(w: &mut Value, auth: &Value) {
    if w["transport"]["kind"] != "http" {
        return;
    }
    let mode = auth.get("mode").and_then(Value::as_str).unwrap_or("none");
    if let Some(headers) = w["transport"]["headers"].as_object_mut() {
        headers.retain(|name, v| !is_auth_header(name, v.as_str().unwrap_or("")));
    }
    let scope = w["transport"]["auth"]
        .get("scope")
        .cloned()
        .unwrap_or_else(|| json!([]));
    match mode {
        "identity" => {
            let Some(url) = w["transport"]["baseUrl"].as_str().map(str::to_string) else {
                return;
            };
            w["transport"]["auth"] = json!({ "type": "obo", "audience": url, "scope": scope });
        }
        "header" => {
            let name = auth
                .get("headerName")
                .and_then(Value::as_str)
                .unwrap_or("Authorization");
            let Some(key) = auth
                .get("envKey")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
            else {
                return;
            };
            if !w["transport"]["headers"].is_object() {
                w["transport"]["headers"] = json!({});
            }
            if let Some(headers) = w["transport"]["headers"].as_object_mut() {
                headers.insert(name.to_string(), json!(format!("${{SECRET:{key}}}")));
            }
            // 自带 token 的请求头会压掉自动 Bearer（RT 侧同口径）——不声明 auth
            if let Some(t) = w["transport"].as_object_mut() {
                t.remove("auth");
            }
        }
        _ => {
            if let Some(t) = w["transport"].as_object_mut() {
                t.remove("auth");
            }
        }
    }
}

#[cfg(unix)]
mod shell_env {
    use std::collections::HashSet;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;
    use std::time::Duration;

    /// 交互初始化脚本挂死保护（重 zshrc/p10k 场景）：超时 kill 回退现状
    const TIMEOUT: Duration = Duration::from_secs(5);

    /// 输出分界标记：常量随机尾不可猜 + 解析取最后一个匹配行，双保险防
    /// 欢迎信息偶然碰瓷
    const MARKER: &str = "BBC_SHELL_ENV_SNAPSHOT_MARKER_7F3A";

    /// 快照产物（合并后的 PATH）；None=解析失败，同样缓存（本进程内不再重试）
    static MERGED: OnceLock<Option<String>> = OnceLock::new();

    /// 注入入口：spawn_child 的 env 链上调用
    pub fn apply(cmd: &mut Command) {
        if let Some(path) = MERGED.get_or_init(resolve).as_ref() {
            cmd.env("PATH", path);
        }
    }

    fn resolve() -> Option<String> {
        // 排障逃生口：一键禁用（行为回退现状）
        if std::env::var("BBC_RT_SHELL_SNAPSHOT").ok().as_deref() == Some("0") {
            return None;
        }
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let output = run_shell(&shell)?;
        let snapshot = parse_after_marker(&output)?
            .into_iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v)?;
        Some(merge_path(
            &snapshot,
            &std::env::var("PATH").unwrap_or_default(),
        ))
    }

    /// 登录 shell 快照：参数分开传（dash 不认 bundled 短参）；脚本
    /// `echo; env` 分号语法在 zsh/bash/fish/sh 通用。主线程拿走 stdout
    /// 交读线程，超时 kill+收尸（读线程随后 EOF 自然退出，无死锁无僵尸）。
    pub fn run_shell(shell: &str) -> Option<String> {
        let script = format!("echo {MARKER}; env");
        let mut child = Command::new(shell)
            .args(["-l", "-i", "-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut buf = String::new();
            let read = stdout.read_to_string(&mut buf).is_ok().then_some(buf);
            let _ = tx.send(read); // 主线程已超时返回则丢弃
        });
        match rx.recv_timeout(TIMEOUT) {
            Ok(out) => {
                let _ = child.wait(); // 收尸
                out
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        }
    }

    /// marker 之后的 env 行解析为 (KEY, VALUE)。非法行（多行值的续行、
    /// 噪声残段）跳过；无 marker 返回 None。
    pub fn parse_after_marker(output: &str) -> Option<Vec<(String, String)>> {
        let lines: Vec<&str> = output.lines().collect();
        let idx = lines.iter().rposition(|l| l.trim() == MARKER)?;
        let mut out = Vec::new();
        for line in lines.iter().skip(idx + 1) {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let head_ok = k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
            let body_ok = k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if head_ok && body_ok {
                out.push((k.to_string(), v.to_string()));
            }
        }
        Some(out)
    }

    /// 合并：快照条目在前（用户 shell 里的 node 优先于系统目录），壳现有
    /// PATH 条目保序去重追加（tauri app 目录等不丢）；空段（= 当前目录
    /// 语义）丢弃更安全
    pub fn merge_path(snapshot: &str, current: &str) -> String {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut parts: Vec<&str> = Vec::new();
        for p in snapshot.split(':').chain(current.split(':')) {
            if !p.is_empty() && seen.insert(p) {
                parts.push(p);
            }
        }
        parts.join(":")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MCP 认证（2026-12-27）：默认推导三态——作者声明→身份；凭据类请求头→自定义
    /// 请求头并点名键；都没有按旧开关；否则不认证。stdio 恒 none；用户配置优先
    #[test]
    fn mcp认证_默认推导三态() {
        let http = json!({ "transport": {
            "kind": "http", "baseUrl": "https://x/mcp",
            "headers": { "Authorization": "${BBC_USER_TOKEN}" },
        } });
        assert_eq!(effective_mcp_auth(&http, None, false)["mode"], "identity");

        let secret = json!({ "transport": {
            "kind": "http", "baseUrl": "https://x/mcp",
            "headers": { "Private-Token": "${SECRET:gitlab_token}" },
        } });
        let a = effective_mcp_auth(&secret, None, false);
        assert_eq!(a["mode"], "header");
        assert_eq!(a["headerName"], "Private-Token");
        assert_eq!(a["envKey"], "gitlab_token");
        assert_eq!(a["valueFrom"], "config");

        let plain = json!({ "transport": { "kind": "http", "baseUrl": "https://x/mcp" } });
        assert_eq!(effective_mcp_auth(&plain, None, false)["mode"], "none");
        assert_eq!(effective_mcp_auth(&plain, None, true)["mode"], "identity");

        let stdio = json!({ "transport": { "kind": "stdio", "command": "node" } });
        let want_identity = json!({ "mode": "identity" });
        assert_eq!(effective_mcp_auth(&stdio, Some(&want_identity), false)["mode"], "none");

        // 用户配置优先于作者声明
        let custom = json!({ "mode": "none" });
        assert_eq!(effective_mcp_auth(&http, Some(&custom), false)["mode"], "none");

        // 作者写死凭据字面量：仍算 header 模式，但值来源要用户重新指定
        let hardcoded = json!({ "transport": {
            "kind": "http", "baseUrl": "https://x/mcp",
            "headers": { "Private-Token": "glpat-hardcoded" },
        } });
        let a = effective_mcp_auth(&hardcoded, None, false);
        assert_eq!(a["mode"], "header");
        assert_eq!(a["headerName"], "Private-Token");
        assert_eq!(a["envKey"], "");
    }

    /// MCP 认证应用：先清作者凭据头再按选择生成——identity 走 transport.auth、
    /// header 走 `${SECRET:key}`并去掉 auth、none 两者都清；普通头保留
    #[test]
    fn mcp认证_应用到wire() {
        let mut w = json!({ "transport": {
            "kind": "http", "baseUrl": "https://x/mcp",
            "headers": { "Authorization": "${BBC_USER_TOKEN}", "X-Base": "${CONFIG:base}" },
            "auth": { "type": "obo", "audience": "https://x/mcp", "scope": ["doc:read"] },
        } });
        apply_mcp_auth(&mut w, &json!({ "mode": "identity" }));
        assert_eq!(w["transport"]["auth"]["type"], "obo");
        assert_eq!(w["transport"]["auth"]["scope"], json!(["doc:read"]));
        assert_eq!(w["transport"]["headers"]["X-Base"], "${CONFIG:base}");
        assert!(w["transport"]["headers"].get("Authorization").is_none());

        apply_mcp_auth(
            &mut w,
            &json!({ "mode": "header", "headerName": "X-Api-Key", "envKey": "k" }),
        );
        assert_eq!(w["transport"]["headers"]["X-Api-Key"], "${SECRET:k}");
        assert!(w["transport"].get("auth").is_none(), "自定义头不叠 Bearer");

        apply_mcp_auth(&mut w, &json!({ "mode": "none" }));
        assert!(w["transport"]["headers"].get("X-Api-Key").is_none());
        assert!(w["transport"].get("auth").is_none());
        assert_eq!(w["transport"]["headers"]["X-Base"], "${CONFIG:base}", "普通头不动");
    }

    /// MCP 认证落盘即生效（2026-12-27）：配置页选择写进 plugin-state.json 的
    /// mcpAuth，装配按它覆盖作者声明——header 换成 ${SECRET:key}、none 清掉凭据头；
    /// 没配过的插件保持作者原样（不伤存量插件）
    #[test]
    fn 装配_按用户mcpAuth覆盖作者认证() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp/auth-assembly");
        let _ = std::fs::remove_dir_all(&dir);
        let plug = dir.join("eco/plugins/demo/1.0.0");
        std::fs::create_dir_all(plug.join(".bbc-plugin")).unwrap();
        std::fs::write(
            plug.join(".bbc-plugin/plugin.json"),
            r#"{"name":"demo","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            plug.join(".mcp.json"),
            r#"{"mcpServers":{"m1":{"url":"https://m1.example.com/mcp","headers":{"Authorization":"${BBC_USER_TOKEN}","X-Base":"${CONFIG:base}"}},"m2":{"command":"node"}}}"#,
        )
        .unwrap();
        let state_path = dir.join("eco/plugins/demo/plugin-state.json");
        let assemble = || {
            let out = assemble_mcp_servers(
                &dir,
                "https://bbc.example",
                &("u1".to_string(), "张三".to_string()),
                None,
            );
            out.into_iter()
                .find(|s| s["name"] == "m1")
                .expect("m1 应在装配结果里")
        };

        // 未配过：作者声明原样（占位保留，auth 归一）
        std::fs::write(&state_path, r#"{"activeVersion":"1.0.0","enabled":true}"#).unwrap();
        let m1 = assemble();
        assert_eq!(m1["transport"]["auth"]["type"], "obo");
        assert_eq!(m1["transport"]["headers"]["Authorization"], "${BBC_USER_TOKEN}");

        // 用户选自定义请求头：凭据头被换掉、普通头保留、auth 清掉
        std::fs::write(
            &state_path,
            r#"{"activeVersion":"1.0.0","enabled":true,"mcpAuth":{"m1":{"mode":"header","headerName":"X-Api-Key","envKey":"demo_key"}}}"#,
        )
        .unwrap();
        let m1 = assemble();
        assert_eq!(m1["transport"]["headers"]["X-Api-Key"], "${SECRET:demo_key}");
        assert!(m1["transport"]["headers"].get("Authorization").is_none());
        assert_eq!(m1["transport"]["headers"]["X-Base"], "${CONFIG:base}");
        assert!(m1["transport"].get("auth").is_none());

        // 用户选不认证：凭据类头全清，普通头保留
        std::fs::write(
            &state_path,
            r#"{"activeVersion":"1.0.0","enabled":true,"mcpAuth":{"m1":{"mode":"none"}}}"#,
        )
        .unwrap();
        let m1 = assemble();
        assert!(m1["transport"]["headers"].get("Authorization").is_none());
        assert!(m1["transport"].get("auth").is_none());
        assert_eq!(m1["transport"]["headers"]["X-Base"], "${CONFIG:base}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snake_keys_recursive() {
        let v = json!({ "sessionId": "s1", "nested": { "finishReason": "stop", "kept": 1 }, "arr": [{ "callId": "c1" }] });
        let out = snake_keys(v);
        assert_eq!(out["session_id"], "s1");
        assert_eq!(out["nested"]["finish_reason"], "stop");
        assert_eq!(out["arr"][0]["call_id"], "c1");
    }

    #[test]
    fn normalize_event_type_and_risk() {
        let out = normalize_event(
            "permission.request",
            json!({ "sessionId": "s1", "risk": "medium" }),
        );
        assert_eq!(out["type"], "permission.request");
        assert_eq!(out["session_id"], "s1");
        assert_eq!(out["risk"], "mid");
        let ok = normalize_event("tool.call", json!({ "risk": "high" }));
        assert_eq!(ok["risk"], "high");
    }

    #[test]
    fn camel_to_snake_cases() {
        assert_eq!(camel_to_snake("sessionId"), "session_id");
        assert_eq!(camel_to_snake("id"), "id");
        assert_eq!(camel_to_snake("modelOverride"), "model_override");
        assert_eq!(camel_to_snake("replayedEvents"), "replayed_events");
    }

    #[test]
    fn sidecar_file_name_matches_externalbin_convention() {
        // Tauri externalBin 打包命名：bbrt-<target-triple>[.exe]（非 Windows 无后缀）
        let name = sidecar_file_name();
        assert!(name.starts_with("bbrt-"), "缺 triple 前缀: {name}");
        if cfg!(windows) {
            assert!(name.ends_with(".exe"), "Windows sidecar 须 .exe: {name}");
            assert!(name.len() > "bbrt-.exe".len(), "triple 为空: {name}");
        } else {
            assert!(!name.contains('.'), "Unix sidecar 不带后缀: {name}");
            assert!(name.len() > "bbrt-".len(), "triple 为空: {name}");
        }
    }

    fn shared_with_starting_session() -> (Arc<Shared>, String) {
        let shared = Arc::new(Shared {
            proc: Mutex::new(ProcState {
                child: None,
                stdin: None,
                pending: HashMap::new(),
                ready: false,
                gen: 0,
            }),
            sessions: Mutex::new(vec![SessionCache {
                id: "s1".into(),
                title: "会话 1".into(),
                workspace: "~/code".into(),
                mode: "ask".into(),
                model_override: None,
                status: "starting".into(),
                created_at: 0,
                updated_at: 0,
                form: "workbench".into(),
                conv_id: None,
                origin: None,
            }]),
            token: Mutex::new(None),
            // 并发防重入锁（ensure_running 双检查用；测试不经并发路径，空锁即可）
            spawn_lock: Mutex::new(()),
            // D22 L4：Shared.user（换账号重推装配）——测试补齐缺省空身份
            user: Mutex::new((String::new(), String::new())),
            // D28 Q0：设备号/OBO 权限集/网关基址（测试缺省空 + 本地兜底）
            did: Mutex::new(String::new()),
            obo_scopes: Mutex::new(Vec::new()),
            gateway: "http://127.0.0.1:8080".into(),
            halted: AtomicBool::new(false),
            // D38 批5：统一身份受众集合（测试缺省空——无受众即无票）
            audiences: Mutex::new(Vec::new()),
            assembled_servers: Mutex::new(Vec::new()),
            plugin_tickets: Mutex::new(HashMap::new()),
            plugin_ticket_lock: Mutex::new(()),
        });
        (shared, "s1".into())
    }

    #[test]
    fn session_ready_flips_cache_to_idle() {
        // RT 建会话只发 session.ready（无 starting→idle 迁移事件）——缓存必须翻 idle
        let (shared, sid) = shared_with_starting_session();
        shared.apply_session_event(
            "session.ready",
            &json!({ "sessionId": sid, "restored": false }),
        );
        assert_eq!(shared.sessions.lock().unwrap()[0].status, "idle");
    }

    #[test]
    fn session_ready_for_unknown_session_ignored() {
        let (shared, _) = shared_with_starting_session();
        shared.apply_session_event(
            "session.ready",
            &json!({ "sessionId": "ghost", "restored": false }),
        );
        assert_eq!(shared.sessions.lock().unwrap()[0].status, "starting");
    }

    // ── D40：本地数据按用户分区（目录名/切换/未登录拒绝/请求归属/泵代际）──

    fn host_for(dir: &Path) -> AgentHost {
        AgentHost::new(dir.to_path_buf(), Arc::new(|_| {}))
    }

    /// 工作空间解析覆写（accounts/默认根）是进程级全局：改写它的测试必须串行，
    /// 否则并行用例读到别人的覆写值（relocate/switch_user 两用例互踩实测）
    static WS_OVERRIDE_LOCK: Mutex<()> = Mutex::new(());

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bbc-d40-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn cache_row(id: &str) -> SessionCache {
        SessionCache {
            id: id.into(),
            title: String::new(),
            workspace: String::new(),
            mode: "ask".into(),
            model_override: None,
            status: "idle".into(),
            created_at: 0,
            updated_at: 0,
            form: "workbench".into(),
            conv_id: None,
            origin: None,
        }
    }

    #[test]
    fn user_dir_name_accepts_uid_rejects_path_chars() {
        assert_eq!(user_dir_name("7").unwrap(), "u-7"); // 旧版序号串（存量目录名兼容校验口径）
        assert_eq!(user_dir_name("a-b_C9").unwrap(), "u-a-b_C9");
        // UUIDv7（2026-11-30 用户 id 切型）：36 字符带连字符须通过
        assert_eq!(
            user_dir_name("0194dc6a-7f11-7cc2-9a33-4ba1d67e21a0").unwrap(),
            "u-0194dc6a-7f11-7cc2-9a33-4ba1d67e21a0"
        );
        assert!(user_dir_name("").unwrap_err().contains("未登录"));
        for bad in ["../x", "a/b", "a\\b", "C:d", "a b", "名字", "\u{1}"] {
            assert!(user_dir_name(bad).is_err(), "应拒: {bad:?}");
        }
        assert!(user_dir_name(&"x".repeat(65)).is_err(), "超长应拒");
    }

    #[test]
    fn switch_user_rescopes_data_dir_and_clears_caches() {
        let _guard = WS_OVERRIDE_LOCK.lock().unwrap();
        let dir = tmp_dir("switch");
        crate::workspace_root::use_default_root_for_test(Some(dir.join("ws")));
        let host = host_for(&dir);
        let env_workspace = std::env::var("BBC_RT_DEFAULT_WORKSPACE").is_ok();
        // 未登录：无用户级目录、会话类命令拒绝
        assert!(host.user_data_dir().is_err());
        if !env_workspace {
            assert!(host.user_workspace().is_err());
        }
        assert!(host.request("x", json!({})).unwrap_err().contains("未登录"));

        // 预置上一个用户的缓存痕迹 + 跟随者
        host.shared.sessions.lock().unwrap().push(cache_row("old"));
        host.shared
            .audiences
            .lock()
            .unwrap()
            .push(("bbc-aigw".into(), vec![]));
        let seen: Arc<Mutex<Vec<(String, Option<PathBuf>)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        host.on_user_switch(Arc::new(move |s| {
            sink.lock()
                .unwrap()
                .push((s.uid.clone(), s.data_dir.clone()))
        }));

        assert!(host.switch_user("7", "张三"));
        assert_eq!(host.user_data_dir().unwrap(), dir.join("ws").join("u-7"));
        if !env_workspace {
            assert_eq!(user_workspace_suffix(&host), "u-7/workspace");
        }
        assert!(
            host.shared.sessions.lock().unwrap().is_empty(),
            "切换须清会话缓存"
        );
        assert!(
            host.shared.audiences.lock().unwrap().is_empty(),
            "切换须清受众集合"
        );
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [("7".to_string(), Some(dir.join("ws").join("u-7")))]
        );

        // 同 uid 仅改名：不算切换、不触发跟随者
        assert!(!host.switch_user("7", "李四"));
        assert_eq!(host.current_user().1, "李四");
        assert_eq!(seen.lock().unwrap().len(), 1);

        // 换用户：目录随 uid 变
        assert!(host.switch_user("8", "王五"));
        assert_eq!(host.user_data_dir().unwrap(), dir.join("ws").join("u-8"));

        // 登出：切到空用户，作用域无目录
        assert!(host.switch_user("", ""));
        assert!(host.user_data_dir().is_err());
        assert_eq!(
            seen.lock().unwrap().last().unwrap(),
            &("".to_string(), None)
        );
        crate::workspace_root::use_default_root_for_test(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// user_workspace 的路径尾两段（~/.baobaochat/<u-uid>/workspace）——HOME 各机不同只比尾部
    fn user_workspace_suffix(host: &AgentHost) -> String {
        let ws = host.user_workspace().unwrap();
        let parts: Vec<_> = ws
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        parts[parts.len() - 2..].join("/")
    }

    /// 挪动根工作空间全链路（四次收正 2026-11-27）：默认→自选（**全部用户一起搬**
    /// /索引落规范目录/跟随者按当前作用域回调/工作区解析跟走）→ 回默认（搬回+索引
    /// 改指默认）；未初始化同位=幂等只落索引。默认根覆写隔离真 HOME；索引随宿主
    /// 参数走（machine_root）天然自密
    #[test]
    fn relocate_workspace_root_moves_all_users_together() {
        let _guard = WS_OVERRIDE_LOCK.lock().unwrap();
        let dir = tmp_dir("relocate");
        let custom = dir.join("custom-root");
        let default_root = dir.join("ws");
        crate::workspace_root::use_default_root_for_test(Some(default_root.clone()));
        let host = host_for(&dir); // machine_root=dir：索引落 dir/workspace-root.json
        assert!(host.switch_user("7", "张三"));

        // 预置默认根下两个用户的数据 + 跟随者捕获
        let u7 = default_root.join("u-7");
        let u8 = default_root.join("u-8");
        std::fs::create_dir_all(u7.join("eco")).unwrap();
        std::fs::write(u7.join("runtime.db"), "db-7").unwrap();
        std::fs::create_dir_all(&u8).unwrap();
        std::fs::write(u8.join("runtime.db"), "db-8").unwrap();
        let seen: Arc<Mutex<Vec<Option<PathBuf>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        host.on_user_switch(Arc::new(move |s| {
            sink.lock().unwrap().push(s.data_dir.clone())
        }));

        // 未初始化 + 同位（启动向导选「使用默认位置」）：幂等只落索引，不报错不搬移
        host.relocate_workspace_root(&default_root).unwrap();
        assert!(crate::workspace_root::is_initialized(&dir));
        assert!(u7.join("runtime.db").exists()); // 位置未动

        // 默认 → 自选：全部用户一起搬 + 索引写入 + 解析跟走 + hooks 新作用域
        host.relocate_workspace_root(&custom).unwrap();
        assert_eq!(
            std::fs::read_to_string(custom.join("u-7/runtime.db")).unwrap(),
            "db-7"
        );
        assert_eq!(
            std::fs::read_to_string(custom.join("u-8/runtime.db")).unwrap(),
            "db-8"
        );
        assert!(!u7.exists() && !u8.exists());
        assert_eq!(host.user_data_dir().unwrap(), custom.join("u-7"));
        assert!(!crate::workspace_root::is_default_location(&dir));
        if !host.workspace_env_pinned() {
            assert_eq!(host.user_workspace().unwrap(), custom.join("u-7/workspace"));
        }
        assert_eq!(
            *seen.lock().unwrap().last().unwrap(),
            Some(custom.join("u-7"))
        );

        // 自选 → 默认：一起搬回 + 索引改指默认（不清除，清除=重新触发启动向导）
        host.relocate_workspace_root(&default_root).unwrap();
        assert!(std::fs::read_to_string(u7.join("runtime.db")).unwrap() == "db-7");
        assert!(std::fs::read_to_string(u8.join("runtime.db")).unwrap() == "db-8");
        assert!(!custom.join("u-7").exists());
        assert!(crate::workspace_root::is_default_location(&dir));
        assert_eq!(host.user_data_dir().unwrap(), u7);
        if !host.workspace_env_pinned() {
            assert_eq!(user_workspace_suffix(&host), "u-7/workspace");
        }

        crate::workspace_root::use_default_root_for_test(None); // 还原覆写防泄漏
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_token_stops_previous_user() {
        let dir = tmp_dir("logout");
        let host = host_for(&dir);
        host.switch_user("7", "张三");
        host.shared.sessions.lock().unwrap().push(cache_row("s7"));
        *host.shared.token.lock().unwrap() = Some(("t".into(), 0));
        host.clear_token();
        assert!(host.user_data_dir().is_err(), "登出后无用户级目录");
        assert!(
            host.shared.sessions.lock().unwrap().is_empty(),
            "登出须清会话缓存"
        );
        assert!(host.shared.token.lock().unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_is_voided_when_user_switched_while_waiting() {
        // 归属复核：进入命令时记下 uid，等 RT 期间被切换则作废
        let dir = tmp_dir("scope");
        let host = host_for(&dir);
        host.switch_user("7", "张三");
        let scope = host.request_scope().unwrap();
        assert!(host.check_scope(&scope).is_ok());
        host.switch_user("8", "王五");
        assert!(!host.scope_valid(&scope));
        assert!(host.check_scope(&scope).unwrap_err().contains("用户已切换"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pump_generation_guards_stale_callbacks() {
        let (shared, _) = shared_with_starting_session();
        // 当前代=0：正常收尾生效
        let (tx, _rx) = mpsc::channel();
        shared.proc.lock().unwrap().pending.insert("h-1".into(), tx);
        assert!(shared.is_current_gen(0));
        shared.mark_ready(0);
        assert!(shared.proc.lock().unwrap().ready);
        // 杀停（换用户）：代际自增，在途 REQ 清空
        assert!(!shared.kill_child(), "无进程可杀");
        assert!(!shared.is_current_gen(0));
        assert_eq!(shared.proc.lock().unwrap().gen, 1);
        assert!(shared.proc.lock().unwrap().pending.is_empty());
        // 新代拉起后，旧代泵的迟到回调不得动当前句柄
        let (tx, _rx) = mpsc::channel();
        shared.proc.lock().unwrap().pending.insert("h-2".into(), tx);
        shared.mark_ready(0);
        assert!(
            !shared.proc.lock().unwrap().ready,
            "旧代 mark_ready 不得置位新代"
        );
        shared.mark_down(0);
        assert_eq!(
            shared.proc.lock().unwrap().pending.len(),
            1,
            "旧代 EOF 不得清新代在途请求"
        );
        shared.mark_down(1);
        assert!(shared.proc.lock().unwrap().pending.is_empty());
    }

    // ── D38 批5：统一身份装配（x-bbc-auth 解析/旧写法归一/stdio 拒装/受众=目的地）──

    #[test]
    fn wire_explicit_auth_audience_is_url() {
        let def = json!({
            "url": "https://oa.company.internal/mcp",
            "x-bbc-auth": { "type": "obo", "scope": ["oa:read"] }
        });
        let w = mcp_server_wire(
            "oa",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &[],
        )
        .expect("声明统一身份应出 wire");
        let auth = &w["transport"]["auth"];
        assert_eq!(auth["type"], "obo");
        assert_eq!(
            auth["audience"], "https://oa.company.internal/mcp",
            "受众=目的地"
        );
        assert_eq!(auth["scope"][0], "oa:read");
    }

    #[test]
    fn wire_legacy_token_header_normalized() {
        // 拍板 12：旧 headers ${BBC_USER_TOKEN} 写法归一为统一身份（headers 原样保留给 RT）
        let def = json!({
            "url": "https://hr.company.internal/mcp",
            "headers": { "Authorization": "Bearer ${BBC_USER_TOKEN}" }
        });
        let w = mcp_server_wire(
            "hr",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &[],
        )
        .expect("旧写法应归一出 wire");
        assert_eq!(
            w["transport"]["auth"]["audience"],
            "https://hr.company.internal/mcp"
        );
        assert_eq!(
            w["transport"]["headers"]["Authorization"], "Bearer ${BBC_USER_TOKEN}",
            "headers 占位保留——RT 按受众票替换"
        );
    }

    #[test]
    fn wire_plain_http_has_no_auth() {
        let def = json!({
            "url": "https://gitlab.company.com/api/mcp",
            "headers": { "Private-Token": "${CONFIG:gitlab_token}" }
        });
        let w = mcp_server_wire(
            "gitlab",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &[("gitlab_token".to_string(), "secret-x".to_string())],
        )
        .expect("普通外部系统应出 wire");
        assert!(w["transport"]["auth"].is_null(), "无声明=匿名不注入");
        assert_eq!(w["transport"]["headers"]["Private-Token"], "secret-x");
    }

    #[test]
    fn wire_config_value_token_composes_into_header() {
        // 组合链（2026-11-26 打通）：配置值填平台凭证经 ${CONFIG:key} 引用进
        // header——替换后占位保留给 RT，且触发旧写法归一（audience=url）
        let def = json!({
            "url": "https://oa.company.internal/mcp",
            "headers": { "X-Api-Key": "k-${CONFIG:api_key}" }
        });
        let w = mcp_server_wire(
            "oa",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &[("api_key".to_string(), "${BBC_USER_TOKEN}".to_string())],
        )
        .expect("配置值引用平台凭证应出 wire");
        assert_eq!(
            w["transport"]["headers"]["X-Api-Key"], "k-${BBC_USER_TOKEN}",
            "CONFIG 替换后占位保留——RT 按受众票动态注入"
        );
        assert_eq!(
            w["transport"]["auth"]["audience"], "https://oa.company.internal/mcp",
            "配置值引用占位=统一身份意图，归一注入"
        );
    }

    #[test]
    fn wire_header_mixes_config_and_token() {
        // header 原文 ${CONFIG:key} 与 ${BBC_USER_TOKEN} 混写——两替换都要发生
        // （旧实现含占位符即跳过 CONFIG 替换，${CONFIG:} 字面量漏到服务端）
        let def = json!({
            "url": "https://hr.company.internal/mcp",
            "headers": { "Authorization": "Bearer ${CONFIG:prefix}-${BBC_USER_TOKEN}" }
        });
        let w = mcp_server_wire(
            "hr",
            &def,
            "",
            "",
            &("u1".into(), "张三".into()),
            &[("prefix".to_string(), "pp".to_string())],
        )
        .expect("混写 header 应出 wire");
        assert_eq!(
            w["transport"]["headers"]["Authorization"],
            "Bearer pp-${BBC_USER_TOKEN}"
        );
        assert_eq!(
            w["transport"]["auth"]["audience"],
            "https://hr.company.internal/mcp"
        );
    }

    #[test]
    fn wire_stdio_config_token_stripped() {
        // stdio 维持剥空（拍板 8：令牌不进子进程）——配置值引用占位也不破例
        let def = json!({
            "command": "node",
            "args": ["server.mjs"],
            "env": { "API_KEY": "${CONFIG:api_key}" }
        });
        let w = mcp_server_wire(
            "std",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &[("api_key".to_string(), "${BBC_USER_TOKEN}".to_string())],
        )
        .expect("stdio 定义应出 wire");
        assert_eq!(w["transport"]["env"]["API_KEY"], "", "stdio 剥空不破例");
    }

    #[test]
    fn wire_plugin_root_alias_expanded() {
        // 根路径变量两写法同义：生态包 ${CLAUDE_PLUGIN_ROOT} 与 bbc 原生
        // ${PLUGIN_ROOT} 都展开为版本目录（混用互不干扰）
        let def = json!({
            "command": "node",
            "args": ["${CLAUDE_PLUGIN_ROOT}/server.js"],
            "env": { "SCRIPT": "${PLUGIN_ROOT}/x.js", "MIX": "${CLAUDE_PLUGIN_ROOT}/a ${PLUGIN_ROOT}/b" }
        });
        let w = mcp_server_wire(
            "eco-pkg",
            &def,
            "/data/eco/plugins/eco-pkg/1.0.0",
            "/data/eco/plugins/eco-pkg/data",
            &(String::new(), String::new()),
            &[],
        )
        .expect("stdio 定义应出 wire");
        let root = "/data/eco/plugins/eco-pkg/1.0.0";
        assert_eq!(w["transport"]["args"][0], format!("{root}/server.js"));
        assert_eq!(w["transport"]["env"]["SCRIPT"], format!("{root}/x.js"));
        assert_eq!(
            w["transport"]["env"]["MIX"],
            format!("{root}/a {root}/b"),
            "同一字符串混用两写法都展开"
        );
    }

    /// D47 §1（2026-12-25）：stdio ${SECRET:key} 替换 + secrets 全量并入 env
    /// （用户显式 env 同键优先）+ ${PLUGIN_DATA} 展开
    #[test]
    fn wire_stdio_secrets_and_plugin_data() {
        let def = json!({
            "command": "node",
            "args": ["${CLAUDE_PLUGIN_ROOT}/server.js"],
            "env": {
                "TOKEN": "${SECRET:GH_TOKEN}",
                "MISSING": "${SECRET:NOPE}",
                "DATA": "${PLUGIN_DATA}/db.json",
                "GH_TOKEN": "user-explicit"
            }
        });
        let secrets = vec![
            ("GH_TOKEN".to_string(), "ghp_x".to_string()),
            ("EXTRA".to_string(), "e1".to_string()),
        ];
        let w = mcp_server_wire(
            "pkg",
            &def,
            "/plugins/pkg/1.0.0",
            "/plugins/pkg/data",
            &(String::new(), String::new()),
            &secrets,
        )
        .expect("stdio 定义应出 wire");
        let env = &w["transport"]["env"];
        assert_eq!(env["TOKEN"], "ghp_x", "SECRET 占位装配期替换为凭据值");
        assert_eq!(env["MISSING"], "${SECRET:NOPE}", "缺键保留原占位文本（401 诚实）");
        assert_eq!(env["DATA"], "/plugins/pkg/data/db.json", "PLUGIN_DATA 占位展开为数据目录");
        assert_eq!(env["EXTRA"], "e1", "secrets 全量并入 stdio env");
        assert_eq!(env["GH_TOKEN"], "user-explicit", "用户显式 env 同键优先");
    }

    /// D47 §1（2026-12-25）：HTTP headers ${SECRET:key} 保留占位——RT 调用层
    /// 逐请求替换，secrets 变更零重启（配置字节不变→reconfigure 保留连接）
    #[test]
    fn wire_http_secret_placeholder_kept() {
        let def = json!({
            "url": "https://gitlab.company.com/api/mcp",
            "headers": { "Private-Token": "${SECRET:GITLAB_PAT}" }
        });
        let secrets = vec![("GITLAB_PAT".to_string(), "glpat-x".to_string())];
        let w = mcp_server_wire(
            "gitlab",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &secrets,
        )
        .expect("普通外部系统应出 wire");
        assert_eq!(
            w["transport"]["headers"]["Private-Token"],
            "${SECRET:GITLAB_PAT}",
            "HTTP headers SECRET 占位保留——RT 逐请求替换"
        );
    }

    #[test]
    fn wire_stdio_with_auth_rejected() {
        // 拍板 8：stdio 永不需要令牌——声明 x-bbc-auth 拒装
        let def = json!({
            "command": "node",
            "args": ["server.mjs"],
            "x-bbc-auth": { "type": "obo" }
        });
        assert!(
            mcp_server_wire(
                "local",
                &def,
                "",
                "",
                &(String::new(), String::new()),
                &[]
            )
            .is_none(),
            "stdio + x-bbc-auth 应拒装"
        );
    }

    /// 2026-12-27 收敛：url 恒取清单值（遗留 bbc.urlOverride.* 键在 secrets.env
    /// 也不生效）；${CONFIG:key} 与 ${SECRET:KEY} 同池（secrets.env），headers
    /// 路径 CONFIG 装配期静态替换
    #[test]
    fn wire_url_manifest_only_and_config_shares_secrets_pool() {
        let def = json!({
            "url": "https://gitlab.example.com/api/v4",
            "headers": { "X-Base": "${CONFIG:gitlab_url}", "Private-Token": "${CONFIG:gitlab_token}" }
        });
        let secrets = vec![
            ("bbc.urlOverride.gitlab".to_string(), "http://127.0.0.1:9999/".to_string()),
            ("gitlab_url".to_string(), "https://real.example.com".to_string()),
            ("gitlab_token".to_string(), "glpat-x".to_string()),
        ];
        let w = mcp_server_wire(
            "gitlab",
            &def,
            "",
            "",
            &(String::new(), String::new()),
            &secrets,
        )
        .expect("wire");
        assert_eq!(
            w["transport"]["baseUrl"], "https://gitlab.example.com/api/v4",
            "url 恒清单值，覆盖键不生效"
        );
        assert_eq!(w["transport"]["headers"]["X-Base"], "https://real.example.com");
        assert_eq!(w["transport"]["headers"]["Private-Token"], "glpat-x");
    }

    /// D47 §3.3：Rust 原生二进制插件 bin/<target-triple>/server 布局——${BBC_TARGET}
    /// 装配期替换为当前三元组（build.rs 注入 cargo TARGET，与 sidecar bbrt-<triple> 同源）；
    /// command/args/env 三处都替换
    #[test]
    fn wire_bbc_target_expanded_to_current_triple() {
        let def = json!({
            "command": "${PLUGIN_ROOT}/bin/${BBC_TARGET}/server",
            "args": ["--data=${PLUGIN_DATA}"],
            "env": { "SERVER_BIN_DIR": "${CLAUDE_PLUGIN_ROOT}/bin/${BBC_TARGET}" }
        });
        let w = mcp_server_wire(
            "native",
            &def,
            "/data/eco/plugins/native/1.0.0",
            "/data/eco/plugins/native/data",
            &(String::new(), String::new()),
            &[],
        )
        .expect("stdio 定义应出 wire");
        let triple = env!("BBC_TARGET_TRIPLE");
        assert!(!triple.is_empty(), "build.rs 须注入 BBC_TARGET_TRIPLE");
        assert_eq!(
            w["transport"]["command"],
            format!("/data/eco/plugins/native/1.0.0/bin/{triple}/server"),
            "command 的 BBC_TARGET 占位展开为当前三元组"
        );
        assert_eq!(
            w["transport"]["env"]["SERVER_BIN_DIR"],
            format!("/data/eco/plugins/native/1.0.0/bin/{triple}")
        );
        assert!(
            !w["transport"]["args"][0].as_str().unwrap().contains("${"),
            "占位符全部展开"
        );
    }

    #[test]
    fn audiences_extracted_from_assembly() {
        // 受众集合提取：corp 恒在 + 插件声明者入集（没装就没受众——D38 §3.1）；
        // 非法受众防御性剔除——服务端整批齐进齐出，毒化会连坐常驻 bbc-corp 致
        // 公司域 MCP 全部 401（2026-11-26 phebs 0.2.0 真机事故回归）。2026-11-26 拍板
        // 修订后 http:// 合法（phebs 形态入集），仍拒非 http(s) 协议与空 host
        let assembly = vec![
            json!({ "name": "corp", "transport": { "kind": "http", "baseUrl": "http://x/mcp/corp",
                "auth": { "type": "obo", "audience": "bbc-corp", "scope": [] } } }),
            json!({ "name": "oa", "transport": { "kind": "http", "baseUrl": "https://oa.internal/mcp",
                "auth": { "type": "obo", "audience": "https://oa.internal/mcp", "scope": ["oa:read"] } } }),
            json!({ "name": "gitlab", "transport": { "kind": "http", "baseUrl": "https://gl/api" } }),
            json!({ "name": "phebs", "meta": { "pluginId": "xiaohailing_plugin_phebs" },
                "transport": { "kind": "http", "baseUrl": "http://172.16.105.109:30700/api/mcp",
                    "auth": { "type": "obo", "audience": "http://172.16.105.109:30700/api/mcp", "scope": [] } } }),
            json!({ "name": "bad-scheme", "transport": { "kind": "http", "baseUrl": "https://x",
                "auth": { "type": "obo", "audience": "ftp://x/mcp", "scope": [] } } }),
            json!({ "name": "bad-host", "transport": { "kind": "http", "baseUrl": "https://x",
                "auth": { "type": "obo", "audience": "https://", "scope": [] } } }),
        ];
        let auds = collect_audiences(&assembly);
        assert_eq!(
            auds.len(),
            3,
            "无 auth 不进集合；ftp 与空 host https:// 非法剔除，http:// 合法"
        );
        assert_eq!(auds[0].0, "bbc-corp");
        assert_eq!(auds[1].0, "https://oa.internal/mcp");
        assert_eq!(auds[1].1, vec!["oa:read".to_string()]);
        assert_eq!(auds[2].0, "http://172.16.105.109:30700/api/mcp");
    }

    /// 回执载荷须携带信封层 type（2026-11-24 幽灵会话根因：Envelope::wrap 把 type
    /// 提升出 payload，等待方只拿 payload → 调用点 `rep["type"] == "error"` 恒假，
    /// RT 拒绝建会话被当成功）。样例=真机抓包（彼时活跃上限 3 的第 4 个
    /// session.start；上限已于同日解除，样例仅作信封格式回归）
    #[test]
    fn reply_payload_carries_envelope_type() {
        let env = json!({
            "v": 1, "id": "r-7", "reply_to": "h-5", "type": "error",
            "payload": { "code": 8001, "fatal": false,
                         "message": "活跃会话已达上限（3），请先结束旧会话", "sessionId": "diag-4" }
        });
        assert!(
            env["payload"].get("type").is_none(),
            "前提：线上回执 payload 本身不带 type"
        );
        let rep = reply_payload(&env);
        assert_eq!(rep["type"], "error");
        assert_eq!(rep["code"], 8001);
        assert_eq!(rep["message"], "活跃会话已达上限（3），请先结束旧会话");
        assert_eq!(rep["sessionId"], "diag-4", "其余字段原样保留");

        // 正常回执同理；原信封不被改动
        let ok =
            json!({ "type": "session.ready", "reply_to": "h-2", "payload": { "sessionId": "s1" } });
        let rep = reply_payload(&ok);
        assert_eq!(rep["type"], "session.ready");
        assert_eq!(rep["sessionId"], "s1");
        assert!(ok["payload"].get("type").is_none());

        // 无字段回执（payload 缺省=Null）不得 panic
        assert_eq!(reply_payload(&json!({ "type": "pong" }))["type"], "pong");
    }

    /// 读泵投递路径：经 complete_req 送达等待方的回执带 type（等待方据此判 RT 拒绝）；
    /// 无等待方（超时后迟到）返回 false 不投递
    #[test]
    fn complete_req_delivers_typed_reply() {
        let (shared, _) = shared_with_starting_session();
        let (tx, rx) = mpsc::channel();
        shared.proc.lock().unwrap().pending.insert("h-5".into(), tx);
        let env = json!({ "reply_to": "h-5", "type": "error", "payload": { "code": 8001, "message": "拒" } });
        assert!(shared.complete_req("h-5", reply_payload(&env)));
        let rep = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(rep["type"], "error");
        assert_eq!(rep["message"], "拒");
        assert!(
            !shared.complete_req("h-late", reply_payload(&env)),
            "无等待方=不投递"
        );
    }
    /// shell_env：噪声在前（欢迎信息/ANSI 碎片）+ marker + env 块 → 正确解析
    /// PATH；marker 后混非法行（无 = / 数字开头 / 续行）跳过
    #[cfg(unix)]
    #[test]
    fn shell_env_parse_skips_noise_and_invalid_lines() {
        use super::shell_env;
        let m = "BBC_SHELL_ENV_SNAPSHOT_MARKER_7F3A";
        let out = format!(
            "Last login: ...\n\x1b[?2004h\n{m}\nPATH=/opt/homebrew/bin:/usr/bin\nHOME=/Users/alice\nmultiline value 续行\n1BAD=x\nno-equals\n"
        );
        let kv = shell_env::parse_after_marker(&out).expect("marker 存在应解析");
        assert_eq!(
            kv.iter()
                .find(|(k, _)| k == "PATH")
                .map(|(_, v)| v.as_str()),
            Some("/opt/homebrew/bin:/usr/bin")
        );
        assert!(
            kv.iter().all(|(k, _)| k == "PATH" || k == "HOME"),
            "非法行全部跳过"
        );
        // 无 marker（快照失败/纯噪声）→ None
        assert_eq!(shell_env::parse_after_marker("PATH=/x\n"), None);
    }

    /// shell_env：marker 出现两次取最后一个（欢迎信息碰瓷双保险）
    #[cfg(unix)]
    #[test]
    fn shell_env_parse_takes_last_marker() {
        use super::shell_env;
        let m = "BBC_SHELL_ENV_SNAPSHOT_MARKER_7F3A";
        let out = format!("{m}\nPATH=/wrong\nnoise\n{m}\nPATH=/right\n");
        let kv = shell_env::parse_after_marker(&out).unwrap();
        assert_eq!(
            kv.iter()
                .find(|(k, _)| k == "PATH")
                .map(|(_, v)| v.as_str()),
            Some("/right")
        );
    }

    /// shell_env：合并=快照前置+现有 PATH 保序去重追加；空段丢弃
    #[cfg(unix)]
    #[test]
    fn shell_env_merge_path_dedups_keeps_order() {
        use super::shell_env;
        let merged = shell_env::merge_path(
            "/opt/homebrew/bin:/usr/bin::/Users/x/.nvm/versions/node/v22/bin",
            "/usr/bin:/Applications/BaobaoChat.app/Contents/MacOS:/opt/homebrew/bin",
        );
        assert_eq!(
            merged,
            "/opt/homebrew/bin:/usr/bin:/Users/x/.nvm/versions/node/v22/bin:\
             /Applications/BaobaoChat.app/Contents/MacOS"
        );
    }

    /// shell_env：真进程冒烟——/bin/sh 全链路（spawn→marker→env 输出→解析出 PATH）
    #[cfg(unix)]
    #[test]
    fn shell_env_run_shell_smoke() {
        use super::shell_env;
        let out = shell_env::run_shell("/bin/sh").expect("/bin/sh 快照应成功");
        let kv = shell_env::parse_after_marker(&out).expect("输出应含 marker");
        assert!(
            kv.iter().any(|(k, _)| k == "PATH"),
            "env 输出必含 PATH，实际：{out}"
        );
    }
    // ── 换票受众回归（2026-12-04 phebs 断连根因修复）────────────────────────────
    //
    // 端到端：真实 AgentHost + 真实 RT 子进程 + 一个本地假服务端（一人分饰三角：
    // 签发端 /api/v1/auth/obo/token、公司网关 /mcp/corp、其余路径=按真 phebs
    // 行为——无 Authorization 回 401）。断言只看假 phebs 是否收到**带头**的握手，
    // 不读 RT 内部状态。需要 agent/target/debug/bbrt 存在（cargo build -p bbrt），
    // 起真实进程约 1.5s/例，故 #[ignore]：显式跑
    // `cargo test --lib phebs_ticket_ -- --ignored`
    //
    // 缺陷形态（修复前实测）：登录换票走 fire()，fire 第一行 ensure_running 拉起 RT
    // 并在 push_mcp_assembly_inner 里同步签出「含插件受众」的一代并下发；外层登录
    // 换票随后才把「受众集合为空时签出的常驻名一代」写入 stdin。RT set_generation
    // 整代覆盖，最后落地的缺插件票 → phebs 查票 miss → 不带 Authorization → 401。
    // 冷启动与换账号两条路径同形；RT 已在跑时换票（续签）不受影响
    mod ticket_e2e {
        use super::*;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        /// 直连上游只认的密钥（2026-12-06 模型直连；`model_providers_reach_upstream_e2e` 用）
        const DIRECT_KEY: &str = "sk-shell-e2e-key-123456";

        #[derive(Clone, Debug)]
        pub struct Seen {
            pub path: String,
            pub method: String,
            pub auth: bool,
            /// 仅签发端请求有值：该次换票申请的受众清单
            pub auds: Vec<String>,
            /// Authorization 头原值（直连上游断言「带的是清单里那把密钥」）
            pub bearer: String,
            /// 请求体 JSON（无体/非 JSON 为 None；对话请求的 model/stream 断言用）
            pub body: Option<Value>,
        }

        fn serve(listener: TcpListener, sink: Arc<Mutex<Vec<Seen>>>) {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let sink = Arc::clone(&sink);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(match s.try_clone() {
                        Ok(s) => s,
                        Err(_) => return,
                    });
                    let mut first = String::new();
                    if reader.read_line(&mut first).is_err() {
                        return;
                    }
                    let mut len = 0usize;
                    let mut auth = false;
                    let mut bearer = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line == "\r\n" {
                            break;
                        }
                        let k: Vec<&str> = line.splitn(2, ':').collect();
                        if k.len() != 2 {
                            continue;
                        }
                        if k[0].eq_ignore_ascii_case("content-length") {
                            len = k[1].trim().parse().unwrap_or(0);
                        }
                        // "Bearer " 之后还有内容才算带头（空值占位不算）
                        if k[0].eq_ignore_ascii_case("authorization") && k[1].trim().len() > 8 {
                            auth = true;
                            bearer = k[1].trim().to_string();
                        }
                    }
                    let mut buf = vec![0u8; len];
                    if reader.read_exact(&mut buf).is_err() {
                        return;
                    }
                    let v: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
                    let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                    let signer = path.ends_with("/auth/obo/token");
                    let corp = path.starts_with("/mcp/corp");
                    // 第四角（2026-12-06 模型直连）：OpenAI 兼容上游——只认 DIRECT_KEY
                    let chat = path.ends_with("/chat/completions");
                    let model_list = path.ends_with("/models");
                    let key_ok = bearer == format!("Bearer {DIRECT_KEY}");
                    let auds: Vec<String> = if signer {
                        v["audiences"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .map(|x| x["aud"].as_str().unwrap_or("").to_string())
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        vec![]
                    };
                    let body_json = (!buf.is_empty())
                        .then(|| serde_json::from_slice::<Value>(&buf).ok())
                        .flatten();
                    sink.lock().unwrap().push(Seen {
                        path: path.clone(),
                        method: v["method"].as_str().unwrap_or("").to_string(),
                        auth,
                        auds: auds.clone(),
                        bearer,
                        body: body_json,
                    });
                    let mut ctype = "application/json";
                    let (status, body) = if signer {
                        let t: Vec<Value> = auds
                            .iter()
                            .map(|a| json!({ "audience": a, "token": format!("tok-{a}"), "exp": now_secs() + 900, "scopes": [] }))
                            .collect();
                        (
                            "200 OK",
                            json!({ "code": 0, "message": "ok", "data": { "tokens": t } })
                                .to_string(),
                        )
                    } else if chat {
                        if key_ok {
                            ctype = "text/event-stream";
                            ("200 OK", format!(
                                "{}{}",
                                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"直连成功：这段回复来自壳下发清单里的那个供应商，由运行时直接请求上游拿到，全程没有经过公司网关。\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\n",
                                "data: [DONE]\n\n"
                            ))
                        } else {
                            ("401 Unauthorized", json!({ "error": { "message": "Invalid API key", "type": "authentication_error" } }).to_string())
                        }
                    } else if model_list {
                        if key_ok {
                            ("200 OK", json!({ "object": "list", "data": [{ "id": "test-model" }, { "id": "other-model" }] }).to_string())
                        } else {
                            ("401 Unauthorized", json!({ "error": { "message": "Invalid API key", "type": "authentication_error" } }).to_string())
                        }
                    } else if !corp && !auth {
                        // 真 phebs：无凭据 401（握手在此失败，连接不进表）
                        (
                            "401 Unauthorized",
                            json!({ "error": "authentication required" }).to_string(),
                        )
                    } else {
                        match v["method"].as_str().unwrap_or("") {
                            "initialize" => ("200 OK", json!({ "jsonrpc": "2.0", "id": v["id"], "result": { "protocolVersion": "2024-11-05", "serverInfo": { "name": "fake" }, "capabilities": { "tools": {} } } }).to_string()),
                            _ => ("200 OK", json!({ "jsonrpc": "2.0", "id": v["id"], "result": { "tools": [] } }).to_string()),
                        }
                    };
                    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                });
            }
        }

        /// 进程级全局覆写（env / 工作空间根）与其它用例互踩：持同一把锁串行
        static E2E_LOCK: Mutex<()> = Mutex::new(());

        pub struct Rig {
            pub host: Option<AgentHost>,
            pub seen: Arc<Mutex<Vec<Seen>>>,
            pub root: PathBuf,
            pub uid: String,
        }

        impl Rig {
            pub fn start(tag: &str, uid: &str) -> Self {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                let port = l.local_addr().unwrap().port();
                let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(Vec::new()));
                let sv = Arc::clone(&seen);
                std::thread::spawn(move || serve(l, sv));
                let root = std::env::temp_dir()
                    .join(format!("bbc-ticket-e2e-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                Rig::install_phebs(&root, uid, port);
                crate::workspace_root::use_default_root_for_test(Some(root.clone()));
                std::env::set_var("BBC_RT_SHELL_SNAPSHOT", "0");
                std::env::set_var(
                    "BBC_RT_BIN",
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../agent/target/debug/bbrt"),
                );
                std::env::set_var("BBC_RT_GATEWAY", format!("http://127.0.0.1:{port}"));
                Self {
                    host: Some(AgentHost::new(root.clone(), Arc::new(|_| {}))),
                    seen,
                    root,
                    uid: uid.to_string(),
                }
            }

            fn install_phebs(root: &Path, uid: &str, port: u16) {
                let base = root.join(format!("u-{uid}/eco/plugins/bbc_plugin_phebs"));
                std::fs::create_dir_all(base.join("0.3.1")).unwrap();
                std::fs::write(
                    base.join("plugin-state.json"),
                    r#"{"enabled":true,"activeVersion":"0.3.1"}"#,
                )
                .unwrap();
                std::fs::write(
                    base.join("0.3.1/.mcp.json"),
                    json!({ "mcpServers": { "phebs": { "url": format!("http://127.0.0.1:{port}/api/mcp"), "x-bbc-auth": { "type": "obo" } } } }).to_string(),
                )
                .unwrap();
            }

            pub fn host(&self) -> &AgentHost {
                self.host.as_ref().unwrap()
            }

            /// 复刻前端 applyLogin：auth_switch_user → auth_set_token
            pub fn login(&self, name: &str) {
                self.host().switch_user(&self.uid, name);
                let _ = self.host().set_user(&self.uid, name);
                let _ = self
                    .host()
                    .set_access_token(format!("access-{name}"), i64::MAX);
            }

            /// 首个会话类命令：惰性拉起 RT
            pub fn boot(&self) {
                let _ = self.host().request("session.list", json!({}));
            }

            pub fn settle(ms: u64) {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }

            /// 假 phebs 自 from 起收到的请求 (method, 是否带头)
            pub fn phebs_requests(&self, from: usize) -> Vec<(String, bool)> {
                self.seen
                    .lock()
                    .unwrap()
                    .iter()
                    .skip(from)
                    .filter(|x| {
                        !x.path.starts_with("/mcp/corp") && !x.path.ends_with("/auth/obo/token")
                    })
                    .map(|x| (x.method.clone(), x.auth))
                    .collect()
            }

            /// 自 from 起每次换票申请的受众清单
            pub fn signer_audiences(&self, from: usize) -> Vec<Vec<String>> {
                self.seen
                    .lock()
                    .unwrap()
                    .iter()
                    .skip(from)
                    .filter(|x| x.path.ends_with("/auth/obo/token"))
                    .map(|x| x.auds.clone())
                    .collect()
            }

            pub fn mark(&self) -> usize {
                self.seen.lock().unwrap().len()
            }

            /// 断言：phebs 收到过带 Authorization 的请求。冷启动/换账号是 initialize；
            /// RT 已在跑时换票连接已在表里，只重发 tools/list——两种形态都算通
            pub fn assert_phebs_request_with_auth(&self, from: usize, what: &str) {
                let reqs = self.phebs_requests(from);
                assert!(!reqs.is_empty(), "{what}：phebs 应被尝试连接");
                assert!(
                    reqs.iter().any(|(_, a)| *a),
                    "{what}：phebs 必须收到带 Authorization 的请求（实际 {:?}）",
                    reqs
                );
            }

            pub fn done(mut self) {
                if let Some(h) = self.host.take() {
                    let _ = h.clear_token();
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        #[ignore = "起真实 RT 子进程，需 agent/target/debug/bbrt；显式 --ignored 跑"]
        fn phebs_ticket_cold_start_login() {
            let _g = E2E_LOCK.lock().unwrap();
            let r = Rig::start("cold", "01a2307f-2085-76c0-8aca-33e3e415a4b3");
            r.login("normal");
            Rig::settle(1500);
            // 根因断言：登录那次换票本身就必须带插件受众（不是靠后续重推补）
            let first = r
                .signer_audiences(0)
                .into_iter()
                .next()
                .expect("登录应触发换票");
            assert!(
                first.iter().any(|a| a.ends_with("/api/mcp")),
                "登录换票必须含插件受众: {first:?}"
            );
            r.assert_phebs_request_with_auth(0, "冷启动登录");
            r.done();
        }

        #[test]
        #[ignore = "起真实 RT 子进程，需 agent/target/debug/bbrt；显式 --ignored 跑"]
        fn phebs_ticket_switch_account() {
            let _g = E2E_LOCK.lock().unwrap();
            let admin = "01a23070-a44d-77e7-81d1-1ece71de8a4d";
            let normal = "01a2307f-2085-76c0-8aca-33e3e415a4b3";
            let r = Rig::start("switch", admin);
            r.login("admin");
            r.boot();
            Rig::settle(1200);
            // 新账号目录下也装了 phebs（插件按用户目录隔离，D40）
            let src = r.root.join(format!("u-{admin}/eco"));
            let dst = r.root.join(format!("u-{normal}/eco"));
            std::fs::create_dir_all(&dst).unwrap();
            std::fs::remove_dir_all(&dst).ok(); // cp -R 到已存在的目录会多套一层
            let st = std::process::Command::new("cp")
                .arg("-R")
                .arg(&src)
                .arg(&dst)
                .status()
                .unwrap();
            assert!(st.success());
            assert!(
                dst.join("plugins/bbc_plugin_phebs/0.3.1/.mcp.json")
                    .exists(),
                "插件应落在 u-{{uid}}/eco/plugins 下"
            );

            let mark = r.mark();
            assert!(r.host().switch_user(normal, "normal"), "换账号应触发切换");
            let _ = r.host().set_user(normal, "normal");
            let _ = r.host().set_access_token("access-normal".into(), i64::MAX);
            Rig::settle(1500);
            r.assert_phebs_request_with_auth(mark, "换账号登录");
            r.done();
        }

        /// RT 已在跑时换票（续签/主 token 刷新路径）：修复前后都应通——回归护栏
        #[test]
        #[ignore = "起真实 RT 子进程，需 agent/target/debug/bbrt；显式 --ignored 跑"]
        fn phebs_ticket_refresh_while_rt_running() {
            let _g = E2E_LOCK.lock().unwrap();
            let r = Rig::start("renew", "01a23070-a44d-77e7-81d1-1ece71de8a4d");
            r.login("admin");
            r.boot();
            Rig::settle(1200);
            let mark = r.mark();
            let _ = r.host().set_access_token("access-admin-2".into(), i64::MAX);
            Rig::settle(1500);
            r.assert_phebs_request_with_auth(mark, "RT 在跑时换票");
            r.done();
        }

        /// 模型直连全链（2026-12-06 停用服务端 AI 网关）：壳落盘的供应商清单 →
        /// 拉起运行时后 ready 首推 `model.providers` → 运行时按引用解析地址与密钥直连
        /// 上游。断言上游**实际收到**的请求：带的是清单里那把密钥、模型是引用第三段、
        /// 带 `stream_options.include_usage`、引用本身不上线。另验两件事：测试连接经
        /// 壳转发回四态（对密钥 ok / 错密钥 rejected·auth）；清单清空并重推后，同一
        /// 会话的下一条消息以 8013 收口且历史带结构化详情（重开回放同源）。
        /// 壳手拼 JSON 的对家是运行时 serde 结构——这条用例是两边的接缝
        #[test]
        #[ignore = "起真实 RT 子进程，需 agent/target/debug/bbrt；显式 --ignored 跑"]
        fn model_providers_reach_upstream_e2e() {
            let _g = E2E_LOCK.lock().unwrap();
            let uid = "01a2307f-2085-76c0-8aca-33e3e415a4b3";
            let r = Rig::start("direct", uid);
            let host = r.host();
            let upstream = std::env::var("BBC_RT_GATEWAY").unwrap();
            assert!(host.switch_user(uid, "直连测试"), "应从未登录切到测试用户");

            // 设置页保存 → 落盘（命令层同一套存储函数）；运行时此刻还没拉起
            let user_dir = host.user_data_dir().unwrap();
            let one = crate::ai_provider_commands::Store {
                providers: vec![crate::ai_provider_commands::Provider {
                    id: "p-e2e-1".into(),
                    name: "测试供应商".into(),
                    base_url: format!("{upstream}/v1"),
                    api_key: DIRECT_KEY.into(),
                    models: vec![crate::ai_provider_commands::Model {
                        id: "test-model".into(),
                        label: None,
                    }],
                    // 用户声明的接口习惯（2026-12-07 供应商适配层）：本机地址认不出
                    // 厂商，声明后按智谱的习惯处理
                    profile: "zhipu".into(),
                    updated_at: 0,
                }],
                default_model: Some("p:p-e2e-1:test-model".into()),
            };
            crate::ai_provider_commands::save(&user_dir, &one).unwrap();

            let mark = r.mark();
            let sid = host
                .start_session("", "ask", None, None, None, None, None)
                .unwrap();
            // 首条消息：惰性拉起 RT → ready 首推清单 → 这条消息直接打上游
            host.request(
                "user.message",
                json!({ "sessionId": sid, "text": "说点什么", "attachments": [], "thinking": null }),
            )
            .unwrap();
            let history = |sid: &str| -> Vec<Value> {
                host.request("session.history", json!({ "sessionId": sid }))
                    .unwrap()["items"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            };
            let mut wait_history = |what: &str, done: &dyn Fn(&[Value]) -> bool| {
                for _ in 0..200 {
                    let items = history(&sid);
                    if done(&items) {
                        return items;
                    }
                    Rig::settle(50);
                }
                panic!("{what}：10s 内未出现在历史里：{:?}", history(&sid));
            };
            wait_history("直连回复", &|items| {
                items.iter().any(|it| {
                    it["kind"] == "assistant"
                        && it["text"].as_str().unwrap_or("").contains("直连成功")
                })
            });
            let chats: Vec<(String, Option<Value>)> = r
                .seen
                .lock()
                .unwrap()
                .iter()
                .skip(mark)
                .filter(|x| x.path.ends_with("/chat/completions"))
                .map(|x| (x.bearer.clone(), x.body.clone()))
                .collect();
            assert_eq!(chats.len(), 1, "恰好一次对话请求：{chats:?}");
            let (bearer, body) = &chats[0];
            assert_eq!(
                bearer.as_str(),
                format!("Bearer {DIRECT_KEY}"),
                "上游应收到清单里的密钥"
            );
            let body = body.as_ref().expect("对话请求应有 JSON 体");
            assert_eq!(body["model"], "test-model", "模型=引用第三段：{body}");
            assert_eq!(body["stream"], true);
            assert_eq!(body["stream_options"]["include_usage"], true, "{body}");
            // 接口习惯贯通：设置里声明的 zhipu 一路带到发往上游的请求体——思考参数
            // 是智谱形态（会话默认档=中 → 开），不带强度、没有 budget_tokens
            assert_eq!(body["thinking"], json!({"type": "enabled"}), "{body}");
            assert!(body.get("reasoning_effort").is_none(), "{body}");
            assert!(
                !body.to_string().contains("p:p-e2e-1"),
                "模型引用不得原样发给上游：{body}"
            );

            // 测试连接经壳转发（REQ model.probe）：对密钥 ok、错密钥 rejected·auth
            let ok = host
                .probe_model(&format!("{upstream}/v1"), DIRECT_KEY, "")
                .unwrap();
            assert_eq!(ok["type"], "model.probe.result");
            assert_eq!(ok["status"], "ok", "{ok}");
            assert_eq!(ok["modelCount"], 2, "{ok}");
            // 没声明接口习惯：回执带按地址识别的结果（本机端口不是任何一家 =
            // 通用兼容）
            assert_eq!(ok["profile"], "generic", "{ok}");
            // 清单随回执带到前端（界面点选候选；壳只搬运不改形态）
            assert_eq!(ok["models"], json!(["test-model", "other-model"]), "{ok}");
            let bad = host
                .probe_model(&format!("{upstream}/v1"), "sk-wrong-key-000000", "")
                .unwrap();
            assert_eq!(bad["status"], "rejected", "{bad}");
            assert_eq!(bad["error"]["reason"], "auth", "{bad}");

            // 清空清单并重推：同一会话的下一条消息以 8013 收口，历史带结构化详情
            crate::ai_provider_commands::save(
                &user_dir,
                &crate::ai_provider_commands::Store::default(),
            )
            .unwrap();
            host.push_model_providers().unwrap();
            host.request(
                "user.message",
                json!({ "sessionId": sid, "text": "再说一句", "attachments": [], "thinking": null }),
            )
            .unwrap();
            let items = wait_history("8013 收口", &|items| {
                items
                    .iter()
                    .any(|it| it["kind"] == "error" && it["code"] == 8013)
            });
            let err = items.iter().rev().find(|it| it["kind"] == "error").unwrap();
            assert_eq!(err["detail"]["reason"], "not_configured", "{err}");
            assert_eq!(err["turn"]["resumable"], true, "配好后可续跑：{err}");
            assert_eq!(err["turn"]["reason"], "gateway_rejected", "{err}");
            r.done();
        }
    }
}
