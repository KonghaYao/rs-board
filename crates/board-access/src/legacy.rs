//! Fold access, schema, and personal reader sessions from a local Board event log.
//! Session-local event indexes are separate from the public board cursor.
use board_core::State;
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};

pub(super) fn iso(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Replay one event in session order. The caller loads public messages and
/// events first, so reader offsets can be mapped to the current event array.
pub fn replay(s: &mut State, session: &str, kind: &str, idx: u64, payload: &Value, at: i64) {
    let (area, key) = session.split_once('\x1f').unwrap_or((session, ""));
    match area {
        "board-access" | "access" => grant(s, kind, payload, at),
        "board-schemas" | "schemas" if kind == "schema.created" => {
            let name = payload["name"].as_str().unwrap_or_default();
            let version = &payload["version"];
            let id = format!("{name}@{version}");
            let schema = &mut s.extra["access"]["schemas"][&id];
            if schema.is_null() {
                *schema = json!({"name":name,"version":version,"id":id,"by":payload["by"],"description":payload["description"],"schema":payload["schema"],"at":iso(at),"builtIn":false});
            }
        }
        "board-readers" => crate::inbox::replay(s, key, kind, idx, payload, at),
        _ => {}
    }
}

fn grant(s: &mut State, kind: &str, p: &Value, at: i64) {
    if !matches!(kind, "grant.created" | "grant.updated" | "grant.deleted") {
        return;
    }
    let state = &mut s.extra["access"];
    if !state["grants"].is_array() {
        state["grants"] = Value::Array(crate::grants::INITIAL.clone())
    }
    let index = if kind == "grant.created" {
        let next = state["nextGrant"].as_u64().unwrap_or(4);
        state["nextGrant"] = json!(next + 1);
        next
    } else {
        p["id"].as_u64().unwrap_or_default()
    };
    let id = format!("g{index}");
    let rows = state["grants"].as_array_mut().unwrap();
    if kind == "grant.deleted" {
        rows.retain(|g| g["id"] != id);
        return;
    }
    let mut principals = p["principals"].clone();
    if let Some(list) = principals.as_array_mut() {
        for person in list {
            // Wire views include these fields, even on boards with no directory.
            let keys: &[&str] = match person["kind"].as_str() {
                Some("project") => &["name", "teamId"],
                Some("app") => &["name"],
                Some("github") => &["repositoryId"],
                Some("user") => &["email"],
                _ => &[],
            };
            for key in keys {
                if person.get(*key).is_none() {
                    person[*key] = Value::Null
                }
            }
        }
    }
    let row = json!({"id":id,"principals":principals,"can":p["can"],"by":p["by"],"at":iso(at),"capped":false});
    if kind == "grant.created" {
        rows.push(row)
    } else if let Some(found) = rows.iter_mut().find(|g| g["id"] == id) {
        *found = row
    }
}
