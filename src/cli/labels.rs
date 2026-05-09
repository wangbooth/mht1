use anyhow::Result;
use crate::ipc::Request;
use super::transport;
use super::output::{resolve, print_value};

pub fn cmd_labels(json: bool) -> Result<()> {
    let resp = transport::send(Request::Labels)?;
    let labels = resp.data.get("labels")
        .cloned()
        .unwrap_or(serde_json::Value::Array(vec![]));
    print_value(&labels, &resolve(json))
}
