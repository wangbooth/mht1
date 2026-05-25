use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=deepmem-version.txt");
    println!("cargo:rerun-if-changed=.git/HEAD");
    emit_git_head_ref_rerun_hint();

    let deepmem_version = std::fs::read_to_string("deepmem-version.txt")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let git_sha = git_output(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let git_dirty = git_output(&["status", "--porcelain"])
        .map(|s| if s.trim().is_empty() { "false" } else { "true" })
        .unwrap_or("unknown");

    println!(
        "cargo:rustc-env=WX_CLI_DISPLAY_VERSION=deepmem-{}-{deepmem_version}",
        env!("CARGO_PKG_VERSION")
    );
    println!("cargo:rustc-env=WX_CLI_GIT_SHA={git_sha}");
    println!("cargo:rustc-env=WX_CLI_GIT_DIRTY={git_dirty}");
}

fn emit_git_head_ref_rerun_hint() {
    let Ok(head) = std::fs::read_to_string(".git/HEAD") else {
        return;
    };
    let Some(head_ref) = head.trim().strip_prefix("ref: ") else {
        return;
    };
    println!("cargo:rerun-if-changed=.git/{head_ref}");
}

fn git_output(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
