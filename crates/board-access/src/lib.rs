//! Board channel grants, reader inboxes and versioned schemas.
use board_core::{Error, Request, Result, State};
use serde_json::Value;

mod grants;
mod inbox;
pub mod mentions;
mod schemas;
mod values;

mod markdown {
    use std::borrow::Cow;

    pub(super) fn fence_marker(line: &str) -> Option<&str> {
        let marker = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let len = line.len() - line.trim_start_matches(marker).len();
        (len >= 3).then(|| &line[..len])
    }

    // pulldown-cmark 0.13 不识别闭合围栏尾随的 tab；Board 原先接受所有尾随空白。
    // 只在纯围栏行上将尾随空白变成等字节数的空格，解析偏移仍对应原文。
    pub(super) fn parser_source(text: &str) -> Cow<'_, str> {
        let mut normalized = None;
        let mut offset = 0;
        for part in text.split_inclusive('\n') {
            let line = part.trim_end_matches(['\r', '\n']);
            let trimmed = line.trim_end();
            let marks = trimmed.trim_start_matches([' ', '\t', '>']);
            if fence_marker(marks) == Some(marks)
                && line[trimmed.len()..].bytes().any(|b| b != b' ')
            {
                let out = normalized.get_or_insert_with(|| text.to_owned());
                out.replace_range(
                    offset + trimmed.len()..offset + line.len(),
                    &" ".repeat(line.len() - trimmed.len()),
                );
            }
            offset += part.len();
        }
        normalized.map_or(Cow::Borrowed(text), Cow::Owned)
    }
}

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
