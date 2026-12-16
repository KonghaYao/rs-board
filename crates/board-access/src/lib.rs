//! Board channel grants, reader inboxes and versioned schemas.
use board_core::{Error, Request, Result, State};
use serde_json::Value;

mod grants;
mod inbox;
pub mod legacy;
pub use legacy::replay;
pub mod mentions;
mod schemas;
mod values;

pub use grants::{allowed, explain_grants, grant_access, parse_can, rename, rename_by, summary};
pub use schemas::{block, blocks, blocks_in, find_blocks, validate_data};
pub use values::{check_definition, check_value};

pub fn handle(s: &mut State, r: &Request) -> Result<Value> {
    match r.path.split('/').nth(1) {
        Some("schemas") => schemas::handle(s, r),
        Some("grants") => grants::handle(s, r),
        Some("me") if r.path.starts_with("/me/inbox") => inbox::handle(s, r),
        _ => Err(missing()),
    }
}
fn missing() -> Error {
    Error::new(404, "not_found", "No matching route")
}
fn invalid(msg: impl Into<String>) -> Error {
    Error::new(400, "invalid_request", msg)
}
fn forbidden(msg: impl Into<String>) -> Error {
    Error::new(403, "forbidden", msg)
}
fn items(v: &Value) -> &[Value] {
    match v {
        Value::Null => &[],
        Value::Array(a) => a,
        _ => std::slice::from_ref(v),
    }
}

/// Fields admitted by the wire contract's strict objects.
fn fields(input: &Value, allowed: &[&str]) -> Result<()> {
    let map = input
        .as_object()
        .ok_or_else(|| invalid("expected an object"))?;
    if let Some(name) = map.keys().find(|name| !allowed.contains(&name.as_str())) {
        return Err(invalid(format!("unrecognized key {name}")));
    }
    Ok(())
}
