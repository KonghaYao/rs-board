//! Recover sync projections when importing a legacy board event log. No event
//! is emitted and no delivery is queued. In particular, deleted messages still
//! own their platform IDs.
use super::*;

fn fold(s: &mut State, e: &Value) -> Result<()> {
    let p = &e["payload"];
    match e["type"].as_str() {
        Some("message.posted") if p["origin"].is_object() => {
            let id = required(e, "id")?;
            let origin = &p["origin"];
            let thread = required(p, "thread")?;
            let target = required(origin, "thread")?;
            let message = required(origin, "message")?;
            if p["re"].is_null() {
                receipts::attach(s, &p["by"], thread, target, "thread", "config", false)?;
            }
            let precise = origin["subthread"].as_str().unwrap_or(target);
            let by = p["importedBy"].as_str().or_else(|| {
                if p["by"]["profile"].is_string() {
                    p["by"]["principal"].as_str()
                } else {
                    None
                }
            });
            receipts::copy(s, id, target, precise, message, by);
            s.extra["sync"]["byMessage"][target][message] = json!(id);
        }
        Some("thread.synced") => {
            let target = required(p, "target")?;
            let thread = required(p, "thread")?;
            let kind = p["kind"].as_str().unwrap_or_else(|| {
                if is_thread(target) {
                    "thread"
                } else {
                    "channel"
                }
            });
            if kind == "thread" && receipts::owner(s, target).is_some_and(|other| other != thread) {
                return Ok(());
            }
            receipts::attach(
                s,
                &p["by"],
                thread,
                target,
                kind,
                p["cause"].as_str().unwrap_or("config"),
                false,
            )?;
        }
        Some("message.synced") => {
            let id = required(p, "id")?;
            let target = required(p, "target")?;
            let external = &p["external"];
            receipts::copy(
                s,
                id,
                target,
                required(external, "thread")?,
                required(external, "message")?,
                p["syncedBy"].as_str(),
            );
            s.extra["sync"]["receipts"][id][target]["message"] = json!(true);
        }
        Some("message.files_synced") => {
            let id = required(p, "id")?;
            let target = required(p, "target")?;
            let copy = &mut s.extra["sync"]["copies"][id][target];
            if copy.is_object() && copy["by"] == p["syncedBy"] {
                copy["files"] = p["files"].clone()
            }
            s.extra["sync"]["receipts"][id][target]["files"] = json!(true);
        }
        Some("message.sync_failed") => {
            s.extra["sync"]["receipts"][required(p, "id")?][required(p, "target")?]["failed"] =
                json!(true);
        }
        _ => {}
    }
    Ok(())
}

pub fn replay(s: &mut State) -> Result<()> {
    let events = std::mem::take(&mut s.events);
    let result = events.iter().try_for_each(|event| fold(s, event));
    s.events = events;
    result
}
