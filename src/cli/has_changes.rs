use anyhow::Result;
use crate::ipc::Request;
use super::output::{print_value, resolve};
use super::transport;

pub fn cmd_has_changes(since: Option<u64>, json: bool) -> Result<()> {
    let resp = transport::send(Request::HasChanges {
        last_session_mtime: since,
    })?;
    print_value(&resp.data, &resolve(json))
}
