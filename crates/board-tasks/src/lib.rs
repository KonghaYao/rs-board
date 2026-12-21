//! A task is a thread root with state, updated in the same store transaction as its events.
//! The public task never contains a credential. Only the active lease table holds a digest.
mod activity;
mod batch;
mod create;
mod leases;
mod query;
mod revision;
mod transition;
use transition::{Transition, change};

use board_access::allowed;
use board_core::{
    Claim, Error, Hold, Lease, Message, Request, Result, State, Task, TaskBatch, TaskPost,
    TaskState,
};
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

fn readable<'a>(s: &'a State, r: &Request, id: &str) -> Result<&'a Message> {
    s.messages
        .get(id)
        .filter(|m| allowed(s, r, &m.channel, "read"))
        .ok_or_else(|| {
            Error::new(
                404,
                "message_not_found",
                format!("message not found: #{id}"),
            )
        })
}

fn task_root<'a>(s: &'a State, r: &Request, id: &str) -> Result<(&'a Message, &'a Task)> {
    let msg = readable(s, r, id)?;
    let task = msg
        .task
        .as_ref()
        .ok_or_else(|| Error::new(404, "not_a_task", format!("#{id} isn't a task")))?;
    Ok((msg, task))
}

fn owns(s: &State, r: &Request, root: &Message, task: &Task) -> Result<()> {
    let channel = &root.channel;
    if allowed(s, r, channel, "manage")
        || (task.owner == r.principal()
            && (r.principal() == r.actor()
                || task.by == r.actor()
                || task
                    .by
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
            root.id
        ),
    ))
}

fn assignee(owner: &str, value: &Value) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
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
        return Ok(Some(actor.to_owned()));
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

fn note(body: &Value, field: &str) -> Result<String> {
    let value = str_of(&body[field]);
    if value.trim().is_empty() || value.contains('\0') {
        return Err(bad(format!("{field}: it is empty or invalid")));
    }
    if value.encode_utf16().count() > 1000 {
        return Err(bad(format!(
            "{field}: a task's {field} is at most 1,000 characters"
        )));
    }
    Ok(value.to_owned())
}

fn completed(s: &State, ids: &[String]) -> bool {
    ids.iter().all(|id| {
        s.messages
            .get(id)
            .and_then(|m| m.task.as_ref())
            .is_some_and(|t| t.state == TaskState::Completed)
    })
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
        let (_, task) = task_root(s, r, id).map_err(|_| missing())?;
        if task.state == TaskState::Canceled {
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
    let mut from: HashMap<_, _> = added.iter().map(|i| (i, i)).collect();
    let mut level: Vec<_> = added.iter().collect();
    while !level.is_empty() {
        let mut next = Vec::new();
        for at in level {
            let Some(m) = s.messages.get(at) else {
                continue;
            };
            let Some(task) = &m.task else { continue };
            if task.state == TaskState::Completed && allowed(s, r, &m.channel, "read") {
                continue;
            }
            let first = from[at];
            for dep in &task.needs {
                if dep == id {
                    return Err(invalid_needs(format!(
                        "#{first} waits for #{id} already: they would wait for each other"
                    )));
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = from.entry(dep) {
                    entry.insert(first);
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

fn ready_dependents(s: &mut State, id: &str) {
    let mut pending = Vec::new();
    for (key, m) in &s.messages {
        let Some(task) = &m.task else { continue };
        if task.state == TaskState::Waiting
            && !m.deleted
            && task.needs.iter().any(|d| d == id)
            && completed(s, &task.needs)
        {
            pending.push(key.clone());
        }
    }
    pending.sort_unstable_by_key(|k| index(k));
    for waiting in pending {
        change(s, &waiting, Transition::Ready, None);
    }
}

fn finished(id: &str, state: TaskState) -> Error {
    conflict("task_finished", format!("#{id} is {state}"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    Claim,
    Renew,
    Release,
    Complete,
    Fail,
    Block,
    Unblock,
    Reopen,
    Revise,
    Assign,
    Needs,
    Cancel,
}

impl Action {
    fn parse(raw: &str) -> Result<Self> {
        Ok(match raw {
            "claim" => Self::Claim,
            "renew" => Self::Renew,
            "release" => Self::Release,
            "complete" => Self::Complete,
            "fail" => Self::Fail,
            "block" => Self::Block,
            "unblock" => Self::Unblock,
            "reopen" => Self::Reopen,
            "revise" => Self::Revise,
            "assign" => Self::Assign,
            "needs" => Self::Needs,
            "cancel" => Self::Cancel,
            _ => return Err(unknown()),
        })
    }
}

fn update(s: &mut State, r: &Request, id: &str, action: Action) -> Result<Value> {
    let b = &r.body;
    let (root, t) = task_root(s, r, id)?;
    let state = t.state;
    let proof = b.get("token").is_some();
    if action == Action::Block && proof != b.get("epoch").is_some() {
        return Err(bad(
            "a claim is its `epoch` and its `token`: pass both, or neither",
        ));
    }
    match action {
        Action::Revise => owns(s, r, root, t)?,
        Action::Claim => require(s, r, &root.channel, "label")?,
        Action::Renew | Action::Release | Action::Complete | Action::Fail => {
            leases::fenced(s, id, t, b)?
        }
        Action::Block if proof => leases::fenced(s, id, t, b)?,
        Action::Block
        | Action::Unblock
        | Action::Reopen
        | Action::Assign
        | Action::Needs
        | Action::Cancel => {
            owns(s, r, root, t)?;
            match state {
                TaskState::Completed | TaskState::Canceled => return Err(finished(id, state)),
                TaskState::Failed if !matches!(action, Action::Reopen | Action::Cancel) => {
                    return Err(finished(id, state));
                }
                TaskState::Failed
                | TaskState::Claimed
                | TaskState::Blocked
                | TaskState::Ready
                | TaskState::Waiting => {}
            }
        }
    }
    let transition = match action {
        Action::Claim => return leases::claim(s, r, id),
        Action::Renew => return leases::renew(s, r, id),
        Action::Release => Some(Transition::Released),
        Action::Complete => Some(Transition::Completed(
            b.get("result").map(|_| note(b, "result")).transpose()?,
        )),
        Action::Fail => Some(Transition::Failed(note(b, "reason")?)),
        Action::Cancel => Some(Transition::Canceled(note(b, "reason")?)),
        Action::Block => {
            let reason = note(b, "reason")?;
            let kind = b.get("kind").map(str_of);
            if let Some(k) = kind {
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
            if !proof && state == TaskState::Claimed && !leases::lapsed(s, id, t) {
                return Err(conflict(
                    "task_claimed",
                    format!(
                        "#{id} is claimed until {}: only its claim holds it",
                        leases::deadline(t)
                    ),
                ));
            }
            if state == TaskState::Blocked {
                let reason = t.blocked.as_ref().map_or("", |h| h.reason.as_str());
                return Err(conflict(
                    "task_blocked",
                    format!("#{id} is held already: {reason}"),
                ));
            }
            Some(Transition::Blocked(Hold {
                kind: kind.map(str::to_owned),
                reason,
                ..Default::default()
            }))
        }
        Action::Unblock => (state == TaskState::Blocked).then_some(Transition::Unblocked),
        Action::Revise => return revision::revise(s, r, id),
        Action::Reopen => (state == TaskState::Failed).then(|| Transition::Reopened {
            ready: completed(s, &t.needs),
        }),
        Action::Assign => {
            let actor = b
                .get("for")
                .ok_or_else(|| bad("for: expected an actor or null"))?;
            let assigned = assignee(&t.owner, actor)?;
            (t.assignee != assigned).then_some(Transition::Assigned(assigned))
        }
        Action::Needs => {
            if b.get("needs").is_none() {
                return Err(bad("needs: expected task IDs"));
            }
            if state == TaskState::Claimed && !leases::lapsed(s, id, t) {
                return Err(conflict(
                    "task_claimed",
                    format!(
                        "#{id} is claimed until {}: what it needs changes once no one holds it",
                        leases::deadline(t)
                    ),
                ));
            }
            let new = needs(s, r, b, Some(id), false)?;
            let added: Vec<_> = new
                .iter()
                .filter(|dep| !t.needs.contains(dep))
                .cloned()
                .collect();
            if added.is_empty() && t.needs.len() == new.len() {
                None
            } else {
                acyclic(s, r, id, &added)?;
                if state == TaskState::Claimed {
                    s.seen(r);
                    leases::expire(s, id);
                }
                Some(Transition::NeedsChanged(new))
            }
        }
    };
    if let Some(transition) = transition {
        change(s, id, transition, Some(r));
        match action {
            Action::Complete => ready_dependents(s, id),
            Action::Unblock | Action::Needs => {
                if let Some(t) = &s.messages[id].task
                    && t.state == TaskState::Waiting
                    && completed(s, &t.needs)
                {
                    change(s, id, Transition::Ready, None);
                }
            }
            _ => {}
        }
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
        ("GET", ["tasks", "activity"]) => activity::list(s, r),
        ("POST", ["tasks"]) => create::one(s, r),
        ("POST", ["tasks", "batch"]) => create::batch(s, r),
        ("GET", ["tasks", "batch", id]) => create::landed(s, r, id, r.q("request")),
        ("POST", ["tasks", "claim"]) => leases::next(s, r),
        ("POST", ["tasks", id, op]) => update(s, r, id, Action::parse(op)?),
        _ => Err(unknown()),
    }
}
