use crate::cli::transport;
use crate::cli::DaemonCommands;
use crate::config;
use crate::version::{Consistency, ConsistencyStatus, VersionIdentity};
use anyhow::Result;
use std::path::Path;

pub fn cmd_daemon(cmd: DaemonCommands) -> Result<()> {
    match cmd {
        DaemonCommands::Status { json } => cmd_status(json),
        DaemonCommands::Stop => cmd_stop(),
        DaemonCommands::Logs { follow, lines } => cmd_logs(follow, lines),
    }
}

fn cmd_status(json: bool) -> Result<()> {
    if json {
        let pid_metadata = status_pid_metadata(transport::read_pid_metadata());
        let payload = status_payload_from_probe(
            pid_metadata,
            crate::version::current_identity(),
            transport::probe_daemon_identity(),
        );
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let running = transport::is_alive();
        let pid_metadata = if running {
            transport::read_pid_metadata()
        } else {
            Ok(None)
        };
        println!("{}", human_status_line(running, pid_metadata)?);
    }
    Ok(())
}

struct StatusPidMetadata {
    pid: Option<u32>,
    error: Option<String>,
}

fn status_pid_metadata(
    pid_metadata: Result<Option<transport::PidFile>>,
) -> StatusPidMetadata {
    match pid_metadata {
        Ok(metadata) => StatusPidMetadata {
            pid: metadata.map(|metadata| metadata.pid),
            error: None,
        },
        Err(err) => StatusPidMetadata {
            pid: None,
            error: Some(err.to_string()),
        },
    }
}

fn human_status_line(
    running: bool,
    pid_metadata: Result<Option<transport::PidFile>>,
) -> Result<String> {
    if !running {
        return Ok("wx-daemon 未运行".into());
    }
    let pid = status_pid_metadata(pid_metadata)
        .pid
        .map(|pid| pid.to_string())
        .unwrap_or_else(|| "?".into());
    Ok(format!("wx-daemon 运行中 (PID {})", pid))
}

fn status_payload_from_probe(
    pid_metadata: StatusPidMetadata,
    current_cli: VersionIdentity,
    probe: transport::DaemonProbe,
) -> serde_json::Value {
    match probe {
        transport::DaemonProbe::NotRunning => status_payload(
            false,
            pid_metadata.pid,
            pid_metadata.error,
            current_cli,
            None,
            Some(Consistency {
                status: ConsistencyStatus::NotRunning,
                reason: Some("daemon is not running".into()),
            }),
        ),
        transport::DaemonProbe::Legacy => status_payload(
            true,
            pid_metadata.pid,
            pid_metadata.error,
            current_cli,
            None,
            None,
        ),
        transport::DaemonProbe::Identity(daemon) => status_payload(
            true,
            pid_metadata.pid,
            pid_metadata.error,
            current_cli,
            Some(daemon),
            None,
        ),
        transport::DaemonProbe::Unknown { running, reason } => status_payload(
            running,
            pid_metadata.pid,
            pid_metadata.error,
            current_cli,
            None,
            Some(Consistency {
                status: ConsistencyStatus::Unknown,
                reason: Some(reason),
            }),
        ),
    }
}

fn status_payload(
    running: bool,
    pid: Option<u32>,
    pid_error: Option<String>,
    current_cli: VersionIdentity,
    daemon: Option<VersionIdentity>,
    consistency: Option<Consistency>,
) -> serde_json::Value {
    let consistency = consistency.unwrap_or_else(|| {
        if running {
            crate::version::compare_identity(&current_cli, daemon.as_ref())
        } else {
            Consistency {
                status: ConsistencyStatus::NotRunning,
                reason: Some("daemon is not running".into()),
            }
        }
    });

    serde_json::json!({
        "running": running,
        "pid": pid,
        "pid_error": pid_error,
        "socket_path": config::sock_path(),
        "pid_path": config::pid_path(),
        "current_cli": current_cli,
        "daemon": daemon,
        "consistency": consistency,
    })
}

fn cmd_stop() -> Result<()> {
    if !transport::is_alive() {
        println!("daemon 未运行");
        return Ok(());
    }

    transport::stop_daemon()?;
    println!("已停止 wx-daemon");
    Ok(())
}

/// 静默停止正在跑的 daemon，给"换配置前清理"场景用（如 `wx init --force`）。
///
/// 行为和 `cmd_stop` 区别：
/// - daemon 未运行直接返回，不打印"未运行"
/// - kill 失败只 warn 不返回错误（init 主流程不该被这里阻塞）
/// - 输出走 stderr，让 init 的主输出干净
///
/// 必须在 `wx init --force` 写完新配置之后调用：daemon 内存里缓的是老配置/老
/// 密钥，不主动 stop 的话下一条 `wx` 命令仍会用老 daemon，造成 `wx whoami`
/// 显示 daemon vs process 不一致。
pub fn stop_daemon_silently() {
    let pid_path = config::pid_path();
    if !pid_path.exists() {
        return;
    }

    let pid: u32 = match pid_for_silent_stop(&pid_path) {
        Some(p) => p,
        None => return,
    };

    #[cfg(unix)]
    {
        let ret = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if ret == 0 {
            eprintln!("[init] 已停止旧 wx-daemon (PID {})，新配置将在下条 wx 命令时生效", pid);
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if errno != libc::ESRCH {
                eprintln!(
                    "[init] 警告：未能停止 wx-daemon (PID {}, errno {})；\
                     新配置可能不会立即生效，请手动 `wx daemon stop`",
                    pid, errno,
                );
            }
        }
    }

    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output();
    }

    let _ = std::fs::remove_file(config::sock_path());
    let _ = std::fs::remove_file(&pid_path);
}

fn pid_for_silent_stop(pid_path: &Path) -> Option<u32> {
    transport::read_daemon_pid(pid_path).ok().flatten()
}

fn cmd_logs(follow: bool, lines: usize) -> Result<()> {
    let log_path = config::log_path();
    if !log_path.exists() {
        println!("暂无日志");
        return Ok(());
    }

    if follow {
        #[cfg(unix)]
        {
            std::process::Command::new("tail")
                .args([&format!("-{}", lines), "-f", &log_path.to_string_lossy()])
                .status()?;
        }
        #[cfg(windows)]
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(&log_path)?;
            let len = file.seek(SeekFrom::End(0))?;
            let start = len.saturating_sub((lines as u64) * 200);
            file.seek(SeekFrom::Start(start))?;
            let mut content = String::new();
            file.read_to_string(&mut content)?;
            let all_lines: Vec<&str> = content.lines().collect();
            let show = &all_lines[all_lines.len().saturating_sub(lines)..];
            for line in show {
                println!("{}", line);
            }
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let mut buf = String::new();
                file.read_to_string(&mut buf)?;
                if !buf.is_empty() {
                    print!("{}", buf);
                }
            }
        }
    } else {
        let content = std::fs::read_to_string(&log_path)?;
        let all_lines: Vec<&str> = content.lines().collect();
        let show = &all_lines[all_lines.len().saturating_sub(lines)..];
        for line in show {
            println!("{}", line);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wx-cli-daemon-cmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn silent_stop_pid_reader_accepts_v2_pid_file() {
        let dir = temp_test_dir("silent-stop-v2");
        let path = dir.join("daemon.pid");
        std::fs::write(
            &path,
            serde_json::json!({
                "schema_version": 2,
                "pid": 4242,
                "exe": "/tmp/wx",
                "started_at": "2026-05-25T00:00:00Z",
                "identity": crate::version::current_identity()
            })
            .to_string(),
        )
        .unwrap();

        assert_eq!(pid_for_silent_stop(&path), Some(4242));
    }

    #[test]
    fn daemon_status_json_marks_not_running() {
        let current = crate::version::current_identity();
        let value = status_payload(false, None, None, current, None, None);

        assert_eq!(value["running"], serde_json::json!(false));
        assert_eq!(value["pid"], serde_json::Value::Null);
        assert_eq!(value["consistency"]["status"], "not_running");
    }

    #[test]
    fn daemon_status_json_marks_legacy_running_without_identity() {
        let current = crate::version::current_identity();
        let value = status_payload(true, Some(4242), None, current, None, None);

        assert_eq!(value["running"], serde_json::json!(true));
        assert_eq!(value["pid"], serde_json::json!(4242));
        assert_eq!(value["consistency"]["status"], "legacy");
    }

    #[test]
    fn daemon_status_json_marks_stale_version() {
        let current = crate::version::current_identity();
        let mut daemon = current.clone();
        daemon.deepmem_version = "0.0.0".to_string();
        daemon.display_version =
            crate::version::display_version_from_parts(&daemon.upstream_version, "0.0.0");

        let value = status_payload(true, Some(4242), None, current, Some(daemon), None);

        assert_eq!(value["consistency"]["status"], "stale_version");
    }

    #[test]
    fn daemon_status_json_can_report_pid_metadata_error() {
        let current = crate::version::current_identity();
        let value = status_payload(
            true,
            None,
            Some("bad pid file".into()),
            current,
            None,
            None,
        );

        assert_eq!(value["running"], serde_json::json!(true));
        assert_eq!(value["pid"], serde_json::Value::Null);
        assert_eq!(value["pid_error"], "bad pid file");
    }

    #[test]
    fn daemon_status_json_marks_unknown_for_daemon_probe_error() {
        let current = crate::version::current_identity();
        let value = status_payload_from_probe(
            status_pid_metadata(Ok(None)),
            current,
            transport::DaemonProbe::Unknown {
                running: true,
                reason: "malformed daemon identity".into(),
            },
        );

        assert_eq!(value["running"], serde_json::json!(true));
        assert_eq!(value["daemon"], serde_json::Value::Null);
        assert_eq!(value["consistency"]["status"], "unknown");
        assert_eq!(value["consistency"]["reason"], "malformed daemon identity");
    }

    #[test]
    fn daemon_status_json_uses_not_running_for_absent_daemon_probe() {
        let current = crate::version::current_identity();
        let value = status_payload_from_probe(
            status_pid_metadata(Ok(None)),
            current,
            transport::DaemonProbe::NotRunning,
        );

        assert_eq!(value["running"], serde_json::json!(false));
        assert_eq!(value["consistency"]["status"], "not_running");
    }

    #[test]
    fn human_status_stopped_ignores_bad_pid_metadata() {
        let pid_result = Err(anyhow::anyhow!("bad pid file"));

        assert_eq!(human_status_line(false, pid_result).unwrap(), "wx-daemon 未运行");
    }

    #[test]
    fn human_status_running_uses_unknown_pid_on_bad_pid_metadata() {
        let pid_result = Err(anyhow::anyhow!("bad pid file"));

        assert_eq!(
            human_status_line(true, pid_result).unwrap(),
            "wx-daemon 运行中 (PID ?)"
        );
    }
}
