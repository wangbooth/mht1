use anyhow::Result;
use crate::ipc::Request;
use super::transport;
use super::output::{resolve, print_value};

pub fn cmd_contacts(query: Option<String>, label_filters: Vec<String>, limit: usize, json: bool) -> Result<()> {
    let label_filters = if label_filters.is_empty() { None } else { Some(label_filters) };
    let resp = transport::send(Request::Contacts { query, limit, label_filters })?;
    let contacts = resp.data.get("contacts")
        .cloned()
        .unwrap_or(serde_json::Value::Array(vec![]));
    print_value(&contacts, &resolve(json))
}
