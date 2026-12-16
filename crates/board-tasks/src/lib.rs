//! A task is a thread root with state, updated in the same store transaction as its events.
//! The public task never contains a credential. Only the active lease table holds a digest.
mod batch;
mod create;
mod leases;
mod query;

use board_access::allowed;
use board_core::{Error, Request, Result, State};
pub use leases::tick;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const MAX_WALK: usize = 500;
const MAX_NEEDS: usize = 20;
const MAX_BATCH: usize = 100;

fn bad(message: impl Into<String>) -> Error {
    Error::new(400, "invalid_request", message)
}

fn invalid_needs(message: impl Into<String>) -> Error {
    Error::new(400, "invalid_needs", format!("needs: {}", message.into()))
}

fn duplicate() -> Error {
    Error::new(
        409,
        "duplicate_id",
        "that id was already used for a different write",
    )
}

fn conflict(code: &str, msg: impl Into<String>) -> Error {
    Error::new(409, code, msg)
}

fn str_of(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn index(value: &str) -> Option<u64> {
    if value.len() > 16
        || (value.starts_with('0') && value.len() > 1)
        || !value.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    value.parse().ok()
}

fn channel_of(msg: &Value) -> &str {
    str_of(&msg["channel"])
}

fn require(s: &State, r: &Request, channel: &str, action: &str) -> Result<()> {
    if allowed(s, r, channel, action) {
        return Ok(());
    }
    Err(Error::new(
        403,
        "forbidden",
        format!("this token can't {action} in {channel}"),
    ))
}

fn readable<'a>(s: &'a State, r: &Request, id: &str) -> Result<&'a Value> {
    s.messages
        .get(id)
        .filter(|m| allowed(s, r, channel_of(m), "read"))
        .ok_or_else(|| {
            Error::new(
                404,
                "message_not_found",
                format!("message not found: #{id}"),
            )
        })
}

fn task_root<'a>(s: &'a State, r: &Request, id: &str) -> Result<&'a Value> {
    let msg = readable(s, r, id)?;
    if !msg["task"].is_object() {
        return Err(Error::new(404, "not_a_task", format!("#{id} isn't a task")));
    }
    Ok(msg)
}

fn owns(s: &State, r: &Request, root: &Value) -> Result<()> {
    let channel = channel_of(root);
    let task = &root["task"];
    if allowed(s, r, channel, "manage")
        || (task["owner"] == r.principal()
            && (r.principal() == r.actor()
                || task["by"] == r.actor()
                || str_of(&task["by"])
                    .strip_prefix(r.actor())
                    .is_some_and(|rest| rest.starts_with('/') && !rest.contains(':')))
            && (allowed(s, r, channel, "post") || allowed(s, r, channel, "label")))
    {
        return Ok(());
    }
    Err(Error::new(
        403,
        "task_not_owned",
        format!(
            "#{} is someone else's task: its owner as itself, the profile that made it, or manage in {channel}, changes it",
            str_of(&root["id"])
        ),
    ))
}

fn assignee(owner: &str, value: &Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let actor = str_of(value);
    if actor.encode_utf16().count() > 256 {
        return Err(bad("for: actor IDs have at most 256 characters"));
    }
    let profile = actor
        .strip_prefix(owner)
        .and_then(|p| p.strip_prefix('+'))
        .unwrap_or("");
    let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if profile.len() <= 128
        && profile.split('/').enumerate().all(|(i, part)| {
            let b = part.as_bytes();
            if i == 0 {
                b.first().is_some_and(u8::is_ascii_lowercase)
                    && b.iter().all(|&c| alnum(c) || c == b'-')
            } else {
                b.first().is_some_and(|&c| alnum(c))
                    && b.last().is_some_and(|&c| alnum(c))
                    && b.iter().all(|&c| alnum(c) || matches!(c, b'-' | b'_'))
            }
        })
    {
        return Ok(());
    }
    Err(bad(format!(
        "for: a task is assigned to one of its owner's profiles, {owner}+<profile>, got {actor}"
    )))
}

fn valid_kind(kind: &str) -> bool {
    kind.as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && kind.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
}

fn note(body: &Value, field: &str) -> Result<()> {
    if field == "result" && body.get(field).is_none() {
        return Ok(());
    }
    let value = str_of(&body[field]);
    if value.trim().is_empty() || value.contains('\0') {
        return Err(bad(format!("{field}: it is empty or invalid")));
    }
    if value.encode_utf16().count() > 1000 {
        return Err(bad(format!(
            "{field}: a task's {field} is at most 1,000 characters"
        )));
    }
    Ok(())
}

fn completed(s: &State, ids: &[String]) -> bool {
    ids.iter().all(|id| {
        s.messages
            .get(id)
            .is_some_and(|m| m["task"]["state"] == "completed")
    })
}

fn prerequisites(task: &Value) -> Vec<String> {
    task["needs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|id| str_of(id).to_owned())
        .collect()
}

/// Parse the outside edges, revealing nothing about unreadable tasks.
fn needs(
    s: &State,
    r: &Request,
    row: &Value,
    own: Option<&str>,
    batched: bool,
) -> Result<Vec<String>> {
    let Some(raw) = row.get("needs") else {
        return Ok(vec![]);
    };
    let refs = raw
        .as_array()
        .ok_or_else(|| bad("needs: expected an array"))?;
    let mut ids = vec![];
    let mut keys = HashSet::new();
    for v in refs {
        if let Some(id) = v.as_str() {
            if id.is_empty() || id.encode_utf16().count() > 128 {
                return Err(bad("needs: invalid message reference"));
            }
            if !ids.iter().any(|x| x == id) {
                ids.push(id.to_owned());
            }
        } else if batched
            && v.as_object().is_some_and(|o| o.len() == 1)
            && v["key"]
                .as_str()
                .is_some_and(|k| !k.is_empty() && !k.contains('\0'))
        {
            keys.insert(str_of(&v["key"]));
        } else {
            return Err(bad("needs: expected a task ID or batch key"));
        }
        if ids.len() + keys.len() > MAX_NEEDS {
            return Err(bad(format!(
                "needs: a task waits for at most {MAX_NEEDS} tasks"
            )));
        }
    }
    for id in &ids {
        if own == Some(id.as_str()) {
            return Err(invalid_needs(format!(
                "#{id} is the task itself: it can't wait for itself"
            )));
        }
        let missing = || invalid_needs(format!("#{id} isn't a task"));
        if index(id).unwrap_or(0) == 0 {
            return Err(missing());
        }
        let task = task_root(s, r, id).map_err(|_| missing())?;
        if task["task"]["state"] == "canceled" {
            return Err(invalid_needs(format!(
                "#{id} was canceled: it can never complete"
            )));
        }
    }
    Ok(ids)
}

/// Only newly added edges can close a cycle. A completed readable subtree cannot
/// depend on an unfinished root. Never use hidden completion to shorten the walk.
fn acyclic(s: &State, r: &Request, id: &str, added: &[String]) -> Result<()> {
    let mut from: HashMap<_, _> = added.iter().map(|i| (i.clone(), i)).collect();
    let mut level = added.to_vec();
    while !level.is_empty() {
        let mut next = Vec::new();
        for at in level {
            let Some(m) = s.messages.get(&at) else {
                continue;
            };
            if m["task"]["state"] == "completed" && allowed(s, r, channel_of(m), "read") {
                continue;
            }
            let first = from[&at];
            for dep in prerequisites(&m["task"]) {
                if dep == id {
                    return Err(invalid_needs(format!(
                        "#{first} waits for #{id} already: they would wait for each other"
                    )));
                }
                if !from.contains_key(&dep) {
                    from.insert(dep.clone(), first);
                    next.push(dep);
                }
            }
        }
        if from.len() > MAX_WALK {
            return Err(invalid_needs(format!(
                "#{} has more than {MAX_WALK} tasks behind it and the others: too many to check that none waits for #{id}",
                added[0]
            )));
        }
        level = next;
    }
    Ok(())
}

/// Apply one event to the root before taking its event snapshot. Only the version
/// changes, so editing text still uses the original message revision.
fn change(
    s: &mut State,
    id: &str,
    kind: &str,
    patch: Value,
    mut payload: Value,
    actor: Option<&Request>,
) {
    // Record the writer only if an event is committed. An idempotent no-op
    // must leave the log untouched, even for a previously unseen profile.
    let by = match actor {
        Some(request) => {
            s.seen(request);
            &request.by
        }
        None => &Value::Null,
    };
    let m = s
        .messages
        .get_mut(id)
        .expect("task change must have a root");
    for (key, value) in patch.as_object().expect("task patch is an object") {
        m["task"][key] = value.clone();
    }
    if m["deleted"] != true {
        m["labels"]["board.task"] = m["task"]["state"].clone();
    }
    m["version"] = json!(s.seq + 1);
    payload["id"] = json!(id);
    payload["thread"] = m["thread"].clone();
    if !by.is_null() {
        payload["by"] = by.clone();
    }
    if m["task"]["state"] != "claimed"
        && let Some(leases) = s.extra["tasks"]["leases"].as_object_mut()
    {
        leases.remove(id);
    }
    s.emit(kind, payload, by);
}

fn ready(s: &mut State, id: &str) {
    let who = s.messages[id]["task"]["for"].clone();
    change(
        s,
        id,
        "task.ready",
        json!({"state":"ready"}),
        json!({"for":who}),
        None,
    );
}

fn ready_dependents(s: &mut State, id: &str) {
    let mut pending = Vec::new();
    for (key, m) in &s.messages {
        if m["task"]["state"] != "waiting" || m["deleted"] == true {
            continue;
        }
        let deps = prerequisites(&m["task"]);
        if deps.iter().any(|d| d == id) && completed(s, &deps) {
            pending.push(key.clone());
        }
    }
    pending.sort_unstable_by_key(|k| index(k));
    for waiting in pending {
        ready(s, &waiting);
    }
}

fn finished(id: &str, state: &str) -> Error {
    conflict("task_finished", format!("#{id} is {state}"))
}

fn update(s: &mut State, r: &Request, id: &str, action: &str) -> Result<Value> {
    let b = &r.body;
    let root = task_root(s, r, id)?;
    let t = &root["task"];
    let state = str_of(&t["state"]);
    let by = &r.by;
    if action == "claim" {
        require(s, r, channel_of(root), "label")?;
        return leases::claim(s, r, id);
    }
    let proof = b.get("token").is_some();
    if action == "block" && (proof != b.get("epoch").is_some()) {
        return Err(bad(
            "a claim is its `epoch` and its `token`: pass both, or neither",
        ));
    }
    if matches!(action, "complete" | "release" | "renew" | "fail") || (action == "block" && proof) {
        leases::fenced(s, id, b)?;
    } else {
        owns(s, r, root)?;
        if matches!(state, "completed" | "canceled")
            || (state == "failed" && !matches!(action, "reopen" | "cancel"))
        {
            return Err(finished(id, state));
        }
    }
    let epoch = &t["epoch"];
    let settle = json!({"epoch":epoch});
    match action {
        "renew" => return leases::renew(s, r, id),
        "release" => change(
            s,
            id,
            "task.released",
            json!({"state":"ready","claim":null}),
            settle,
            Some(r),
        ),
        "complete" => {
            note(b, "result")?;
            change(
                s,
                id,
                "task.completed",
                json!({"state":"completed","claim":null,"result":b["result"]}),
                json!({"epoch":epoch,"result":b["result"]}),
                Some(r),
            );
            ready_dependents(s, id);
        }
        "fail" => {
            note(b, "reason")?;
            change(
                s,
                id,
                "task.failed",
                json!({"state":"failed","claim":null,"reason":b["reason"]}),
                json!({"epoch":epoch,"reason":b["reason"]}),
                Some(r),
            );
        }
        "block" => {
            note(b, "reason")?;
            if let Some(v) = b.get("kind") {
                let k = str_of(v);
                if k == "edited" {
                    return Err(bad(
                        "`edited` is the board's own kind, for a task whose root someone else edited: name another",
                    ));
                }
                if k.len() > 64 || !valid_kind(k) {
                    return Err(bad(
                        "kind: a kind is up to 64 lowercase letters, numbers, and _.-",
                    ));
                }
            }
            if !proof && state == "claimed" && !leases::lapsed(s, id) {
                return Err(conflict(
                    "task_claimed",
                    format!(
                        "#{id} is claimed until {}: only its claim holds it",
                        str_of(&t["claim"]["until"])
                    ),
                ));
            }
            if state == "blocked" {
                return Err(conflict(
                    "task_blocked",
                    format!("#{id} is held already: {}", str_of(&t["blocked"]["reason"])),
                ));
            }
            let hold = json!({"kind":b["kind"],"reason":b["reason"]});
            change(
                s,
                id,
                "task.blocked",
                json!({"state":"blocked","claim":null,"blocked":hold}),
                hold,
                Some(r),
            );
        }
        "unblock" if state == "blocked" => {
            let deps = prerequisites(t);
            let next = if deps.is_empty() { "ready" } else { "waiting" };
            change(
                s,
                id,
                "task.unblocked",
                json!({"state":next,"blocked":null}),
                json!({}),
                Some(r),
            );
            if !deps.is_empty() && completed(s, &deps) {
                ready(s, id);
            }
        }
        "reopen" if state == "failed" => change(
            s,
            id,
            "task.reopened",
            json!({"state":"ready","reason":null}),
            json!({}),
            Some(r),
        ),
        "unblock" | "reopen" => {}
        "assign" => {
            let actor = b
                .get("for")
                .ok_or_else(|| bad("for: expected an actor or null"))?;
            assignee(str_of(&t["owner"]), actor)?;
            if t["for"] != *actor {
                change(
                    s,
                    id,
                    "task.assigned",
                    json!({"for":actor,"assignedBy":by}),
                    json!({"for":actor}),
                    Some(r),
                );
            }
        }
        "needs" => {
            if b.get("needs").is_none() {
                return Err(bad("needs: expected task IDs"));
            }
            if state == "claimed" && !leases::lapsed(s, id) {
                return Err(conflict(
                    "task_claimed",
                    format!(
                        "#{id} is claimed until {}: what it needs changes once no one holds it",
                        str_of(&t["claim"]["until"])
                    ),
                ));
            }
            let new = needs(s, r, b, Some(id), false)?;
            let old = prerequisites(t);
            let added: Vec<_> = new
                .iter()
                .filter(|dep| !old.contains(dep))
                .cloned()
                .collect();
            if !added.is_empty() || old.len() != new.len() {
                acyclic(s, r, id, &added)?;
                let blocked = state == "blocked";
                if state == "claimed" {
                    s.seen(r);
                    leases::expire(s, id);
                }
                let next = if blocked {
                    "blocked"
                } else if new.is_empty() {
                    "ready"
                } else {
                    "waiting"
                };
                let setter = if new.is_empty() { &Value::Null } else { by };
                change(
                    s,
                    id,
                    "task.needs_changed",
                    json!({"state":next,"needs":new,"needsBy":setter}),
                    json!({"needs":new}),
                    Some(r),
                );
                if !blocked && !new.is_empty() && completed(s, &new) {
                    ready(s, id);
                }
            }
        }
        "cancel" => {
            note(b, "reason")?;
            change(
                s,
                id,
                "task.canceled",
                json!({"state":"canceled","reason":b["reason"],"claim":null,"blocked":null}),
                json!({"reason":b["reason"]}),
                Some(r),
            );
        }
        _ => return Err(unknown()),
    }
    Ok(json!({"task":s.messages[id]}))
}

fn unknown() -> Error {
    Error::new(404, "not_found", "unknown task route")
}

/// One request, under the storage layer's write transaction. A waiting claim is
/// retried by the HTTP layer outside that transaction to allow other writers in.
pub fn handle(s: &mut State, r: &Request) -> Result<Value> {
    let parts: Vec<&str> = r.path.trim_matches('/').split('/').collect();
    match (r.method.as_str(), parts.as_slice()) {
        ("GET", ["tasks"]) => query::list(s, r),
        ("POST", ["tasks"]) => create::one(s, r),
        ("POST", ["tasks", "batch"]) => create::batch(s, r),
        ("GET", ["tasks", "batch", id]) => create::landed(s, r, id, r.q("request")),
        ("POST", ["tasks", "claim"]) => leases::next(s, r),
        (
            "POST",
            [
                "tasks",
                id,
                op @ ("claim" | "renew" | "release" | "complete" | "fail" | "block" | "unblock"
                | "reopen" | "assign" | "needs" | "cancel"),
            ],
        ) => update(s, r, id, op),
        _ => Err(unknown()),
    }
}
