use anyhow::{Context, Result};
use std::path::Path;

pub struct EnsureLock {
    #[cfg(unix)]
    file: std::fs::File,
    #[cfg(windows)]
    file: Option<std::fs::File>,
    #[cfg(windows)]
    path: std::path::PathBuf,
}

#[allow(dead_code)]
impl EnsureLock {
    pub fn acquire() -> Result<Self> {
        Self::acquire_at(&crate::config::cli_dir().join("daemon.ensure.lock"))
    }

    pub fn acquire_at(path: &Path) -> Result<Self> {
        Self::acquire_at_with_mode(path, false)
    }

    #[cfg(test)]
    pub(crate) fn try_acquire_at_for_test(path: &Path) -> Result<Self> {
        Self::acquire_at_with_mode(path, true)
    }

    fn acquire_at_with_mode(path: &Path, nonblocking: bool) -> Result<Self> {
        ensure_parent_dir(path)?;

        #[cfg(unix)]
        {
            if nonblocking {
                acquire_unix_lock_file_once(path)
            } else {
                acquire_unix_lock_file_blocking(path)
            }
        }

        #[cfg(windows)]
        {
            if nonblocking {
                acquire_windows_lock_file_once(path)
            } else {
                acquire_windows_lock_file_blocking(path)
            }
        }
    }
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建 ensure lock 目录 {} 失败", parent.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn acquire_unix_lock_file_blocking(path: &Path) -> Result<EnsureLock> {
    acquire_unix_lock_file_blocking_with_timeout(
        path,
        ENSURE_LOCK_TIMEOUT,
        ENSURE_LOCK_POLL_INTERVAL,
    )
}

#[cfg(unix)]
fn acquire_unix_lock_file_blocking_with_timeout(
    path: &Path,
    timeout: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<EnsureLock> {
    let file = open_unix_lock_file(path)?;
    let started = std::time::Instant::now();

    loop {
        match try_flock_exclusive_nonblocking(&file) {
            Ok(()) => return Ok(EnsureLock { file }),
            Err(err) if unix_lock_is_busy(&err) => {
                if started.elapsed() >= timeout {
                    anyhow::bail!(
                        "failed to acquire ensure lock {} within {:?}: another wx \
                         ensure/restart may be running; if no wx ensure/restart is active, retry \
                         after the owner exits",
                        path.display(),
                        timeout
                    );
                }

                let remaining = timeout.saturating_sub(started.elapsed());
                let sleep_for = std::cmp::min(poll_interval, remaining);
                if sleep_for.is_zero() {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(sleep_for);
                }
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("锁定 ensure lock {} 失败", path.display()))
            }
        }
    }
}

#[cfg(unix)]
fn acquire_unix_lock_file_once(path: &Path) -> Result<EnsureLock> {
    let file = open_unix_lock_file(path)?;
    try_flock_exclusive_nonblocking(&file)
        .with_context(|| format!("锁定 ensure lock {} 失败", path.display()))?;
    Ok(EnsureLock { file })
}

#[cfg(unix)]
fn open_unix_lock_file(path: &Path) -> Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("打开 ensure lock {} 失败", path.display()))
}

#[cfg(unix)]
fn try_flock_exclusive_nonblocking(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn unix_lock_is_busy(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    )
}

#[cfg(unix)]
impl Drop for EnsureLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(any(unix, windows, test))]
const ENSURE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(any(unix, windows))]
const ENSURE_LOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(windows)]
fn acquire_windows_lock_file_blocking(path: &Path) -> Result<EnsureLock> {
    acquire_windows_lock_file_blocking_with_timeout(
        path,
        ENSURE_LOCK_TIMEOUT,
        ENSURE_LOCK_POLL_INTERVAL,
    )
}

#[cfg(windows)]
fn acquire_windows_lock_file_blocking_with_timeout(
    path: &Path,
    timeout: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<EnsureLock> {
    let started = std::time::Instant::now();

    loop {
        match create_windows_lock_file(path) {
            Ok(file) => {
                return Ok(EnsureLock {
                    file: Some(file),
                    path: path.to_path_buf(),
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if started.elapsed() >= timeout {
                    anyhow::bail!(
                        "failed to acquire ensure lock {} within {:?}: another wx ensure/restart \
                         may be running, or a stale lock file exists; if no wx ensure/restart is \
                         active, remove this lock file",
                        path.display(),
                        timeout
                    );
                }

                let remaining = timeout.saturating_sub(started.elapsed());
                let sleep_for = std::cmp::min(poll_interval, remaining);
                if sleep_for.is_zero() {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(sleep_for);
                }
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("锁定 ensure lock {} 失败", path.display()))
            }
        }
    }
}

#[cfg(windows)]
fn acquire_windows_lock_file_once(path: &Path) -> Result<EnsureLock> {
    match create_windows_lock_file(path) {
        Ok(file) => Ok(EnsureLock {
            file: Some(file),
            path: path.to_path_buf(),
        }),
        Err(err) => Err(err).with_context(|| format!("锁定 ensure lock {} 失败", path.display())),
    }
}

#[cfg(windows)]
fn create_windows_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(windows)]
impl Drop for EnsureLock {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_test_dir(name: &str) -> PathBuf {
        let unique = format!(
            "wx-cli-ensure-lock-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ensure_lock_is_exclusive() {
        let dir = temp_test_dir("exclusive");
        let path = dir.join("daemon.ensure.lock");

        let _first = EnsureLock::acquire_at(&path).unwrap();

        assert!(EnsureLock::try_acquire_at_for_test(&path).is_err());
    }

    #[test]
    fn ensure_lock_can_be_reacquired_after_drop() {
        let dir = temp_test_dir("reacquire");
        let path = dir.join("daemon.ensure.lock");

        let first = EnsureLock::acquire_at(&path).unwrap();
        drop(first);

        EnsureLock::try_acquire_at_for_test(&path).unwrap();
    }

    #[test]
    fn ensure_lock_timeout_covers_daemon_startup_budget_with_margin() {
        assert!(ENSURE_LOCK_TIMEOUT >= std::time::Duration::from_secs(30));
    }

    #[cfg(unix)]
    #[test]
    fn unix_blocking_acquire_returns_timeout_instead_of_hanging() {
        let dir = temp_test_dir("unix-timeout");
        let path = dir.join("daemon.ensure.lock");
        let _first = EnsureLock::acquire_at(&path).unwrap();

        let err = match acquire_unix_lock_file_blocking_with_timeout(
            &path,
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
        ) {
            Ok(_) => panic!("held ensure lock should not be acquired"),
            Err(err) => err.to_string(),
        };

        assert!(err.contains(&path.display().to_string()));
        assert!(err.contains("within"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_stale_lock_file_returns_actionable_timeout_error() {
        let dir = temp_test_dir("windows-stale");
        let path = dir.join("daemon.ensure.lock");
        std::fs::write(&path, b"stale").unwrap();

        let err = match acquire_windows_lock_file_blocking_with_timeout(
            &path,
            std::time::Duration::ZERO,
            std::time::Duration::ZERO,
        ) {
            Ok(_) => panic!("stale lock file should not be acquired"),
            Err(err) => err.to_string(),
        };

        assert!(err.contains(&path.display().to_string()));
        assert!(err.contains("stale lock file"));
    }
}
