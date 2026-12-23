//! 模型供应商接入命令层（2026-12-06 停用服务端 AI 网关、改为每人自配供应商）。
//!
//! 存储（纯客户端本地，**明文**——用户 2026-12-06 拍板，不再提钥匙串）：
//!   {用户数据根}/ai-providers.json
//!     { "providers": [{ id, name, baseUrl, apiKey, models: [{id,label?}], profile?, updatedAt }],
//!       "defaultModel": "p:<供应商ID>:<模型>" }
//!
//! 文件保护（参考 hermes-agent 的做法）：类 Unix 平台文件创建即 0600、所在目录
//! 收紧到 0700、原子替换（tmp+rename，读不到半截文件）；Windows 依赖用户目录自身
//! 的访问控制。
//!
//! **密钥对界面只写不读**：保存时经 IPC 进壳落盘；清单接口只回掩码与「是否已
//! 保存」，明文不回 WebView——前端状态、控制台、壳日志都不持有它。测已保存的
//! 供应商时壳直接取盘上的密钥；测还没保存的表单值时用表单里现填的密钥。
//!
//! 每次变更后向运行时整代下发 `model.providers`（NTF）；拉起运行时后在 ready 时
//! 首推（agent_bridge::ensure_running）。运行时据此按模型引用解析地址与密钥、直连
//! 上游——服务端不经手任何模型流量与密钥。
//!
//! 按用户分区（D40）：文件落当前用户数据目录，另一账号配的供应商对本账号不可见；
//! 「迁移工作空间」整目录搬走时随之带走（拍板时已知）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::State;

use crate::agent_bridge::AgentHost;

type Host<'a> = State<'a, Arc<AgentHost>>;

const FILE_NAME: &str = "ai-providers.json";

/// 变更串行锁：命令是 async 的（跑在线程池），并发的读改写会互相覆盖
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// 供应商下的一个模型（`label`=界面显示名，可空）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Model {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// 一个 OpenAI 兼容供应商（密钥明文，只在本文件与运行时内存里）
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Provider {
    pub id: String,
    pub name: String,
    /// OpenAI 兼容根地址，需自带版本路径（如 `https://api.deepseek.com/v1`）
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub models: Vec<Model>,
    /// 接口习惯（画像标识；2026-12-07 供应商适配层）：思考参数形态、历史思考回传、
    /// 流式思考字段名、错误码按哪一家的习惯处理。空 = 按地址识别。存量记录没有
    /// 这个字段，读回为空
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub updated_at: u64,
}

/// 清单文件整体（一整代供应商 + 默认模型引用）
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Store {
    #[serde(default)]
    pub providers: Vec<Provider>,
    /// 本地默认模型引用 `p:<供应商ID>:<模型>`；None=还没有可用的默认模型
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

/// `model.providers` 载荷的线上形态（与 bbrt-protocol `HostToRuntime::ModelProviders`
/// 逐字段对齐，camelCase）。⚠壳手拼 JSON 的对家是运行时的 serde 结构，字段名以协议
/// 金样为准（bbrt-protocol roundtrip.rs `golden_model_providers`）——改名必须两边同改
#[derive(Serialize)]
struct WireModel<'a> {
    id: &'a str,
    #[serde(rename = "label", skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
}

#[derive(Serialize)]
struct WireProvider<'a> {
    id: &'a str,
    name: &'a str,
    #[serde(rename = "baseUrl")]
    base_url: &'a str,
    #[serde(rename = "apiKey")]
    api_key: &'a str,
    /// 接口习惯（空 = 按地址识别；键不出现——与协议金样一致）
    #[serde(rename = "profile", skip_serializing_if = "str::is_empty")]
    profile: &'a str,
    models: Vec<WireModel<'a>>,
}

#[derive(Serialize)]
struct WireRegistry<'a> {
    providers: Vec<WireProvider<'a>>,
    #[serde(rename = "defaultModel", skip_serializing_if = "Option::is_none")]
    default_model: Option<&'a str>,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 模型引用 `p:<供应商ID>:<模型>` → 壳内配置里的显示名（`label` 优先，其次模型 id）。
/// 引用对该用户不可见/格式不对 → None（调用方回落 ref 本身）
pub(crate) fn model_label(user_dir: &Path, model_ref: &str) -> Option<String> {
    let mut parts = model_ref.trim().splitn(3, ':');
    let tag = parts.next()?;
    let pid = parts.next()?;
    let mid = parts.next()?;
    if tag != "p" || pid.is_empty() || mid.is_empty() {
        return None;
    }
    let store = load(user_dir).ok()?;
    let model = store
        .providers
        .iter()
        .find(|p| p.id == pid)?
        .models
        .iter()
        .find(|m| m.id == mid)?;
    Some(
        model
            .label
            .clone()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| model.id.clone()),
    )
}

/// 清单文件位置（用户数据根下）
fn providers_path(user_dir: &Path) -> PathBuf {
    user_dir.join(FILE_NAME)
}

/// 读清单。缺失=空表；损坏=先把原文件改名留证（`ai-providers.json.corrupt-<时间>`）
/// 再按空表起步——用户回来重配时不被同一个坏文件反复挡住，原文件也还在
fn load(user_dir: &Path) -> Result<Store, String> {
    let path = providers_path(user_dir);
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Store::default());
    };
    match serde_json::from_str::<Store>(&text) {
        Ok(store) => Ok(store),
        Err(e) => {
            let backup = user_dir.join(format!("{FILE_NAME}.corrupt-{}", now_secs()));
            let _ = fs::rename(&path, &backup);
            crate::hlog!(
                "[bbc-model] 供应商清单损坏（{e}），已改名留证后按空表起步：{}",
                backup.display()
            );
            Ok(Store::default())
        }
    }
}

/// 原子写 + 文件保护（模块注释）：先写临时文件再 rename，任何时刻读到的都是完整
/// 的一份；临时文件写失败不碰原文件
pub(crate) fn save(user_dir: &Path, store: &Store) -> Result<(), String> {
    fs::create_dir_all(user_dir).map_err(|e| format!("目录创建失败：{e}"))?;
    let body = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    let path = providers_path(user_dir);
    let tmp = user_dir.join(format!("{FILE_NAME}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp); // 上次进程被杀留下的同名临时文件
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // 用户数据根整个只给本用户（runtime.db/记忆/供应商密钥都在这）
        fs::set_permissions(user_dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("目录权限收紧失败：{e}"))?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("临时文件创建失败：{e}"))?;
        let written = file
            .write_all(body.as_bytes())
            .and_then(|_| file.sync_all());
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(format!("写入失败：{e}"));
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(e) = fs::write(&tmp, body.as_bytes()) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("写入失败：{e}"));
        }
    }
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("落盘失败：{e}")
    })
}

/// 组 `model.providers` 载荷（agent_bridge 首推与变更重推用）
pub(crate) fn registry_wire(user_dir: &Path) -> Result<Value, String> {
    let store = load(user_dir)?;
    let providers: Vec<WireProvider<'_>> = store
        .providers
        .iter()
        .map(|p| WireProvider {
            id: &p.id,
            name: &p.name,
            base_url: &p.base_url,
            api_key: &p.api_key,
            profile: &p.profile,
            models: p
                .models
                .iter()
                .map(|m| WireModel {
                    id: &m.id,
                    label: m.label.as_deref(),
                })
                .collect(),
        })
        .collect();
    let wire = WireRegistry {
        providers,
        default_model: store.default_model.as_deref(),
    };
    serde_json::to_value(&wire).map_err(|e| format!("供应商清单序列化失败：{e}"))
}

// ── 校验与默认模型维护 ───────────────────────────────────────────────────────

/// 密钥掩码（与运行时 bbrt_aigw::mask_key 同规则）：短于 12 字符整体掩掉，否则保留
/// 前 4 后 4——够用户认出「是哪一把」，又不足以拿去用
fn key_hint(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() < 12 {
        "***".to_string()
    } else {
        format!(
            "{}…{}",
            chars[..4].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    }
}

/// 拆模型引用 `p:<供应商ID>:<模型>`（模型段可再含冒号，如 Ollama 的 `llama3.1:8b`）
fn parse_ref(model_ref: &str) -> Option<(&str, &str)> {
    let (id, model) = model_ref.strip_prefix("p:")?.split_once(':')?;
    (!id.is_empty() && !model.is_empty()).then_some((id, model))
}

/// 供应商 ID 字符集（模型引用的第二段，不能含冒号）：uuid 天然满足；留白名单是
/// 不信任前端传入的 id
fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 接口习惯标识的字符集（运行时 `profile/` 注册表的标识用小写、数字、下划线）。
/// 壳只管格式，不维护厂商清单——不认识的标识由运行时按地址识别兜底
fn valid_profile_id(id: &str) -> bool {
    id.is_empty()
        || (id.len() <= 32
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

/// 接口习惯的取值：表单给了就用表单的（去空白、转小写；空串=自动）；没给（旧
/// 前端）则编辑时保持原值
fn resolve_profile(input: Option<&str>, existing: Option<&Provider>) -> String {
    match input {
        Some(s) => s.trim().to_lowercase(),
        None => existing.map(|p| p.profile.clone()).unwrap_or_default(),
    }
}

/// 条目校验（保存与换默认模型的入口闸门）。密钥只收可见 ASCII：`Authorization`
/// 头是原样拼请求字节的，换行会拆开请求头——粘贴事故在入口就挡掉
fn validate(p: &Provider) -> Result<(), String> {
    if !valid_provider_id(&p.id) {
        return Err("供应商 ID 非法".into());
    }
    if !valid_profile_id(&p.profile) {
        return Err("接口习惯标识非法（只允许小写字母、数字、下划线）".into());
    }
    let name = p.name.trim();
    if name.is_empty() {
        return Err("供应商名称不能为空".into());
    }
    if name.chars().count() > 60 {
        return Err("供应商名称不超过 60 字".into());
    }
    let base = p.base_url.trim();
    let parsed = url::Url::parse(base)
        .map_err(|_| format!("接口地址不是合法 URL（须以 http:// 或 https:// 开头）：{base}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("接口地址须以 http:// 或 https:// 开头：{base}"));
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err(format!("接口地址缺少主机名：{base}"));
    }
    if base.chars().any(char::is_whitespace) {
        return Err("接口地址不能含空白字符".into());
    }
    if p.api_key.len() > 512 {
        return Err("密钥过长（上限 512 字符）".into());
    }
    if !p.api_key.bytes().all(|b| (0x21..0x7e).contains(&b)) {
        return Err("密钥含空白或控制字符（请检查粘贴时是否带入了换行）".into());
    }
    if p.models.len() > 200 {
        return Err("单个供应商的模型不超过 200 个".into());
    }
    let mut seen = std::collections::HashSet::new();
    for m in &p.models {
        if m.id.trim().is_empty() {
            return Err("模型 ID 不能为空".into());
        }
        if m.id.chars().count() > 128 {
            return Err(format!("模型 ID 过长（上限 128 字符）：{}", m.id));
        }
        if m.id.chars().any(char::is_whitespace) {
            return Err(format!("模型 ID 不能含空白：{}", m.id));
        }
        if !seen.insert(m.id.as_str()) {
            return Err(format!("模型 ID 重复：{}", m.id));
        }
    }
    Ok(())
}

/// 默认模型引用是否解析得到（供应商在、模型在该供应商清单里）
fn default_resolves(store: &Store) -> bool {
    store
        .default_model
        .as_deref()
        .and_then(parse_ref)
        .is_some_and(|(pid, mid)| {
            store
                .providers
                .iter()
                .any(|p| p.id == pid && p.models.iter().any(|m| m.id == mid))
        })
}

/// 保默认模型恒有效：失效（供应商被删、模型被改名或移除）时，优先留在原供应商
/// 用它的第一个模型，原供应商没了再顺延到第一个有模型的供应商；一个都没有则
/// 清空——此时会话以 8013 引导去配置，而不是指向一个不存在的模型
fn repair_default(store: &mut Store) {
    if default_resolves(store) {
        return;
    }
    let same_provider = store
        .default_model
        .as_deref()
        .and_then(parse_ref)
        .map(|(pid, _)| pid)
        .and_then(|pid| store.providers.iter().find(|p| p.id == pid))
        .filter(|p| !p.models.is_empty());
    let target = same_provider.or_else(|| store.providers.iter().find(|p| !p.models.is_empty()));
    store.default_model = target.map(|p| format!("p:{}:{}", p.id, p.models[0].id));
}

/// 交给界面的条目（密钥不回明文，见模块注释）
fn public_provider(p: &Provider) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "base_url": p.base_url,
        "profile": p.profile,
        "models": p.models,
        "has_key": !p.api_key.is_empty(),
        "key_hint": if p.api_key.is_empty() { String::new() } else { key_hint(&p.api_key) },
        "updated_at": p.updated_at,
    })
}

// ── 命令 ─────────────────────────────────────────────────────────────────────

/// 保存命令的入参（前端表单，camelCase）
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveInput {
    #[serde(default)]
    id: Option<String>,
    name: String,
    base_url: String,
    #[serde(default)]
    api_key: String,
    /// 接口习惯；None（旧前端不带这个字段）= 编辑时保持原值。空串 = 自动（按地址
    /// 识别）
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    models: Vec<Model>,
}

/// 模型条目归一：ID 去两端空白，显示名去空白后为空视同没填
fn normalize_models(models: Vec<Model>) -> Vec<Model> {
    models
        .into_iter()
        .map(|m| Model {
            id: m.id.trim().to_string(),
            label: m
                .label
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty()),
        })
        .collect()
}

/// 变更后整代下发运行时。失败只告警不回滚：清单已落盘，运行时下次拉起时 ready
/// 首推会补上（与个人 MCP 装配同口径）
fn push(host: &AgentHost) -> Result<(), String> {
    if let Err(e) = host.push_model_providers() {
        crate::hlog!("[bbc-model] 供应商清单下发失败（降级，重启会话后生效）: {e}");
    }
    Ok(())
}

/// 清单（密钥只回掩码与「是否已保存」）。未登录 Err——文件按用户分区
#[tauri::command(async)]
pub fn ai_provider_list(host: Host) -> Result<Value, String> {
    let user_dir = host.user_data_dir()?;
    let _guard = STORE_LOCK.lock().unwrap();
    let store = load(&user_dir)?;
    Ok(json!({
        "providers": store.providers.iter().map(public_provider).collect::<Vec<_>>(),
        "default_model": store.default_model,
    }))
}

/// 新增/更新。id 为身份键（缺省=新增，壳生成 uuid）；**apiKey 留空且该 id 已存在
/// =保持原密钥不变**（界面只写不读，编辑已保存的供应商时前端没有明文可回填）。
/// 保存即生效：整代下发运行时；默认模型失效时顺延（见 repair_default）。
/// 返回保存后的条目（掩码形态）与当前默认模型
#[tauri::command(async)]
pub fn ai_provider_save(host: Host, provider: Value) -> Result<Value, String> {
    let input: SaveInput =
        serde_json::from_value(provider).map_err(|e| format!("供应商数据不完整：{e}"))?;
    let user_dir = host.user_data_dir()?;
    let (saved, default_model) = {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut store = load(&user_dir)?;
        let mut id = input.id.unwrap_or_default().trim().to_string();
        if !id.is_empty() {
            if !valid_provider_id(&id) {
                return Err("供应商 ID 非法".into());
            }
            // 界面拿着一个已不存在的 id 提交（列表过期）：按新增处理，不沿用旧 id
            if !store.providers.iter().any(|p| p.id == id) {
                id.clear();
            }
        }
        let mut p = Provider {
            id: if id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                id
            },
            name: input.name.trim().to_string(),
            base_url: input.base_url.trim().trim_end_matches('/').to_string(),
            api_key: input.api_key.trim().to_string(),
            models: normalize_models(input.models),
            profile: String::new(),
            updated_at: now_secs(),
        };
        // 密钥留空 = 保持原密钥；接口习惯字段缺失（旧前端）= 保持原值
        let existing = store.providers.iter().find(|x| x.id == p.id).cloned();
        if let Some(old) = &existing {
            if p.api_key.is_empty() {
                p.api_key = old.api_key.clone();
            }
        }
        p.profile = resolve_profile(input.profile.as_deref(), existing.as_ref());
        validate(&p)?;
        match store.providers.iter_mut().find(|x| x.id == p.id) {
            Some(slot) => *slot = p.clone(),
            None => store.providers.push(p.clone()),
        }
        repair_default(&mut store);
        save(&user_dir, &store)?;
        (public_provider(&p), store.default_model.clone())
    };
    push(&host)?;
    Ok(json!({ "provider": saved, "default_model": default_model }))
}

/// 删除（幂等）。默认模型落在它上面时顺延到下一个可用模型
#[tauri::command(async)]
pub fn ai_provider_delete(host: Host, id: String) -> Result<(), String> {
    let user_dir = host.user_data_dir()?;
    {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut store = load(&user_dir)?;
        let before = store.providers.len();
        store.providers.retain(|p| p.id != id);
        if store.providers.len() == before {
            return Ok(());
        }
        repair_default(&mut store);
        save(&user_dir, &store)?;
    }
    push(&host)
}

/// 设默认模型（新建会话与「默认」档用它）。model=`p:<供应商ID>:<模型>`，须指向
/// 清单里存在的模型——默认指向不存在的模型时每条消息都以 8013 失败
#[tauri::command(async)]
pub fn ai_provider_set_default(host: Host, model: String) -> Result<(), String> {
    let user_dir = host.user_data_dir()?;
    {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut store = load(&user_dir)?;
        store.default_model = Some(model.trim().to_string());
        if !default_resolves(&store) {
            return Err("模型不存在（供应商或模型已被删除），请刷新后重试".into());
        }
        save(&user_dir, &store)?;
    }
    push(&host)
}

/// 清除已保存的密钥（供应商改成本地无密钥服务时用——保存时留空是「保持原值」，
/// 清空只能走这里）
#[tauri::command(async)]
pub fn ai_provider_clear_key(host: Host, id: String) -> Result<(), String> {
    let user_dir = host.user_data_dir()?;
    {
        let _guard = STORE_LOCK.lock().unwrap();
        let mut store = load(&user_dir)?;
        let slot = store
            .providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or("供应商不存在")?;
        if slot.api_key.is_empty() {
            return Ok(());
        }
        slot.api_key.clear();
        slot.updated_at = now_secs();
        save(&user_dir, &store)?;
    }
    push(&host)
}

/// 测试连接：转发 REQ model.probe，由运行时执行（与真实调用共用传输、证书与错误
/// 分类——只有一份实现；壳不自己发请求）。baseUrl 恒取表单现值（编辑态测的是
/// 正在填的地址）；密钥优先用表单现填的值，没填则取 provider_id 对应的已保存密钥。
/// `profile`=表单里选的接口习惯（空串=自动）；没带这个参数（旧前端）且测的是已
/// 保存的供应商时，用它保存时的接口习惯。回执带运行时解析出的接口习惯。
/// 运行时探测连不上时要等满连接超时，回执等待窗放宽（见 PROBE_TIMEOUT）
#[tauri::command(async)]
pub fn ai_provider_probe(
    host: Host,
    base_url: String,
    api_key: Option<String>,
    provider_id: Option<String>,
    profile: Option<String>,
) -> Result<Value, String> {
    let typed = api_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let (key, profile) = if typed.is_some() && profile.is_some() {
        (
            typed.unwrap_or_default(),
            resolve_profile(profile.as_deref(), None),
        )
    } else {
        let _guard = STORE_LOCK.lock().unwrap();
        let store = load(&host.user_data_dir()?)?;
        let existing = provider_id
            .as_deref()
            .and_then(|id| store.providers.iter().find(|p| p.id == id));
        (
            typed.unwrap_or_else(|| existing.map(|p| p.api_key.clone()).unwrap_or_default()),
            resolve_profile(profile.as_deref(), existing),
        )
    };
    let mut rep = host.probe_model(base_url.trim(), &key, &profile)?;
    if rep["type"] == "error" {
        return Err(format!(
            "测试连接失败：{}",
            rep["message"].as_str().unwrap_or("runtime error")
        ));
    }
    if let Some(obj) = rep.as_object_mut() {
        obj.remove("type");
    }
    Ok(crate::agent_bridge::snake_keys(rep))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bbc-ai-providers-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn provider(id: &str, key: &str, models: &[&str]) -> Provider {
        Provider {
            id: id.into(),
            name: format!("供应商{id}"),
            base_url: format!("https://{id}.example/v1"),
            api_key: key.into(),
            models: models
                .iter()
                .map(|m| Model {
                    id: (*m).into(),
                    label: None,
                })
                .collect(),
            profile: String::new(),
            updated_at: 0,
        }
    }

    /// 与 bbrt-protocol roundtrip.rs `golden_model_providers` 同一份样本：壳手拼的
    /// JSON 必须与运行时 serde 结构逐字段一致（wire 教训：rename_all 不传导，
    /// 壳侧须字面量金样锁定）
    #[test]
    fn wire_matches_protocol_golden() {
        let d = dir("wire");
        let store = Store {
            providers: vec![
                Provider {
                    id: "3f1c9a2e".into(),
                    name: "智谱".into(),
                    base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
                    api_key: "sk-zhipu-test-000000".into(),
                    models: vec![
                        Model {
                            id: "glm-5.4".into(),
                            label: Some("GLM-5.4".into()),
                        },
                        Model {
                            id: "glm-4.7".into(),
                            label: None,
                        },
                    ],
                    profile: "zhipu".into(),
                    updated_at: 1,
                },
                Provider {
                    id: "local-1".into(),
                    name: "本地".into(),
                    base_url: "http://127.0.0.1:11434/v1".into(),
                    api_key: String::new(),
                    models: vec![],
                    profile: String::new(),
                    updated_at: 2,
                },
            ],
            default_model: Some("p:3f1c9a2e:glm-5.4".into()),
        };
        save(&d, &store).unwrap();
        assert_eq!(
            registry_wire(&d).unwrap(),
            json!({
                "providers": [
                    {"id":"3f1c9a2e","name":"智谱","baseUrl":"https://open.bigmodel.cn/api/paas/v4",
                     "apiKey":"sk-zhipu-test-000000","profile":"zhipu",
                     "models":[{"id":"glm-5.4","label":"GLM-5.4"},{"id":"glm-4.7"}]},
                    {"id":"local-1","name":"本地","baseUrl":"http://127.0.0.1:11434/v1",
                     "apiKey":"","models":[]}
                ],
                "defaultModel":"p:3f1c9a2e:glm-5.4"
            })
        );
        // 没有默认模型：键整个不出现（运行时 Option 缺省口径）
        let mut none = store.clone();
        none.default_model = None;
        save(&d, &none).unwrap();
        assert!(registry_wire(&d).unwrap().get("defaultModel").is_none());

        // 文件本体：明文密钥（用户拍板）、camelCase 键、读回等值
        let text = fs::read_to_string(providers_path(&d)).unwrap();
        assert!(
            text.contains("\"apiKey\": \"sk-zhipu-test-000000\""),
            "{text}"
        );
        assert!(text.contains("\"baseUrl\""), "{text}");
        assert_eq!(load(&d).unwrap(), none);
    }

    /// 文件保护：类 Unix 文件 0600、目录 0700；不留临时文件；上次残留的同名临时
    /// 文件不挡路
    #[test]
    fn save_is_owner_only_and_leaves_no_tmp() {
        let d = dir("perm");
        let store = Store {
            providers: vec![provider("a", "sk-abcdefghijklmnop", &["m"])],
            default_model: Some("p:a:m".into()),
        };
        fs::write(
            d.join(format!("{FILE_NAME}.{}.tmp", std::process::id())),
            "stale",
        )
        .unwrap();
        save(&d, &store).unwrap();
        let leftovers: Vec<String> = fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(providers_path(&d))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&d).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    /// 缺失=空表；损坏=改名留证后按空表起步（不被同一个坏文件反复挡住）
    #[test]
    fn missing_and_corrupt_files_degrade_to_empty() {
        let d = dir("degrade");
        assert_eq!(load(&d).unwrap(), Store::default());
        fs::write(providers_path(&d), "{ not json").unwrap();
        assert_eq!(load(&d).unwrap(), Store::default());
        let backups: Vec<String> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{FILE_NAME}.corrupt-")))
            .collect();
        assert_eq!(backups.len(), 1, "坏文件应改名留证：{backups:?}");
        assert!(!providers_path(&d).exists());
        // 结构对但字段类型不对（手工改坏）同样降级
        fs::write(providers_path(&d), r#"{"providers":"oops"}"#).unwrap();
        assert_eq!(load(&d).unwrap(), Store::default());
    }

    /// 默认模型恒有效：首次添加自动落第一个模型；原供应商还在则留在它上面；供应商
    /// 被删则顺延；全删则清空；有效时不动（不强行改回「第一个」）
    #[test]
    fn repair_default_keeps_default_resolvable() {
        // 空：保持空
        let mut s = Store::default();
        repair_default(&mut s);
        assert_eq!(s.default_model, None);

        // 首个供应商（无密钥本地服务、没模型）→ 仍无默认
        s.providers.push(provider("local", "", &[]));
        repair_default(&mut s);
        assert_eq!(s.default_model, None);

        // 添加带模型的供应商 → 自动成为默认
        s.providers.push(provider("a", "k", &["m1", "m2"]));
        repair_default(&mut s);
        assert_eq!(s.default_model.as_deref(), Some("p:a:m1"));

        // 有效默认不动：用户选了第二个模型，再动清单也不改回去
        s.default_model = Some("p:a:m2".into());
        s.providers.push(provider("b", "k", &["x"]));
        repair_default(&mut s);
        assert_eq!(s.default_model.as_deref(), Some("p:a:m2"));

        // 默认模型被改名/移除：留在原供应商，落到它现有的第一个模型
        s.providers[1].models = vec![Model {
            id: "m3".into(),
            label: None,
        }];
        repair_default(&mut s);
        assert_eq!(s.default_model.as_deref(), Some("p:a:m3"));

        // 原供应商被删：顺延到下一个有模型的供应商
        s.providers.retain(|p| p.id != "a");
        repair_default(&mut s);
        assert_eq!(s.default_model.as_deref(), Some("p:b:x"));

        // 全删：清空（会话以 8013 引导配置，不指向不存在的模型）
        s.providers.clear();
        repair_default(&mut s);
        assert_eq!(s.default_model, None);
    }

    #[test]
    fn parse_ref_accepts_colons_in_model_segment() {
        assert_eq!(parse_ref("p:a:glm-5.4"), Some(("a", "glm-5.4")));
        // Ollama 形态：模型段自带冒号
        assert_eq!(parse_ref("p:a:llama3.1:8b"), Some(("a", "llama3.1:8b")));
        assert_eq!(parse_ref("a:glm"), None);
        assert_eq!(parse_ref("p::m"), None);
        assert_eq!(parse_ref("p:a:"), None);
        assert_eq!(parse_ref(""), None);
    }

    /// 入口闸门：名称/地址/密钥/模型 ID 逐项校验，文案指向具体怎么改
    #[test]
    fn validation_rejects_bad_input() {
        let ok = provider("a", "sk-abc", &["m1", "m2"]);
        assert!(validate(&ok).is_ok(), "{:?}", validate(&ok));

        let cases: Vec<(&str, Provider, &str)> = vec![
            (
                "空名称",
                Provider {
                    name: "  ".into(),
                    ..ok.clone()
                },
                "名称",
            ),
            (
                "无协议",
                Provider {
                    base_url: "api.deepseek.com/v1".into(),
                    ..ok.clone()
                },
                "http://",
            ),
            (
                "非 http 协议",
                Provider {
                    base_url: "ftp://h/v1".into(),
                    ..ok.clone()
                },
                "http://",
            ),
            // 注：`https:///v1` 按 WHATWG 规则会解析成主机 v1，不算缺主机
            (
                "只有协议",
                Provider {
                    base_url: "https://".into(),
                    ..ok.clone()
                },
                "URL",
            ),
            (
                "地址含空白",
                Provider {
                    base_url: "https://h.example/v 1".into(),
                    ..ok.clone()
                },
                "空白",
            ),
            (
                "密钥带换行",
                Provider {
                    api_key: "sk-a\r\nX: 1".into(),
                    ..ok.clone()
                },
                "控制字符",
            ),
            (
                "密钥带空格",
                Provider {
                    api_key: "sk a".into(),
                    ..ok.clone()
                },
                "控制字符",
            ),
            (
                "密钥含非 ASCII",
                Provider {
                    api_key: "sk密钥".into(),
                    ..ok.clone()
                },
                "控制字符",
            ),
            (
                "模型 ID 为空",
                Provider {
                    models: vec![Model {
                        id: " ".into(),
                        label: None,
                    }],
                    ..ok.clone()
                },
                "模型 ID 不能为空",
            ),
            (
                "模型 ID 重复",
                Provider {
                    models: vec![
                        Model {
                            id: "m".into(),
                            label: None,
                        },
                        Model {
                            id: "m".into(),
                            label: None,
                        },
                    ],
                    ..ok.clone()
                },
                "重复",
            ),
            (
                "id 非法",
                Provider {
                    id: "a:b".into(),
                    ..ok.clone()
                },
                "ID",
            ),
            (
                "id 为空",
                Provider {
                    id: String::new(),
                    ..ok.clone()
                },
                "ID",
            ),
        ];
        for (what, p, needle) in cases {
            let err = validate(&p).unwrap_err();
            assert!(err.contains(needle), "{what}：{err}");
        }
        // 无密钥合法（本地推理服务）
        assert!(validate(&provider("l", "", &["m"])).is_ok());
    }

    /// 交给界面的条目不含密钥明文；掩码保留首尾各 4 位，短密钥整体掩掉
    #[test]
    fn public_view_never_carries_the_key() {
        let p = provider("a", "sk-abcdefghij123456", &["m"]);
        let v = public_provider(&p);
        assert!(!v.to_string().contains("sk-abcdefghij123456"), "{v}");
        assert_eq!(v["profile"], "");
        assert_eq!(v["has_key"], true);
        assert_eq!(v["key_hint"], "sk-a…3456");
        let bare = public_provider(&provider("b", "", &[]));
        assert_eq!(bare["has_key"], false);
        assert_eq!(bare["key_hint"], "");
        assert_eq!(key_hint("short"), "***");
    }

    /// 接口习惯（2026-12-07 供应商适配层）：落盘读回、下发帧、对外视图都带；空 =
    /// 自动（下发帧里键不出现，与协议金样一致）；存量记录没有这个字段读回为空
    #[test]
    fn profile_is_stored_pushed_and_shown() {
        let d = dir("profile");
        let mut store = Store {
            providers: vec![provider("a", "sk-abc", &["m"]), provider("b", "", &["n"])],
            default_model: Some("p:a:m".into()),
        };
        store.providers[0].profile = "qwen".into();
        save(&d, &store).unwrap();
        assert_eq!(load(&d).unwrap(), store, "落盘读回应等值");
        let wire = registry_wire(&d).unwrap();
        assert_eq!(wire["providers"][0]["profile"], "qwen");
        assert!(
            wire["providers"][1].get("profile").is_none(),
            "空 = 键不出现：{wire}"
        );
        assert_eq!(public_provider(&store.providers[0])["profile"], "qwen");

        // 存量记录（没有这个字段）读回为空 = 按地址识别
        fs::write(
            providers_path(&d),
            r#"{"providers":[{"id":"a","name":"旧","baseUrl":"https://open.bigmodel.cn/api/paas/v4","apiKey":"k","models":[],"updatedAt":1}]}"#,
        )
        .unwrap();
        let loaded = load(&d).unwrap();
        assert_eq!(loaded.providers[0].profile, "");
        assert!(registry_wire(&d).unwrap()["providers"][0]
            .get("profile")
            .is_none());
    }

    /// 接口习惯的取值与校验：表单给了用表单的（规整成小写）；没给则编辑保持原值；
    /// 格式只允许小写字母、数字、下划线（壳不维护厂商清单，认不出的交给运行时）
    #[test]
    fn profile_resolution_and_validation() {
        let mut old = provider("a", "k", &["m"]);
        old.profile = "deepseek".into();
        assert_eq!(resolve_profile(Some("  Qwen "), Some(&old)), "qwen");
        assert_eq!(resolve_profile(Some(""), Some(&old)), "");
        assert_eq!(resolve_profile(None, Some(&old)), "deepseek");
        assert_eq!(resolve_profile(None, None), "");

        assert!(valid_profile_id(""), "空 = 自动，合法");
        assert!(valid_profile_id("zhipu_2"));
        assert!(!valid_profile_id("Zhipu"), "大写不收（规整后才落盘）");
        assert!(!valid_profile_id("a-b"));
        assert!(!valid_profile_id("中文"));
        let mut bad = provider("a", "k", &["m"]);
        bad.profile = "a b".into();
        assert!(validate(&bad).unwrap_err().contains("接口习惯"));
    }
}
