# DeepMem wx-cli Version Management Design

Date: 2026-05-25
Status: Implemented in `feat/deepmem-version-management`

## Problem

DeepMem calls the `wx` binary, but daemon-backed commands are served by a
long-lived `wx-daemon`. Replacing or rebuilding `wx` does not replace an
already-running daemon, so a new CLI can accidentally forward requests to old
query code, old IPC behavior, or old output fields.

The fix lives inside wx-cli. DeepMem does not need to inspect pid files or
manage the daemon lifecycle after each wx-cli update.

## Version Scheme

Cargo package versions remain valid SemVer and continue to track upstream
wx-cli:

```text
upstream_version = Cargo.toml package.version
deepmem_version = deepmem-version.txt
display_version = deepmem-<upstream_version>-<deepmem_version>
flavor = deepmem
protocol_version = 1
```

Example:

```text
deepmem-0.3.0-0.1.0
```

DeepMem release tags use the same display version.

## Version Sources

- `Cargo.toml [package].version`: upstream wx-cli version.
- `deepmem-version.txt`: DeepMem fork release version, containing only `a.b.c`.
- `src/version.rs`: version identity, executable fingerprinting, and
  consistency comparison.
- `build.rs`: emits `WX_CLI_DISPLAY_VERSION`, `WX_CLI_GIT_SHA`, and
  `WX_CLI_GIT_DIRTY`.

The executable fingerprint includes the current executable path, canonical path,
size, and modified time where those fields are available. This catches local
rebuilds where the DeepMem version was not bumped.

## Identity Payload

`wx version --json`, `wx daemon status --json`, daemon `Ping` responses, and v2
pid files use this identity shape:

```json
{
  "flavor": "deepmem",
  "upstream_version": "0.3.0",
  "deepmem_version": "0.1.0",
  "display_version": "deepmem-0.3.0-0.1.0",
  "protocol_version": 1,
  "git_sha": "bf462e2",
  "git_dirty": false,
  "exe_fingerprint": {
    "path": ".../wx",
    "canonical_path": ".../wx",
    "size": 12345678,
    "mtime_ns": 1770000000000000000
  }
}
```

## CLI Diagnostics

`wx --version` reports the DeepMem display version:

```text
wx deepmem-0.3.0-0.1.0
```

`wx version` and `wx version --json` report only the current CLI identity and do
not connect to the daemon.

`wx daemon status --json` is observational only. It probes the daemon when
possible, but does not start, stop, or restart it:

```json
{
  "running": true,
  "pid": 46245,
  "pid_error": null,
  "socket_path": "/Users/mimi/.wx-cli/daemon.sock",
  "pid_path": "/Users/mimi/.wx-cli/daemon.pid",
  "current_cli": { "...": "VersionIdentity" },
  "daemon": { "...": "VersionIdentity" },
  "consistency": {
    "status": "ok",
    "reason": null
  }
}
```

`pid_error` is populated when the pid file cannot be read or parsed. Probe
failures and malformed ping responses are reported through
`consistency.status = "unknown"` and `consistency.reason`.

Possible consistency statuses:

- `ok`: daemon identity matches current CLI.
- `not_running`: no daemon is running.
- `legacy`: daemon is alive but does not expose version metadata.
- `stale_version`: flavor, upstream version, DeepMem version, protocol version,
  or known git SHA differs.
- `stale_binary`: comparable executable fingerprint fields differ.
- `unknown`: daemon, pid, socket, or ping inspection failed in a way that cannot
  be safely classified.

## IPC and PID Files

`Request::Ping` remains the compatibility probe. New daemons respond with:

```json
{
  "ok": true,
  "data": {
    "pong": true,
    "daemon": { "...": "VersionIdentity" }
  }
}
```

Old daemons that return only `pong: true` are classified as `legacy`.

`daemon.pid` is written as schema version 2:

```json
{
  "schema_version": 2,
  "pid": 46245,
  "exe": ".../wx",
  "started_at": "2026-05-25T00:00:00Z",
  "identity": { "...": "VersionIdentity" }
}
```

The parser remains backward-compatible with old JSON pid files and plain numeric
pid files. Missing identity means `legacy`. Live `Ping` identity is
authoritative; pid file identity is diagnostic metadata.

## Lifecycle Ensure

Daemon-backed business commands call `ensure_daemon_current()` before IPC:

1. Acquire `~/.wx-cli/daemon.ensure.lock`.
2. If no daemon is alive, clean stale IPC files when pid proof says the pid file
   does not belong to a daemon, then start a daemon from the current executable.
3. If a daemon is alive, probe its identity with `Ping`.
4. Restart only `legacy`, `stale_version`, or `stale_binary` daemons.
5. After start or restart, verify the daemon identity is `ok`.
6. If status is `unknown` or otherwise not `ok`, block business IPC with a clear
   error instead of forwarding to an unverified daemon.

The start path sets both `WX_DAEMON_MODE=1` and an internal
`--wx-daemon-mode` argv marker. The env-only mode remains accepted so older
daemon invocations can still run.

`stop_daemon()` is fail-safe. It refuses to kill a pid unless process proof shows
that the pid belongs to a wx daemon. Unix checks the command line against the
expected executable and marker/no-arg legacy daemon shape. Windows checks the
process image path plus the internal marker or no-arg legacy command line; if
command-line proof is unavailable, it refuses automatic termination.

## Ensure Lock

`~/.wx-cli/daemon.ensure.lock` protects lifecycle transitions only. Normal IPC
requests can still run concurrently.

- Unix uses `flock` on the lock file.
- Windows uses exclusive lock-file creation. It waits up to a bounded timeout and
  returns an actionable stale-lock error if the file remains present.

## Request Retry Behavior

`transport::send(req)`:

```text
ensure_daemon_current()
send req
if the request fails with a retryable transport error:
    ensure_daemon_current()
    retry req once
```

The retry path re-enters lifecycle ensure and lets the locked lifecycle logic
decide whether cleanup, start, or restart is safe. It does not blindly remove
IPC files before re-ensuring. Daemon business errors are not retried.

## DeepMem Integration

DeepMem continues to call existing commands such as:

```bash
wx history ...
wx sns-feed ...
wx sns-notifications ...
```

No DeepMem-side daemon restart logic is required. Diagnostics can collect:

```bash
wx version --json
wx daemon status --json
```

After a daemon-backed business command starts or restarts the daemon,
`wx daemon status --json` should report `consistency.status = "ok"`.

## Release Rules

- Keep `Cargo.toml [package].version` aligned with upstream wx-cli.
- Bump `deepmem-version.txt` for DeepMem fork changes.
- Build and tag releases as `deepmem-<upstream_version>-<deepmem_version>`.
- Bump `protocol_version` when IPC request/response compatibility changes.
- Verify `wx daemon status --json` reports `consistency.status = "ok"` after a
  business command starts or restarts the daemon.

## Validation

Implementation validation on 2026-05-25:

- `cargo test`: passed, 191 tests.
- `cargo check`: passed.
- `cargo run -- version --json`: passed and reported
  `deepmem-0.3.0-0.1.0`.
- Isolated `HOME` daemon status smoke: raw `HOME=... cargo run ...` was blocked
  by rustup toolchain lookup, then passed after preserving the existing
  `RUSTUP_HOME` and `CARGO_HOME`; it reported `running: false` with
  `consistency.status = "not_running"`.
- `cargo check --target x86_64-unknown-linux-gnu`: blocked locally because
  `x86_64-linux-gnu-gcc` is missing for native dependencies such as
  `zstd-sys` and `libsqlite3-sys`.
- `cargo check --target x86_64-pc-windows-msvc`: blocked locally because the
  Windows Rust target/toolchain and MSVC C headers are not installed.
- Live `sns-feed` validation was skipped to avoid reading real local WeChat
  data during the automated implementation pass.

Recommended checks:

```bash
cargo test
cargo check
cargo check --target x86_64-unknown-linux-gnu
cargo check --target x86_64-pc-windows-msvc
cargo run -- version --json
cargo build
tmp_home="$(mktemp -d)"
HOME="$tmp_home" target/debug/wx daemon status --json
```

Live `sns-feed` validation should only be run against intentionally selected
local WeChat data.
