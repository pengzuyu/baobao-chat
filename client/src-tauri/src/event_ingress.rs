//! 事件接入管道（D48 §2 四段）：Ingress（webhook 监听/鉴权/幂等）→ 归一化信封 →
//! 规则路由（首匹配）→ 分派（L0 归档 / L1 通知 / L3 预处理 / L4 自主）。
//!
//! 口径（2026-12-26 D48 拍板）：
//! - webhook 监听器**独立 bind**（默认 127.0.0.1，可在配置改内网地址收外部推送）——
//!   与 /mcp/local（本机+轮换 token）物理分离，local_token 面绝不对外；
//! - 每 source 一个 secret（存 secrets.env 键 `<SRC大写>_WEBHOOK_SECRET`）——与 D47
//!   凭据体系统一；未配置 source 的请求 404 默认拒绝；
//! - 未匹配规则默认 L1 通知（宁多告知不默默丢）；dedup_key 24h 去重窗口；
//! - L3/L4 = 唤醒 agent 会话（复用定时任务链路：start_session(unattended) +
//!   user.message），mode=ask/full-auto 即「预处理/自主」——写操作审批卡恒在（L3）。
//! - 归一化 P0=raw（subject/summary 从 body 顶层常见字段试取）；精细适配器随插件
//!   （bbc.events，P1 起）。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::agent_bridge::AgentHost;

type Host<'a> = &'a AgentHost;

// ── 配置模型（eco/event-sources.json：listen + sources + rules 三合一）──

#[derive(Debug, Clone)]
pub struct SourceConfig {
    /// 事件源 id（webhook URL 段、secret 键名前缀）
    pub id: String,
    /// 鉴权方式：header-token（默认）/ bearer
    pub verify: String,
    /// 鉴权头名（header-token 用；缺省 X-Gitlab-Token——GitLab 惯例）
    pub verify_header: Option<String>,
    /// 身份过滤（可选）：payload 取值位置 + 期望值——不等则事件降 archive
    pub identity_path: Option<String>,
    pub identity_value: Option<String>,
    /// 注册来源插件（bbc.ext.events 导入；手动新增=None）。卸载/禁用插件时
    /// 据此停用对应源（规则保留，D48 §4「源标灰」）
    pub from_plugin: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct EventRule {
    pub id: String,
    /// match 维度（None=任意）
    pub source: Option<String>,
    pub r#type: Option<String>,
    /// payload 条件（dotted path + op + value；可选）
    pub path: Option<String>,
    pub op: Option<String>, // equals | contains
    pub value: Option<String>,
    /// archive | notify | prepare | auto
    pub action: String,
    /// L3/L4 关联 skill（写进唤醒 prompt）
    pub skill: Option<String>,
    /// L3/L4 会话档位（缺省 ask；auto 建议 full-auto）
    pub mode: Option<String>,
    /// 注册来源插件（导入预填；用户可改，卸载插件规则保留）
    pub from_plugin: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EventConfig {
    /// 监听地址（改后需重启应用生效）
    pub listen: String,
    pub sources: Vec<SourceConfig>,
    pub rules: Vec<EventRule>,
}

impl EventConfig {
    pub fn to_json(&self) -> Value {
        json!({
            "listen": self.listen,
            "sources": self.sources.iter().map(|s| json!({
                "id": s.id, "verify": s.verify,
                "verifyHeader": s.verify_header,
                "identityPath": s.identity_path, "identityValue": s.identity_value,
                "fromPlugin": s.from_plugin,
                "enabled": s.enabled,
            })).collect::<Vec<_>>(),
            "rules": self.rules.iter().map(|r| json!({
                "id": r.id, "source": r.source, "type": r.r#type,
                "path": r.path, "op": r.op, "value": r.value,
                "action": r.action, "skill": r.skill, "mode": r.mode,
                "fromPlugin": r.from_plugin,
            })).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let get_s = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
        let get_b = |o: &Value, k: &str| o.get(k).and_then(Value::as_bool).unwrap_or(true);
        let parse_sources = |a: &Vec<Value>| -> Vec<SourceConfig> {
            a.iter()
                .map(|s| SourceConfig {
                    id: get_s(s, "id").unwrap_or_default(),
                    verify: get_s(s, "verify").unwrap_or_else(|| "header-token".into()),
                    verify_header: get_s(s, "verifyHeader"),
                    identity_path: get_s(s, "identityPath"),
                    identity_value: get_s(s, "identityValue"),
                    from_plugin: get_s(s, "fromPlugin"),
                    enabled: get_b(s, "enabled"),
                })
                .collect()
        };
        let parse_rules = |a: &Vec<Value>| -> Vec<EventRule> {
            a.iter()
                .map(|r| EventRule {
                    id: get_s(r, "id").unwrap_or_default(),
                    source: get_s(r, "source"),
                    r#type: get_s(r, "type"),
                    path: get_s(r, "path"),
                    op: get_s(r, "op"),
                    value: get_s(r, "value"),
                    action: get_s(r, "action").unwrap_or_else(|| "notify".into()),
                    skill: get_s(r, "skill"),
                    mode: get_s(r, "mode"),
                    from_plugin: get_s(r, "fromPlugin"),
                })
                .collect()
        };
        // 默认内网共享（2026-12-26 用户拍板：意图口径「仅本机/内网共享」默认后者；
        // 推翻 D48 初版「默认 127.0.0.1」——门槛在 per-source secret：未注册 404、密钥错 401）
        EventConfig {
            listen: get_s(v, "listen").unwrap_or_else(|| "0.0.0.0:8791".into()),
            sources: v["sources"].as_array().map(parse_sources).unwrap_or_default(),
            rules: v["rules"].as_array().map(parse_rules).unwrap_or_default(),
        }
    }
}

// ── 事件信封 ──

#[derive(Debug, Clone)]
pub struct EventEnvelope {
    pub id: String,
    pub source: String,
    pub r#type: String,
    pub subject: String,
    pub summary: String,
    pub dedup_key: String,
    pub payload: Value,
    pub received_at: i64,
}

impl EventEnvelope {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id, "source": self.source, "type": self.r#type,
            "subject": self.subject, "summary": self.summary,
            "dedupKey": self.dedup_key, "payload": self.payload,
            "receivedAt": self.received_at,
        })
    }
}

/// 收件箱行（信封 + 分派结果）
#[derive(Debug, Clone)]
pub struct InboxEntry {
    pub envelope: EventEnvelope,
    pub action: String,
    pub session_id: Option<String>,
    pub note: Option<String>,
}

impl InboxEntry {
    fn to_json(&self) -> Value {
        json!({
            "envelope": self.envelope.to_json(),
            "action": self.action,
            "sessionId": self.session_id,
            "note": self.note,
        })
    }
}

// ── 事件中心（单例；监听线程与命令层共享）──

pub struct EventCenter {
    state: Mutex<EventState>,
    /// 编译期注入的 BBC 服务端 host（webhook 前缀选「发往服务端出口」网卡用）
    gateway_host: Option<String>,
    /// 监听线程实际状态（事件中心「切换中…→已生效」判定）：配置现读 ≠ 已绑定——改 listen
    /// 后监听线程要等空闲轮询才发现、释放端口再重绑，期间 bound 仍是旧地址
    listener: Mutex<ListenerStatus>,
}

#[derive(Default)]
struct ListenerStatus {
    /// 当前实际绑定的地址（启动未绑定/重绑中为 None）
    bound: Option<String>,
    /// 最近一次 bind 失败的（地址, 原因）；绑定成功即清
    error: Option<(String, String)>,
}

struct EventState {
    config: EventConfig,
    /// dedup_key → received_at（24h 窗口；惰性清理）
    dedup: HashMap<String, i64>,
}

const DEDUP_WINDOW_MS: i64 = 24 * 3600 * 1000;
/// webhook secret 在 secrets.env 的键名（`<SRC大写>_WEBHOOK_SECRET`）
fn secret_key_for(source: &str) -> String {
    format!("{}_WEBHOOK_SECRET", source.to_ascii_uppercase().replace('-', "_"))
}

impl EventCenter {
    /// user_dir 由调用方每次现取（host.user_data_dir()——D40 跟随用户切换，
    /// 配置/凭据/收件箱全部 per-user）
    pub fn new(gateway_host: Option<String>) -> Self {
        Self {
            state: Mutex::new(EventState {
                config: EventConfig::default(),
                dedup: HashMap::new(),
            }),
            gateway_host,
            listener: Mutex::new(ListenerStatus::default()),
        }
    }

    fn config_path(&self, user_dir: &std::path::Path) -> PathBuf {
        user_dir.join("eco/event-sources.json")
    }

    fn load_config(user_dir: &std::path::Path) -> EventConfig {
        std::fs::read_to_string(user_dir.join("eco/event-sources.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .map(|v| EventConfig::from_json(&v))
            // 缺失/损坏 → 走 from_json 默认（listen=0.0.0.0:8791 内网共享）——
            // 不用 derive Default（listen 空串会让端口解析为空）
            .unwrap_or_else(|| EventConfig::from_json(&serde_json::json!({})))
    }

    /// 读配置（前端事件中心；每次现读——用户切换/外部改动即时反映）
    pub fn config_json(&self, user_dir: &std::path::Path) -> Value {
        let _ = &self.state; // dedup 状态与配置无关；配置不驻内存缓存
        Self::load_config(user_dir).to_json()
    }

    /// 写配置（前端事件中心保存；listen 变更重启应用生效）
    pub fn set_config(&self, user_dir: &std::path::Path, v: &Value) -> Result<(), String> {
        let config = EventConfig::from_json(v);
        let path = self.config_path(user_dir);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(
            path,
            serde_json::to_string_pretty(&config.to_json()).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let mut st = self.state.lock().unwrap();
        st.config = config; // 内存副本供监听线程热用
        Ok(())
    }

    /// 生成/轮换某 source 的 webhook secret（随机串；写 secrets.env——壳侧合并写
    /// 与 read_secrets_env 同源锁定）。返回明文一次（事件中心展示给用户抄到平台侧）
    pub fn rotate_secret(&self, user_dir: &std::path::Path, source_id: &str) -> Result<String, String> {
        let val = format!("whk_{}", uuid::Uuid::new_v4().simple());
        let path = user_dir.join("eco/secrets.env");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        merge_secret_env(&path, &secret_key_for(source_id), &val)?;
        Ok(val)
    }

    /// Ingress 主入口（监听线程调）：鉴权 → 归一化 → 幂等 → 规则 → 分派 → 收件箱。
    /// 配置/凭据/收件箱全部按 user_dir 现读（D40 跟随用户切换）。返回 HTTP 状态码与文案
    pub fn handle_webhook(
        &self,
        host: Host,
        user_dir: &std::path::Path,
        source: &str,
        headers: &[(String, String)],
        body: &str,
    ) -> (u16, &'static str) {
        let payload: Value = match serde_json::from_str(body) {
            Ok(v) => v,
            Err(_) => return (400, "body not json"),
        };
        let config = Self::load_config(user_dir);
        // 持锁段：幂等 + 规则判定（提取 action/mode/skill 后即放锁——分派是慢操作）
        let (cfg, envelope, action, mode, skill, matched) = {
            let mut st = self.state.lock().unwrap();
            let Some(cfg) = config.sources.iter().find(|s| s.id == source && s.enabled).cloned() else {
                return (404, "unknown source");
            };
            let envelope = normalize(source, &payload);
            let now = now_ms();
            st.dedup.retain(|_, t| now - *t < DEDUP_WINDOW_MS);
            if st.dedup.contains_key(&envelope.dedup_key) {
                return (200, "duplicate ignored");
            }
            st.dedup.insert(envelope.dedup_key.clone(), now);
            let rule = config
                .rules
                .iter()
                .find(|r| rule_matches(r, &envelope, &payload));
            let hit = (
                rule.map(|r| r.action.clone()).unwrap_or_else(|| "notify".into()),
                rule.and_then(|r| r.mode.clone()),
                rule.and_then(|r| r.skill.clone()),
                rule.is_some(),
            );
            (cfg, envelope, hit.0, hit.1, hit.2, hit.3)
        };
        let Some(secret) = self.secret_of(user_dir, source) else {
            return (404, "source not configured");
        };
        // 鉴权（大小写不敏感取头）
        let header_of = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        let ok = match cfg.verify.as_str() {
            "bearer" => header_of("authorization")
                .and_then(|v| v.strip_prefix("Bearer ").map(str::to_string))
                .map(|t| t == secret)
                .unwrap_or(false),
            _ => {
                let h = cfg
                    .verify_header
                    .clone()
                    .unwrap_or_else(|| "X-Gitlab-Token".into());
                header_of(&h).map(|v| v == secret).unwrap_or(false)
            }
        };
        if !ok {
            return (401, "bad secret");
        }

        let mut entry = InboxEntry {
            envelope: envelope.clone(),
            action: action.clone(),
            session_id: None,
            note: if matched {
                None
            } else {
                Some("未匹配规则，默认通知".into())
            },
        };

        // 身份过滤（可选）：不匹配 → 降 archive
        if let (Some(p), Some(v)) = (&cfg.identity_path, &cfg.identity_value) {
            let got = json_path(&payload, p).unwrap_or_default();
            if got != *v {
                entry.action = "archive".into();
                entry.note = Some("身份过滤不匹配".into());
            }
        }

        // 分派（mode：prepare 缺省 ask、auto 缺省 full-auto；规则显式 mode 优先）
        match entry.action.as_str() {
            "prepare" | "auto" => {
                let m = mode.unwrap_or_else(|| {
                    if entry.action == "auto" {
                        "full-auto".into()
                    } else {
                        "ask".into()
                    }
                });
                match wake_agent(host, &envelope, entry.action.as_str(), &m, &skill) {
                    Ok(sid) => entry.session_id = Some(sid),
                    Err(e) => entry.note = Some(format!("会话启动失败: {e}")),
                }
            }
            "archive" => {}
            // L1 通知：落收件箱 + emit（前端提示音/弹条挂 event://arrived）
            _ => {
                entry.action = "notify".into();
            }
        }

        append_inbox(user_dir, &entry);
        (200, "accepted")
    }

    /// webhook 鉴权 secret（读 secrets.env；未配置=None=404）
    fn secret_of(&self, user_dir: &std::path::Path, source_id: &str) -> Option<String> {
        crate::agent_bridge::read_secrets_env(&user_dir.join("eco/secrets.env"))
            .iter()
            .find(|(k, _)| k == &secret_key_for(source_id))
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    }

    /// 收件箱（尾部 N 条，时间倒序）
    pub fn inbox_list(&self, user_dir: &std::path::Path, limit: usize) -> Vec<Value> {
        read_inbox(user_dir, limit)
    }

    /// 注入测试事件（事件中心「测试」按钮）——走完整管道（不鉴权）
    pub fn fire_test(&self, host: Host, user_dir: &std::path::Path, source: &str) -> Result<Value, String> {
        let body = json!({
            "test": true,
            "title": format!("{} 测试事件", source),
            "summary": "事件中心手动触发的连通性测试",
        });
        let (code, msg) =
            self.handle_webhook(host, user_dir, source, &[("X-Gitlab-Token".into(), self.secret_of(user_dir, source).unwrap_or_default())], &body.to_string());
        if code == 200 {
            Ok(json!({ "ok": true, "note": msg }))
        } else {
            Err(format!("HTTP {code}: {msg}"))
        }
    }

    /// 监听地址（页面展示；读当前用户配置）
    pub fn listen_addr(&self, user_dir: &std::path::Path) -> String {
        Self::load_config(user_dir).listen
    }

    /// 监听状态（事件中心展示 + 切换接收范围后等生效）：configured=配置现读，
    /// bound=监听线程实际绑定地址（None=未绑定/重绑中），error=最近 bind 失败的地址与原因
    pub fn listen_status(&self, user_dir: &std::path::Path) -> Value {
        let configured = Self::load_config(user_dir).listen;
        let st = self.listener.lock().unwrap();
        json!({
            "configured": configured,
            "bound": st.bound,
            "error": st.error.as_ref().map(|(addr, reason)| json!({ "addr": addr, "reason": reason })),
        })
    }

    fn set_bound(&self, addr: &str) {
        *self.listener.lock().unwrap() = ListenerStatus { bound: Some(addr.to_string()), error: None };
    }

    fn set_bind_error(&self, addr: &str, reason: &str) {
        *self.listener.lock().unwrap() =
            ListenerStatus { bound: None, error: Some((addr.to_string(), reason.to_string())) };
    }

    /// webhook 展示前缀（意图化口径，2026-12-26）：监听回环=仅本机 → 127.0.0.1；
    /// 内网共享（0.0.0.0/具体地址）→ 「发往服务端出口 > 同网段 > 首个非回环」网卡
    /// （local_host_addrs 已按此排序）。枚举失败回落监听 host 原值
    pub fn webhook_base(&self, user_dir: &std::path::Path) -> String {
        let listen = Self::load_config(user_dir).listen;
        let host = listen.split(':').next().unwrap_or("127.0.0.1");
        let port = listen.rsplit(':').next().unwrap_or("8791");
        let loopback = host.starts_with("127.") || host == "localhost" || host == "::1";
        let ip = if loopback {
            "127.0.0.1".to_string()
        } else {
            local_host_addrs(self.gateway_host.as_deref())
                .into_iter()
                .find(|a| !a.loopback)
                .map(|a| a.ip)
                .unwrap_or_else(|| host.to_string())
        };
        format!("http://{ip}:{port}")
    }

    /// 插件清单 bbc.ext.events 适配器声明 → 事件源 + 默认规则导入（D48 §4 P1，
    /// 2026-12-26 实现）。幂等：源已存在只重新启用（用户改过的 verify 等不动），
    /// 规则按「插件+源+条件」签名去重；secret 只在缺失时生成并返回明文一次。
    /// 返回 { sourceId, secret?, envKey, rulesAdded, reenabled }
    pub fn import_plugin_events(
        &self,
        user_dir: &std::path::Path,
        plugin_id: &str,
        decl: &Value,
    ) -> Result<Value, String> {
        let source = non_empty_str(decl.get("source"))
            .ok_or("bbc.ext.events 缺 source（事件源 id）")?;
        if !source.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("事件源 id 非法（限字母数字-_）: {source}"));
        }
        let verify = non_empty_str(decl.get("verify")).unwrap_or_else(|| "header-token".into());
        let verify_header = non_empty_str(decl.get("verifyHeader"));
        let mut config = Self::load_config(user_dir);
        let mut rules_added = 0usize;
        let mut reenabled = false;
        if let Some(s) = config.sources.iter_mut().find(|s| s.id == source) {
            if !s.enabled {
                s.enabled = true;
                reenabled = true;
            }
        } else {
            config.sources.push(SourceConfig {
                id: source.clone(),
                verify,
                verify_header,
                identity_path: None,
                identity_value: None,
                from_plugin: Some(plugin_id.to_string()),
                enabled: true,
            });
        }
        // types[] → 默认规则（match 缺省=任意事件；action 缺省 notify）
        if let Some(types) = decl.get("types").and_then(Value::as_array) {
            for (i, t) in types.iter().enumerate() {
                let (path, op, value) = match t.get("match") {
                    Some(m) => (
                        non_empty_str(m.get("path")),
                        non_empty_str(m.get("op")),
                        non_empty_str(m.get("value")),
                    ),
                    None => (None, None, None),
                };
                let exists = config.rules.iter().any(|r| {
                    r.from_plugin.as_deref() == Some(plugin_id)
                        && r.source.as_deref() == Some(source.as_str())
                        && r.path == path
                        && r.op == op
                        && r.value == value
                });
                if exists {
                    continue;
                }
                config.rules.push(EventRule {
                    id: format!("plg-{source}-{i}"),
                    source: Some(source.clone()),
                    r#type: None,
                    path,
                    op,
                    value,
                    action: non_empty_str(t.get("action")).unwrap_or_else(|| "notify".into()),
                    skill: non_empty_str(t.get("skill")),
                    mode: non_empty_str(t.get("mode")),
                    from_plugin: Some(plugin_id.to_string()),
                });
                rules_added += 1;
            }
        }
        self.set_config(user_dir, &config.to_json())?;
        // secret：只在缺失时生成（重装/升级不轮换；明文仅新建这一次返回）
        let mut secret = None;
        if self.secret_of(user_dir, &source).is_none() {
            secret = Some(self.rotate_secret(user_dir, &source)?);
        }
        Ok(json!({
            "sourceId": source,
            "webhookUrl": format!("{}/webhook/{source}", self.webhook_base(user_dir)),
            "secret": secret,
            "envKey": secret_key_for(&source),
            "rulesAdded": rules_added,
            "reenabled": reenabled,
        }))
    }

    /// 插件卸载/禁用 → 其注册的源停用（规则保留；重装/再启用经 import_plugin_events
    /// 自动恢复）。返回停用的源数
    pub fn mark_plugin_sources_gone(&self, user_dir: &std::path::Path, plugin_id: &str) -> usize {
        let mut config = Self::load_config(user_dir);
        let mut n = 0usize;
        for s in &mut config.sources {
            if s.from_plugin.as_deref() == Some(plugin_id) && s.enabled {
                s.enabled = false;
                n += 1;
            }
        }
        if n > 0 {
            let _ = self.set_config(user_dir, &config.to_json());
        }
        n
    }

    /// 源 secret 确保存在（缺失才生成；明文仅新建这一次返回——已有 secret 不回读）。
    /// 自定义源「起名即出 secret」一步到位用
    pub fn ensure_secret(&self, user_dir: &std::path::Path, source_id: &str) -> Result<Value, String> {
        let webhook_url = format!("{}/webhook/{source_id}", self.webhook_base(user_dir));
        if self.secret_of(user_dir, source_id).is_none() {
            let v = self.rotate_secret(user_dir, source_id)?;
            return Ok(json!({ "secret": v, "envKey": secret_key_for(source_id), "created": true, "webhookUrl": webhook_url }));
        }
        Ok(json!({ "secret": Value::Null, "envKey": secret_key_for(source_id), "created": false, "webhookUrl": webhook_url }))
    }
}

/// 非空字符串字段
fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty())
}

// ── 归一化（P0=raw；精细适配器随插件 P1）──

fn normalize(source: &str, payload: &Value) -> EventEnvelope {
    let subject = ["title", "subject", "name", "summary"]
        .iter()
        .find_map(|k| payload.get(*k).and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| {
            let raw = payload.to_string();
            raw.chars().take(80).collect()
        });
    let summary = ["summary", "message", "text", "detail"]
        .iter()
        .find_map(|k| payload.get(*k).and_then(Value::as_str))
        .map(|s| s.chars().take(120).collect())
        .unwrap_or_else(|| subject.clone());
    let dedup = format!(
        "{source}:{}",
        payload.get("dedup_key").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| {
            // 无业务幂等键：body 摘要 + 分钟窗（同分钟同 body 视为重推）
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut h = DefaultHasher::new();
            payload.to_string().hash(&mut h);
            format!("{}-{:x}", now_ms() / 60_000, h.finish())
        })
    );
    EventEnvelope {
        id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
        source: source.to_string(),
        r#type: "raw".into(),
        subject,
        summary,
        dedup_key: dedup,
        payload: payload.clone(),
        received_at: now_ms(),
    }
}

// ── 规则匹配（dotted path + equals/contains；首匹配）──

fn rule_matches(rule: &EventRule, env: &EventEnvelope, payload: &Value) -> bool {
    if let Some(s) = &rule.source {
        if *s != env.source {
            return false;
        }
    }
    if let Some(t) = &rule.r#type {
        if *t != env.r#type {
            return false;
        }
    }
    if let (Some(p), Some(op), Some(v)) = (&rule.path, &rule.op, &rule.value) {
        let got = match json_path(payload, p) {
            Some(g) => g,
            None => return false,
        };
        let hit = match op.as_str() {
            "contains" => got.contains(v.as_str()),
            _ => got == *v,
        };
        if !hit {
            return false;
        }
    } else if rule.path.is_some() || rule.op.is_some() || rule.value.is_some() {
        return false; // 条件残缺视为不匹配（配置错误宁不命中）
    }
    true
}

/// 极简 dotted-path 取值（`$.a.b.c`；`[*]` 数组通配——首个匹配元素）。
/// 自造不引 jsonpath 依赖；够 P0 规则与身份过滤用
fn json_path(v: &Value, path: &str) -> Option<String> {
    let mut cur = v;
    let segs: Vec<&str> = path
        .trim_start_matches("$.")
        .split('.')
        .filter(|s| !s.is_empty())
        .collect();
    for seg in segs {
        let (key, wild) = match seg.strip_suffix("[*]") {
            Some(k) => (k, true),
            None => (seg, false),
        };
        cur = cur.get(key)?;
        if wild {
            // 通配与数组语义统一：取到数组 → 首元素字符串（contains 匹配友好；
            // 空数组=空串）。`b[*]` 与 `b` 同效
            if let Some(arr) = cur.as_array() {
                return arr
                    .first()
                    .map(|e| e.as_str().map(str::to_string).unwrap_or_else(|| e.to_string()))
                    .or_else(|| Some(String::new()));
            }
        }
    }
    match cur {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => match other.as_array() {
            Some(arr) => arr
                .first()
                .map(|e| e.as_str().map(str::to_string).unwrap_or_else(|| e.to_string()))
                .or_else(|| Some(String::new())),
            None => Some(other.to_string()),
        },
    }
}

// ── 分派 ──

/// L3/L4：唤醒 agent 会话（复用定时任务链路：start_session unattended + user.message）
fn wake_agent(
    host: Host,
    env: &EventEnvelope,
    action: &str,
    mode: &str,
    skill: &Option<String>,
) -> Result<String, String> {
    let title = format!("[事件] {}", env.subject);
    let sid = host.start_session("", mode, None, Some(&title), true, None, None, None)?;
    let skill_line = skill
        .as_deref()
        .map(|s| format!("按 `{s}` skill 的流程执行。"))
        .unwrap_or_default();
    let depth = if action == "auto" {
        "这是自主处理档：直接完成处理并在结束后给出结果报告。"
    } else {
        "这是预处理档：完成分析与方案，涉及对外写操作（提交/评论/重试等）先征求用户确认。"
    };
    let text = format!(
        "【事件驱动】{} ({})\n{}\n{}\n事件 payload：{}",
        env.subject, env.source, skill_line, depth, env.payload
    );
    let rep = host.request(
        "user.message",
        json!({ "sessionId": sid, "text": text, "attachments": [], "thinking": Value::Null }),
    )?;
    if rep["type"] == "error" {
        let _ = host.fire("session.end", json!({ "sessionId": sid, "reason": "normal" }));
        return Err(rep["message"].as_str().unwrap_or("runtime error").to_string());
    }
    Ok(sid)
}

// ── 收件箱（JSONL 追加；读尾部 N 条）──

fn inbox_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("eco/events/inbox.jsonl")
}

fn append_inbox(data_dir: &std::path::Path, entry: &InboxEntry) {
    use std::io::Write;
    if let Some(parent) = inbox_path(data_dir).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(inbox_path(data_dir))
    {
        let _ = writeln!(f, "{}", entry.to_json());
    }
}

/// 尾部 N 条（时间倒序=文件序倒取）
fn read_inbox(data_dir: &std::path::Path, limit: usize) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(inbox_path(data_dir)) else {
        return Vec::new();
    };
    text.lines()
        .rev()
        .take(limit)
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// 网关 URL → host（去掉 scheme/端口；IPv4 字面量才可用于选路探测，域名返回 None）
pub(crate) fn gateway_host_of(gateway: &str) -> Option<String> {
    let rest = gateway
        .strip_prefix("http://")
        .or_else(|| gateway.strip_prefix("https://"))
        .unwrap_or(gateway);
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or(authority);
    if host.split('.').all(|s| s.parse::<u8>().is_ok()) && host.contains('.') {
        Some(host.to_string())
    } else {
        None
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 壳侧 secrets.env 合并写（读行→原位替换/追加；保注释顺序）——与 bbrt-sec::secrets
/// merge_key / 壳内 read_secrets_env 三者语义同源锁定，改动须同步
fn merge_secret_env(path: &std::path::Path, key: &str, value: &str) -> Result<(), String> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let new_line = format!("{key}={value}");
    if let Some(pos) = lines
        .iter()
        .position(|l| l.trim().trim_start_matches("export ").split('=').next().map(str::trim) == Some(key))
    {
        lines[pos] = new_line;
    } else {
        lines.push(new_line);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    std::fs::write(path, out).map_err(|e| format!("凭据写入失败: {e}"))
}

// ── 本机地址枚举（事件中心拼真实 webhook URL 用）──

/// 单个候选地址（一张网卡一个 IPv4）
#[derive(Debug, Clone, PartialEq)]
pub struct HostAddr {
    pub ip: String,
    /// 网卡名（unix ifa_name / Windows FriendlyName）——Windows 虚拟网卡多
    /// （WSL/Hyper-V/VMware），靠它区分哪张是真内网
    pub name: Option<String>,
    /// 子网掩码四段（未知 None）
    pub mask: Option<[u8; 4]>,
    /// 发往 BBC 服务端（编译期注入）的路由出口网卡——服务端与推送方（GitLab/Jenkins）
    /// 同内网时，推送可达的就是这张网卡。读系统路由表最长前缀匹配得出，不开 socket：
    /// 服务端不在本机任何网段（经路由器转发，如 172.16 段）时同网段判不出来，靠它定默认
    pub route_to_gateway: bool,
    /// 与编译期注入的 BBC 服务端同网段（按真实掩码）
    pub same_subnet_as_gateway: bool,
    /// 回环（仅本机可达；恒排末位兜底）
    pub loopback: bool,
}

impl HostAddr {
    /// 按真实掩码判同网段（掩码未知/全零不判）
    fn same_subnet(ip: [u8; 4], mask: Option<[u8; 4]>, gw: Option<[u8; 4]>) -> bool {
        match (mask, gw) {
            (Some(m), Some(g)) if m != [0, 0, 0, 0] => (0..4).all(|i| ip[i] & m[i] == g[i] & m[i]),
            _ => false,
        }
    }
}

/// 本机候选地址。**不开任何 socket**：UDP 探测法在 Windows 防火墙 / macOS 应用防火墙
/// 下会被当作「监听入站」弹授权，用户点取消还会生成拦截规则、连累 webhook 监听本身——
/// 各平台走原生枚举：unix getifaddrs（libc 在依赖树）/ Windows GetAdaptersAddresses；
/// 「发往服务端的路由出口」同样读原生路由接口（macOS sysctl / Linux procfs / Win IpHelper）。
/// 排序：路由出口 → 与服务端同网段 → 平台返回序；末位恒补 127.0.0.1（GitLab/Jenkins 跑本机）
pub fn local_host_addrs(gateway_host: Option<&str>) -> Vec<HostAddr> {
    let gw = gateway_host.and_then(parse_ipv4);
    let mut out = platform_addrs(gw);
    let mut seen: Vec<String> = Vec::new();
    out.retain(|a| {
        if seen.contains(&a.ip) {
            false
        } else {
            seen.push(a.ip.clone());
            true
        }
    });
    for a in &mut out {
        a.same_subnet_as_gateway = parse_ipv4(&a.ip)
            .map(|ip| HostAddr::same_subnet(ip, a.mask, gw))
            .unwrap_or(false);
    }
    out.sort_by_key(|a| (!a.route_to_gateway, !a.same_subnet_as_gateway));
    out.push(HostAddr {
        ip: "127.0.0.1".into(),
        name: None,
        mask: Some([255, 0, 0, 0]),
        route_to_gateway: false,
        same_subnet_as_gateway: false,
        loopback: true,
    });
    out
}

fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut o = [0u8; 4];
    let mut it = s.split('.');
    for v in o.iter_mut() {
        *v = it.next()?.parse().ok()?;
    }
    it.next().is_none().then_some(o)
}

fn fmt_ipv4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// 前缀长度 → 掩码四段（Windows OnLinkPrefixLength 用；unix 直接拿 netmask）
#[cfg(any(windows, test))]
fn prefix_mask(prefix: u8) -> [u8; 4] {
    let mut m = [0u8; 4];
    for (i, o) in m.iter_mut().enumerate() {
        let bits = (prefix as usize).saturating_sub(i * 8).min(8);
        *o = if bits == 8 { 255 } else { ((0xFFu16 << (8 - bits)) & 0xFF) as u8 };
    }
    m
}

#[cfg(unix)]
fn platform_addrs(gw: Option<[u8; 4]>) -> Vec<HostAddr> {
    let route_name = gw.and_then(route_iface_to);
    let mut out: Vec<HostAddr> = Vec::new();
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            // IFF_UP/IFF_LOOPBACK 常量值 macOS 与 Linux 不同——取 libc 的按平台常量，不写死
            let up = ifa.ifa_flags & libc::IFF_UP as libc::c_uint != 0;
            let lo = ifa.ifa_flags & libc::IFF_LOOPBACK as libc::c_uint != 0;
            let Some(ip) = sockaddr_ipv4(ifa.ifa_addr) else { continue };
            // 未启用 / 回环 / 未指定 / 链路本地（169.254，VPN 与 awdl 常见）不算候选
            if !up || lo || ip == [0, 0, 0, 0] || ip[..2] == [169, 254] {
                continue;
            }
            let name = (!ifa.ifa_name.is_null())
                .then(|| std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned());
            out.push(HostAddr {
                route_to_gateway: route_name.as_deref() == name.as_deref(),
                name,
                ip: fmt_ipv4(ip),
                mask: sockaddr_ipv4(ifa.ifa_netmask),
                same_subnet_as_gateway: false,
                loopback: false,
            });
        }
        libc::freeifaddrs(head);
    }
    out
}

/// sockaddr → IPv4 四段（仅 AF_INET）。sockaddr_in 两平台同布局：前 4 字节 family(+len)/port，
/// sin_addr 在偏移 4；网络序 u32 的内存字节序即点分顺序
#[cfg(unix)]
unsafe fn sockaddr_ipv4(sa: *const libc::sockaddr) -> Option<[u8; 4]> {
    if sa.is_null() || (*sa).sa_family as libc::c_int != libc::AF_INET {
        return None;
    }
    let b = std::slice::from_raw_parts(sa.cast::<u8>(), 8);
    Some([b[4], b[5], b[6], b[7]])
}

/// 发往目标 IP 的出口网卡名（macOS）：sysctl NET_RT_DUMP 读路由表做最长前缀匹配。
/// 消息 = rt_msghdr + rtm_addrs 位序排列的 sockaddr（每个按 8 字节向上取整），sin_addr 在槽位偏移 4
#[cfg(target_os = "macos")]
fn route_iface_to(dst: [u8; 4]) -> Option<String> {
    unsafe {
        let mut mib: [libc::c_int; 6] = [
            libc::CTL_NET,
            libc::PF_ROUTE,
            0,
            libc::AF_INET,
            libc::NET_RT_DUMP,
            libc::RTF_UP,
        ];
        let mut len: libc::size_t = 0;
        if libc::sysctl(mib.as_mut_ptr(), 6, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) != 0
            || len == 0
        {
            return None;
        }
        // 两次调用间路由表可能增长，多留余量；按 u64 分配保证结构体对齐
        let buf: Vec<u64> = vec![0u64; ((len as usize) + 4096).div_ceil(8)];
        let total = buf.len() * 8;
        let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, total);
        len = total;
        if libc::sysctl(mib.as_mut_ptr(), 6, buf.as_ptr() as *mut libc::c_void, &mut len, std::ptr::null_mut(), 0) != 0 {
            return None;
        }
        let hdr = std::mem::size_of::<libc::rt_msghdr>();
        let mut best: Option<(u32, libc::c_ushort)> = None;
        let mut off = 0usize;
        while off + hdr <= len {
            let rtm = std::ptr::read_unaligned(bytes[off..].as_ptr() as *const libc::rt_msghdr);
            let msglen = rtm.rtm_msglen as usize;
            if msglen < hdr || off + msglen > len {
                break;
            }
            let end = off + msglen;
            let mut cursor = off + hdr;
            let mut dst_sa: Option<[u8; 4]> = None;
            let mut mask_sa: Option<[u8; 4]> = None;
            // rtm_addrs 位序即 sockaddr 排列序：bit0=RTA_DST、bit2=RTA_NETMASK
            for bit in 0..8 {
                if rtm.rtm_addrs & (1 << bit) == 0 {
                    continue;
                }
                if cursor + 8 > end {
                    break;
                }
                let sa = &bytes[cursor..cursor + 8];
                match bit {
                    0 => dst_sa = Some([sa[4], sa[5], sa[6], sa[7]]),
                    2 => mask_sa = Some([sa[4], sa[5], sa[6], sa[7]]),
                    _ => {}
                }
                let sa_len = sa[0] as usize;
                cursor += if sa_len > 0 { (sa_len + 7) & !7 } else { 8 };
            }
            off = end;
            let Some(d) = dst_sa else { continue };
            if rtm.rtm_flags & (libc::RTF_REJECT | libc::RTF_BLACKHOLE) != 0 {
                continue;
            }
            let (mask, plen): ([u8; 4], u32) = if rtm.rtm_flags & libc::RTF_HOST != 0 {
                ([255; 4], 32)
            } else {
                match mask_sa {
                    Some(m) => (m, m.iter().map(|b| b.count_ones()).sum()),
                    None => ([0; 4], 0),
                }
            };
            if (0..4).all(|i| d[i] & mask[i] == dst[i] & mask[i])
                && best.map(|(p, _)| plen > p).unwrap_or(true)
            {
                best = Some((plen, rtm.rtm_index));
            }
        }
        let idx = best?.1 as libc::c_uint;
        let mut name = [0 as libc::c_char; libc::IFNAMSIZ];
        let p = libc::if_indextoname(idx, name.as_mut_ptr());
        if p.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}

/// 发往目标 IP 的出口网卡名（Linux）：/proc/net/route 最长前缀匹配。
/// 列：Iface Destination Gateway Flags RefCnt Use Metric Mask…；地址列是小端 u32 十六进制，
/// to_le_bytes 还原成网络序四段
#[cfg(any(target_os = "linux", test))]
fn parse_proc_route(text: &str, dst: [u8; 4]) -> Option<String> {
    const RTF_UP: u32 = 0x1;
    const RTF_REJECT: u32 = 0x200;
    let mut best: Option<(u32, &str)> = None;
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 8 {
            continue;
        }
        let (Ok(flags), Ok(d), Ok(m)) = (
            u32::from_str_radix(f[3], 16),
            u32::from_str_radix(f[1], 16),
            u32::from_str_radix(f[7], 16),
        ) else {
            continue;
        };
        if flags & RTF_UP == 0 || flags & RTF_REJECT != 0 {
            continue;
        }
        let (db, mb) = (d.to_le_bytes(), m.to_le_bytes());
        if !(0..4).all(|i| db[i] & mb[i] == dst[i] & mb[i]) {
            continue;
        }
        let plen = mb.iter().map(|b| b.count_ones()).sum::<u32>();
        if best.map(|(p, _)| plen > p).unwrap_or(true) {
            best = Some((plen, f[0]));
        }
    }
    best.map(|(_, n)| n.to_string())
}

#[cfg(target_os = "linux")]
fn route_iface_to(dst: [u8; 4]) -> Option<String> {
    parse_proc_route(&std::fs::read_to_string("/proc/net/route").ok()?, dst)
}

#[cfg(windows)]
fn platform_addrs(gw: Option<[u8; 4]>) -> Vec<HostAddr> {
    use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{
        AF_INET, IpDadStateDeprecated, IpDadStatePreferred, SOCKADDR_IN,
    };

    let route_idx = gw.and_then(route_index_to);
    // 两段式：先问长度（返回 ERROR_BUFFER_OVERFLOW 并回填 size）再取数据；
    // 缓冲按 u64 分配保证结构体 8 字节对齐
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let buf: Vec<u64> = loop {
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut size,
            )
        };
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if ret != 0 {
            crate::hlog!("[bbc-events] GetAdaptersAddresses 失败: {ret}");
            return Vec::new();
        }
        break buf;
    };
    let mut out = Vec::new();
    unsafe {
        let mut cur: *const IP_ADAPTER_ADDRESSES_LH = buf.as_ptr().cast();
        while !cur.is_null() {
            let a = &*cur;
            cur = a.Next;
            if a.OperStatus != IfOperStatusUp || a.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                continue;
            }
            let name = (!a.FriendlyName.is_null()).then(|| a.FriendlyName.to_string().ok()).flatten();
            let mut ua = a.FirstUnicastAddress;
            while !ua.is_null() {
                let u = &*ua;
                ua = u.Next;
                // Tentative/Duplicate/Invalid 态地址不可用；Preferred/Deprecated 均可收包
                if u.DadState != IpDadStatePreferred && u.DadState != IpDadStateDeprecated {
                    continue;
                }
                let sa = u.Address.lpSockaddr;
                if sa.is_null() || (*sa).sa_family != AF_INET {
                    continue;
                }
                let sin = &*sa.cast::<SOCKADDR_IN>();
                let ip = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                if ip == [0, 0, 0, 0] || ip[..2] == [169, 254] {
                    continue;
                }
                out.push(HostAddr {
                    route_to_gateway: Some(a.Anonymous1.Anonymous.IfIndex) == route_idx,
                    name: name.clone(),
                    ip: fmt_ipv4(ip),
                    // OnLinkPrefixLength=255 表示未知（旧系统）
                    mask: (u.OnLinkPrefixLength <= 32).then(|| prefix_mask(u.OnLinkPrefixLength)),
                    same_subnet_as_gateway: false,
                    loopback: false,
                });
            }
        }
    }
    out
}

/// 发往目标 IP 的出口接口索引（Windows）：GetBestInterfaceEx 只查路由表不起 socket
#[cfg(windows)]
fn route_index_to(dst: [u8; 4]) -> Option<u32> {
    use windows::Win32::NetworkManagement::IpHelper::GetBestInterfaceEx;
    use windows::Win32::Networking::WinSock::{AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR, SOCKADDR_IN};
    let sa = SOCKADDR_IN {
        sin_family: AF_INET,
        sin_port: 0,
        sin_addr: IN_ADDR { S_un: IN_ADDR_0 { S_addr: u32::from_ne_bytes(dst) } },
        sin_zero: [0; 8],
    };
    let mut idx: u32 = 0;
    let ret = unsafe { GetBestInterfaceEx(&sa as *const SOCKADDR_IN as *const SOCKADDR, &mut idx) };
    (ret == 0 && idx != 0).then_some(idx)
}

/// 当前监听地址（配置现读；未登录回落默认回环）
fn current_listen(host: &AgentHost, center: &EventCenter) -> String {
    host.user_data_dir()
        .ok()
        .map(|ud| center.listen_addr(&ud))
        .unwrap_or_else(|| "127.0.0.1:8791".into())
}

/// 独立监听线程（lib.rs setup 调）：bind 配置地址，循环处理 POST /webhook/<source>。
/// 空闲时每 1s 核对配置 listen——变了就关旧监听重绑：事件中心改地址即时生效不必重启，
/// Windows/macOS 防火墙的授权框也在这一刻弹，用户看得见因果。绑定结果（成功地址/失败
/// 原因）记进 center.listener，事件中心据此显示「切换中…→已生效」。
/// bind 失败（地址不存在/被占）30s 后重试；recv 出错关监听 1s 后重建
pub fn spawn_listener(_app: tauri::AppHandle, host: std::sync::Arc<AgentHost>, center: std::sync::Arc<EventCenter>) {
    std::thread::spawn(move || loop {
        let addr = current_listen(&host, &center);
        let server = tiny_http::Server::http(&addr);
        let server = match server {
            Ok(s) => s,
            Err(e) => {
                crate::hlog!("[bbc-events] 监听 {addr} 失败（30s 后重试，可在事件中心改地址）: {e}");
                center.set_bind_error(&addr, &e.to_string());
                std::thread::sleep(std::time::Duration::from_secs(30));
                continue;
            }
        };
        center.set_bound(&addr);
        crate::hlog!("[bbc-events] webhook 监听 http://{addr}/webhook/<source>");
        loop {
            match server.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(Some(mut req)) => {
                    let url = req.url().to_string();
                    if !url.starts_with("/webhook/") || req.method() != &tiny_http::Method::Post {
                        let _ = req.respond(tiny_http::Response::from_string("not found").with_status_code(404));
                        continue;
                    }
                    let source = url.trim_start_matches("/webhook/").to_string();
                    let mut body = String::new();
                    let _ = std::io::Read::read_to_string(req.as_reader(), &mut body);
                    let headers: Vec<(String, String)> = req
                        .headers()
                        .iter()
                        .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
                        .collect();
                    let (code, msg) = match host.user_data_dir() {
                        Ok(ud) => center.handle_webhook(&host, &ud, &source, &headers, &body),
                        Err(_) => (503, "no user bound"),
                    };
                    if code != 200 {
                        crate::hlog!("[bbc-events] /webhook/{source} → {code} {msg}");
                    }
                    let _ = req.respond(
                        tiny_http::Response::from_string(msg).with_status_code(code),
                    );
                }
                Ok(None) => {
                    // 空闲轮询：listen 变更 → 关旧监听重绑
                    let now = current_listen(&host, &center);
                    if now != addr {
                        crate::hlog!("[bbc-events] 监听地址变更 {addr} → {now}，重建监听");
                        break;
                    }
                }
                Err(e) => {
                    crate::hlog!("[bbc-events] recv 错误: {e}");
                    break;
                }
            }
        }
        drop(server); // 先释放端口再重绑
        std::thread::sleep(std::time::Duration::from_secs(1));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str) -> EventRule {
        EventRule {
            id: "r1".into(),
            source: Some("gitlab".into()),
            r#type: None,
            path: None,
            op: None,
            value: None,
            action: action.into(),
            skill: Some("mr-review".into()),
            mode: Some("ask".into()),
            from_plugin: None,
        }
    }

    #[test]
    fn 规则匹配_source与payload条件() {
        let payload = json!({"object_attributes": {"status": "failed"}, "n": 3});
        let env = normalize("gitlab", &payload);
        let mut r = rule("notify");
        r.r#type = Some("raw".into());
        assert!(rule_matches(&r, &env, &payload));
        r.path = Some("$.object_attributes.status".into());
        r.op = Some("equals".into());
        r.value = Some("failed".into());
        assert!(rule_matches(&r, &env, &payload));
        r.value = Some("success".into());
        assert!(!rule_matches(&r, &env, &payload));
        // 条件残缺不命中
        r.op = None;
        assert!(!rule_matches(&r, &env, &payload));
        // source 不匹配
        r.source = Some("jenkins".into());
        r.op = Some("equals".into());
        r.value = Some("failed".into());
        assert!(!rule_matches(&r, &env, &payload));
    }

    #[test]
    fn json_path_取值与数组通配() {
        let v = json!({"a": {"b": ["x", "y"]}, "c": 1});
        assert_eq!(json_path(&v, "$.a.b[0]"), None); // 不支持下标（通配取首元素）
        assert_eq!(json_path(&v, "$.a.b"), Some("x".to_string())); // 数组→首元素
        assert_eq!(json_path(&v, "$.c"), Some("1".to_string()));
        assert_eq!(json_path(&v, "$.missing"), None);
    }

    #[test]
    fn 归一化_字段试取与截断() {
        let env = normalize("gitlab", &json!({"title": "登录页改造", "summary": "描述文本"}));
        assert_eq!(env.subject, "登录页改造");
        assert_eq!(env.summary, "描述文本");
        assert!(env.dedup_key.starts_with("gitlab:"));
        let long = "x".repeat(200);
        let env2 = normalize("jenkins", &json!({"other": long}));
        assert_eq!(env2.subject.chars().count(), 80, "无 title 字段截断 body 前缀");
    }

    #[test]
    fn secret键名规范化() {
        assert_eq!(secret_key_for("gitlab"), "GITLAB_WEBHOOK_SECRET");
        assert_eq!(secret_key_for("my-cicd"), "MY_CICD_WEBHOOK_SECRET");
    }

    #[test]
    fn 同网段判定_按真实掩码() {
        let m24 = Some([255, 255, 255, 0]);
        assert!(HostAddr::same_subnet([192, 168, 1, 5], m24, Some([192, 168, 1, 1])));
        assert!(!HostAddr::same_subnet([192, 168, 1, 5], m24, Some([192, 168, 2, 1])));
        // /16 掩码下跨 /24 也算同网段（之前拍脑袋 /24 判定会漏）
        assert!(HostAddr::same_subnet([192, 168, 1, 5], Some([255, 255, 0, 0]), Some([192, 168, 2, 1])));
        // 掩码未知/全零/网关未知都不判同段
        assert!(!HostAddr::same_subnet([192, 168, 1, 5], None, Some([192, 168, 1, 1])));
        assert!(!HostAddr::same_subnet([192, 168, 1, 5], Some([0, 0, 0, 0]), Some([192, 168, 1, 1])));
        assert!(!HostAddr::same_subnet([192, 168, 1, 5], m24, None));
    }

    #[test]
    fn 前缀长度换算掩码() {
        assert_eq!(prefix_mask(24), [255, 255, 255, 0]);
        assert_eq!(prefix_mask(16), [255, 255, 0, 0]);
        assert_eq!(prefix_mask(12), [255, 240, 0, 0]);
        assert_eq!(prefix_mask(0), [0, 0, 0, 0]);
        assert_eq!(prefix_mask(32), [255, 255, 255, 255]);
    }

    #[test]
    fn ipv4字面量解析() {
        assert_eq!(parse_ipv4("172.16.105.109"), Some([172, 16, 105, 109]));
        assert_eq!(parse_ipv4("172.16.105"), None);
        assert_eq!(parse_ipv4("1.2.3.4.5"), None);
        assert_eq!(parse_ipv4("a.b.c.d"), None);
        assert_eq!(parse_ipv4("300.1.1.1"), None);
    }

    /// /proc/net/route 最长前缀：172.16 段经 eth1 路由器、默认路由 eth0 → 目标 172.16.x 应选 eth1
    #[test]
    fn procfs路由表_最长前缀匹配() {
        let text = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTTT\n\
                    eth0\t00000000\t0A0101FE\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                    eth1\t000010AC\tFE6FA8C0\t0003\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
                    eth1\t000010AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        assert_eq!(parse_proc_route(text, [172, 16, 105, 109]).as_deref(), Some("eth1"));
        assert_eq!(parse_proc_route(text, [8, 8, 8, 8]).as_deref(), Some("eth0"));
        assert_eq!(parse_proc_route("Iface\tDestination\n", [8, 8, 8, 8]), None);
    }

    /// macOS 路由表：回环路由恒在；发往 BBC 服务端的出口应是本机某张网卡（本机 172.16 段
    /// 经 en16 路由器转发——没有 172.16 本机地址也要判到 en16，而不是默认路由的 en0）
    #[cfg(target_os = "macos")]
    #[test]
    fn 路由出口_最长前缀() {
        assert!(route_iface_to([127, 0, 0, 1]).is_some(), "回环路由恒在");
        let r = route_iface_to([172, 16, 105, 109]);
        eprintln!("[test] route to 172.16.105.109 = {r:?}");
        if let Some(n) = r {
            let names: Vec<String> = platform_addrs(None).into_iter().filter_map(|a| a.name).collect();
            assert!(names.contains(&n), "路由出口 {n} 应是本机网卡 {names:?}");
        }
    }

    /// 本机原生枚举：无 127./169.254 混入、路由出口/同网段排前、末位恒 127.0.0.1 兜底
    #[test]
    fn 本机地址枚举_原生无socket() {
        let addrs = local_host_addrs(Some("172.16.105.109"));
        assert_eq!(addrs.last().map(|a| a.loopback), Some(true), "末位恒为回环兜底");
        for a in &addrs[..addrs.len() - 1] {
            assert!(!a.ip.starts_with("127.") && !a.ip.starts_with("169.254."), "混入 {}", a.ip);
        }
        let flags: Vec<(bool, bool)> = addrs.iter().map(|a| (a.route_to_gateway, a.same_subnet_as_gateway)).collect();
        let mut sorted = flags.clone();
        sorted.sort_by(|x, y| y.cmp(x));
        assert_eq!(flags, sorted, "路由出口/同网段候选应排在前面");
        assert!(flags.iter().filter(|(r, _)| *r).count() <= 1, "路由出口至多一张网卡");
        let mut ips: Vec<&String> = addrs.iter().map(|a| &a.ip).collect();
        let n = ips.len();
        ips.sort();
        ips.dedup();
        assert_eq!(ips.len(), n, "候选不应重复");
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("bbc-evtest-{}-{}", tag, uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn 插件事件源导入_幂等与secret一次() {
        let ud = tmp_dir("import");
        let center = EventCenter::new(None);
        let decl = json!({
            "source": "gitlab", "verify": "header-token", "verifyHeader": "X-Gitlab-Token",
            "types": [
                { "match": { "path": "object_attributes.status", "op": "equals", "value": "failed" }, "action": "notify" },
                { "match": { "path": "object_kind", "op": "equals", "value": "merge_request" }, "action": "prepare", "mode": "ask" }
            ]
        });
        let r1 = center.import_plugin_events(&ud, "gitlab-events", &decl).unwrap();
        assert_eq!(r1["rulesAdded"], 2);
        assert!(r1["secret"].as_str().unwrap().starts_with("whk_"));
        // 二次导入（升级/重装）：规则不重复、已有 secret 不回读
        let r2 = center.import_plugin_events(&ud, "gitlab-events", &decl).unwrap();
        assert_eq!(r2["rulesAdded"], 0);
        assert!(r2["secret"].is_null());
        let cfg = center.config_json(&ud);
        assert_eq!(cfg["sources"][0]["fromPlugin"], "gitlab-events");
        assert_eq!(cfg["sources"][0]["enabled"], true);
        assert_eq!(cfg["rules"].as_array().unwrap().len(), 2);
        assert_eq!(cfg["rules"][0]["fromPlugin"], "gitlab-events");
        // 卸载标记 → 源停用、规则保留；重装自动恢复
        assert_eq!(center.mark_plugin_sources_gone(&ud, "gitlab-events"), 1);
        let cfg = center.config_json(&ud);
        assert_eq!(cfg["sources"][0]["enabled"], false);
        assert_eq!(cfg["rules"].as_array().unwrap().len(), 2);
        let r3 = center.import_plugin_events(&ud, "gitlab-events", &decl).unwrap();
        assert_eq!(r3["reenabled"], true);
        let _ = std::fs::remove_dir_all(&ud);
    }

    #[test]
    fn 源secret确保_只新建一次() {
        let ud = tmp_dir("ensure");
        let center = EventCenter::new(None);
        let a = center.ensure_secret(&ud, "my-cicd").unwrap();
        assert_eq!(a["created"], true);
        assert!(a["secret"].as_str().unwrap().starts_with("whk_"));
        let b = center.ensure_secret(&ud, "my-cicd").unwrap();
        assert_eq!(b["created"], false);
        assert!(b["secret"].is_null());
        let _ = std::fs::remove_dir_all(&ud);
    }

    #[test]
    fn 适配器声明_缺省与非法id() {
        let ud = tmp_dir("decl");
        let center = EventCenter::new(None);
        // match 缺省 = 任意事件 catch-all；action 缺省 notify
        let r = center
            .import_plugin_events(&ud, "p", &json!({ "source": "jenkins", "types": [{}] }))
            .unwrap();
        assert_eq!(r["rulesAdded"], 1);
        let cfg = center.config_json(&ud);
        assert_eq!(cfg["rules"][0]["action"], "notify");
        // 非法 source id 拒绝（它要进 URL 段与 secret 键名）
        assert!(center
            .import_plugin_events(&ud, "p", &json!({ "source": "a b/" }))
            .is_err());
        let _ = std::fs::remove_dir_all(&ud);
    }

    /// 意图口径：默认 listen 已是 0.0.0.0（内网共享）→ 前缀用非回环地址；
    /// 回环 listen → 127.0.0.1；导入结果带完整 webhookUrl
    #[test]
    fn webhook前缀_意图口径() {
        let ud = tmp_dir("base");
        let center = EventCenter::new(Some("172.16.105.109".into()));
        let b = center.webhook_base(&ud);
        assert!(b.ends_with(":8791") && !b.contains("127.0.0.1"), "默认内网共享: {b}");
        center
            .set_config(&ud, &json!({ "listen": "127.0.0.1:8791", "sources": [], "rules": [] }))
            .unwrap();
        assert_eq!(center.webhook_base(&ud), "http://127.0.0.1:8791");
        let r = center
            .import_plugin_events(&ud, "p", &json!({ "source": "gitlab" }))
            .unwrap();
        assert_eq!(r["webhookUrl"], "http://127.0.0.1:8791/webhook/gitlab");
        let _ = std::fs::remove_dir_all(&ud);
    }

    /// 监听状态口径：配置现读 ≠ 已绑定——初始未绑定；绑定成功记地址清错误；
    /// bind 失败记（地址, 原因）且 bound 清空（旧监听已释放）
    #[test]
    fn 监听状态_配置与实际绑定分离() {
        let ud = tmp_dir("listen-status");
        let center = EventCenter::new(None);
        let st = center.listen_status(&ud);
        assert_eq!(st["configured"], "0.0.0.0:8791");
        assert!(st["bound"].is_null() && st["error"].is_null(), "初始未绑定: {st}");
        center.set_bound("0.0.0.0:8791");
        let st = center.listen_status(&ud);
        assert_eq!(st["bound"], "0.0.0.0:8791");
        assert!(st["error"].is_null());
        center.set_config(&ud, &json!({ "listen": "127.0.0.1:8791", "sources": [], "rules": [] })).unwrap();
        // 改配置后 bound 仍是旧地址——前端据此判「切换中」
        let st = center.listen_status(&ud);
        assert_eq!(st["configured"], "127.0.0.1:8791");
        assert_eq!(st["bound"], "0.0.0.0:8791");
        center.set_bind_error("127.0.0.1:8791", "Address already in use");
        let st = center.listen_status(&ud);
        assert!(st["bound"].is_null());
        assert_eq!(st["error"]["addr"], "127.0.0.1:8791");
        assert_eq!(st["error"]["reason"], "Address already in use");
        let _ = std::fs::remove_dir_all(&ud);
    }
}
