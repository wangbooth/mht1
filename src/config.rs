use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub db_dir: PathBuf,
    pub keys_file: PathBuf,
    pub decrypted_dir: PathBuf,
    #[serde(default)]
    pub wechat_process: String,
}

/// 从 <exe_dir>/config.json 或 $HOME/.wx-cli/config.json 加载配置
pub fn load_config() -> Result<Config> {
    let config_path = find_config_file()?;
    let content = std::fs::read_to_string(&config_path)
        .with_context(|| format!("读取 config.json 失败: {}", config_path.display()))?;
    let raw: serde_json::Value = serde_json::from_str(&content)
        .with_context(|| "config.json 格式错误")?;

    let db_dir = raw.get("db_dir")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
        .unwrap_or_else(default_db_dir);

    let base_dir = config_path.parent().unwrap_or(Path::new("."));

    let keys_file = raw.get("keys_file")
        .and_then(|v| v.as_str())
        .map(|s| {
            let p = PathBuf::from(s);
            if p.is_absolute() { p } else { base_dir.join(p) }
        })
        .unwrap_or_else(|| base_dir.join("all_keys.json"));

    let decrypted_dir = raw.get("decrypted_dir")
        .and_then(|v| v.as_str())
        .map(|s| {
            let p = PathBuf::from(s);
            if p.is_absolute() { p } else { base_dir.join(p) }
        })
        .unwrap_or_else(|| base_dir.join("decrypted"));

    let wechat_process = raw.get("wechat_process")
        .and_then(|v| v.as_str())
        .unwrap_or(default_wechat_process())
        .to_string();

    Ok(Config {
        db_dir,
        keys_file,
        decrypted_dir,
        wechat_process,
    })
}

fn find_config_file() -> Result<PathBuf> {
    // 1. 优先查找可执行文件同目录
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("config.json");
            if p.exists() {
                return Ok(p);
            }
        }
    }
    // 2. 当前工作目录
    let cwd = std::env::current_dir().unwrap_or_default().join("config.json");
    if cwd.exists() {
        return Ok(cwd);
    }
    // 3. ~/.wx-cli/config.json
    if let Some(home) = dirs::home_dir() {
        let p = home.join(".wx-cli").join("config.json");
        if p.exists() {
            return Ok(p);
        }
    }
    // 返回默认路径（可能不存在，调用方负责处理）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return Ok(dir.join("config.json"));
        }
    }
    Ok(PathBuf::from("config.json"))
}

pub fn cli_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".wx-cli")
}

pub fn sock_path() -> PathBuf {
    cli_dir().join("daemon.sock")
}

pub fn pid_path() -> PathBuf {
    cli_dir().join("daemon.pid")
}

pub fn log_path() -> PathBuf {
    cli_dir().join("daemon.log")
}

pub fn cache_dir() -> PathBuf {
    cli_dir().join("cache")
}

pub fn mtime_file() -> PathBuf {
    cache_dir().join("_mtimes.json")
}

fn default_db_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_default()
            .join("Library/Containers/com.tencent.xinWeChat/Data/Documents/xwechat_files")
    }
    #[cfg(target_os = "linux")]
    {
        dirs::home_dir()
            .unwrap_or_default()
            .join("Documents/xwechat_files")
    }
    #[cfg(target_os = "windows")]
    {
        PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
            .join("Tencent/xwechat")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        PathBuf::from(".")
    }
}

fn default_wechat_process() -> &'static str {
    #[cfg(target_os = "macos")]
    { "WeChat" }
    #[cfg(target_os = "linux")]
    { "wechat" }
    #[cfg(target_os = "windows")]
    { "Weixin.exe" }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    { "WeChat" }
}

/// 自动检测微信 db_storage 目录
pub fn auto_detect_db_dir() -> Option<PathBuf> {
    detect_db_dir_impl()
}

#[cfg(target_os = "macos")]
fn detect_db_dir_impl() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    // 支持 sudo 环境
    let home = if let Ok(sudo_user) = std::env::var("SUDO_USER") {
        if !sudo_user.is_empty() {
            PathBuf::from("/Users").join(&sudo_user)
        } else {
            home
        }
    } else {
        home
    };

    let base = home.join("Library/Containers/com.tencent.xinWeChat/Data/Documents/xwechat_files");
    if !base.exists() {
        return None;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&base) {
        for entry in entries.flatten() {
            let storage = entry.path().join("db_storage");
            if storage.is_dir() {
                candidates.push(storage);
            }
        }
    }
    candidates.sort_by_key(|p| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    });
    candidates.into_iter().next_back()
}

#[cfg(target_os = "linux")]
fn detect_db_dir_impl() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let sudo_home = std::env::var("SUDO_USER").ok()
        .filter(|s| !s.is_empty())
        .map(|u| PathBuf::from("/home").join(u));

    let mut candidates: Vec<PathBuf> = Vec::new();
    for base_home in [Some(home.clone()), sudo_home].into_iter().flatten() {
        let xwechat = base_home.join("Documents/xwechat_files");
        if xwechat.exists() {
            if let Ok(entries) = std::fs::read_dir(&xwechat) {
                for entry in entries.flatten() {
                    let storage = entry.path().join("db_storage");
                    if storage.is_dir() {
                        candidates.push(storage);
                    }
                }
            }
        }
        let old = base_home.join(".local/share/weixin/data/db_storage");
        if old.is_dir() {
            candidates.push(old);
        }
    }
    candidates.sort_by_key(|p| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    });
    candidates.into_iter().next_back()
}

#[cfg(target_os = "windows")]
fn detect_db_dir_impl() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    let config_dir = PathBuf::from(&appdata).join("Tencent/xwechat/config");
    if !config_dir.exists() {
        return None;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&config_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().map(|e| e == "ini").unwrap_or(false) {
                if let Ok(content) = std::fs::read_to_string(&path) {
                    let data_root = content.trim().to_string();
                    if PathBuf::from(&data_root).is_dir() {
                        let pattern = PathBuf::from(&data_root)
                            .join("xwechat_files");
                        if let Ok(entries2) = std::fs::read_dir(&pattern) {
                            for entry2 in entries2.flatten() {
                                let storage = entry2.path().join("db_storage");
                                if storage.is_dir() {
                                    candidates.push(storage);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    candidates.into_iter().next()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn detect_db_dir_impl() -> Option<PathBuf> {
    None
}

/// 通过运行中的 WeChat 进程定位它实际打开的 db_storage 目录。
///
/// 比 `auto_detect_db_dir` 更可靠：当机器上同时存在多个 WeChat container
/// （例如 `xinWeChat` + `xinWeChat2` 双开场景），mtime 排序无法判断哪个
/// 才是当前进程对应的；而 lsof 直接告诉我们这个 PID 打开了哪些文件。
///
/// 实现：调 `lsof -p <pid> -F n` 拿进程的所有文件名，正则找 `/db_storage/`
/// 子串，取它前面的路径作为 db_storage 目录。
///
/// macOS only — Linux 上同样可以用 `/proc/<pid>/fd` 实现，目前未做。
#[cfg(target_os = "macos")]
pub fn detect_db_dir_from_pid(pid: u32) -> Option<PathBuf> {
    let output = std::process::Command::new("lsof")
        .args(["-p", &pid.to_string(), "-F", "n"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let s = String::from_utf8_lossy(&output.stdout);
    const STORAGE_MARKER: &str = "/db_storage/";
    const STORAGE_SEGMENT: &str = "/db_storage";

    for line in s.lines() {
        // `lsof -F n` 把每个 fd 的文件名输出到一行，前缀是 'n'
        let path_str = line.strip_prefix('n').unwrap_or(line);
        if let Some(idx) = path_str.find(STORAGE_MARKER) {
            let storage_dir = PathBuf::from(&path_str[..idx + STORAGE_SEGMENT.len()]);
            if storage_dir.is_dir() {
                return Some(storage_dir);
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
pub fn detect_db_dir_from_pid(_pid: u32) -> Option<PathBuf> {
    // TODO Linux: parse /proc/<pid>/maps or scan /proc/<pid>/fd
    None
}

/// 从 db_dir 路径里反推当前账号的 wxid（contact.db 里的 username 列）
///
/// db_dir 形如 `.../xwechat_files/<username>_<4位hex>/db_storage`：
/// - WeChat 4.x 给每个账号目录都加了一个 4 位 hex 后缀（每次新登录可能变）
/// - `<username>` 部分对新号是 `wxid_xxxxxxx`，对老号是用户自定义短号
/// - 后缀本身**不是** username 的一部分，剥掉后得到的字符串和 contact 表里的
///   `username` 列完全一致
///
/// 启发式：取路径上层目录名，如果末尾是 `_<4 ASCII hex>` 就剥掉。匹配失败时
/// 原样保留（兜底覆盖一些可能没有后缀的旧布局）。
pub fn extract_wxid_from_db_dir(db_dir: &Path) -> Option<String> {
    let account_dir = db_dir.parent()?;
    let raw = account_dir.file_name()?.to_str()?;
    Some(strip_hex4_suffix(raw).to_string())
}

fn strip_hex4_suffix(s: &str) -> &str {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len >= 5
        && bytes[len - 5] == b'_'
        && bytes[len - 4..].iter().all(|b| b.is_ascii_hexdigit())
    {
        &s[..len - 5]
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_wxid_handles_new_id_with_hex_suffix() {
        let p = PathBuf::from("/Users/x/Library/Containers/com.tencent.xinWeChat2/Data/Documents/xwechat_files/wxid_gkhcxp7mp5y722_04de/db_storage");
        assert_eq!(extract_wxid_from_db_dir(&p).as_deref(), Some("wxid_gkhcxp7mp5y722"));
    }

    #[test]
    fn extract_wxid_handles_legacy_id_with_hex_suffix() {
        let p = PathBuf::from("/foo/xwechat_files/wangbaomi_5857/db_storage");
        assert_eq!(extract_wxid_from_db_dir(&p).as_deref(), Some("wangbaomi"));
    }

    #[test]
    fn extract_wxid_strips_uppercase_hex_suffix() {
        let p = PathBuf::from("/foo/wxid_abc_FFFF/db_storage");
        assert_eq!(extract_wxid_from_db_dir(&p).as_deref(), Some("wxid_abc"));
    }

    #[test]
    fn extract_wxid_keeps_non_hex_4_suffix() {
        // 末尾是 _xxxx 但不是 hex → 不剥
        let p = PathBuf::from("/foo/wxid_zzzz/db_storage");
        assert_eq!(extract_wxid_from_db_dir(&p).as_deref(), Some("wxid_zzzz"));
    }

    #[test]
    fn extract_wxid_keeps_hex_suffix_of_wrong_length() {
        // 5 位 hex 不剥，3 位也不剥
        let p1 = PathBuf::from("/foo/wxid_abc_12345/db_storage");
        assert_eq!(extract_wxid_from_db_dir(&p1).as_deref(), Some("wxid_abc_12345"));
        let p2 = PathBuf::from("/foo/wxid_abc_123/db_storage");
        assert_eq!(extract_wxid_from_db_dir(&p2).as_deref(), Some("wxid_abc_123"));
    }

    #[test]
    fn extract_wxid_returns_none_for_root() {
        // 路径太短，没有上层目录
        assert!(extract_wxid_from_db_dir(Path::new("/")).is_none());
        assert!(extract_wxid_from_db_dir(Path::new("")).is_none());
    }

    #[test]
    fn extract_wxid_returns_none_for_db_storage_at_root() {
        // parent 存在但 file_name 不存在的边界 case
        let p = PathBuf::from("/db_storage");
        // parent 是 "/"，"/" 没有 file_name → None
        assert!(extract_wxid_from_db_dir(&p).is_none());
    }
}
