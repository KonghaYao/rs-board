//! Board sync registry, inbound events, import and delivery records. Provider credentials
//! are resolved at the transport boundary and never added to a persisted event or job.
use board_access::allowed;
use board_core::{Error, Request, Result, State};
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod imports;
mod inbox;
pub mod links;
mod outbound;
pub mod providers;
mod reads;
mod receipts;
pub use reads::{ProviderRead, prepare_read};
mod replay;
pub use replay::replay;
mod webhooks;
pub use webhooks::{Webhook, jira_events};

pub use outbound::{Typing, deliver, deliver_with_files, lease, observe, settle};

fn bad(why: impl Into<String>) -> Error {
    Error::new(400, "bad_request", why)
}
fn forbidden(why: impl Into<String>) -> Error {
    Error::new(403, "forbidden", why)
}
fn missing() -> Error {
    Error::new(
        404,
        "message_not_found",
        "no message on this board for that link",
    )
}
fn taken(why: impl Into<String>) -> Error {
    Error::new(409, "already_synced", why)
}
fn required<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(format!("missing {key}")))
}
fn strings(input: &Value) -> Vec<&str> {
    if let Some(one) = input.as_str() {
        vec![one]
    } else {
        input
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect()
    }
}
fn key_of(location: &str) -> &str {
    location.split_once(':').map(|v| v.0).unwrap_or(location)
}
fn is_thread(location: &str) -> bool {
    location.matches(':').count() > 1
}
fn may(s: &State, r: &Request, message: &Value, permission: &str) -> bool {
    message["channel"]
        .as_str()
        .is_some_and(|ch| allowed(s, r, ch, permission))
}

pub(crate) fn config(s: &State) -> Value {
    std::env::var("BOARD_SYNC_PROVIDERS")
        .ok()
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_else(|| s.extra["providers"].clone())
}
fn registration<'a>(s: &'a State, owner: &str, key: &str) -> Option<&'a str> {
    s.extra["sync"]["registrations"][owner]
        .as_array()?
        .iter()
        .find(|e| e["key"] == key)?["platform"]
        .as_str()
}
fn can_sync(s: &State, r: &Request) -> bool {
    board_access::summary(s, r)
        .as_object()
        .into_iter()
        .flatten()
        .any(|(_, perms)| strings(perms).contains(&"sync"))
}

fn everywhere(s: &State, r: &Request, action: &str) -> bool {
    let grants = board_access::summary(s, r);
    strings(&grants["*"]).contains(&action)
        && grants
            .as_object()
            .into_iter()
            .flatten()
            .all(|(_, perms)| strings(perms).contains(&action))
}

/// A remote registration cannot take a local adapter's key.
pub fn validate_registration(s: &State, r: &Request, entries: &Value) -> Result<()> {
    let entries = entries
        .as_array()
        .filter(|a| a.len() <= 32)
        .ok_or_else(|| bad("sync takes up to 32 entries"))?;
    if entries.is_empty() {
        return Ok(());
    }
    if !can_sync(s, r) {
        return Err(forbidden(
            "this token can't register a sync: it needs sync somewhere",
        ));
    }
    let cfg = config(s);
    for entry in entries {
        let key = required(entry, "key")?;
        if key.encode_utf16().count() > 64
            || required(entry, "platform")?.encode_utf16().count() > 64
        {
            return Err(bad("a sync key and platform are at most 64 characters"));
        }
        if cfg.get(key).is_some() {
            return Err(Error::new(
                409,
                "sync_key_taken",
                format!("this board's own sync has sync entry {key}: give yours another key"),
            ));
        }
    }
    Ok(())
}

/// Discovery advertises local providers first, then unique remote registrations.
pub fn entries(s: &State) -> Value {
    let mut entries = serde_json::Map::new();
    let source = config(s);
    for (key, options) in source.as_object().into_iter().flatten() {
        entries.insert(
            key.clone(),
            json!({"key":key,"platform":options["platform"].as_str().unwrap_or(key)}),
        );
    }
    for (owner, registrations) in s.extra["sync"]["registrations"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if !can_sync(s, &Request::default().as_user(owner, None)) {
            continue;
        }
        for row in registrations.as_array().into_iter().flatten() {
            if let (Some(key), Some(platform)) = (row["key"].as_str(), row["platform"].as_str()) {
                entries
                    .entry(key.to_owned())
                    .or_insert_with(|| json!({"key":key,"platform":platform}));
            }
        }
    }
    Value::Array(entries.into_iter().map(|(_, v)| v).collect())
}

pub(crate) fn provider(s: &State, r: &Request, key: &str, own: bool) -> Result<String> {
    let cfg = config(s);
    if own && !cfg[key].is_null() {
        return Ok(cfg[key]["platform"].as_str().unwrap_or(key).to_string());
    }
    if cfg[key].is_null()
        && let Some(platform) = registration(s, r.principal(), key)
    {
        return Ok(platform.to_string());
    }
    Err(forbidden(format!(
        "this token doesn't sync {key} here: its board registers its sync entries"
    )))
}

fn linked(s: &mut State, r: &Request) -> Result<Value> {
    let loc =
        links::locate(r.q("url").ok_or_else(|| bad("url is required"))?).ok_or_else(missing)?;
    for entry in entries(s).as_array().into_iter().flatten() {
        if entry["platform"] != loc.platform {
            continue;
        }
        let Some(key) = entry["key"].as_str() else {
            continue;
        };
        let thread = format!("{key}:{}", loc.thread);
        if let Some(id) = receipts::locate(s, &thread, loc.message.as_deref()) {
            let mut read = r.clone();
            read.path = format!("/messages/{id}");
            read.query = json!({});
            return board_messages::handle(s, &read)
                .map_err(|err| if err.status == 404 { missing() } else { err });
        }
    }
    Err(missing())
}

pub fn handle(s: &mut State, r: &Request) -> Result<Value> {
    if let Some(read) = prepare_read(s, r)? {
        return read.execute(r, |resolved| handle(s, resolved));
    }
    let path: Vec<_> = r.path.trim_matches('/').split('/').collect();
    let method = r.method.as_str();
    match (method, path.as_slice()) {
        ("GET", ["links"]) => return linked(s, r),
        ("POST", ["webhooks", key]) => return webhooks::receive(s, r, key),
        (_, ["syncs", ..]) => {
            return Err(Error::new(
                501,
                "no_managed_sync",
                "this board does not run managed syncs",
            ));
        }
        _ => {}
    }
    if !can_sync(s, r) {
        return Err(forbidden("this token needs sync"));
    }
    if !r.headers["x-board-can"].is_null() && (method == "POST" || path.first() == Some(&"inbox")) {
        return Err(forbidden(
            "a narrowed token can't write sync records or read sync inboxes",
        ));
    }
    match (method, path.as_slice()) {
        ("POST", ["sync", "imports"]) => imports::apply(s, r, false),
        ("POST", ["sync", "receipts"]) => receipts::record(s, r, false),
        ("GET", ["sync", "threads", thread]) => receipts::thread(s, r, thread),
        ("GET", ["sync", "find"]) => Ok(receipts::find(s, r)),
        ("GET", ["sync", "copies"]) => receipts::copies(s, r),
        ("GET", ["inbox", key]) => inbox::history(s, r, key),
        ("POST", ["inbox", key]) => {
            let events = r.body["events"]
                .as_array()
                .ok_or_else(|| bad("missing events"))?;
            inbox::push(s, r.principal(), key, events, false)?;
            Ok(json!({"ok":true}))
        }
        ("GET", ["inbox", key, "next"]) => inbox::next(s, r, key),
        ("POST", ["inbox", key, id, "ack"]) => inbox::ack(s, r, key, id),
        _ => Err(Error::new(404, "not_found", "no such sync route")),
    }
}
