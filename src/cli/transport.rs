use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config;
use crate::ipc::{Request, Response};

const STARTUP_TIMEOUT_SECS: u64 = 15;
#[cfg(unix)]
const STOP_TIMEOUT_MS: u64 = 2_000;
#[cfg(windows)]
const WINDOWS_PING_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PidFile {
    #[serde(default = "default_pid_schema_version")]
    pub(crate) schema_version: u32,
    pub(crate) pid: u32,
    #[serde(default)]
    pub(crate) exe: Option<PathBuf>,
    #[serde(default)]
    pub(crate) started_at: Option<String>,
    #[serde(default)]
    pub(crate) identity: Option<crate::version::VersionIdentity>,
}

#[derive(Debug, Clone)]
pub(crate) enum DaemonProbe {
    NotRunning,
    Legacy,
    Identity(crate::version::VersionIdentity),
    Unknown { running: bool, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopDaemonOutcome {
    Stopped,
    NotRunning,
}

fn default_pid_schema_version() -> u32 {
    1
}

/// 检查 daemon 是否存活
pub fn is_alive() -> bool {
    #[cfg(unix)]
    {
        ping_unix().unwrap_or(false)
    }
    #[cfg(windows)]
    {
        ping_windows().unwrap_or(false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// 确保 daemon 运行且版本身份与当前 CLI 一致，必要时自动启动或重启。
pub fn ensure_daemon_current() -> Result<()> {
    let _lock = crate::cli::daemon_lock::EnsureLock::acquire()?;

    if !is_alive() {
        if let Some(pid_file) = read_pid_file(&config::pid_path())? {
            if pid_belongs_to_daemon(&pid_file)? {
                wait_for_daemon_ready()?;
            } else {
                cleanup_ipc_files();
            }
        }
    }

    if !is_alive() {
        eprintln!("启动 wx-daemon...");
        start_daemon()?;
        verify_current_daemon()?;
        return Ok(());
    }

    let current = crate::version::current_identity();
    let probe = probe_daemon_identity();
    let consistency = consistency_from_probe(&current, &probe);
    if restart_required(&consistency) {
        eprintln!(
            "wx-daemon 版本已过期，正在重启: {}",
            consistency
                .reason
                .as_deref()
                .unwrap_or("daemon version identity mismatch")
        );
        stop_daemon()?;
        start_daemon()?;
        verify_current_daemon()?;
        return Ok(());
    }
    verify_business_ipc_consistency(&consistency)?;

    Ok(())
}

#[allow(dead_code)]
fn ensure_daemon() -> Result<()> {
    ensure_daemon_current()
}

fn restart_required(consistency: &crate::version::Consistency) -> bool {
    matches!(
        consistency.status,
        crate::version::ConsistencyStatus::Legacy
            | crate::version::ConsistencyStatus::StaleVersion
            | crate::version::ConsistencyStatus::StaleBinary
    )
}

fn verify_business_ipc_consistency(consistency: &crate::version::Consistency) -> Result<()> {
    if consistency.status == crate::version::ConsistencyStatus::Ok {
        return Ok(());
    }

    bail!(
        "wx-daemon identity is not verified for business IPC: {:?} ({})",
        consistency.status,
        consistency
            .reason
            .as_deref()
            .unwrap_or("no reason reported")
    )
}

fn verify_current_daemon() -> Result<()> {
    let current = crate::version::current_identity();
    verify_current_daemon_probe(&current, probe_daemon_identity())
}

fn verify_current_daemon_probe(
    current: &crate::version::VersionIdentity,
    probe: DaemonProbe,
) -> Result<()> {
    match &probe {
        DaemonProbe::Legacy => {
            bail!("wx-daemon started/restarted but still exposes legacy ping response")
        }
        DaemonProbe::NotRunning => bail!("wx-daemon started/restarted but is not running"),
        DaemonProbe::Unknown { reason, .. } => {
            bail!("wx-daemon started/restarted but identity could not be verified: {reason}")
        }
        DaemonProbe::Identity(_) => {}
    }

    let consistency = consistency_from_probe(current, &probe);
    if consistency.status != crate::version::ConsistencyStatus::Ok {
        bail!(
            "wx-daemon started/restarted but is still inconsistent: {:?} ({})",
            consistency.status,
            consistency.reason.unwrap_or_default()
        );
    }
    Ok(())
}

fn consistency_from_probe(
    current: &crate::version::VersionIdentity,
    probe: &DaemonProbe,
) -> crate::version::Consistency {
    match probe {
        DaemonProbe::NotRunning => crate::version::Consistency {
            status: crate::version::ConsistencyStatus::NotRunning,
            reason: Some("daemon is not running".into()),
        },
        DaemonProbe::Legacy => crate::version::compare_identity(current, None),
        DaemonProbe::Identity(daemon) => crate::version::compare_identity(current, Some(daemon)),
        DaemonProbe::Unknown { reason, .. } => crate::version::Consistency {
            status: crate::version::ConsistencyStatus::Unknown,
            reason: Some(reason.clone()),
        },
    }
}

/// 停止 daemon（如果正在运行）
pub fn stop_daemon() -> Result<()> {
    stop_daemon_with_outcome().map(|_| ())
}

pub(crate) fn stop_daemon_with_outcome() -> Result<StopDaemonOutcome> {
    let pid_path = config::pid_path();
    let pid_file = read_pid_file(&pid_path)?;
    let daemon_alive = is_alive();

    stop_daemon_from_state(
        &pid_path,
        pid_file,
        daemon_alive,
        pid_belongs_to_daemon,
        terminate_pid,
        cleanup_ipc_files,
    )
}

fn stop_daemon_from_state<BelongsToDaemon, TerminatePid, CleanupIpc>(
    pid_path: &Path,
    pid_file: Option<PidFile>,
    daemon_alive: bool,
    belongs_to_daemon: BelongsToDaemon,
    terminate_pid: TerminatePid,
    mut cleanup_ipc: CleanupIpc,
) -> Result<StopDaemonOutcome>
where
    BelongsToDaemon: FnOnce(&PidFile) -> Result<bool>,
    TerminatePid: FnOnce(u32) -> Result<()>,
    CleanupIpc: FnMut(),
{
    let mut stopped = false;

    match pid_file {
        Some(pid_file) => {
            let belongs = belongs_to_daemon(&pid_file)?;
            if !belongs {
                if daemon_alive {
                    bail!(
                        "daemon 正在运行，但 {} 指向的 PID {} 无法确认属于当前 wx-daemon",
                        pid_path.display(),
                        pid_file.pid
                    );
                }
                cleanup_ipc();
                return Ok(StopDaemonOutcome::NotRunning);
            }
            terminate_pid(pid_file.pid)?;
            stopped = true;
        }
        None if daemon_alive => {
            bail!(
                "daemon 正在运行，但 {} 缺失或损坏，无法安全停止",
                pid_path.display()
            );
        }
        None => {}
    }

    cleanup_ipc();
    Ok(if stopped {
        StopDaemonOutcome::Stopped
    } else {
        StopDaemonOutcome::NotRunning
    })
}

/// 启动 daemon 前检查 `~/.wx-cli/` 可写，给出比"超时"更明确的错误。
///
/// 典型坑：旧版本 `sudo wx init` 把目录留成 root 属主，非 root 的 daemon
/// 连 socket/log 都建不了，会静默失败 15s 超时。
fn preflight_cli_dir_writable() -> Result<()> {
    let cli_dir = config::cli_dir();
    std::fs::create_dir_all(&cli_dir)
        .with_context(|| format!("创建 {} 失败", cli_dir.display()))?;

    let probe = cli_dir.join(".daemon_probe");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let dir = cli_dir.display();
            if cfg!(unix) {
                bail!(
                    "无法写入 {dir}（权限不足）\n\n\
                     这通常是老版本的 `sudo wx init` 把目录属主留成了 root。\n\
                     修复：\n\n    \
                     sudo chown -R $(whoami) {dir}\n\n\
                     （新版已修复此问题，下次 init 不会再发生）",
                )
            } else {
                bail!("无法写入 {dir}: {e}")
            }
        }
        Err(e) => bail!("无法写入 {}: {}", cli_dir.display(), e),
    }
}

/// 启动 daemon 进程（自身二进制，设置 WX_DAEMON_MODE=1 和内部 argv marker）
fn start_daemon() -> Result<()> {
    let exe = std::env::current_exe().context("无法获取当前可执行文件路径")?;
    let child_pid: u32;

    // 预检：当前用户是否能写 ~/.wx-cli/。如果不能，给出可操作的错误信息，
    // 而不是 spawn 一个注定失败的 daemon 然后超时 15s。
    preflight_cli_dir_writable()?;

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // 日志文件：~/.wx-cli/daemon.log
        let log_path = config::log_path();
        // 确保父目录存在
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (stdout_stdio, stderr_stdio) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .and_then(|f| f.try_clone().map(|g| (f, g)))
            .map(|(f, g)| (std::process::Stdio::from(f), std::process::Stdio::from(g)))
            .unwrap_or_else(|_| (std::process::Stdio::null(), std::process::Stdio::null()));
        let mut cmd = std::process::Command::new(&exe);
        cmd.env("WX_DAEMON_MODE", "1")
            .arg(crate::daemon_mode::ARG_MARKER)
            .stdin(std::process::Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio);
        // SAFETY: setsid() 在 fork 后的子进程中调用，使 daemon 脱离控制终端
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let child = cmd.spawn().context("无法启动 daemon 进程")?;
        child_pid = child.id();
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let log_path = config::log_path();
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (stdout_stdio, stderr_stdio) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .and_then(|f| f.try_clone().map(|g| (f, g)))
            .map(|(f, g)| (std::process::Stdio::from(f), std::process::Stdio::from(g)))
            .unwrap_or_else(|_| (std::process::Stdio::null(), std::process::Stdio::null()));
        let child = std::process::Command::new(&exe)
            .env("WX_DAEMON_MODE", "1")
            .arg(crate::daemon_mode::ARG_MARKER)
            .stdin(std::process::Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .creation_flags(0x00000008) // DETACHED_PROCESS
            .spawn()
            .context("无法启动 daemon 进程")?;
        child_pid = child.id();
    }

    // 先写 pidfile：daemon 预热可能超过 STARTUP_TIMEOUT_SECS。没有 pidfile 时，
    // 并发客户端会误以为 daemon 不存在并继续 spawn，导致多个进程争用同一个
    // socket/cache。后续 ensure_daemon() 会看到这个 pidfile 并等待该进程就绪。
    write_pid_file(child_pid, &exe)?;
    wait_for_daemon_ready()?;
    Ok(())
}

fn wait_for_daemon_ready() -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(STARTUP_TIMEOUT_SECS);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(300));
        if is_alive() {
            return Ok(());
        }
    }
    bail!(
        "wx-daemon 启动超时（>{}s）\n请查看日志: {}",
        STARTUP_TIMEOUT_SECS,
        config::log_path().display()
    )
}

fn write_pid_file(pid: u32, exe: &Path) -> Result<()> {
    if let Some(parent) = config::pid_path().parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建 {} 失败", parent.display()))?;
    }
    let pid_file = new_pid_file(pid, exe);
    let content = serde_json::to_string(&pid_file)?;
    std::fs::write(config::pid_path(), content)
        .with_context(|| format!("写入 {} 失败", config::pid_path().display()))?;
    Ok(())
}

fn new_pid_file(pid: u32, exe: &Path) -> PidFile {
    PidFile {
        schema_version: 2,
        pid,
        exe: Some(exe.to_path_buf()),
        started_at: Some(chrono::Utc::now().to_rfc3339()),
        identity: Some(crate::version::current_identity()),
    }
}

fn read_pid_file(path: &Path) -> Result<Option<PidFile>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("读取 {} 失败", path.display())),
    };
    if let Ok(pid_file) = serde_json::from_str::<PidFile>(&content) {
        return Ok(Some(pid_file));
    }
    if let Ok(pid) = content.trim().parse::<u32>() {
        return Ok(Some(PidFile {
            schema_version: default_pid_schema_version(),
            pid,
            exe: std::env::current_exe().ok(),
            started_at: None,
            identity: None,
        }));
    }
    bail!("{} 不是合法的 PID 文件", path.display())
}

pub(crate) fn read_pid_metadata() -> Result<Option<PidFile>> {
    read_pid_file(&config::pid_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wx-cli-transport-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_plain_numeric_pid_file_as_legacy() {
        let dir = temp_test_dir("plain-pid");
        let path = dir.join("daemon.pid");
        std::fs::write(&path, "12345").unwrap();
        let pid_file = read_pid_file(&path).unwrap().unwrap();
        assert_eq!(pid_file.pid, 12345);
        assert!(pid_file.identity.is_none());
    }

    #[test]
    fn parses_v2_pid_file_with_identity() {
        let dir = temp_test_dir("v2-pid");
        let path = dir.join("daemon.pid");
        let identity = crate::version::current_identity();
        std::fs::write(
            &path,
            serde_json::json!({
                "schema_version": 2,
                "pid": 12345,
                "exe": "/tmp/wx",
                "started_at": "2026-05-25T00:00:00Z",
                "identity": identity
            })
            .to_string(),
        )
        .unwrap();
        let pid_file = read_pid_file(&path).unwrap().unwrap();
        assert_eq!(pid_file.schema_version, 2);
        assert!(pid_file.identity.is_some());
    }

    #[test]
    fn new_pid_file_round_trips_v2_identity_shape() {
        let dir = temp_test_dir("write-shape");
        let path = dir.join("daemon.pid");
        let pid_file = new_pid_file(12345, Path::new("/tmp/wx"));
        std::fs::write(&path, serde_json::to_string(&pid_file).unwrap()).unwrap();

        let parsed = read_pid_file(&path).unwrap().unwrap();
        assert_eq!(parsed.schema_version, 2);
        assert_eq!(parsed.pid, 12345);
        assert_eq!(parsed.exe.as_deref(), Some(Path::new("/tmp/wx")));
        assert!(parsed.started_at.is_some());
        assert!(parsed.identity.is_some());
    }

    #[test]
    fn ping_identity_parser_extracts_new_daemon_identity() {
        let identity = crate::version::current_identity();
        let response = Response::ok(serde_json::json!({
            "pong": true,
            "daemon": identity,
        }));

        assert!(ping_identity_from_response(response).unwrap().is_some());
    }

    #[test]
    fn ping_identity_parser_treats_missing_daemon_as_legacy() {
        let response = Response::ok(serde_json::json!({
            "pong": true,
        }));

        assert!(ping_identity_from_response(response).unwrap().is_none());
    }

    #[test]
    fn ping_identity_parser_treats_null_daemon_as_legacy() {
        let response = Response::ok(serde_json::json!({
            "pong": true,
            "daemon": null,
        }));

        assert!(ping_identity_from_response(response).unwrap().is_none());
    }

    #[test]
    fn ping_identity_parser_rejects_malformed_daemon_identity() {
        let response = Response::ok(serde_json::json!({
            "pong": true,
            "daemon": {"display_version": 42},
        }));

        assert!(ping_identity_from_response(response).is_err());
    }

    #[test]
    fn daemon_probe_response_marks_missing_identity_as_legacy() {
        let response = Response::ok(serde_json::json!({
            "pong": true,
        }));

        assert!(matches!(
            probe_identity_from_response(response),
            DaemonProbe::Legacy
        ));
    }

    #[test]
    fn daemon_probe_response_marks_malformed_identity_as_unknown() {
        let response = Response::ok(serde_json::json!({
            "pong": true,
            "daemon": {"display_version": 42},
        }));

        match probe_identity_from_response(response) {
            DaemonProbe::Unknown { running, reason } => {
                assert!(running);
                assert!(reason.contains("解析 daemon 版本身份失败"));
            }
            other => panic!("expected unknown probe, got {other:?}"),
        }
    }

    #[test]
    fn daemon_probe_response_marks_invalid_protocol_as_unknown() {
        let response = Response::ok(serde_json::json!({
            "pong": false,
        }));

        match probe_identity_from_response(response) {
            DaemonProbe::Unknown { running, reason } => {
                assert!(running);
                assert!(reason.contains("pong=true"));
            }
            other => panic!("expected unknown probe, got {other:?}"),
        }
    }

    #[test]
    fn restart_required_for_stale_daemon_states() {
        for status in [
            crate::version::ConsistencyStatus::Legacy,
            crate::version::ConsistencyStatus::StaleVersion,
            crate::version::ConsistencyStatus::StaleBinary,
        ] {
            assert!(restart_required(&crate::version::Consistency {
                status,
                reason: None,
            }));
        }
    }

    #[test]
    fn restart_not_required_for_current_absent_or_unknown_daemon_states() {
        for status in [
            crate::version::ConsistencyStatus::Ok,
            crate::version::ConsistencyStatus::NotRunning,
            crate::version::ConsistencyStatus::Unknown,
        ] {
            assert!(!restart_required(&crate::version::Consistency {
                status,
                reason: None,
            }));
        }
    }

    #[test]
    fn ipc_transport_io_errors_are_retryable() {
        for kind in [
            std::io::ErrorKind::ConnectionRefused,
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::BrokenPipe,
            std::io::ErrorKind::UnexpectedEof,
            std::io::ErrorKind::NotFound,
        ] {
            let err: anyhow::Error = std::io::Error::new(kind, "ipc transport failed").into();
            assert!(
                is_retryable_transport_error(&err),
                "expected {kind:?} to be retryable"
            );
        }
    }

    #[test]
    fn response_json_parse_errors_are_retryable() {
        let err = serde_json::from_str::<Response>("").context("解析 daemon 响应失败");
        let err = err.unwrap_err();

        assert!(is_retryable_transport_error(&err));
    }

    #[test]
    fn non_transport_errors_are_not_retryable() {
        let err = anyhow::anyhow!("normal application error");

        assert!(!is_retryable_transport_error(&err));
    }

    #[test]
    fn daemon_business_response_errors_are_not_retryable() {
        let err = ensure_successful_response(Response::err("invalid query")).unwrap_err();

        assert!(!is_retryable_transport_error(&err));
    }

    #[test]
    fn retryable_transport_failure_reensures_before_single_retry() {
        let events = std::cell::RefCell::new(Vec::new());
        let raw_attempts = std::cell::Cell::new(0);

        let resp = send_with_one_retry(
            Request::Ping,
            || {
                events.borrow_mut().push("ensure");
                Ok(())
            },
            |req| {
                assert!(matches!(req, Request::Ping));
                events.borrow_mut().push("raw");
                let attempt = raw_attempts.get();
                raw_attempts.set(attempt + 1);
                if attempt == 0 {
                    Err(
                        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "first reset")
                            .into(),
                    )
                } else {
                    Ok(Response::ok(serde_json::json!({})))
                }
            },
        )
        .unwrap();

        assert!(resp.ok);
        assert_eq!(raw_attempts.get(), 2);
        assert_eq!(events.into_inner(), vec!["ensure", "raw", "ensure", "raw"]);
    }

    #[test]
    fn retryable_transport_failure_preserves_first_error_when_reensure_fails() {
        let ensure_attempts = std::cell::Cell::new(0);
        let raw_attempts = std::cell::Cell::new(0);

        let err = send_with_one_retry(
            Request::Ping,
            || {
                let attempt = ensure_attempts.get();
                ensure_attempts.set(attempt + 1);
                if attempt == 0 {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("ensure failed"))
                }
            },
            |_| {
                raw_attempts.set(raw_attempts.get() + 1);
                Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "first broken").into())
            },
        )
        .unwrap_err();

        let msg = format!("{err:#}");
        assert!(msg.contains("could not ensure daemon after transport failure"));
        assert!(msg.contains("ensure failed"));
        assert!(msg.contains("first broken"));
        assert_eq!(ensure_attempts.get(), 2);
        assert_eq!(raw_attempts.get(), 1);
    }

    #[test]
    fn retry_failure_context_does_not_claim_restart() {
        let raw_attempts = std::cell::Cell::new(0);

        let err = send_with_one_retry(
            Request::Ping,
            || Ok(()),
            |_| {
                let attempt = raw_attempts.get();
                raw_attempts.set(attempt + 1);
                let message = if attempt == 0 {
                    "first reset"
                } else {
                    "second reset"
                };
                Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, message).into())
            },
        )
        .unwrap_err();

        let msg = format!("{err:#}");
        assert!(msg.contains("retry after wx-daemon transport failure failed"));
        assert!(!msg.contains("restart"));
        assert!(msg.contains("first reset"));
        assert!(msg.contains("second reset"));
        assert_eq!(raw_attempts.get(), 2);
    }

    #[test]
    fn unknown_probe_blocks_business_ipc_without_restart() {
        let consistency = crate::version::Consistency {
            status: crate::version::ConsistencyStatus::Unknown,
            reason: Some("malformed daemon identity".into()),
        };

        assert!(!restart_required(&consistency));
        let err = verify_business_ipc_consistency(&consistency).unwrap_err();

        assert!(err.to_string().contains("malformed daemon identity"));
    }

    #[test]
    fn not_running_probe_blocks_business_ipc_without_restart() {
        let consistency = crate::version::Consistency {
            status: crate::version::ConsistencyStatus::NotRunning,
            reason: Some("daemon disappeared during probe".into()),
        };

        assert!(!restart_required(&consistency));
        let err = verify_business_ipc_consistency(&consistency).unwrap_err();

        assert!(err.to_string().contains("daemon disappeared during probe"));
    }

    #[test]
    fn verify_current_daemon_probe_accepts_matching_identity() {
        let current = crate::version::current_identity();

        assert!(
            verify_current_daemon_probe(&current, DaemonProbe::Identity(current.clone())).is_ok()
        );
    }

    #[test]
    fn verify_current_daemon_probe_rejects_legacy_ping_response() {
        let current = crate::version::current_identity();
        let err = verify_current_daemon_probe(&current, DaemonProbe::Legacy).unwrap_err();

        assert!(err
            .to_string()
            .contains("still exposes legacy ping response"));
    }

    #[test]
    fn verify_current_daemon_probe_rejects_stale_identity() {
        let current = crate::version::current_identity();
        let mut daemon = current.clone();
        daemon.deepmem_version = "stale".into();
        daemon.display_version =
            crate::version::display_version_from_parts(&daemon.upstream_version, "stale");

        let err = verify_current_daemon_probe(&current, DaemonProbe::Identity(daemon)).unwrap_err();

        assert!(err.to_string().contains("still inconsistent"));
    }

    #[test]
    fn verify_current_daemon_probe_rejects_unknown_probe() {
        let current = crate::version::current_identity();
        let err = verify_current_daemon_probe(
            &current,
            DaemonProbe::Unknown {
                running: true,
                reason: "malformed daemon identity".into(),
            },
        )
        .unwrap_err();

        assert!(err.to_string().contains("malformed daemon identity"));
    }

    #[test]
    fn stop_daemon_from_state_never_terminates_unproven_stale_pid() {
        let pid_file = PidFile {
            schema_version: 2,
            pid: 4242,
            exe: Some(PathBuf::from("/tmp/wx")),
            started_at: None,
            identity: None,
        };
        let terminated = std::cell::Cell::new(false);
        let cleaned = std::cell::Cell::new(false);

        let outcome = stop_daemon_from_state(
            Path::new("/tmp/daemon.pid"),
            Some(pid_file),
            false,
            |_| Ok(false),
            |_| {
                terminated.set(true);
                Ok(())
            },
            || cleaned.set(true),
        )
        .unwrap();

        assert_eq!(outcome, StopDaemonOutcome::NotRunning);
        assert!(!terminated.get());
        assert!(cleaned.get());
    }

    #[test]
    fn stop_daemon_from_state_errors_on_unproven_live_daemon_pid() {
        let pid_file = PidFile {
            schema_version: 2,
            pid: 4242,
            exe: Some(PathBuf::from("/tmp/wx")),
            started_at: None,
            identity: None,
        };
        let terminated = std::cell::Cell::new(false);
        let cleaned = std::cell::Cell::new(false);

        let err = stop_daemon_from_state(
            Path::new("/tmp/daemon.pid"),
            Some(pid_file),
            true,
            |_| Ok(false),
            |_| {
                terminated.set(true);
                Ok(())
            },
            || cleaned.set(true),
        )
        .unwrap_err();

        assert!(err.to_string().contains("无法确认属于当前 wx-daemon"));
        assert!(!terminated.get());
        assert!(!cleaned.get());
    }

    #[test]
    fn run_with_timeout_returns_error_instead_of_hanging() {
        let started = std::time::Instant::now();
        let err = run_with_timeout(
            Duration::from_millis(10),
            "test operation",
            || -> Result<()> {
                std::thread::sleep(Duration::from_millis(200));
                Ok(())
            },
        )
        .unwrap_err();

        assert!(started.elapsed() < Duration::from_millis(150));
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn run_with_timeout_returns_inner_result() {
        let value = run_with_timeout(Duration::from_secs(1), "fast operation", || Ok(42)).unwrap();

        assert_eq!(value, 42);
    }

    #[test]
    fn current_process_pid_is_not_daemon_pid() {
        assert!(pid_is_current_process(std::process::id()));
    }

    #[test]
    fn pid_belongs_to_daemon_rejects_current_process_pid() {
        let pid_file = PidFile {
            schema_version: 2,
            pid: std::process::id(),
            exe: std::env::current_exe().ok(),
            started_at: None,
            identity: None,
        };

        assert!(!pid_belongs_to_daemon(&pid_file).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn unix_daemon_command_matcher_accepts_exact_executable_only() {
        assert!(unix_command_matches_daemon(
            "/opt/deepmem/bin/wx\n",
            Path::new("/opt/deepmem/bin/wx")
        ));
        assert!(unix_command_matches_daemon(
            "wx\n",
            Path::new("/opt/deepmem/bin/wx")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_daemon_command_matcher_accepts_internal_marker() {
        assert!(unix_command_matches_daemon(
            &format!("/opt/deepmem/bin/wx {}\n", crate::daemon_mode::ARG_MARKER),
            Path::new("/opt/deepmem/bin/wx")
        ));
        assert!(unix_command_matches_daemon(
            &format!("wx {}\n", crate::daemon_mode::ARG_MARKER),
            Path::new("/opt/deepmem/bin/wx")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_daemon_command_matcher_accepts_internal_marker_path_with_spaces() {
        assert!(unix_command_matches_daemon(
            &format!(
                "/Applications/Deep Mem/bin/wx {}\n",
                crate::daemon_mode::ARG_MARKER
            ),
            Path::new("/Applications/Deep Mem/bin/wx")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unix_daemon_command_matcher_rejects_foreground_cli_invocations() {
        assert!(!unix_command_matches_daemon(
            "/opt/deepmem/bin/wx sessions --json\n",
            Path::new("/opt/deepmem/bin/wx")
        ));
        assert!(!unix_command_matches_daemon(
            "wx daemon status\n",
            Path::new("/opt/deepmem/bin/wx")
        ));
        assert!(!unix_command_matches_daemon(
            &format!(
                "/Applications/Deep Mem/bin/wx sessions {}\n",
                crate::daemon_mode::ARG_MARKER
            ),
            Path::new("/Applications/Deep Mem/bin/wx")
        ));
    }

    #[test]
    fn windows_daemon_command_matcher_requires_internal_marker() {
        assert!(windows_command_matches_daemon(
            Path::new(r"C:\DeepMem\wx.exe"),
            Some(&format!(
                r#""C:\DeepMem\wx.exe" {}"#,
                crate::daemon_mode::ARG_MARKER
            )),
            Path::new(r"c:\deepmem\WX.EXE")
        ));
        assert!(!windows_command_matches_daemon(
            Path::new(r"C:\DeepMem\wx.exe"),
            Some(r#""C:\DeepMem\wx.exe" sessions --json"#),
            Path::new(r"C:\DeepMem\wx.exe")
        ));
        assert!(!windows_command_matches_daemon(
            Path::new(r"C:\DeepMem\wx.exe"),
            None,
            Path::new(r"C:\DeepMem\wx.exe")
        ));
    }

    #[test]
    fn windows_daemon_command_matcher_accepts_no_arg_legacy_daemon_invocations() {
        assert!(windows_command_matches_daemon(
            Path::new(r"C:\DeepMem\wx.exe"),
            Some(r#""C:\DeepMem\wx.exe""#),
            Path::new(r"c:\deepmem\WX.EXE")
        ));
        assert!(windows_command_matches_daemon(
            Path::new(r"C:\DeepMem\wx.exe"),
            Some(r"C:\DeepMem\wx.exe"),
            Path::new(r"C:\DeepMem\wx.exe")
        ));
        assert!(windows_command_matches_daemon(
            Path::new(r"C:\Program Files\DeepMem\wx.exe"),
            Some(r#""C:\Program Files\DeepMem\wx.exe""#),
            Path::new(r"C:\Program Files\DeepMem\wx.exe")
        ));
    }

    #[test]
    fn windows_daemon_command_matcher_rejects_wrong_binary_even_with_marker() {
        assert!(!windows_command_matches_daemon(
            Path::new(r"C:\Other\wx.exe"),
            Some(&format!(
                r#""C:\Other\wx.exe" {}"#,
                crate::daemon_mode::ARG_MARKER
            )),
            Path::new(r"C:\DeepMem\wx.exe")
        ));
    }
}

fn cleanup_ipc_files() {
    let _ = std::fs::remove_file(config::sock_path());
    let _ = std::fs::remove_file(config::pid_path());
}

#[cfg(unix)]
fn ping_unix() -> Result<bool> {
    let resp = ping_unix_response()?;
    Ok(resp.ok && resp.data.get("pong").and_then(|p| p.as_bool()) == Some(true))
}

#[cfg(unix)]
fn ping_unix_response() -> Result<Response> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    if !sock_path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("daemon socket 不存在: {}", sock_path.display()),
        )
        .into());
    }
    let mut stream = UnixStream::connect(&sock_path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();

    let req = serde_json::to_string(&Request::Ping)? + "\n";
    stream.write_all(req.as_bytes())?;

    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader.read_line(&mut line)?;

    let resp: Response = serde_json::from_str(&line)?;
    Ok(resp)
}

#[cfg(windows)]
fn ping_windows() -> Result<bool> {
    let resp = ping_windows_response()?;
    Ok(resp.ok && resp.data.get("pong").and_then(|p| p.as_bool()) == Some(true))
}

#[cfg(windows)]
fn ping_windows_response() -> Result<Response> {
    run_with_timeout(WINDOWS_PING_TIMEOUT, "wx-daemon Windows ping", || {
        ping_windows_response_blocking()
    })
}

#[cfg(windows)]
fn ping_windows_response_blocking() -> Result<Response> {
    use interprocess::local_socket::{prelude::*, GenericNamespaced, Stream};

    let name = "wx-cli-daemon".to_ns_name::<GenericNamespaced>()?;
    let stream = Stream::connect(name)?;
    let mut reader = BufReader::new(stream);

    let req = serde_json::to_string(&Request::Ping)? + "\n";
    reader.get_mut().write_all(req.as_bytes())?;

    let mut line = String::new();
    reader.read_line(&mut line)?;

    let resp: Response = serde_json::from_str(&line)?;
    Ok(resp)
}

#[cfg(any(windows, test))]
fn run_with_timeout<T, F>(timeout: Duration, label: &'static str, f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });

    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            bail!("{label} timed out after {timeout:?}")
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            bail!("{label} worker exited without a result")
        }
    }
}

#[allow(dead_code)]
pub(crate) fn ping_daemon_identity() -> Result<Option<crate::version::VersionIdentity>> {
    #[cfg(unix)]
    {
        return ping_identity_from_response(ping_unix_response()?);
    }
    #[cfg(windows)]
    {
        return ping_identity_from_response(ping_windows_response()?);
    }
    #[cfg(not(any(unix, windows)))]
    {
        bail!("不支持当前平台")
    }
}

pub(crate) fn probe_daemon_identity() -> DaemonProbe {
    #[cfg(unix)]
    {
        return probe_daemon_identity_unix();
    }
    #[cfg(windows)]
    {
        return probe_daemon_identity_windows();
    }
    #[cfg(not(any(unix, windows)))]
    {
        DaemonProbe::Unknown {
            running: false,
            reason: "不支持当前平台".into(),
        }
    }
}

#[cfg(unix)]
fn probe_daemon_identity_unix() -> DaemonProbe {
    let sock_path = config::sock_path();
    if !sock_path.exists() {
        return DaemonProbe::NotRunning;
    }
    match ping_unix_response() {
        Ok(resp) => probe_identity_from_response(resp),
        Err(err) if probe_error_means_not_running(&err) => DaemonProbe::NotRunning,
        Err(err) => DaemonProbe::Unknown {
            running: probe_error_implies_connected_daemon(&err),
            reason: err.to_string(),
        },
    }
}

#[cfg(windows)]
fn probe_daemon_identity_windows() -> DaemonProbe {
    match ping_windows_response() {
        Ok(resp) => probe_identity_from_response(resp),
        Err(err) if probe_error_means_not_running(&err) => DaemonProbe::NotRunning,
        Err(err) => DaemonProbe::Unknown {
            running: probe_error_implies_connected_daemon(&err),
            reason: err.to_string(),
        },
    }
}

fn probe_error_means_not_running(err: &anyhow::Error) -> bool {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .is_some_and(|io_err| {
            matches!(
                io_err.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            )
        })
}

fn probe_error_implies_connected_daemon(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.downcast_ref::<serde_json::Error>().is_some())
}

fn probe_identity_from_response(resp: Response) -> DaemonProbe {
    match ping_identity_from_response(resp) {
        Ok(Some(identity)) => DaemonProbe::Identity(identity),
        Ok(None) => DaemonProbe::Legacy,
        Err(err) => DaemonProbe::Unknown {
            running: true,
            reason: err.to_string(),
        },
    }
}

fn ping_identity_from_response(resp: Response) -> Result<Option<crate::version::VersionIdentity>> {
    if !resp.ok {
        bail!("{}", resp.error.as_deref().unwrap_or("daemon ping 失败"));
    }
    if resp.data.get("pong").and_then(|p| p.as_bool()) != Some(true) {
        bail!("daemon ping 响应缺少 pong=true");
    }
    let Some(daemon) = resp.data.get("daemon") else {
        return Ok(None);
    };
    if daemon.is_null() {
        return Ok(None);
    }
    let identity = serde_json::from_value(daemon.clone()).context("解析 daemon 版本身份失败")?;
    Ok(Some(identity))
}

fn pid_belongs_to_daemon(pid_file: &PidFile) -> Result<bool> {
    if pid_is_current_process(pid_file.pid) {
        return Ok(false);
    }

    let expected_exe = pid_file
        .exe
        .clone()
        .or_else(|| std::env::current_exe().ok());
    #[cfg(unix)]
    {
        unix_pid_matches_daemon(pid_file.pid, expected_exe.as_deref())
    }
    #[cfg(windows)]
    {
        windows_pid_matches_daemon(pid_file.pid, expected_exe.as_deref())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = expected_exe;
        Ok(true)
    }
}

fn pid_is_current_process(pid: u32) -> bool {
    pid == std::process::id()
}

#[cfg(unix)]
fn unix_pid_matches_daemon(pid: u32, expected_exe: Option<&Path>) -> Result<bool> {
    let Some(expected_exe) = expected_exe else {
        return Ok(false);
    };
    let output = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .with_context(|| format!("读取 PID {} 的 command 失败", pid))?;
    if !output.status.success() {
        return Ok(false);
    }
    let command = String::from_utf8_lossy(&output.stdout);
    Ok(unix_command_matches_daemon(&command, expected_exe))
}

#[cfg(unix)]
fn unix_command_matches_daemon(command: &str, expected_exe: &Path) -> bool {
    let command = command.trim();
    let expected = expected_exe.to_string_lossy();
    let unquoted_command = trim_matching_quotes(command);
    if unquoted_command == expected.as_ref() {
        return true;
    }
    let Some(exe_name) = expected_exe.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if unquoted_command == exe_name {
        return true;
    }

    let Some(program) = unix_program_before_daemon_marker(command) else {
        return false;
    };
    program == expected.as_ref()
        || program == exe_name
        || program.ends_with(&format!("/{exe_name}"))
}

#[cfg(unix)]
fn unix_program_before_daemon_marker(command: &str) -> Option<&str> {
    let marker_suffix = format!(" {}", crate::daemon_mode::ARG_MARKER);
    let program = command.strip_suffix(&marker_suffix)?.trim();
    let program = trim_matching_quotes(program);
    (!program.is_empty()).then_some(program)
}

#[cfg(unix)]
fn trim_matching_quotes(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(value)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_command_matches_daemon(
    actual_path: &Path,
    command_line: Option<&str>,
    expected_exe: &Path,
) -> bool {
    if normalize_exe_path(actual_path) != normalize_exe_path(expected_exe) {
        return false;
    }

    command_line.is_some_and(|command_line| {
        command_line_has_daemon_marker(command_line)
            || windows_command_line_is_no_arg_invocation(command_line, expected_exe)
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn command_line_has_daemon_marker(command_line: &str) -> bool {
    command_line
        .split_whitespace()
        .map(|arg| arg.trim_matches('"'))
        .any(|arg| arg == crate::daemon_mode::ARG_MARKER)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_command_line_is_no_arg_invocation(command_line: &str, expected_exe: &Path) -> bool {
    let Some((program, rest)) = split_windows_program_from_command_line(command_line) else {
        return false;
    };
    rest.trim().is_empty()
        && normalize_exe_path(Path::new(&program)) == normalize_exe_path(expected_exe)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn split_windows_program_from_command_line(command_line: &str) -> Option<(String, &str)> {
    let command_line = command_line.trim();
    if command_line.is_empty() {
        return None;
    }

    if let Some(after_opening_quote) = command_line.strip_prefix('"') {
        let closing_quote = after_opening_quote.find('"')?;
        let program = after_opening_quote[..closing_quote].to_string();
        let rest = &after_opening_quote[closing_quote + 1..];
        return Some((program, rest));
    }

    let split_at = command_line
        .char_indices()
        .find_map(|(idx, ch)| ch.is_whitespace().then_some(idx))
        .unwrap_or(command_line.len());
    Some((
        command_line[..split_at].to_string(),
        &command_line[split_at..],
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_pid_matches_daemon(pid: u32, expected_exe: Option<&Path>) -> Result<bool> {
    #[cfg(windows)]
    {
        use windows::core::PWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
            PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let Some(expected_exe) = expected_exe else {
            return Ok(false);
        };
        let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(handle) => handle,
            Err(_) => return Ok(false),
        };

        let mut buf = vec![0u16; 260];
        let mut len = buf.len() as u32;
        let actual = unsafe {
            let result = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(handle);
            result
        };
        if actual.is_err() {
            return Ok(false);
        }

        let actual_path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        // Windows image path alone cannot distinguish a daemon from a foreground
        // wx command. If command-line inspection is unavailable, fail safe and
        // refuse automatic termination rather than killing an unproven process.
        let command_line = windows_process_command_line(pid);
        return Ok(windows_command_matches_daemon(
            &actual_path,
            command_line.as_deref(),
            expected_exe,
        ));
    }

    #[cfg(not(windows))]
    {
        let _ = pid;
        let _ = expected_exe;
        Ok(false)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_exe_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

#[cfg(windows)]
fn windows_process_command_line(pid: u32) -> Option<String> {
    let script = format!(
        "$p = Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}'; \
         if ($null -ne $p) {{ [Console]::Out.Write($p.CommandLine) }}"
    );
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let command_line = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!command_line.is_empty()).then_some(command_line)
}

fn terminate_pid(pid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        terminate_pid_unix(pid)
    }
    #[cfg(windows)]
    {
        terminate_pid_windows(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        Ok(())
    }
}

#[cfg(unix)]
fn terminate_pid_unix(pid: u32) -> Result<()> {
    let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        bail!("停止 PID {} 失败: {}", pid, err);
    }

    let deadline = std::time::Instant::now() + Duration::from_millis(STOP_TIMEOUT_MS);
    while std::time::Instant::now() < deadline {
        if !unix_process_exists(pid) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    bail!("等待 PID {} 退出超时", pid)
}

#[cfg(unix)]
fn unix_process_exists(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    err.raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn terminate_pid_windows(pid: u32) -> Result<()> {
    let status = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .status()
        .with_context(|| format!("执行 taskkill /PID {} 失败", pid))?;
    if !status.success() {
        bail!("停止 PID {} 失败: taskkill exit {:?}", pid, status.code());
    }
    Ok(())
}

/// 向 daemon 发送请求并返回响应
pub fn send(req: Request) -> Result<Response> {
    send_with_one_retry(req, ensure_daemon_current, send_raw)
}

fn send_with_one_retry<EnsureDaemon, SendRaw>(
    req: Request,
    mut ensure_daemon: EnsureDaemon,
    mut send_raw_req: SendRaw,
) -> Result<Response>
where
    EnsureDaemon: FnMut() -> Result<()>,
    SendRaw: FnMut(Request) -> Result<Response>,
{
    ensure_daemon()?;

    let resp = match send_raw_req(req.clone()) {
        Ok(resp) => resp,
        Err(first) if is_retryable_transport_error(&first) => {
            ensure_daemon().with_context(|| {
                format!("could not ensure daemon after transport failure; first error: {first:#}")
            })?;
            send_raw_req(req).with_context(|| {
                format!("retry after wx-daemon transport failure failed; first error: {first:#}")
            })?
        }
        Err(err) => return Err(err),
    };

    ensure_successful_response(resp)
}

fn send_raw(req: Request) -> Result<Response> {
    #[cfg(unix)]
    {
        send_unix(req)
    }
    #[cfg(windows)]
    {
        send_windows(req)
    }
    #[cfg(not(any(unix, windows)))]
    {
        bail!("不支持当前平台")
    }
}

fn ensure_successful_response(resp: Response) -> Result<Response> {
    if !resp.ok {
        bail!("{}", resp.error.as_deref().unwrap_or("未知错误"));
    }
    Ok(resp)
}

fn is_retryable_transport_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| is_retryable_ipc_io_error_kind(io_err.kind()))
            || cause.downcast_ref::<serde_json::Error>().is_some()
    })
}

fn is_retryable_ipc_io_error_kind(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::NotFound
    )
}

#[cfg(unix)]
fn send_unix(req: Request) -> Result<Response> {
    use std::os::unix::net::UnixStream;
    let sock_path = config::sock_path();
    let mut stream = UnixStream::connect(&sock_path).context("连接 daemon socket 失败")?;
    stream.set_read_timeout(Some(Duration::from_secs(120))).ok();
    stream
        .set_write_timeout(Some(Duration::from_secs(120)))
        .ok();

    let req_str = serde_json::to_string(&req)? + "\n";
    stream.write_all(req_str.as_bytes())?;

    let mut line = String::new();
    let mut reader = BufReader::new(&stream);
    reader.read_line(&mut line)?;

    let resp: Response = serde_json::from_str(&line).context("解析 daemon 响应失败")?;

    Ok(resp)
}

#[cfg(windows)]
fn send_windows(req: Request) -> Result<Response> {
    use interprocess::local_socket::{prelude::*, GenericNamespaced, Stream};

    let name = "wx-cli-daemon"
        .to_ns_name::<GenericNamespaced>()
        .context("构造 pipe name 失败")?;
    let stream = Stream::connect(name).context("连接 daemon named pipe 失败")?;

    // interprocess::Stream 同时实现 Read + Write，但需要拆分读写端
    let mut reader = BufReader::new(stream);

    let req_str = serde_json::to_string(&req)? + "\n";
    reader.get_mut().write_all(req_str.as_bytes())?;

    let mut line = String::new();
    reader.read_line(&mut line)?;

    let resp: Response = serde_json::from_str(&line).context("解析 daemon 响应失败")?;

    Ok(resp)
}
