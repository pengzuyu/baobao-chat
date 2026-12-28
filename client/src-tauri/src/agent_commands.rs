//! Agent IPC 命令层（D08 §5.1 命令表的 Tauri 实现）：
//! 前端 bridge/tauri.ts 的 invoke 全表（参数 camelCase 由 Tauri 自动映射 snake_case 形参）。
//! 全部声明 `(async)`（2026-11-23 登录整窗卡死修复）：Tauri 无该属性的同步命令在
//! WebView2 WebResourceRequested（主线程）内联执行——request() 阻塞等回执（15s）+
//! ensure_running 握手（10s）会冻结整个窗口；带属性后函数体进 async_runtime 线程池。
//! 事件回流：agent_bridge 事件泵 → app.emit("agent://event", payload)（setup 装配注入）。
//! 泵对 UNT 事件无类型白名单（未知类型照常归一转发），D49 的 steer.event 直达前端。

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

use crate::agent_bridge::AgentHost;
use crate::file_open;

type Host<'a> = State<'a, Arc<AgentHost>>;

/// 会话列表（宿主缓存镜像；协议无查询消息）
/// D57：事项会话（origin=project-issue）额外带 `issue_id` 与 `parent_workspace`
/// （事项会话跑在隔离 worktree 里，前端靠这两个字段把它归到所属项目并打「事项」徽标）
#[tauri::command(async)]
pub fn session_list(
    host: Host,
    evo: State<'_, Arc<crate::evolution::Runtime>>,
) -> Result<Value, String> {
    let mut rows = host.list_sessions();
    let map = evo.issue_session_map();
    if !map.is_empty() {
        for r in rows.iter_mut() {
            if r["origin"].as_str() != Some("project-issue") {
                continue;
            }
            let Some(sid) = r["id"].as_str().and_then(|s| map.get(s)) else {
                continue;
            };
            if let Some(o) = r.as_object_mut() {
                o.insert("issue_id".into(), json!(sid.0));
                o.insert("parent_workspace".into(), json!(sid.1));
            }
        }
    }
    Ok(json!({ "items": rows }))
}

/// 会话历史（RT session.history 直读 WAL 透传：user/assistant 原文+工具摘要；
/// 工作台打开会话加载聊天记录——含 IM embedded 同一会话的跨端历史）
#[tauri::command(async)]
pub fn session_history(host: Host, session_id: String) -> Result<Value, String> {
    host.request("session.history", json!({ "sessionId": session_id }))
}

/// 消息回退（2026-12-03 工作台消息编辑重发）：删第 user_index 条（0 起，
/// 按 WAL user.text 行计）用户消息及其后全部事件；expect_text=被回退消息
/// 原文校验（不符 RT 回 8003 防漂移误删）。回合进行中回 8002
#[tauri::command(async)]
pub fn session_rollback(
    host: Host,
    session_id: String,
    user_index: usize,
    expect_text: String,
) -> Result<Value, String> {
    host.request(
        "session.rollback",
        json!({
            "sessionId": session_id,
            "userIndex": user_index,
            "expectText": expect_text,
        }),
    )
}

/// run 历史（D33：RT run.history 直读 WAL 透传——子 agent 侧栏过程回放，
/// agent_event 按 run_id 过滤投影：spawn→User / trace→Assistant·Tool）
#[tauri::command(async)]
pub fn run_history(host: Host, run_id: String) -> Result<Value, String> {
    host.request("run.history", json!({ "runId": run_id }))
}

/// 新建会话：宿主生成 sessionId → session.start（等 session.ready 回执）。
/// title 可选初始标题（IM embedded 会话来源名；缺省=「会话 n」占位，
/// 前端首条用户消息后经 agent_rename 派生）。
/// model=直达引用 p:<供应商ID>:<模型>；缺省=本地默认模型（2026-12-06 模型直连
/// 后无公司默认档；2026-11-26 单档化：原档位参数退役，前端不再传档位键）。
/// 值守按回合（D56）：定时任务/通知自动分析的首条消息带 source=external，那一回合在 RT
/// 侧无人值守（工具面剔除 ask_user、审批一律自动拒绝）；创建会话时不再设
#[tauri::command(async)]
pub fn agent_start_session(
    host: Host,
    workspace_id: String,
    mode: String,
    model: Option<String>,
    title: Option<String>,
    origin: Option<String>,
    conv_id: Option<String>,
    conv_type: Option<String>,
) -> Result<Value, String> {
    let sid = host.start_session(
        &workspace_id,
        &mode,
        model.as_deref(),
        title.as_deref(),
        origin.as_deref(),
        conv_id.as_deref(),
        conv_type.as_deref(),
    )?;
    Ok(json!({ "session_id": sid }))
}

/// 用户输入回执分流（D49 steer：请求仍是 user.message，Runtime 按会话态决定受理形态）：
/// - 新回合：回执 session.state running/queued → `{ok:true, mode:"turn"}`
/// - 回合活跃期到达（running / 子任务 fanout / 门控等待）→ 补充指令：回执
///   `steer.accepted{sessionId, seq}` → `{ok:true, mode:"steer", seq}`（不打断在跑
///   回合，步界注入；注入/丢弃另经 agent://event 的 steer.event 通知）
/// - error（含 8014 补充排队过多）→ 外抛，前端走撤回链
fn input_reply(rep: &Value) -> Result<Value, String> {
    // RT 错误回执必须外抛（2026-11-16 幽灵会话事故：回执 type=error 被静默吞成
    // Ok——上层 agentFlow 全链无感知）。注意幽灵会话的「会话不存在」是异步
    // error 事件（ack 仍 queued），前端另有映射自愈兜底
    if rep["type"] == "error" {
        return Err(format!(
            "消息被拒：{}",
            rep["message"].as_str().unwrap_or("runtime error")
        ));
    }
    if rep["type"] == "steer.accepted" {
        return Ok(json!({ "ok": true, "mode": "steer", "seq": rep["seq"] }));
    }
    Ok(json!({ "ok": true, "mode": "turn" }))
}

/// 用户输入（回执经 input_reply 分流：新回合 `{ok, mode:"turn"}` / 补充指令
/// `{ok, mode:"steer", seq}`；error 外抛）。thinking 思考三档（2026-11-11 轮级生效）：
/// low/medium/high，缺省 None=medium。
/// attachments 附件（2026-11-26）：本机路径引用，camelCase（path/kind/name/size/mime）；
/// 壳侧校验存在+单文件上限后原样透传（视觉加载/读授权都在 RT 侧）；
/// 图片附件登记 asset 显示授权（缩略图 asset:// 协议渲染 + 重启恢复）
#[tauri::command(async)]
pub fn agent_input(
    host: Host,
    assets: State<'_, Arc<crate::asset_grants::AssetGrants>>,
    app: tauri::AppHandle,
    session_id: String,
    text: String,
    thinking: Option<String>,
    attachments: Option<Value>,
    // 消息来源（D56）：external=外部系统事件（通知自动分析投递）——RT 侧回合无人值守、
    // 运行中以外部事件前缀注入；None/user=用户输入。按调用入口由前端定，不接受 payload 自报
    source: Option<String>,
) -> Result<Value, String> {
    let source = match source.as_deref() {
        None | Some("") | Some("user") => Value::Null,
        Some("external") => json!("external"),
        Some(other) => return Err(format!("source 非法（须为 user/external）: {other}")),
    };
    // 附件校验：路径存在且是普通文件；每条消息 ≤20 个。单文件大小不设限
    // （2026-12-23 用户拍板：附件只是本机路径引用交给 RT，不读字节不上传，
    // 358MB 的包此前被 100MB 旧限拦死且前端无感知）。校验失败外抛（前端可还原输入）
    const MAX_ATTACHMENTS: usize = 20;
    let atts = attachments.unwrap_or(Value::Null);
    let empty = Vec::new();
    let list = atts.as_array().unwrap_or(&empty);
    if list.len() > MAX_ATTACHMENTS {
        return Err(format!(
            "附件过多：{0} 个（上限 {MAX_ATTACHMENTS} 个）",
            list.len()
        ));
    }
    let mut image_paths: Vec<String> = Vec::new();
    for a in list {
        let path = a["path"].as_str().unwrap_or_default();
        let meta = std::fs::metadata(path).map_err(|_| format!("附件不存在：{path}"))?;
        if !meta.is_file() {
            return Err(format!("附件不是普通文件：{path}"));
        }
        if a["kind"].as_str() == Some("image") {
            image_paths.push(path.to_string());
        }
    }
    let rep = host.request(
        "user.message",
        json!({ "sessionId": session_id, "text": text, "attachments": list, "thinking": thinking, "source": source }),
    )?;
    let ack = input_reply(&rep)?;
    // 发送成功后登记显示授权（失败不影响消息链路）
    if !image_paths.is_empty() {
        assets.grant_session(&session_id, &image_paths);
        crate::asset_grants::allow_scope(&app, &image_paths);
    }
    Ok(ack)
}

/// 附件待发区元数据（2026-11-26）：文件名/大小/是否图片——前端选中后逐个调用。
/// 图片项同时加入运行时 asset scope：待发区缩略图走 asset:// 协议渲染，而此前
/// 授权只在发送链路登记（agent_input）——📎 选择靠 dialog 插件自动入 scope 能显示，
/// 粘贴/拖拽进来的图片发送前一律 403（2026-12-02 真机「粘贴图片显示失败」；
/// 工作台 Composer 与 IM 机器人模式同链）。只加运行时 scope 不落盘，持久授权仍由
/// 发送链路 grant_session 登记。全部路径校验通过后才授权（校验失败不入待发区）
#[tauri::command(async)]
pub fn agent_attach_stat(app: tauri::AppHandle, paths: Vec<String>) -> Result<Value, String> {
    const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];
    let mut items = Vec::with_capacity(paths.len());
    let mut image_paths: Vec<String> = Vec::new();
    for p in &paths {
        let meta = std::fs::metadata(p).map_err(|_| format!("文件不存在：{p}"))?;
        if !meta.is_file() {
            return Err(format!("不是普通文件：{p}"));
        }
        let name = std::path::Path::new(p)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.clone());
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let kind = if IMAGE_EXTS.contains(&ext.as_str()) {
            "image"
        } else {
            "file"
        };
        if kind == "image" {
            image_paths.push(p.clone());
        }
        items.push(json!({
            "path": p,
            "name": name,
            "size": meta.len(),
            "kind": kind,
        }));
    }
    if !image_paths.is_empty() {
        crate::asset_grants::allow_scope(&app, &image_paths);
    }
    Ok(json!({ "items": items }))
}

/// 粘贴图片落盘（2026-11-26）：剪贴板图片没有本机原文件——壳写入用户工作空间
/// inbox/ 后按普通附件引用。data 为 PNG/JPEG 原始字节（前端 Clipboard 从
/// clipboardData 拿的 blob 字节）
#[tauri::command(async)]
pub fn agent_paste_image(host: Host, data_base64: String) -> Result<Value, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("图片数据解码失败：{e}"))?;
    if bytes.is_empty() {
        return Err("图片数据为空".into());
    }
    // 嗅探格式（只收 png/jpeg/gif/webp；粘贴源基本是 png）
    let ext = match bytes.first() {
        Some(0x89) => "png",
        Some(0xFF) => "jpg",
        Some(0x47) => "gif",
        Some(0x52) => "webp",
        _ => return Err("剪贴板内容不是支持的图片格式".into()),
    };
    // 用户工作空间 inbox：取宿主同源解析（D40 按用户分区——RT 侧拿的是同一路径）
    let inbox = host.user_workspace()?.join("inbox");
    std::fs::create_dir_all(&inbox).map_err(|e| format!("inbox 目录创建失败：{e}"))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let path = inbox.join(format!("paste-{ts}.{ext}"));
    std::fs::write(&path, &bytes).map_err(|e| format!("写入失败：{e}"))?;
    Ok(json!({ "path": path.to_string_lossy() }))
}

/// IM 引用附件预取落盘（2026-12-01「图+小文件预取」拍板）：机器人模式引用含附件
/// 消息提问时，前端取票下载字节交此命令写入用户工作空间 inbox/（与粘贴图同目录
/// 同授权面），返回本机路径随提问走 attachments 通道交 Agent。name 只取末段防
/// 路径穿越；重名加毫秒前缀防覆盖；写完即加运行时 asset scope（气泡预览先于
/// 发送授权到位，持久授权仍由发送链路 grant_session 登记）。
#[tauri::command(async)]
pub fn agent_save_attachment(
    host: Host,
    app: tauri::AppHandle,
    data_base64: String,
    name: String,
) -> Result<Value, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("附件数据解码失败：{e}"))?;
    if bytes.is_empty() {
        return Err("附件数据为空".into());
    }
    let safe = std::path::Path::new(&name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n != "." && n != "..")
        .unwrap_or_else(|| "attachment".into());
    let inbox = host.user_workspace()?.join("inbox");
    std::fs::create_dir_all(&inbox).map_err(|e| format!("inbox 目录创建失败：{e}"))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let mut path = inbox.join(&safe);
    if path.exists() {
        path = inbox.join(format!("{ts}-{safe}"));
    }
    std::fs::write(&path, &bytes).map_err(|e| format!("写入失败：{e}"))?;
    crate::asset_grants::allow_scope(&app, &[path.to_string_lossy().into_owned()]);
    Ok(json!({ "path": path.to_string_lossy() }))
}

/// 在文件管理器中定位文件（附件卡点击/预览定位/输出流路径定位；复用 opener 插件）。
/// 2026-12-10：`~/` 展开（opener 的 canonicalize 不认波浪线，HOME 是壳侧事实）；
/// 文件不存在给出中文提示而非 io::Error 原文（opener 的错误不带路径，用户看不出是哪个文件）
#[tauri::command(async)]
pub fn sys_reveal_path(path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径为空".into());
    }
    let resolved = expand_reveal_target(trimmed);
    if !resolved.exists() {
        return Err(format!("文件不存在或已被移动：{}", resolved.display()));
    }
    tauri_plugin_opener::reveal_item_in_dir(&resolved).map_err(|e| format!("定位失败：{e}"))
}

/// 用系统默认应用打开文件/目录（2026-12-28 对话文件展示；目录=进目录）。可执行类后缀
/// 一律拒绝：默认应用打开 .exe/.command 等于直接运行，模型输出里的路径不可信
#[tauri::command(async)]
pub fn sys_open_path(path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径为空".into());
    }
    let resolved = expand_reveal_target(trimmed);
    if !resolved.exists() {
        return Err(format!("文件不存在或已被移动：{}", resolved.display()));
    }
    if file_open::is_executable_ext(&resolved) {
        return Err(format!(
            "为安全起见不直接打开可执行文件：{}",
            resolved.display()
        ));
    }
    tauri_plugin_opener::open_path(&resolved, None::<&str>).map_err(|e| format!("打开失败：{e}"))
}

#[derive(serde::Serialize, Debug, PartialEq)]
pub struct PathInfo {
    pub exists: bool,
    pub dir: bool,
}

/// 批量存在性查询（2026-12-10 输出定位）：正文里像路径的文本渲染时要区分
/// 「真文件」与「示意/写错的路径」——真文件出定位芯片，不存在的保持普通行内码。
/// 只查存在，不授权、不读内容；目录也算存在（2026-12-28 起回 dir 供图标/点击分流）。
/// `~/` 同定位展开。逐条返回与入参同序
#[tauri::command(async)]
pub fn sys_paths_exist(paths: Vec<String>) -> Result<Vec<PathInfo>, String> {
    Ok(paths
        .iter()
        .map(|p| {
            let t = p.trim();
            if t.is_empty() {
                return PathInfo { exists: false, dir: false };
            }
            match std::fs::metadata(expand_reveal_target(t)) {
                Ok(m) => PathInfo { exists: true, dir: m.is_dir() },
                Err(_) => PathInfo { exists: false, dir: false },
            }
        })
        .collect())
}

/// 预览面板读取（2026-12-28）：文本读前 512KB + 二进制判定；图片不读字节，授权
/// webview asset scope 并回规范化路径（convertFileSrc 必须用同一串请求——macOS 临时
/// 目录是 /var→/private/var 符号链接，授权与请求不一致则图片 403，同截图线踩过的坑）
#[tauri::command(async)]
pub fn sys_file_preview(app: tauri::AppHandle, path: String) -> Result<Value, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径为空".into());
    }
    let resolved = expand_reveal_target(trimmed);
    let preview = file_open::read_preview(&resolved)?;
    let mut value = serde_json::to_value(&preview).map_err(|e| e.to_string())?;
    if preview.kind == "image" {
        let canon = std::fs::canonicalize(&resolved).unwrap_or(resolved);
        let asset = canon.to_string_lossy().into_owned();
        crate::asset_grants::allow_scope(&app, std::slice::from_ref(&asset));
        value["assetPath"] = json!(asset);
    }
    Ok(value)
}

/// 已安装的外部编辑器（右键「打开方式」；白名单∩文件系统，无缓存）
#[tauri::command(async)]
pub fn sys_editors_installed() -> Vec<file_open::EditorInfo> {
    file_open::detect_editors()
}

/// 用外部编辑器打开（带可选行号：VS Code 系 `-g path:line`、JetBrains `--line`）
#[tauri::command(async)]
pub fn sys_open_with(editor_id: String, path: String, line: Option<u32>) -> Result<(), String> {
    let resolved = expand_reveal_target(path.trim());
    if !resolved.exists() {
        return Err(format!("文件不存在或已被移动：{}", resolved.display()));
    }
    file_open::open_in_editor(&editor_id, &resolved.to_string_lossy(), line)
}

/// 定位目标解析：`~`/`~/x` 按 HOME 展开，其余原样（相对路径按进程 cwd——前端已按
/// 会话 workspace 拼好绝对路径才调此处）
fn expand_reveal_target(trimmed: &str) -> PathBuf {
    if trimmed == "~" {
        return std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/"));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        return std::path::Path::new(&home).join(rest);
    }
    PathBuf::from(trimmed)
}

#[cfg(test)]
mod reveal_tests {
    use super::expand_reveal_target;

    #[test]
    fn absolute_passes_through() {
        assert_eq!(
            expand_reveal_target("/Users/x/a b.txt"),
            std::path::PathBuf::from("/Users/x/a b.txt")
        );
        assert_eq!(
            expand_reveal_target("src/a.rs"),
            std::path::PathBuf::from("src/a.rs")
        );
    }

    #[test]
    fn tilde_expands_under_home() {
        // 不改进程 HOME（并行测试互扰）：只断言展开结果以 HOME 为前缀且保留余段
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        let got = expand_reveal_target("~/Desktop/a.txt");
        assert!(got.starts_with(&home), "{got:?} 不以 {home:?} 开头");
        assert!(got.ends_with("Desktop/a.txt"), "{got:?}");
        assert_eq!(expand_reveal_target("~"), std::path::PathBuf::from(&home));
        // `~user/` 不是本机语义，原样不当波浪线展开
        assert_eq!(
            expand_reveal_target("~x/a"),
            std::path::PathBuf::from("~x/a")
        );
    }

    #[test]
    fn paths_exist_keeps_order_and_allows_dirs() {
        use super::PathInfo;
        // 存在：本文件所在目录（dir）/ 本源文件；不存在：示意路径与空串——同序返回
        let dir = env!("CARGO_MANIFEST_DIR");
        let src = format!("{dir}/src/agent_commands.rs");
        let got = super::sys_paths_exist(vec![
            "/nonexistent/__bbc_probe__/x.xlsx".into(),
            dir.into(),
            src,
            "   ".into(),
        ])
        .unwrap();
        assert_eq!(
            got,
            vec![
                PathInfo { exists: false, dir: false },
                PathInfo { exists: true, dir: true },
                PathInfo { exists: true, dir: false },
                PathInfo { exists: false, dir: false },
            ]
        );
    }

    /// agent_input 回执分流（D49 steer）：steer.accepted → mode=steer+seq；新回合回执
    /// → mode=turn；error（8001/8014）外抛不吞
    #[test]
    fn input_reply_splits_steer_turn_and_error() {
        let steer = super::input_reply(&serde_json::json!({
            "type": "steer.accepted", "sessionId": "s1", "seq": 3
        }))
        .unwrap();
        assert_eq!(steer, serde_json::json!({ "ok": true, "mode": "steer", "seq": 3 }));
        let turn = super::input_reply(&serde_json::json!({
            "type": "session.state", "sessionId": "s1", "state": "running", "reason": "queued"
        }))
        .unwrap();
        assert_eq!(turn, serde_json::json!({ "ok": true, "mode": "turn" }));
        let err = super::input_reply(&serde_json::json!({
            "type": "error", "code": 8014, "fatal": false, "message": "补充指令排队过多"
        }))
        .unwrap_err();
        assert!(err.contains("补充指令排队过多"), "{err}");
    }
}

/// 拖入文件路径 → webview asset scope 运行时授权（发布管理页拖拽上传用：
/// Tauri 拖拽只给绝对路径，前端经 convertFileSrc+fetch 读回字节前须授权）。
/// 只加当次运行时 scope 不落盘（对比图片气泡的 AssetGrants 持久授权：
/// 上传场景用完即弃，重启失效，授权面最窄）
#[tauri::command(async)]
pub fn sys_grant_asset_paths(app: tauri::AppHandle, paths: Vec<String>) -> Result<usize, String> {
    crate::asset_grants::allow_scope(&app, &paths);
    Ok(paths.len())
}

/// 按块读本机文件字节（base64，单块 ≤1MB，前端循环拼装）：给 webview 一条不经 asset 协议、
/// 不经 canvas 的取字节通道。原 <img src=asset://>→canvas→toBlob 在两端都因跨源污染同步抛错
/// 且 Promise 永不 resolve（Windows「Tainted canvases may not be exported」/ macOS「The
/// operation is insecure」，2026-12-28），fetch(asset://) 在 WKWebView 同样抛 SecurityError。
/// 只服务已进 asset scope 的路径（与显示授权同一份名单，不新开读权限）
#[tauri::command(async)]
pub fn sys_read_file_chunk(
    app: tauri::AppHandle,
    path: String,
    offset: u64,
    len: u32,
) -> Result<Value, String> {
    use tauri::Manager;
    use base64::Engine;
    use std::io::{Read, Seek, SeekFrom};
    let main = app.get_webview_window("main").ok_or("主窗口不存在")?;
    if !main.asset_protocol_scope().is_allowed(&path) {
        return Err("文件未授权读取（先经 sys_grant_asset_paths 授权）".into());
    }
    let mut f = std::fs::File::open(&path).map_err(|e| format!("打开文件失败：{e}"))?;
    let total = f
        .metadata()
        .map_err(|e| format!("读取文件元数据失败：{e}"))?
        .len();
    f.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("定位文件失败：{e}"))?;
    let mut buf = vec![0u8; (len as usize).min(1 << 20)];
    // read 可能短读，循环到填满或 EOF
    let mut n = 0usize;
    while n < buf.len() {
        let k = f.read(&mut buf[n..]).map_err(|e| format!("读取文件失败：{e}"))?;
        if k == 0 {
            break;
        }
        n += k;
    }
    buf.truncate(n);
    Ok(json!({
        "data": base64::engine::general_purpose::STANDARD.encode(buf),
        "total": total,
    }))
}

/// 会话删除时的附件显示授权清理（agent_delete_session 内联调用；命令供测试/兜底）
#[tauri::command(async)]
pub fn agent_asset_revoke_session(
    assets: State<'_, Arc<crate::asset_grants::AssetGrants>>,
    session_id: String,
) -> Result<Value, String> {
    let removed = assets.revoke_session(&session_id);
    Ok(json!({ "removed": removed.len() }))
}

/// 会话内切换模型（model=直达引用 p:<供应商ID>:<模型>，None=回本地默认模型；回执
/// model.switched 事件驱动 UI）。2026-11-26 单档化：原档位参数退役
#[tauri::command(async)]
pub fn agent_switch_model(
    host: Host,
    session_id: String,
    model: Option<String>,
) -> Result<(), String> {
    host.fire(
        "model.switch",
        json!({ "sessionId": session_id, "model": model, "reason": "user" }),
    )
}

/// 会话模型上下文窗口通报（2026-12-05）：前端按桌面端上下文注册表（内置预设 +
/// 本机覆盖，与用量条同源）解析出会话当前模型的真实窗口后下发，runtime 以它为
/// 压缩阈值的 W——此前 runtime 恒按写死的 128k 算。NTF 无回执。
/// source：ref=按直达引用里的模型名解析（runtime 恒采信）/ upstream=按上游回报的
/// 实际模型名解析（runtime 只在最近一次响应出自当前模型时采信）
#[tauri::command(async)]
pub fn agent_model_context_window(
    host: Host,
    session_id: String,
    model: String,
    context_window: u64,
    source: String,
) -> Result<(), String> {
    let source = match source.as_str() {
        "ref" => "ref",
        "upstream" => "upstream",
        other => return Err(format!("source 非法（须为 ref/upstream）: {other}")),
    };
    host.fire(
        "model.context_window",
        json!({ "sessionId": session_id, "model": model, "contextWindow": context_window, "source": source }),
    )
}

/// 权限模式切换：本地会话行 + session.set_mode 下发 runtime（中途切档即时生效；
/// 原协议缺口=仅本地记录，门控恒按 session.start 时的模式）
#[tauri::command(async)]
pub fn agent_set_mode(host: Host, session_id: String, mode: String) -> Result<(), String> {
    host.set_mode(&session_id, &mode)
}

/// 中断当前轮（2026-11-11 取代旧 agent_pause/resume——暂停按钮已移除，
/// 「停止」=中断当前回答、会话保留可继续；置旗即回，收口以 session.state idle 上行）
#[tauri::command(async)]
pub fn agent_interrupt(host: Host, session_id: String) -> Result<Value, String> {
    host.request("session.interrupt", json!({ "sessionId": session_id }))?;
    Ok(json!({ "ok": true }))
}

/// 回合续跑（2026-12-02）：上一回合因模型/网关失败中断后原样重发（session.resume：
/// 不追加用户消息，历史完整，步数从零计）。上一回合已正常结束 → runtime 回 8002
#[tauri::command(async)]
pub fn agent_resume(host: Host, session_id: String) -> Result<Value, String> {
    host.request("session.resume", json!({ "sessionId": session_id }))?;
    Ok(json!({ "ok": true }))
}

/// 会话重命名（标题派生/手动改名；RT 落库 + 宿主缓存行同步）
#[tauri::command(async)]
pub fn agent_rename(host: Host, session_id: String, title: String) -> Result<Value, String> {
    host.rename_session(&session_id, &title)
}

#[tauri::command(async)]
pub fn agent_stop(host: Host, session_id: String, reason: String) -> Result<Value, String> {
    host.request("session.end", json!({ "sessionId": session_id, "reason": if reason.is_empty() { "normal".into() } else { reason } }))?;
    Ok(json!({ "ok": true }))
}

/// 会话删除（2026-11-24 工作台需求）：回合运行中 RT 拒 8002（先停止）；
/// 整体清除运行态+持久层（事件 WAL/上下文/授权/审计/run 子表与审计文件），不可恢复
#[tauri::command(async)]
pub fn agent_delete_session(
    host: Host,
    assets: State<'_, Arc<crate::asset_grants::AssetGrants>>,
    session_id: String,
) -> Result<Value, String> {
    host.delete_session(&session_id)?;
    // 附件显示授权清理（该会话登记过的图片路径）
    let _ = assets.revoke_session(&session_id);
    Ok(json!({ "ok": true }))
}

/// 会话存储占用统计（2026-12-28「会话清理」推荐）：RT session.storage 透传——
/// 逐会话事件条数 + payload 字节，前端清理面板据此挑候选、排序与估释放量
#[tauri::command(async)]
pub fn session_storage(host: Host) -> Result<Value, String> {
    let rep = host.session_storage()?;
    Ok(json!({ "items": rep["items"].clone() }))
}

/// 会话清理（2026-12-28「会话清理」推荐）：批量删除 + 回收库空闲空间。
/// 逐个走 host.delete_session（RT session.delete：回合进行中的会话失败并原样列出，
/// 其余照删）；有删成功即跑一次 VACUUM 回收磁盘页（失败只记日志，不阻断删除回执）。
/// 返回 { deleted: [sid], failed: [{id, message}], vacuum: {beforeBytes, afterBytes} | null }
#[tauri::command(async)]
pub fn session_cleanup_delete(
    host: Host,
    assets: State<'_, Arc<crate::asset_grants::AssetGrants>>,
    session_ids: Vec<String>,
) -> Result<Value, String> {
    let mut deleted: Vec<String> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    for sid in &session_ids {
        match host.delete_session(sid) {
            Ok(()) => {
                let _ = assets.revoke_session(sid);
                deleted.push(sid.clone());
            }
            Err(e) => failed.push(json!({ "id": sid, "message": e })),
        }
    }
    let vacuum = if deleted.is_empty() {
        Value::Null
    } else {
        match host.vacuum_store() {
            Ok(rep) => json!({
                "beforeBytes": rep["beforeBytes"].clone(),
                "afterBytes": rep["afterBytes"].clone(),
            }),
            Err(e) => {
                crate::hlog!("[bbc-host] 会话清理后整理数据库失败（删除已完成）: {e}");
                Value::Null
            }
        }
    };
    Ok(json!({ "deleted": deleted, "failed": failed, "vacuum": vacuum }))
}

/// 紧急停止：杀 Runtime 进程组（D09 §4.6；killed/cancelled 由宿主拼装）
#[tauri::command(async)]
pub fn agent_emergency_stop(host: Host) -> Result<Value, String> {
    Ok(host.emergency_stop())
}

#[tauri::command(async)]
pub fn agent_approve(
    host: Host,
    secret_approvals: tauri::State<'_, Arc<std::sync::Mutex<Vec<String>>>>,
    request_id: String,
    scope: String,
    edited_args: Option<Value>,
) -> Result<(), String> {
    // D47 §1.3 C1：secret_* 工具批准命中 → 异步触发 MCP 重装配（stdio env
    // 快照更新；spawn 线程避免阻塞命令返回——push_mcp_assembly 内含 RT 往返）
    let hit = {
        let mut v = secret_approvals.lock().unwrap();
        let hit = v.iter().any(|r| r == &request_id);
        if hit {
            v.retain(|r| r != &request_id);
        }
        hit
    };
    if hit {
        let h = host.inner().clone();
        std::thread::spawn(move || {
            if let Err(e) = h.push_mcp_assembly() {
                crate::hlog!("[bbc-host] secret 批准后装配推送失败（重启会话后生效）: {e}");
            }
        });
    }
    host.fire(
        "permission.response",
        json!({
            "requestId": request_id, "decision": "allow", "scope": scope, "editedArgs": edited_args,
        }),
    )
}

#[tauri::command(async)]
pub fn agent_reject(host: Host, request_id: String) -> Result<(), String> {
    host.fire(
        "permission.response",
        json!({ "requestId": request_id, "decision": "deny", "scope": "once" }),
    )
}

/// D20 澄清回答（clarify.response；camelCase 键——协议侧按 camelCase 反序列化）
#[tauri::command(async)]
pub fn agent_clarify_respond(
    host: Host,
    question_id: String,
    answers: Vec<String>,
    free_text: Option<String>,
) -> Result<(), String> {
    host.fire(
        "clarify.response",
        json!({
            "questionId": question_id, "answers": answers, "freeText": free_text,
        }),
    )
}

/// 知识记忆列表（REQ→memory.list.result；条目键名转 snake 供 FE MemoryRow）。
/// D19 作用域参数：scope="project" + workspace_path=项目路径 → 该项目分区
#[tauri::command(async)]
pub fn memory_list(
    host: Host,
    scope: Option<String>,
    workspace_path: Option<String>,
) -> Result<Value, String> {
    let result = host.request(
        "memory.list",
        json!({ "limit": 200, "scope": scope, "workspacePath": workspace_path }),
    )?;
    Ok(json!({ "items": result["items"].clone() }))
}

/// 记忆删除（D19 作用域参数同上；缺省=用户级，旧口径兼容）
#[tauri::command(async)]
pub fn memory_delete(
    host: Host,
    name: String,
    scope: Option<String>,
    workspace_path: Option<String>,
) -> Result<Value, String> {
    host.request(
        "memory.delete",
        json!({ "name": name, "scope": scope, "workspacePath": workspace_path }),
    )?;
    Ok(json!({ "ok": true }))
}

/// 公共层记忆移除（D23 §3.5/M3：USER.md 条目撤销——条目粒度 tombstone，
/// 返回被移除清单；项目知识条目仍走 memory_delete）
#[tauri::command(async)]
pub fn memory_forget(host: Host, memory_type: String, contains: String) -> Result<Value, String> {
    let result = host.request(
        "memory.forget",
        json!({ "memoryType": memory_type, "contains": contains }),
    )?;
    Ok(json!({ "removed": result["removed"].clone() }))
}

/// D19 项目登记（workspace.register → workspace.registered；realpath upsert）
#[tauri::command(async)]
pub fn workspace_register(host: Host, path: String, name: Option<String>) -> Result<Value, String> {
    host.register_workspace(&path, name.as_deref())
}

/// D19 项目列表（last_opened_at 倒序；camelCase 直出）
#[tauri::command(async)]
pub fn workspace_list(host: Host) -> Result<Value, String> {
    Ok(json!({ "items": host.list_workspaces()? }))
}

/// D19 项目移除登记（只删登记行；会话/记忆分区不动）
#[tauri::command(async)]
pub fn workspace_forget(host: Host, id: String) -> Result<Value, String> {
    let ok = host.forget_workspace(&id)?;
    Ok(json!({ "ok": ok }))
}

/// 取消后台 run（run.cancel：terminal 后台命令/探查/专家在跑任务统一入口；
/// RT 侧 hub 按 run_id 定向路由，未命中报 NotFound）
#[tauri::command(async)]
pub fn agent_run_cancel(host: Host, run_id: String) -> Result<(), String> {
    host.fire("run.cancel", json!({ "runId": run_id, "graceful": true }))
}

/// run 清单（D16 §3.1：runs.list REQ → agent_run 行 camelCase 投影；
/// session_id 缺省=全部会话。run 面板/审计检索数据源）
#[tauri::command(async)]
pub fn agent_runs_list(host: Host, session_id: Option<String>) -> Result<Value, String> {
    let result = host.request("runs.list", json!({ "sessionId": session_id }))?;
    Ok(json!({ "items": result["items"].clone() }))
}

/// 用户切换（D40 按用户分区）：登录链路**第一步**调用——停上一个用户的 RT、清会话
/// 缓存、把数据目录切到 u-{uid}，并通知定时任务/附件授权/外部任务表重绑。
/// 只切换不拉 RT（毫秒级返回）：前端 await 本命令后才落登录态、才发会话类命令，
/// 保证它们恒落新用户目录。uid 未变时为空操作
#[tauri::command(async)]
pub fn auth_switch_user(
    host: Host,
    user_id: Option<String>,
    user_name: Option<String>,
) -> Result<(), String> {
    let _ = host.switch_user(
        user_id.as_deref().unwrap_or(""),
        user_name.as_deref().unwrap_or(""),
    );
    Ok(())
}

/// 登录/刷新成功后下发 token（D28 批0/Q0-2：宿主持 access 试签 OBO → obo.token
/// 下发 RT 的 OboCache；obo.renew 由桥真换签）。user_id/user_name（D22/L4）：
/// 装配器静态替换 ${BBC_USER_ID}/${BBC_USER_NAME} 用——换账号触发装配重推（stdio
/// env 是 spawn 快照）；did/perms：OBO agent_session_id 归因前缀与 scope。
/// 顺序（D40）：**用户切换先于一切**——set_access_token 含一次阻塞换票 HTTP，用户
/// 若排在其后写入，登录后的首批会话命令会拿到「未登录」
#[tauri::command(async)]
pub fn auth_set_token(
    host: Host,
    token: String,
    expires_at: i64,
    user_id: Option<String>,
    user_name: Option<String>,
    did: Option<String>,
    perms: Option<Vec<String>>,
) -> Result<(), String> {
    if let Some(id) = user_id.as_deref() {
        let _ = host.set_user(id, user_name.as_deref().unwrap_or("")); // 失败仅告警（重登自愈）
    }
    if let Some(d) = did {
        host.set_device(&d, perms.as_deref().unwrap_or(&[]));
    }
    host.set_access_token(token, expires_at)
}

/// 登出清 token 缓存（D28 批0/Q0-3）：Rust 侧 Shared.token 归零 + 切到空用户
/// （D40：停 RT、清会话缓存、定时任务解绑——此前登出后 RT 带旧票续命、定时任务照跑）
#[tauri::command(async)]
pub fn auth_clear_token(host: Host) -> Result<(), String> {
    host.clear_token();
    Ok(())
}

// ── 工作空间位置（D40 增量，2026-11-27 二次拍板：账号数据根可整体挪动，
//    ~/.baobaochat 只留地址索引 accounts/<uid>.json；动机=Windows AppData 全在 C 盘） ──

/// 根工作空间查询（启动向导 + 设置页双消费）：initialized=索引存在（缺失=启动
/// 待向导，不分用户）；root=当前生效根；defaultRoot=默认 ~/.baobaochat；
/// agentWorkspace/userDir 仅登录时有值
#[tauri::command(async)]
pub fn workspace_root_get(host: Host) -> Result<Value, String> {
    let machine = host.data_dir();
    let (uid, _) = host.current_user();
    Ok(json!({
        "initialized": crate::workspace_root::is_initialized(machine),
        "root": crate::workspace_root::resolve_root(machine).display().to_string(),
        "defaultRoot": crate::workspace_root::default_root().display().to_string(),
        "isDefault": crate::workspace_root::is_default_location(machine),
        "loggedIn": !uid.is_empty(),
        "userDir": host.user_data_dir().ok().map(|p| p.display().to_string()),
        "agentWorkspace": host.user_workspace().ok().map(|p| p.display().to_string()),
        "workspaceEnvPinned": host.workspace_env_pinned(),
    }))
}

/// 搬移守卫：有运行中会话或未收口定时 run 时不许搬库（进行中状态映射会随
/// 目录搬移断链；RT 持 sqlite 句柄由 relocate 内部先杀再搬）
fn relocate_guard(
    host: &Host<'_>,
    schedule_rt: &State<'_, Arc<crate::schedule::Runtime>>,
) -> Result<(), String> {
    if host.running_session_count() > 0 {
        return Err("有运行中的会话，请先停止再迁移工作空间".into());
    }
    if schedule_rt.has_active_runs() {
        return Err("有运行中的定时任务，请等待完成再迁移工作空间".into());
    }
    Ok(())
}

/// 挪动根工作空间到新位置（含启动向导初始化：两个选择都走本命令——选默认传
/// defaultRoot，relocate 幂等初始化只落索引不报错；**不分用户，所有账号一起迁移**；
/// 登录前可调用——启动向导先于登录）：守卫 → 目标校验（空目录/新路径、与现状/
/// 规范目录不嵌套）→ relocate_workspace_root（杀 RT+搬全部 u-{uid}+重写索引+
/// 跟随者重绑）
#[tauri::command(async)]
pub fn workspace_root_set(
    host: Host,
    schedule_rt: State<'_, Arc<crate::schedule::Runtime>>,
    new_root: String,
) -> Result<Value, String> {
    if host.workspace_env_pinned() {
        return Err("当前由 BBC_RT_DEFAULT_WORKSPACE 环境变量钉死工作区，搬移不可用".into());
    }
    let target = PathBuf::from(new_root.trim());
    if target.as_os_str().is_empty() {
        return Err("目标目录不能为空".into());
    }
    let machine = host.data_dir();
    let uninitialized = !crate::workspace_root::is_initialized(machine);
    // 未初始化（启动向导）：目标已含当前兜底位置，跳过同位校验由 relocate 幂等化处理
    if !uninitialized {
        let old_root = crate::workspace_root::resolve_root(machine);
        if target.exists() {
            let empty_dir = target.is_dir()
                && std::fs::read_dir(&target)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false);
            if !empty_dir {
                return Err("目标目录已存在且非空，请选择空目录或新路径".into());
            }
        }
        let _ = std::fs::create_dir_all(&target);
        let target_c =
            std::fs::canonicalize(&target).map_err(|e| format!("目标目录不可访问: {e}"))?;
        // 拒绝与现状互相嵌套/同位（搬进自己内部=数据被吞）；规范目录一并纳管
        let machine_c =
            std::fs::canonicalize(machine).map_err(|e| format!("规范目录不可访问: {e}"))?;
        let old_c = std::fs::canonicalize(&old_root).unwrap_or(old_root);
        if old_c == target_c
            || crate::workspace_root::is_inside(&target_c, &old_c)
            || crate::workspace_root::is_inside(&old_c, &target_c)
        {
            return Err("目标目录不能与当前根工作空间相同或互相嵌套".into());
        }
        if crate::workspace_root::is_inside(&target_c, &machine_c)
            || crate::workspace_root::is_inside(&machine_c, &target_c)
        {
            return Err("目标目录不能与规范目录相同或互相嵌套".into());
        }
        relocate_guard(&host, &schedule_rt)?;
    }
    host.relocate_workspace_root(&target)?;
    Ok(json!({
        "root": crate::workspace_root::resolve_root(machine).display().to_string(),
        "agentWorkspace": host.user_workspace().ok().map(|p| p.display().to_string()),
    }))
}

/// 回默认根位置（~/.baobaochat）：全部用户一起搬回 + 索引改指默认
/// （不清索引——清了会被判定为未初始化重新触发启动向导）
#[tauri::command(async)]
pub fn workspace_root_reset(
    host: Host,
    schedule_rt: State<'_, Arc<crate::schedule::Runtime>>,
) -> Result<Value, String> {
    if host.workspace_env_pinned() {
        return Err("当前由 BBC_RT_DEFAULT_WORKSPACE 环境变量钉死工作区，搬移不可用".into());
    }
    let machine = host.data_dir();
    if crate::workspace_root::is_default_location(machine) {
        return Ok(json!({
            "root": crate::workspace_root::resolve_root(machine).display().to_string(),
        }));
    }
    let target = crate::workspace_root::default_root();
    if target.exists()
        && std::fs::read_dir(&target)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
    {
        return Err("默认位置 ~/.baobaochat 已有内容，先手工清理再回迁".into());
    }
    relocate_guard(&host, &schedule_rt)?;
    host.relocate_workspace_root(&target)?;
    Ok(json!({
        "root": crate::workspace_root::resolve_root(machine).display().to_string(),
    }))
}
