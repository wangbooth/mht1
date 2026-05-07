use anyhow::Result;
use serde_json::{json, Value};

use crate::config;
use crate::ipc::Request;
use crate::scanner;

use super::output::{print_value, resolve};
use super::transport;

/// `wx whoami` — 显示并对比两个独立的"当前账号"概念：
///
/// 1. **daemon** 当前服务的账号：来自 `~/.wx-cli/config.json` 的 `db_dir`
///    路径解析。切号后必须 `sudo wx init --force` 才会更新。
/// 2. **process** 当前 WeChat 进程登录的账号：通过 `pgrep -x WeChat` + lsof
///    实时反推。反映系统真实状态。
///
/// 两者不一致时退出码为 2，方便脚本检测。
pub fn cmd_whoami(json: bool) -> Result<()> {
    let resp = transport::send(Request::Whoami)?;
    let daemon = resp.data;
    let daemon_wxid = daemon.get("wxid").and_then(|v| v.as_str()).map(String::from);

    let process = current_process_account();

    let status = match (&daemon_wxid, &process) {
        (Some(d), ProcessAccount::Found { wxid, .. }) if d == wxid => "matched",
        (Some(_), ProcessAccount::Found { .. }) => "mismatched",
        (_, ProcessAccount::NotRunning) => "process_not_running",
        (_, ProcessAccount::DetectionUnsupported) => "unsupported_platform",
        (_, ProcessAccount::DetectionFailed) => "detection_failed",
        (None, _) => "daemon_unknown",
    };

    let process_value = match &process {
        ProcessAccount::Found { wxid, pid, db_dir } => json!({
            "wxid": wxid,
            "pid": pid,
            "db_dir": db_dir,
        }),
        ProcessAccount::NotRunning => Value::Null,
        ProcessAccount::DetectionUnsupported => json!({
            "error": "PID-based detection not supported on this platform",
        }),
        ProcessAccount::DetectionFailed => json!({
            "error": "WeChat is running but db_storage path could not be located",
        }),
    };

    let out = json!({
        "daemon": daemon,
        "process": process_value,
        "status": status,
    });

    print_value(&out, &resolve(json))?;

    if status == "mismatched" {
        eprintln!(
            "\n⚠ daemon 服务的账号和当前 WeChat 进程登录的账号不一致。\n  \
             修复：sudo wx init --force（详见 docs/account-switching.md）"
        );
        std::process::exit(2);
    }
    Ok(())
}

/// WeChat 进程当前登录账号的检测结果
#[allow(dead_code)] // DetectionUnsupported 仅在非 macOS 平台构造
enum ProcessAccount {
    /// 成功定位到当前进程的 db_storage 路径并解析出 wxid
    Found { wxid: String, pid: u32, db_dir: String },
    /// pgrep 找不到 WeChat 进程
    NotRunning,
    /// 当前平台不支持 PID 反查（仅 macOS 已实现）
    DetectionUnsupported,
    /// WeChat 进程在跑但 lsof 输出里找不到 db_storage 路径，或路径解析失败
    DetectionFailed,
}

fn current_process_account() -> ProcessAccount {
    // 当前平台没实现 PID 反查（Linux/Windows 还是 TODO）
    #[cfg(not(target_os = "macos"))]
    {
        return ProcessAccount::DetectionUnsupported;
    }

    #[cfg(target_os = "macos")]
    {
        let pid = match scanner::find_wechat_pid() {
            Some(p) => p,
            None => return ProcessAccount::NotRunning,
        };
        let db_dir = match config::detect_db_dir_from_pid(pid) {
            Some(d) => d,
            None => return ProcessAccount::DetectionFailed,
        };
        let wxid = match config::extract_wxid_from_db_dir(&db_dir) {
            Some(w) => w,
            None => return ProcessAccount::DetectionFailed,
        };
        ProcessAccount::Found {
            wxid,
            pid,
            db_dir: db_dir.to_string_lossy().to_string(),
        }
    }
}
