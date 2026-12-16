//! Delivery is split into a short transaction that claims a job, a provider
//! call with no storage lock held, and a transaction committing its receipt.
use super::*;
use board_core::millis;
use std::collections::HashSet;
const PRINCIPAL: &str = "board:sync";

fn enqueue(s: &mut State, config: &Value, event: &Value, message: &Value, target: &str) {
    let key = key_of(target);
    let options = &config[key];
    if options.is_null()
        || matches!(
            options["platform"].as_str().unwrap_or(key),
            "plain" | "jira"
        )
    {
        return;
    }
    let id = message["id"].as_str().unwrap_or_default();
    let posting = matches!(
        event["type"].as_str(),
        Some("message.posted" | "thread.synced")
    );
    if posting
        && (message["origin"]["thread"] == target
            || message["from"] == key
            || message["deleted"] == true
            || message["noSync"] == true
            || s.extra["sync"]["copies"][id][target].is_object())
    {
        return;
    }
    if !posting && event["payload"]["from"] == key {
        return;
    }
    let queue = &mut s.extra["sync"]["outbox"];
    if !queue.is_array() {
        *queue = json!([])
    }
    let queue = queue.as_array_mut().unwrap();
    if posting
        && queue.iter().any(|row| {
            row["target"] == target && row["id"] == id && row["event"] == "message.posted"
        })
    {
        return;
    }
    let kind = if posting {
        "message.posted"
    } else {
        event["type"].as_str().unwrap_or_default()
    };
    queue.push(json!({"id":id,"thread":message["thread"],"event":kind,"emoji":event["payload"]["emoji"],"key":key,"target":target,"attempt":0,"until":0}));
}
fn backfill(s: &mut State, cfg: &Value, e: &Value, thread: &str, target: &str) {
    let mut messages: Vec<_> = s
        .messages
        .values()
        .filter(|v| v["thread"] == thread)
        .cloned()
        .collect();
    messages.sort_by_key(|v| v["id"].as_str().and_then(|id| id.parse::<u64>().ok()));
    if messages
        .first()
        .is_none_or(|m| m["noSync"] == true || m["deleted"] == true)
    {
        return;
    }
    for msg in messages {
        enqueue(s, cfg, e, &msg, target)
    }
}
/// Observe writes since the given sequence, including scheduled posts.
pub fn observe(s: &mut State, _r: &Request, start: u64) -> Result<()> {
    if start == s.seq {
        return Ok(());
    }
    let cfg = config(s);
    let Some(options) = cfg.as_object().filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    let mut events: Vec<_> = s
        .events
        .iter()
        .rev()
        .take_while(|e| {
            e["id"]
                .as_str()
                .and_then(|id| id.parse::<u64>().ok())
                .is_some_and(|n| n > start)
        })
        .cloned()
        .collect();
    events.reverse();
    let by = Request::default().as_user(PRINCIPAL, None).by;
    for event in &events {
        let payload = &event["payload"];
        let kind = event["type"].as_str().unwrap_or_default();
        if kind == "thread.synced" {
            if payload["kind"] == "channel" {
                backfill(
                    s,
                    &cfg,
                    event,
                    required(payload, "thread")?,
                    required(payload, "target")?,
                );
            }
            continue;
        }
        if !matches!(
            kind,
            "message.posted"
                | "message.edited"
                | "message.deleted"
                | "reaction.added"
                | "reaction.removed"
        ) {
            continue;
        }
        let msg = &event["message"];
        let Some(thread) = msg["thread"].as_str() else {
            continue;
        };
        let Some(id) = msg["id"].as_str() else {
            continue;
        };
        let root = msg["re"].as_str().unwrap_or(id);
        if msg["noSync"] == true || s.messages.get(root).is_some_and(|m| m["noSync"] == true) {
            continue;
        }
        if kind == "message.posted" && msg["re"].is_null() {
            for (key, settings) in options {
                if !matches!(
                    settings["platform"].as_str().unwrap_or(key),
                    "slack" | "linear"
                ) || msg["from"] == *key
                {
                    continue;
                }
                for (name, channel) in settings["channels"].as_object().into_iter().flatten() {
                    if msg["channel"] != *channel && msg["channel"] != channel["channel"] {
                        continue;
                    }
                    let target = format!("{key}:{name}");
                    if msg["origin"]["channel"] == target {
                        continue;
                    }
                    let kind = if is_thread(&target) {
                        "thread"
                    } else {
                        "channel"
                    };
                    if receipts::attach(s, &by, thread, &target, kind, "config", true)?
                        && kind == "channel"
                    {
                        backfill(s, &cfg, event, thread, &target);
                    }
                }
            }
            continue;
        }
        let targets = s.extra["sync"]["threads"][thread]["targets"].clone();
        for target in strings(&targets) {
            enqueue(s, &cfg, event, msg, target)
        }
    }
    Ok(())
}

fn job(s: &State, row: &Value, options: &Value) -> Option<Value> {
    let id = row["id"].as_str()?;
    let target = row["target"].as_str()?;
    let thread = row["thread"].as_str()?;
    let key = row["key"].as_str()?;
    let message = s.messages.get(id)?;
    if options.is_null() || message["noSync"] == true {
        return None;
    }
    let external = &s.extra["sync"]["threads"][thread]["external"][target];
    let copies = &s.extra["sync"]["copies"][id];
    let copy = copies
        .get(target)
        .or_else(|| external.as_str().and_then(|t| copies.get(t)))
        .unwrap_or(&Value::Null);
    let place = if row["event"] == "message.posted" {
        if copy.is_object() || message["deleted"] == true {
            return None;
        }
        if message["re"].is_null() {
            target
        } else {
            let replying_to = message["replyTo"]
                .as_str()
                .and_then(|other| s.extra["sync"]["copies"][other][target]["thread"].as_str());
            replying_to.or_else(|| external.as_str())?
        }
    } else {
        if matches!(row["event"].as_str(), Some("message.edited" | "files"))
            && message["deleted"] == true
        {
            return None;
        }
        copy["thread"].as_str()?
    };
    let mut job = row.clone();
    job["message"] = message.clone();
    if let Some(text) = message["text"].as_str().filter(|s| s.contains("@[")) {
        let mention = regex::Regex::new(r"@\[([^\]\s]+)\]").unwrap();
        let rendered = mention.replace_all(text, |m: &regex::Captures<'_>| {
            let actor = &m[1];
            if actor.starts_with(&format!("{key}:user:"))
                && options["platform"].as_str().unwrap_or(key) == "slack"
            {
                return m[0].to_string();
            }
            if let Some(name) = s.actors.get(actor).and_then(|p| p["name"].as_str()) {
                return name.to_owned();
            }
            if actor.contains('@') {
                return actor.to_owned();
            }
            m[0].to_string()
        });
        job["message"]["text"] = json!(rendered);
    }
    job["copy"] = copy.clone();
    job["place"] = json!(place);
    job["options"] = options.clone();
    job["platform"] = json!(options["platform"].as_str().unwrap_or(key));
    Some(job)
}

/// Only the oldest pending delivery for each target and thread may run.
pub fn lease(s: &mut State) -> Option<Value> {
    if s.extra["sync"]["outbox"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        return None;
    }
    let cfg = config(s);
    let now = millis();
    let mut seen = HashSet::new();
    let mut index = 0;
    while let Some(row) = s.extra["sync"]["outbox"].get(index) {
        let lane = (
            row["thread"].as_str()?.to_string(),
            row["target"].as_str()?.to_string(),
        );
        if seen.contains(&lane) {
            index += 1;
            continue;
        }
        if row["until"].as_i64().is_some_and(|at| at > now) {
            seen.insert(lane);
            index += 1;
            continue;
        }
        let selected = job(s, row, &cfg[row["key"].as_str()?]);
        let queue = s.extra["sync"]["outbox"].as_array_mut()?;
        if let Some(mut job) = selected {
            let lease = hex::encode(rand::random::<[u8; 16]>());
            queue[index]["lease"] = json!(lease);
            queue[index]["until"] = json!(now + inbox::LEASE_MS);
            job["lease"] = json!(lease);
            return Some(job);
        }
        queue.remove(index);
    }
    None
}
pub fn deliver(job: &Value) -> Result<Value> {
    providers::send(job)
}

/// Uploading attachments is a separate job so a failed upload never re-posts the text.
pub fn deliver_with_files(job: &Value, get: impl FnMut(&str) -> Result<Vec<u8>>) -> Result<Value> {
    if job["event"] != "files" {
        return deliver(job);
    }
    match providers::upload(job, get) {
        Err(_) if job["attempt"].as_u64().unwrap_or_default() >= 4 => {
            let mut note = job.clone();
            note["event"] = json!("message.edited");
            note["noteFiles"] = json!(true);
            providers::send(&note)?;
            Ok(Value::Null)
        }
        outcome => outcome,
    }
}

/// A stale completion cannot settle a lease issued to another worker.
pub fn settle(s: &mut State, job: &Value, result: Result<Value>) -> Result<()> {
    let Some(queue) = s.extra["sync"]["outbox"].as_array_mut() else {
        return Ok(());
    };
    let Some(index) = queue
        .iter()
        .position(|row| row["lease"] == job["lease"] && row["lease"].is_string())
    else {
        return Ok(());
    };
    let files = job["event"] == "files";
    if job["event"] != "message.posted" && !files {
        queue.remove(index);
        return Ok(());
    }
    let attempt = job["attempt"].as_u64().unwrap_or_default() + 1;
    let mut body = json!({"message":job["id"],"target":job["target"]});
    match result {
        Ok(value) if files => {
            body["kind"] = json!("files");
            body["files"] = value;
        }
        Ok(mut value) => {
            body["kind"] = json!("message");
            if let Some(files) = value.as_object_mut().and_then(|map| map.remove("files")) {
                body["files"] = files
            }
            body["external"] = value;
        }
        Err(_) if attempt < 5 => {
            queue[index]["attempt"] = json!(attempt);
            queue[index]["lease"] = Value::Null;
            queue[index]["until"] = json!(millis() + (1000i64 << (attempt - 1)));
            return Ok(());
        }
        Err(error) => {
            body["kind"] = json!("failed");
            body["error"] = json!(error.message);
        }
    }
    let mut done = queue.remove(index);
    if body["kind"] == "message"
        && job["platform"] == "slack"
        && job["message"]["attachments"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        && body.get("files").is_none()
    {
        done["event"] = json!("files");
        done["attempt"] = json!(0);
        done["until"] = json!(0);
        done["lease"] = Value::Null;
        queue.insert(index, done);
    }
    let request = Request::new("POST", "/sync/receipts")
        .as_user(PRINCIPAL, None)
        .with_body(body);
    receipts::record(s, &request, true)?;
    Ok(())
}

/// Target resolution is local. The provider calls happen after the board commits typing.
pub struct Typing {
    destinations: Vec<(String, Value)>,
    status: Option<String>,
}
impl Typing {
    pub fn new(s: &State, r: &Request) -> Self {
        let cfg = config(s);
        let id = r
            .path
            .trim_matches('/')
            .split('/')
            .nth(1)
            .unwrap_or_default();
        let mut destinations = Vec::new();
        let mut seen = HashSet::new();
        if let Some(thread) = board_messages::lookup(s, id).and_then(|m| m["thread"].as_str()) {
            for (_, place) in s.extra["sync"]["threads"][thread]["external"]
                .as_object()
                .into_iter()
                .flatten()
            {
                if let Some(external) = place.as_str()
                    && seen.insert(external)
                    && let Some(options) = cfg.get(key_of(external))
                {
                    destinations.push((external.to_owned(), options.clone()));
                }
            }
        }
        Self {
            destinations,
            status: r.body["status"].as_str().map(str::to_owned),
        }
    }
    pub fn send(self) -> Value {
        let mut targets = Vec::new();
        for (external, options) in self.destinations {
            if providers::typing(&options, &external, self.status.as_deref()).is_ok() {
                targets.push(external)
            }
        }
        json!({"targets":targets})
    }
}
