use crate::cli::transport;
use crate::cli::DaemonCommands;
use crate::config;
use anyhow::Result;
use std::path::Path;

pub fn cmd_daemon(cmd: DaemonCommands) -> Result<()> {
    match cmd {
        DaemonCommands::Status => cmd_status(),
        DaemonCommands::Stop => cmd_stop(),
        DaemonCommands::Logs { follow, lines } => cmd_logs(follow, lines),
    }
}

fn cmd_status() -> Result<()> {
    if transport::is_alive() {
        let pid_path = config::pid_path();
        let pid = std::fs::read_to_string(&pid_path)
            .map(|s| {
                serde_json::from_str::<serde_json::Value>(&s)
                    .ok()
                    .and_then(|v| v.get("pid").and_then(|p| p.as_u64()))
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| s.trim().to_string())
            })
            .unwrap_or_else(|_| "?".into());
        println!("wx-daemon 运行中 (PID {})", pid);
    } else {
        println!("wx-daemon 未运行");
    }
    Ok(())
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
}
