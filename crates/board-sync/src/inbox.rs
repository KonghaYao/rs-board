//! Per-principal platform inbox. Lease the head of each thread, never skip a
//! waiting head to deliver a newer reply. Acknowledged events remain in history.
use super::{bad, required};
use board_core::{Error, Request, Result, State, millis, now};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(crate) const LEASE_MS: i64 = 300_000;
const MAX_TRIES: u64 = 5;

pub(crate) fn event_id(key: &str, id: &str) -> String {
    let digest = Sha256::digest(json!(["board-inbox", key, id]).to_string().as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = bytes[6] & 15 | 128;
    bytes[8] = bytes[8] & 63 | 128;
    uuid::Uuid::from_bytes(bytes).to_string()
}

pub(crate) fn push(
    s: &mut State,
    owner: &str,
    key: &str,
    items: &[Value],
    own: bool,
) -> Result<Vec<Value>> {
    if !(1..=50).contains(&items.len()) {
        return Err(bad("an inbox write takes 1 to 50 events"));
    }
    let mut inserted = Vec::new();
    let queue = &mut s.extra["sync"]["inboxes"][owner][key];
    if !queue.is_array() {
        *queue = json!([])
    }
    let queue = queue.as_array_mut().unwrap();
    for input in items {
        let source_id = required(input, "id")?;
        if source_id.encode_utf16().count() > 300 {
            return Err(bad("an inbox event ID is 300 characters at most"));
        }
        let id = event_id(key, source_id);
        let event = &input["event"];
        let thread = required(event, "thread")?;
        let channel = required(event, "channel")?;
        if !matches!(
            event["kind"].as_str(),
            Some("message" | "edited" | "deleted" | "reaction" | "lifecycle")
        ) {
            return Err(bad("unknown platform event kind"));
        }
        for location in [Some(thread), Some(channel), event["subthread"].as_str()]
            .into_iter()
            .flatten()
        {
            if !location.starts_with(&format!("{key}:")) {
                return Err(bad(format!(
                    "an inbox's platform locations belong to its sync key: {location} isn't {key}'s"
                )));
            }
        }
        if !queue.iter().any(|row| row["id"] == id) {
            let row = json!({"id":id,"channel":channel,"createdAt":now(),"sync":key,"event":event,"raw":input["raw"],"done":own,"attempt":0});
            inserted.push(row.clone());
            queue.push(row);
        }
    }
    Ok(inserted)
}

fn limit(r: &Request, default: usize, max: usize) -> Result<usize> {
    match r.q("limit") {
        None => Ok(default),
        Some(n) => n
            .parse()
            .ok()
            .filter(|i| (1..=max).contains(i))
            .ok_or_else(|| bad(format!("limit must be 1 to {max}"))),
    }
}

pub(crate) fn history(s: &State, r: &Request, key: &str) -> Result<Value> {
    let mut rows = Vec::new();
    let cfg = super::config(s);
    let filter = match (cfg.get(key), r.q("channel")) {
        (Some(options), Some(input)) => Some(
            super::providers::channel(key, options, input)
                .map_err(|e| bad(format!("can't resolve inbox channel: {e}")))?,
        ),
        (_, name) => name.map(str::to_owned),
    };
    let all = super::everywhere(s, r, "sync");
    for (principal, inboxes) in s.extra["sync"]["inboxes"].as_object().into_iter().flatten() {
        if principal != r.principal() && !all {
            continue;
        }
        for row in inboxes[key].as_array().into_iter().flatten().rev() {
            if filter.as_deref().is_some_and(|c| row["channel"] != c) {
                continue;
            }
            rows.push(json!({"id":row["id"],"channel":row["channel"],"createdAt":row["createdAt"],"sync":key,"event":row["event"],"raw":row["raw"]}));
        }
    }
    rows.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
    rows.truncate(limit(r, 50, 500)?);
    Ok(json!({"events":rows}))
}

pub(crate) fn next(s: &mut State, r: &Request, key: &str) -> Result<Value> {
    let now = millis();
    let max = limit(r, 10, 50)?;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for row in s.extra["sync"]["inboxes"][r.principal()][key]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        if items.len() == max {
            break;
        }
        let thread = row["event"]["thread"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if row["done"] == true
            || !seen.insert(thread.clone())
            || row["until"].as_i64().is_some_and(|deadline| deadline > now)
        {
            continue;
        }
        let mut attempt = row["attempt"].as_u64().unwrap_or_default();
        if row["lease"].is_string() {
            attempt += 1;
            if attempt >= MAX_TRIES {
                row["done"] = json!(true);
                row["error"] = json!("lease expired");
                continue;
            }
        }
        row["lease"] = json!(hex::encode(rand::random::<[u8; 16]>()));
        row["until"] = json!(now + LEASE_MS);
        row["attempt"] = json!(attempt);
        items.push(json!({"id":row["id"],"thread":thread,"key":key,"lease":row["lease"],"attempt":attempt,"event":row["event"],"raw":row["raw"]}));
    }
    Ok(json!({"items":items}))
}

pub(crate) fn ack(s: &mut State, r: &Request, key: &str, id: &str) -> Result<Value> {
    let lease = required(&r.body, "lease")?;
    let row = s.extra["sync"]["inboxes"][r.principal()][key]
        .as_array_mut()
        .and_then(|queue| {
            queue
                .iter_mut()
                .find(|row| row["id"] == id && row["done"] != true)
        })
        .ok_or_else(|| {
            Error::new(
                404,
                "no_item",
                format!("no inbox event {id} is waiting for this token"),
            )
        })?;
    if row["lease"] != lease {
        return Err(Error::new(
            409,
            "stale_lease",
            "that lease ran out, and the event was pulled again",
        ));
    }
    row["lease"] = Value::Null;
    if let Some(error) = r.body["error"].as_str() {
        let tries = row["attempt"].as_u64().unwrap_or_default() + 1;
        row["attempt"] = json!(tries);
        row["error"] = json!(error);
        row["done"] = json!(tries >= MAX_TRIES);
        row["until"] = json!(millis() + (1000i64 << (tries - 1)).min(30000));
    } else {
        row["done"] = json!(true);
    }
    Ok(json!({"ok":true}))
}
