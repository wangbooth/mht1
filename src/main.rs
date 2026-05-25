mod attachment;
mod cli;
mod config;
mod crypto;
mod daemon;
mod daemon_mode;
mod ipc;
mod scanner;
mod version;

fn main() {
    if std::env::var("WX_DAEMON_MODE").is_ok()
        || std::env::args_os().any(|arg| arg == std::ffi::OsStr::new(daemon_mode::ARG_MARKER))
    {
        daemon::run();
    } else {
        cli::run();
    }
}
