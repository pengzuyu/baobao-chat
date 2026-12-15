//! bbrt-mcp：MCP client（D11 §2.10，2026-11-07 裁决新增）。
//!
//! 公司域能力统一经 MCP 网关/外部 server 供给（D14 §6.1）：本 crate 负责
//! 连接管理（stdio 子进程 / 远程 HTTP·SSE）、initialize 握手、
//! list_tools 动态发现（注入 `mcp.{server}.{tool}` 命名空间）与
//! tools/call 受控调用——**主体身份（OBO）逐请求注入**（D14 §6.2
//! 三层身份：连接凭证归传输层，sub=用户的 OBO 每次调用随行）。
//!
//! 与沙箱/管线的关系：发现的工具进 bbrt-tools 注册表后走同一九步管线
//! （gate→审批→脱敏）；本 crate 只做传输与命名空间，不做门控。
//!
//! 依赖方向：protocol（RiskLevel）；不依赖 session（连接随宿主进程，
//! 非会话级）。被 tools 依赖（网关工具执行转发）。

#![forbid(unsafe_code)]

pub mod call;
pub mod conn;
pub mod discovery;
pub mod http;
pub mod policy;
pub mod transport;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, SystemTime};

pub use call::{call_tool, McpCallResult, TokenProvider};
pub use conn::McpConnection;
pub use discovery::ToolEntry;
pub use policy::PolicyFilter;
pub use transport::{
    HttpTransport, McpServerConfig, SecretProvider, ServerMeta, StdioTransport, Transport,
    TransportConfig, secret_provider_from_path,
};

/// MCP client 错误（调用方映射协议错误码：未注册/断连标灰 → 8002；
/// 连接失败 → 8047 语义位，暂由调用方文案承载）
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("连接失败: {0}")]
    Connect(String),
    #[error("协议违规: {0}")]
    Protocol(String),
    #[error("调用失败: {0}")]
    Call(String),
    #[error("超时: {0}")]
    Timeout(String),
    #[error("不支持: {0}")]
    Unsupported(String),
    /// 用户「停止」中断：等响应期间取消旗置位，放弃等待（2026-12-14）。
    /// 不等于服务端已停工——stdio 下发过 notifications/cancelled，是否停由 server 决定
    #[error("已取消: {0}")]
    Cancelled(String),
}

impl McpError {
    /// 用户「停止」中断（调用方按停止口径回工具结果，不按失败）
    pub fn is_cancelled(&self) -> bool {
        matches!(self, McpError::Cancelled(_))
    }
}

/// 各 server 连接结果（单条失败不阻塞其余）
pub type ConnectResults = Vec<(String, Result<(), McpError>)>;

/// server 清单条目（`McpClient::inventory` 产出；list_plugins 自省面）
#[derive(Debug, Clone)]
pub struct McpServerInfo {
    pub name: String,
    /// "stdio" | "http"
    pub transport: String,
    /// 连接表在册=已连接（懒补连前/降级=false）
    pub connected: bool,
    /// 来源元数据（None=env 兜底启动）
    pub meta: Option<ServerMeta>,
}

/// 连接失败退避阶梯（秒）：同一 server 连续不可达时不再每轮装配/发现都
/// 重吃满握手超时。索引=fail 次数（第 1 次失败 15s、第 2 次 60s、第 3 次起 300s 封顶）
const BACKOFF_SECS: [u64; 4] = [0, 15, 60, 300];

/// 单 server 的重试状态
#[derive(Default)]
struct RetryState {
    fails: u32,
    next_at: Option<SystemTime>,
}

/// 连接在飞标记的守卫：无论成功、失败还是 panic，出作用域即释放——
/// 不留「该 server 永不再连」的僵尸标记
struct InflightGuard<'a> {
    client: &'a McpClient,
    name: String,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut s) = self.client.connecting.lock() {
            s.remove(&self.name);
        }
    }
}

/// 多 server 聚合客户端（bin 装配持有；连接生命周期与进程一致）
pub struct McpClient {
    conns: Mutex<HashMap<String, McpConnection>>,
    /// 已连接 server 的配置快照（reconfigure 判断「同名但配置变了」用——
    /// McpConnection 自身不保留配置）
    active: Mutex<HashMap<String, McpServerConfig>>,
    /// 主体令牌提供者（OboCache 闭包；每次调用现取——逐请求传播）
    tokens: TokenProvider,
    /// 用户级凭据提供者（D47：Http headers ${SECRET:key} 逐请求替换）
    secrets: SecretProvider,
    /// 全量配置（懒重连用：启动失败/无令牌降级的 server，登录后首次使用时补连；
    /// mcp.config 动态重配可替换——D22 §5.3/L3）
    configs: Mutex<Vec<McpServerConfig>>,
    /// 正在连接的 server（防并发重复拉起子进程/重复握手）
    connecting: Mutex<HashSet<String>>,
    /// 连接失败退避表（server 名 → 下次允许重试的时间）
    backoff: Mutex<HashMap<String, RetryState>>,
}

impl McpClient {
    /// 连接全部配置的 server（单条失败不阻塞其余——降级语义 D11 §2.10：
    /// 断连 server 的工具标灰，不拖垮其它来源）；返回 (client, 各 server 结果)。
    /// tokens 同时供 Http 传输（Authorization 头）与 call 层（_meta.bbcObo）逐请求取用；
    /// secrets 供 Http headers ${SECRET:key} 逐请求替换（D47——每次现读，零重启）
    pub fn connect(
        configs: &[McpServerConfig],
        tokens: TokenProvider,
        secrets: SecretProvider,
    ) -> (Self, ConnectResults) {
        let mut conns = HashMap::new();
        let mut active = HashMap::new();
        let mut results = vec![];
        for cfg in configs {
            match McpConnection::connect(cfg, tokens.clone(), secrets.clone()) {
                Ok(c) => {
                    active.insert(cfg.name.clone(), cfg.clone());
                    conns.insert(cfg.name.clone(), c);
                    results.push((cfg.name.clone(), Ok(())));
                }
                Err(e) => results.push((cfg.name.clone(), Err(e))),
            }
        }
        (
            Self {
                conns: Mutex::new(conns),
                active: Mutex::new(active),
                tokens,
                secrets,
                configs: Mutex::new(configs.to_vec()),
                connecting: Mutex::new(HashSet::new()),
                backoff: Mutex::new(HashMap::new()),
            },
            results,
        )
    }

    /// 全量重配（D22 §5.3：宿主 mcp.config 下发后调用）：
    /// - 名字与配置（PartialEq）都未变的连接**原样保留**（不打断在用 server）；
    /// - 同名但配置变化 → 断开旧连接（插件更新换版本目录场景），随懒补连重建；
    /// - 不在新配置中的连接断开移除（卸载/禁用）；
    /// - 新增 server **不立即连接**——走既有懒补连（下次 list_tools/call 入口），
    ///   失败降级语义与启动路径一致。
    pub fn reconfigure(&self, configs: Vec<McpServerConfig>) {
        let mut conns = match self.conns.lock() {
            Ok(c) => c,
            Err(_) => return,
        };
        let mut active = match self.active.lock() {
            Ok(a) => a,
            Err(_) => return,
        };
        conns.retain(|name, _| {
            match active.get(name) {
                Some(cur) => configs.iter().any(|c| c == cur), // 未变保留；变了/被移除 → 断开
                None => false,
            }
        });
        active.retain(|name, cur| configs.iter().any(|c| c == cur && &c.name == name));
        if let Ok(mut c) = self.configs.lock() {
            *c = configs;
        }
    }

    /// 按名取该 server 的统一身份受众（D38 单票制：call 层据此查票；
    /// 快照缺该 server → None=匿名）
    fn audience_of(&self, server: &str) -> Option<String> {
        self.active
            .lock()
            .ok()
            .and_then(|a| a.get(server).and_then(|c| c.audience.clone()))
    }

    /// 补连「配置表里有、连接表里没有」的 server（单条失败不阻塞其余——
    /// 降级语义 D11 §2.10）。
    ///
    /// 2026-12-15 根治：原实现在 `conns` 锁内逐个 `connect`，一个不可达
    /// server 就持锁 30s（CALL_TIMEOUT）——装插件触发 `mcp.config` 时主线程
    /// `reconfigure` 抢同一把锁，主循环停读 stdin，壳侧报「Runtime 响应超时:
    /// workspace.register」。现在连接全程不持表锁（锁只在取/插表那一下），
    /// 并发重复连接由 `connecting` 在飞表挡掉，失败按退避阶梯冷却。
    pub fn connect_missing(&self) -> ConnectResults {
        let configs = match self.configs.lock() {
            Ok(c) => c.clone(),
            Err(_) => return vec![],
        };
        let missing: Vec<McpServerConfig> = {
            let conns = match self.conns.lock() {
                Ok(c) => c,
                Err(_) => return vec![],
            };
            configs
                .into_iter()
                .filter(|c| !conns.contains_key(&c.name))
                .collect()
        };
        let mut results = vec![];
        for cfg in missing {
            match self.connect_one(&cfg) {
                Some(Ok(())) => results.push((cfg.name, Ok(()))),
                Some(Err(e)) => results.push((cfg.name, Err(e))),
                // 退避中 / 已有其他线程在连：本轮不产生条目（上轮已记过结果）
                None => {}
            }
        }
        results
    }

    /// 单 server 补连：锁外握手、锁内插表。
    ///
    /// 返回 `None` = 本轮跳过（退避期未到 / 已有其它线程在连）。
    fn connect_one(&self, cfg: &McpServerConfig) -> Option<Result<(), McpError>> {
        if !self.backoff_ready(&cfg.name) {
            return None;
        }
        let _inflight = self.begin_connect(&cfg.name)?;
        match McpConnection::connect(cfg, self.tokens.clone(), self.secrets.clone()) {
            Ok(c) => {
                eprintln!("[bbrt] MCP server '{}' 懒补连成功", cfg.name);
                if let Ok(mut m) = self.backoff.lock() {
                    m.remove(&cfg.name);
                }
                // 两张表分别取放（不嵌套）——与 reconfigure 的 conns→active
                // 顺序不成环
                if let Ok(mut a) = self.active.lock() {
                    a.insert(cfg.name.clone(), cfg.clone());
                }
                if let Ok(mut conns) = self.conns.lock() {
                    conns.insert(cfg.name.clone(), c);
                }
                Some(Ok(()))
            }
            Err(e) => {
                // 失败原因进 stderr（宿主汇入 bbrt.log）——此前静默 continue，
                // server 为什么断连日志里一片空白，真机排障只能靠猜
                eprintln!("[bbrt] MCP server '{}' 懒补连失败: {e}", cfg.name);
                self.note_fail(&cfg.name);
                Some(Err(e))
            }
        }
    }

    /// 退避期已过（未失败过 / 已到重试时间）
    fn backoff_ready(&self, name: &str) -> bool {
        match self.backoff.lock() {
            Ok(m) => match m.get(name).and_then(|r| r.next_at) {
                Some(t) => SystemTime::now() >= t,
                None => true,
            },
            Err(_) => true,
        }
    }

    /// 记一次失败并按阶梯排下次重试时间
    fn note_fail(&self, name: &str) {
        if let Ok(mut m) = self.backoff.lock() {
            let e = m.entry(name.to_string()).or_default();
            e.fails = e.fails.saturating_add(1);
            let idx = (e.fails as usize).min(BACKOFF_SECS.len() - 1);
            e.next_at = SystemTime::now().checked_add(Duration::from_secs(BACKOFF_SECS[idx]));
        }
    }

    /// 占在飞位（已被占→ None），配套 [`InflightGuard`] 出作用域释放
    fn begin_connect(&self, name: &str) -> Option<InflightGuard<'_>> {
        {
            let mut set = self.connecting.lock().ok()?;
            if !set.insert(name.to_string()) {
                return None;
            }
        }
        Some(InflightGuard {
            client: self,
            name: name.to_string(),
        })
    }

    /// 调用入口的按名补连（用户正在等这次调用，值得同步补一次；已有连接 /
    /// 退避中 / 别人在连 → 不等待，随后按「未连接」拒绝）
    fn ensure_connected(&self, server: &str) {
        let connected = self
            .conns
            .lock()
            .map(|c| c.contains_key(server))
            .unwrap_or(true);
        if connected {
            return;
        }
        let cfg = match self.configs.lock() {
            Ok(c) => c.iter().find(|c| c.name == server).cloned(),
            Err(_) => None,
        };
        if let Some(cfg) = cfg {
            let _ = self.connect_one(&cfg);
        }
    }

    /// 聚合发现全部工具（policy 过滤后；供 bbrt-tools 注册表注入）。
    /// 入口先补连——连接在锁外做（见 [`Self::connect_missing`]），
    /// 本函数自身只聚合已连 server（不持锁握手）。
    pub fn list_tools(&self, policy: &PolicyFilter) -> Vec<ToolEntry> {
        self.connect_missing();
        let mut all = vec![];
        if let Ok(mut conns) = self.conns.lock() {
            for (name, conn) in conns.iter_mut() {
                if policy.disabled(name) {
                    continue;
                }
                if let Ok(tools) = conn.list_tools() {
                    all.extend(tools);
                }
            }
        }
        policy.filter_tools(all)
    }

    /// server 清单快照（list_plugins 自省面；D26 OQ-3 同批）：配置表 × 连接态
    /// 求交，纯内存零网络——工具清单不在此列（模型 tools 数组已可见全量工具，
    /// 再发现一轮是无谓的调用期 roundtrip）。降级/未连 server 照列（connected=false）
    pub fn inventory(&self) -> Vec<McpServerInfo> {
        let configs = match self.configs.lock() {
            Ok(c) => c.clone(),
            Err(_) => return vec![],
        };
        let conns = match self.conns.lock() {
            Ok(c) => c,
            Err(_) => return vec![],
        };
        configs
            .iter()
            .map(|cfg| McpServerInfo {
                name: cfg.name.clone(),
                transport: match cfg.transport {
                    TransportConfig::Stdio { .. } => "stdio".into(),
                    TransportConfig::Http { .. } => "http".into(),
                },
                connected: conns.contains_key(&cfg.name),
                meta: cfg.meta.clone(),
            })
            .collect()
    }

    /// 受控调用（full_name = mcp.{server}.{tool}；OBO 从 tokens 现取注入 _meta）
    pub fn call(
        &self,
        full_name: &str,
        args: serde_json::Value,
    ) -> Result<McpCallResult, McpError> {
        self.call_inner(full_name, args, "agent", None)
    }

    /// 可取消调用（用户「停止」，2026-12-14）：连接表被别的会话占用时轮询等锁、
    /// 传输层等响应期间都周期查 `cancel`，置位即 [`McpError::Cancelled`]
    /// 返回——此前 MCP 调用不看旗，按停止要等到 30s 超时或服务端回包
    pub fn call_cancellable(
        &self,
        full_name: &str,
        args: serde_json::Value,
        cancel: Option<&AtomicBool>,
    ) -> Result<McpCallResult, McpError> {
        self.call_inner(full_name, args, "agent", cancel)
    }

    /// 归因身份（act）扩展位：专家装配器接线时替换默认 "agent"
    pub fn call_as(
        &self,
        full_name: &str,
        args: serde_json::Value,
        act: &str,
    ) -> Result<McpCallResult, McpError> {
        self.call_inner(full_name, args, act, None)
    }

    fn call_inner(
        &self,
        full_name: &str,
        args: serde_json::Value,
        act: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<McpCallResult, McpError> {
        let mut it = full_name.splitn(3, '.');
        match (it.next(), it.next(), it.next()) {
            (Some("mcp"), Some(server), Some(tool)) => {
                self.ensure_connected(server);
                let audience = self.audience_of(server);
                let mut conns = self.lock_conns(cancel)?;
                let conn = conns.get_mut(server).ok_or_else(|| {
                    McpError::Call(format!("MCP server 未连接: {server}（标灰）"))
                })?;
                let obo = audience
                    .as_deref()
                    .and_then(|a| (self.tokens)(a))
                    .unwrap_or_default();
                call_tool(conn, tool, args, &obo, act, cancel)
            }
            _ => Err(McpError::Call(format!("非法 MCP 工具名: {full_name}"))),
        }
    }

    /// 连接表加锁：无取消语义=直接 lock（旧行为）；带旗=try_lock 轮询——连接表
    /// 全局一把锁，别的会话的 MCP 调用持锁期间这里本来会盲等
    fn lock_conns(
        &self,
        cancel: Option<&AtomicBool>,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, McpConnection>>, McpError> {
        const SLICE: std::time::Duration = std::time::Duration::from_millis(50);
        loop {
            match self.conns.try_lock() {
                Ok(g) => return Ok(g),
                Err(TryLockError::Poisoned(_)) => {
                    return Err(McpError::Protocol("连接表锁中毒".into()))
                }
                Err(TryLockError::WouldBlock) => {
                    if cancel.is_none() {
                        return self
                            .conns
                            .lock()
                            .map_err(|_| McpError::Protocol("连接表锁中毒".into()));
                    }
                    if cancel.is_some_and(|f| f.load(AtomicOrdering::Relaxed)) {
                        return Err(McpError::Cancelled("等待 MCP 连接表".into()));
                    }
                    std::thread::sleep(SLICE);
                }
            }
        }
    }
}

/// 默认空令牌提供者（无票环境的本地 server 用；D38：按受众查恒 None）
pub fn no_token() -> TokenProvider {
    Arc::new(|_: &str| None)
}
