//! Message log, channel indices, thread and feed projections, and timed writes.
//! All mutations run within the caller's board transaction.
use board_access::allowed;
use board_core::{Error, Request, Result, State, millis, now};
use serde_json::{Value, json};

pub mod legacy;
pub use legacy::replay_schedule;
mod mentions;
mod reads;
mod schedules;
mod typing;
mod views;
mod writes;
pub use board_core::{display_emoji, normalize_emoji};
pub use reads::{Filter, summaries, summary, watcher_event};
pub use views::{attachment_readable, project};
pub use writes::{change_import, import, mentions, post, prepare};

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(400, "invalid_request", msg)
}
fn conflict(code: &str, msg: impl Into<String>) -> Error {
    Error::new(409, code, msg)
}
fn hidden(id: &str) -> Error {
    Error::new(
        404,
        "message_not_found",
        format!("message not found: #{id}"),
    )
}
fn require(s: &State, r: &Request, ch: &str, action: &str) -> Result<()> {
    if allowed(s, r, ch, action) {
        Ok(())
    } else {
        Err(Error::new(
            403,
            "forbidden",
            format!("cannot {action} in {ch}"),
        ))
    }
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(format!("{key} must be a nonempty string")))
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn keys(v: &Value, names: &[&str]) -> Result<()> {
    if let Some(obj) = v.as_object()
        && let Some(bad) = obj.keys().find(|k| !names.contains(&k.as_str()))
    {
        return Err(invalid(format!("unknown field: {bad}")));
    }
    Ok(())
}
fn channel(v: &str) -> Result<&str> {
    if v.len() > 2048
        || !v.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
    {
        return Err(invalid("invalid channel path"));
    }
    Ok(v)
}
fn root_id(v: &Value) -> &str {
    v["re"].as_str().unwrap_or_else(|| string(&v["id"]))
}
fn seq(v: &Value) -> u64 {
    string(v).parse().unwrap_or(0)
}
fn owned(r: &Request, by: &Value) -> bool {
    by["principal"] == r.principal()
        && (r.actor() == r.principal()
            || by["actor"] == r.actor()
            || string(&by["actor"])
                .strip_prefix(r.actor())
                .is_some_and(|rest| rest.starts_with('/')))
}
pub fn lookup<'a>(s: &'a State, id: &str) -> Option<&'a Value> {
    s.messages.get(id).or_else(|| {
        if id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.messages
            .values()
            .find(|m| m["re"].is_null() && m["thread"] == id)
    })
}
fn read<'a>(s: &'a State, r: &Request, id: &str) -> Result<&'a Value> {
    lookup(s, id)
        .filter(|m| allowed(s, r, string(&m["channel"]), "read"))
        .ok_or_else(|| hidden(id))
}
fn answer(mut v: Value, mentions: Vec<Value>) -> Value {
    if !mentions.is_empty() {
        v["mentions"] = json!(mentions)
    }
    v
}
fn flag(r: &Request, key: &str) -> Result<bool> {
    match r.q(key) {
        None | Some("0" | "false") => Ok(false),
        Some("1" | "true") => Ok(true),
        _ => Err(invalid(format!("{key} must be true or false"))),
    }
}
fn check_wait(r: &Request) -> Result<()> {
    if r.q("wait")
        .is_some_and(|v| !v.parse::<f64>().is_ok_and(|n| (0.0..=300.).contains(&n)))
    {
        return Err(invalid("wait must be between 0 and 300 seconds"));
    }
    Ok(())
}

pub fn handle(s: &mut State, r: &Request) -> Result<Value> {
    let path: Vec<_> = r.path.trim_matches('/').split('/').collect();
    match (r.method.as_str(), path.as_slice()) {
        ("GET", ["channels"]) => reads::channels(s, r),
        ("POST", ["channels"]) => writes::create_channel(s, r),
        ("POST", ["channels", "rename"]) => writes::rename(s, r),
        ("GET", ["actors"]) => reads::actors(s, r),
        ("GET", ["threads"]) => reads::threads(s, r),
        ("GET", ["messages"]) => reads::messages(s, r),
        ("GET", ["messages", id]) => reads::thread(s, r, id),
        ("GET", ["posts", id]) => writes::posted(s, r, id),
        ("POST", ["messages"]) => writes::create(s, r, None, None),
        ("POST", ["messages", id, "typing"]) => typing::start(s, r, id),
        ("POST", ["messages", _, action])
            if matches!(*action, "edit" | "delete" | "reactions" | "labels") =>
        {
            writes::change(s, r, None)
        }
        ("GET", ["events"]) => reads::events(s, r),
        ("GET", ["typing"]) => typing::list(s, r),
        ("POST", ["schedules"]) => schedules::create(s, r),
        ("GET", ["schedules"]) => schedules::list(s, r),
        ("POST", ["schedules", id, "cancel"]) => schedules::cancel(s, r, id),
        _ => Err(Error::new(404, "not_found", "unknown message route")),
    }
}

pub fn tick(s: &mut State) {
    typing::expire(s);
    schedules::tick(s);
}
