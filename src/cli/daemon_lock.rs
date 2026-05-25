use anyhow::{Context, Result};
use std::path::Path;

pub struct EnsureLock {
    #[cfg(unix)]
    file: std::fs::File,
    #[cfg(windows)]
    _file: std::fs::File,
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
            use std::os::fd::AsRawFd;

            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(path)
                .with_context(|| format!("打开 ensure lock {} 失败", path.display()))?;
            let flags = if nonblocking {
                libc::LOCK_EX | libc::LOCK_NB
            } else {
                libc::LOCK_EX
            };
            let rc = unsafe { libc::flock(file.as_raw_fd(), flags) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                return Err(err)
                    .with_context(|| format!("锁定 ensure lock {} 失败", path.display()));
            }
            Ok(Self { file })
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
impl Drop for EnsureLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(windows)]
fn acquire_windows_lock_file_blocking(path: &Path) -> Result<EnsureLock> {
    loop {
        match create_windows_lock_file(path) {
            Ok(file) => {
                return Ok(EnsureLock {
                    _file: file,
                    path: path.to_path_buf(),
                })
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                std::thread::sleep(std::time::Duration::from_millis(50));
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
            _file: file,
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
}
