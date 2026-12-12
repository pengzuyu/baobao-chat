//! 用户级凭据文件（D47 §1）：`{dataDir}/u-{uid}/eco/secrets.env` 的解析与合并写。
//!
//! 口径（2026-12-25 拍板）：凭据用户级共享、明文可接受、不按插件隔离、卸载插件不清。
//! 格式=`.env` 标准（`KEY=value`、`#` 注释、单双引号剥除）；解析容错——非法行跳过不报错。
//! 写入走「保留注释与顺序的合并」（[merge_key]/[remove_key]），原子写（临时文件 + rename），
//! 文件权限 0600（unix；目录由调用方保证 0700）。
//!
//! 硬约束沿用 crate 级：仅标准库，同步 API。

use std::fs;
use std::path::Path;

/// 单条凭据（解析产物；写回时 value 原样不带引号）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretEntry {
    pub key: String,
    pub value: String,
}

/// 行类型（保留注释/空行用——合并写不重排用户文件）
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    /// 空行或纯注释
    Filler(String),
    /// `KEY=value`（value 已剥引号；解析失败/无键名不产出）
    Entry(SecretEntry),
    /// 非法行（原样保留——不是我们写的文件，别替用户「修」）
    Raw(String),
}

/// 单行解析：空/注释 → Filler；`KEY=value` → Entry（value 剥一层配对引号）；
/// 其余（无 `=`、键名空）→ Raw。行内 `#` 注释不截断（value 可能含 `#`）——
/// `.env` 惯例里行尾注释本就有方言分歧，保守取「整行为值」。
fn parse_line(raw: &str) -> Line {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Line::Filler(raw.to_string());
    }
    // 允许 `export KEY=value` 前缀（shell 习惯粘贴进来不炸）
    let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
    let Some(eq) = body.find('=') else {
        return Line::Raw(raw.to_string());
    };
    let key = body[..eq].trim();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Line::Raw(raw.to_string());
    }
    let mut value = body[eq + 1..].trim().to_string();
    // 剥一层配对引号（单双都认；不配对不剥）
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        let (first, last) = (bytes[0], bytes[value.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            value = value[1..value.len() - 1].to_string();
        }
    }
    Line::Entry(SecretEntry {
        key: key.to_string(),
        value,
    })
}

/// 解析整个文件文本。非法行跳过（产出里没有它，不报错）。
pub fn parse_env_file(text: &str) -> Vec<SecretEntry> {
    text.lines()
        .filter_map(|l| match parse_line(l) {
            Line::Entry(e) => Some(e),
            _ => None,
        })
        .collect()
}

/// 读文件并解析（文件不存在=空表；目录/权限错=同口径空表——调用方自行决定是否告警）
pub fn load(path: &Path) -> Vec<SecretEntry> {
    match fs::read_to_string(path) {
        Ok(text) => parse_env_file(&text),
        Err(_) => Vec::new(),
    }
}

/// 行 → 文本（Entry 重写为 `KEY=value`，值含空格时加双引号）
fn render_line(line: &Line) -> String {
    match line {
        Line::Filler(s) | Line::Raw(s) => s.clone(),
        Line::Entry(e) => {
            if e.value.contains(' ') || e.value.contains('#') || e.value.is_empty() {
                format!("{}=\"{}\"", e.key, e.value)
            } else {
                format!("{}={}", e.key, e.value)
            }
        }
    }
}

/// 合并写一个键（有则原位覆盖，无则追加到文件尾）。保留全部注释/空行/非法行的
/// 顺序与内容——只动目标行。原子写：同目录临时文件 → rename（rename 同卷原子）。
/// 文件不存在则创建（父目录必须已存在——调用方先 create_dir_all）。
pub fn merge_key(path: &Path, key: &str, value: &str) -> Result<(), String> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<Line> = existing.lines().map(parse_line).collect();
    let entry = SecretEntry {
        key: key.to_string(),
        value: value.to_string(),
    };
    let mut replaced = false;
    for line in lines.iter_mut() {
        if let Line::Entry(e) = line {
            if e.key == key {
                *line = Line::Entry(entry.clone());
                replaced = true;
                break;
            }
        }
    }
    if !replaced {
        // 追加前保证一个空行分隔（文件非空且尾行不是 Filler 时）
        if let Some(last) = lines.last() {
            if !matches!(last, Line::Filler(_)) {
                lines.push(Line::Filler(String::new()));
            }
        }
        lines.push(Line::Entry(entry));
    }
    let mut out = lines.iter().map(render_line).collect::<Vec<_>>().join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomic_write(path, &out)
}

/// 删除一个键（连带其 `export ` 变体）。键不存在=幂等成功。
/// 同键多行（手编文件可能出现）全删。
pub fn remove_key(path: &Path, key: &str) -> Result<(), String> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<Line> = existing.lines().map(parse_line).collect();
    let kept: Vec<&Line> = lines
        .iter()
        .filter(|l| match l {
            Line::Entry(e) => e.key != key,
            _ => true,
        })
        .collect();
    // 没删到任何行 = 原样返回（文件可能不存在，不无谓创建）
    if kept.len() == lines.len() {
        return Ok(());
    }
    let mut out = kept
        .iter()
        .map(|l| render_line(l))
        .collect::<Vec<_>>()
        .join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomic_write(path, &out)
}

/// 原子写：同目录 `.tmp-<pid>` 临时文件 → rename。unix 上 0600；windows 无该语义（ACL 继承父目录）。
fn atomic_write(path: &Path, text: &str) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "凭据路径非法".to_string())?;
    let tmp = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&tmp, text).map_err(|e| format!("凭据文件写入失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("凭据文件替换失败: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手写临时目录（crate 零依赖——tempfile 不可用；同 path.rs 测试惯例）。
    /// 名字带进程内原子计数——并行测试同 pid 同纳秒会撞名
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "bbc-sec-secrets-{tag}-{}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> std::path::PathBuf {
            self.0.clone()
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn tmpfile(name: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new(name);
        let p = dir.path().join("secrets.env");
        (dir, p)
    }

    #[test]
    fn 解析六种形态() {
        let text = "# 注释\nA=1\nexport B=two words\nC=\"quoted value\"\nD='single'\n\nE=\n坏行\nF=v # 行尾井号是值的一部分\nG-H=x\n=empty_key\n";
        let got = parse_env_file(text);
        let find = |k: &str| got.iter().find(|e| e.key == k).map(|e| e.value.clone());
        assert_eq!(find("A").as_deref(), Some("1"));
        assert_eq!(find("B").as_deref(), Some("two words"));
        assert_eq!(find("C").as_deref(), Some("quoted value"));
        assert_eq!(find("D").as_deref(), Some("single"));
        assert_eq!(find("E").as_deref(), Some(""));
        assert_eq!(find("F").as_deref(), Some("v # 行尾井号是值的一部分"));
        // 非法：连字符键、空键、无等号
        assert!(find("G-H").is_none());
        assert_eq!(got.len(), 6);
    }

    #[test]
    fn 合并写保留注释顺序_覆盖原位() {
        let (dir, p) = tmpfile("secrets.env");
        std::fs::write(&p, "# 头注释\nOLD=1\n\nA=2\n# 尾注释\n").unwrap();
        merge_key(&p, "OLD", "new-value").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("# 头注释\n"));
        assert!(text.contains("# 尾注释\n"));
        // 原位覆盖：OLD 不再出现两次，且位置仍在 A 前
        assert_eq!(text.matches("OLD=").count(), 1);
        let old_pos = text.find("OLD=").unwrap();
        let a_pos = text.find("\nA=2").unwrap();
        assert!(old_pos < a_pos);
        assert!(text.contains("OLD=\"new-value\"") || text.contains("OLD=new-value"));
        let _ = dir;
    }

    #[test]
    fn 追加新键_空值加引号() {
        let (dir, p) = tmpfile("secrets.env");
        merge_key(&p, "NEW", "hello world").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text, "NEW=\"hello world\"\n");
        merge_key(&p, "PLAIN", "v").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("PLAIN=v\n"));
        let _ = dir;
    }

    #[test]
    fn 删除键_幂等_多行全删() {
        let (dir, p) = tmpfile("secrets.env");
        std::fs::write(&p, "K=1\nA=2\nexport K=3\nK=4\n").unwrap();
        remove_key(&p, "K").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text, "A=2\n");
        // 幂等：再删一次 OK 且文件不动
        remove_key(&p, "K").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "A=2\n");
        let _ = dir;
    }

    #[test]
    fn load_不存在返回空() {
        let (dir, p) = tmpfile("nope.env");
        assert!(load(&p).is_empty());
        let _ = dir;
    }

    #[test]
    fn roundtrip_中文值() {
        let (dir, p) = tmpfile("secrets.env");
        merge_key(&p, "TOKEN", "中文密钥值").unwrap();
        let got = load(&p);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].key, "TOKEN");
        assert_eq!(got[0].value, "中文密钥值");
        let _ = dir;
    }
}
