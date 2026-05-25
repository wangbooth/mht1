use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

pub const FLAVOR: &str = "deepmem";
pub const UPSTREAM_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEEPMEM_VERSION: &str = include_str!("../deepmem-version.txt");
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExeFingerprint {
    pub path: String,
    pub canonical_path: Option<String>,
    pub size: Option<u64>,
    pub mtime_ns: Option<u128>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionIdentity {
    pub flavor: String,
    pub upstream_version: String,
    pub deepmem_version: String,
    pub display_version: String,
    pub protocol_version: u32,
    pub git_sha: String,
    pub git_dirty: Option<bool>,
    pub exe_fingerprint: ExeFingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum ConsistencyStatus {
    Ok,
    NotRunning,
    Legacy,
    StaleVersion,
    StaleBinary,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct Consistency {
    pub status: ConsistencyStatus,
    pub reason: Option<String>,
}

pub fn deepmem_version() -> &'static str {
    DEEPMEM_VERSION.trim()
}

pub fn display_version() -> String {
    display_version_from_parts(UPSTREAM_VERSION, deepmem_version())
}

pub fn display_version_from_parts(upstream: &str, deepmem: &str) -> String {
    format!("deepmem-{upstream}-{deepmem}")
}

pub fn current_identity() -> VersionIdentity {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("unknown"));
    VersionIdentity {
        flavor: FLAVOR.to_string(),
        upstream_version: UPSTREAM_VERSION.to_string(),
        deepmem_version: deepmem_version().to_string(),
        display_version: display_version(),
        protocol_version: PROTOCOL_VERSION,
        git_sha: option_env!("WX_CLI_GIT_SHA")
            .unwrap_or("unknown")
            .to_string(),
        git_dirty: match option_env!("WX_CLI_GIT_DIRTY").unwrap_or("unknown") {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        exe_fingerprint: fingerprint_for_path(exe),
    }
}

pub fn fingerprint_for_path(path: PathBuf) -> ExeFingerprint {
    let metadata = std::fs::metadata(&path).ok();
    let canonical_path = std::fs::canonicalize(&path)
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    let size = metadata.as_ref().map(|m| m.len());
    let mtime_ns = metadata
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    ExeFingerprint {
        path: path.to_string_lossy().to_string(),
        canonical_path,
        size,
        mtime_ns,
    }
}

#[allow(dead_code)]
pub fn compare_identity(
    current: &VersionIdentity,
    daemon: Option<&VersionIdentity>,
) -> Consistency {
    let Some(daemon) = daemon else {
        return Consistency {
            status: ConsistencyStatus::Legacy,
            reason: Some("daemon did not expose version identity".into()),
        };
    };
    if current.flavor != daemon.flavor
        || current.upstream_version != daemon.upstream_version
        || current.deepmem_version != daemon.deepmem_version
        || current.protocol_version != daemon.protocol_version
    {
        return Consistency {
            status: ConsistencyStatus::StaleVersion,
            reason: Some("daemon version identity differs from current CLI".into()),
        };
    }
    if current.git_sha != "unknown"
        && daemon.git_sha != "unknown"
        && current.git_sha != daemon.git_sha
    {
        return Consistency {
            status: ConsistencyStatus::StaleVersion,
            reason: Some("daemon git sha differs from current CLI".into()),
        };
    }
    match compare_fingerprint(&current.exe_fingerprint, &daemon.exe_fingerprint) {
        FingerprintComparison::Match => Consistency {
            status: ConsistencyStatus::Ok,
            reason: None,
        },
        FingerprintComparison::Mismatch => Consistency {
            status: ConsistencyStatus::StaleBinary,
            reason: Some("daemon executable fingerprint differs from current CLI".into()),
        },
        FingerprintComparison::Unknown => Consistency {
            status: ConsistencyStatus::Unknown,
            reason: Some("daemon executable fingerprint cannot be compared".into()),
        },
    }
}

#[allow(dead_code)]
enum FingerprintComparison {
    Match,
    Mismatch,
    Unknown,
}

#[allow(dead_code)]
fn compare_fingerprint(current: &ExeFingerprint, daemon: &ExeFingerprint) -> FingerprintComparison {
    let mut compared = false;

    if let (Some(current_path), Some(daemon_path)) =
        (&current.canonical_path, &daemon.canonical_path)
    {
        compared = true;
        if current_path != daemon_path {
            return FingerprintComparison::Mismatch;
        }
    }

    if let (Some(current_size), Some(daemon_size)) = (current.size, daemon.size) {
        compared = true;
        if current_size != daemon_size {
            return FingerprintComparison::Mismatch;
        }
    }

    if let (Some(current_mtime), Some(daemon_mtime)) = (current.mtime_ns, daemon.mtime_ns) {
        compared = true;
        if current_mtime != daemon_mtime {
            return FingerprintComparison::Mismatch;
        }
    }

    if compared {
        FingerprintComparison::Match
    } else {
        FingerprintComparison::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint_for_test(seed: u64) -> ExeFingerprint {
        ExeFingerprint {
            path: format!("path-{seed}"),
            canonical_path: Some(format!("canonical-path-{seed}")),
            size: Some(seed),
            mtime_ns: Some(seed as u128),
        }
    }

    fn identity_for_test(
        upstream_version: &str,
        deepmem_version: &str,
        protocol_version: u32,
        git_sha: &str,
        exe_fingerprint: ExeFingerprint,
    ) -> VersionIdentity {
        VersionIdentity {
            flavor: FLAVOR.to_string(),
            upstream_version: upstream_version.to_string(),
            deepmem_version: deepmem_version.to_string(),
            display_version: display_version_from_parts(upstream_version, deepmem_version),
            protocol_version,
            git_sha: git_sha.to_string(),
            git_dirty: Some(false),
            exe_fingerprint,
        }
    }

    #[test]
    fn display_version_ties_deepmem_to_upstream() {
        assert_eq!(
            display_version_from_parts("0.3.0", "0.1.0"),
            "deepmem-0.3.0-0.1.0"
        );
    }

    #[test]
    fn identical_identities_are_consistent() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(1));
        let daemon = current.clone();
        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::Ok
        );
    }

    #[test]
    fn missing_daemon_identity_is_legacy() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(1));
        assert_eq!(
            compare_identity(&current, None).status,
            ConsistencyStatus::Legacy
        );
    }

    #[test]
    fn deepmem_version_mismatch_is_stale_version() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(1));
        let daemon = identity_for_test("0.3.0", "0.0.9", 1, "sha", fingerprint_for_test(1));
        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::StaleVersion
        );
    }

    #[test]
    fn fingerprint_mismatch_is_stale_binary() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(2));
        let daemon = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(1));
        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::StaleBinary
        );
    }

    #[test]
    fn missing_overlapping_fingerprint_metadata_is_unknown() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(1));
        let mut daemon_fingerprint = fingerprint_for_test(1);
        daemon_fingerprint.canonical_path = None;
        daemon_fingerprint.size = None;
        daemon_fingerprint.mtime_ns = None;
        let daemon = identity_for_test("0.3.0", "0.1.0", 1, "sha", daemon_fingerprint);

        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::Unknown
        );
    }

    #[test]
    fn matching_size_and_mtime_allows_different_raw_paths() {
        let mut current_fingerprint = fingerprint_for_test(1);
        current_fingerprint.path = "current-path".to_string();
        current_fingerprint.canonical_path = None;
        let mut daemon_fingerprint = fingerprint_for_test(1);
        daemon_fingerprint.path = "daemon-path".to_string();
        daemon_fingerprint.canonical_path = None;
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", current_fingerprint);
        let daemon = identity_for_test("0.3.0", "0.1.0", 1, "sha", daemon_fingerprint);

        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::Ok
        );
    }

    #[test]
    fn size_mismatch_is_stale_binary() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(2));
        let mut daemon_fingerprint = fingerprint_for_test(2);
        daemon_fingerprint.size = Some(1);
        let daemon = identity_for_test("0.3.0", "0.1.0", 1, "sha", daemon_fingerprint);

        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::StaleBinary
        );
    }

    #[test]
    fn mtime_mismatch_is_stale_binary() {
        let current = identity_for_test("0.3.0", "0.1.0", 1, "sha", fingerprint_for_test(2));
        let mut daemon_fingerprint = fingerprint_for_test(2);
        daemon_fingerprint.mtime_ns = Some(1);
        let daemon = identity_for_test("0.3.0", "0.1.0", 1, "sha", daemon_fingerprint);

        assert_eq!(
            compare_identity(&current, Some(&daemon)).status,
            ConsistencyStatus::StaleBinary
        );
    }
}
