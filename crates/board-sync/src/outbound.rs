//! Delivery is split into a short transaction that claims a job, a provider
//! call with no storage lock held, and a transaction committing its receipt.
use super::*;
use backon::{BackoffBuilder, ExponentialBuilder};
use board_core::millis;
use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};
const PRINCIPAL: &str = "board:sync";
const BACKOFF_MIN: Duration = Duration::from_millis(1000);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const RETRY_AFTER_MAX_MS: u64 = 5 * 60 * 1000;

fn backoff_delay(attempt: u64) -> Duration {
    let mut backoff = ExponentialBuilder::default()
        .with_min_delay(BACKOFF_MIN)
        .with_max_delay(BACKOFF_MAX)
        .with_factor(2.0)
        .with_jitter()
        .without_max_times()
        .build();
    let mut delay = backoff.next().unwrap_or(BACKOFF_MIN);
    for _ in 1..attempt.max(1) {
        delay = backoff.next().unwrap_or(delay);
    }
    delay
}

fn retry_delay(attempt: u64, error: &Error) -> Duration {
    if let Some(ms) = error.details.get("retryAfterMs").and_then(Value::as_u64) {
        return Duration::from_millis(ms.min(RETRY_AFTER_MAX_MS));
    }
    backoff_delay(attempt)
}

fn enqueue(sync: &mut Value, config: &Value, event: &Event, message: &Message, target: &str) {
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
    let id = message.id.as_str();
    let posting = matches!(
        event.kind,
        EventKind::MessagePosted | EventKind::ThreadSynced
    );
    if posting
        && (message.origin["thread"] == target
            || message.from.as_deref() == Some(key)
            || message.deleted
            || message.no_sync
            || sync["copies"][id][target].is_object())
    {
        return;
    }
    if !posting && event.payload["from"] == key {
        return;
    }
    let queue = &mut sync["outbox"];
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
        &EventKind::MessagePosted
    } else {
        &event.kind
    };
    queue.push(json!({"id":id,"thread":message.thread,"event":kind,"emoji":event.payload["emoji"],"key":key,"target":target,"attempt":0,"until":0}));
}
fn backfill(s: &mut State, cfg: &Value, index: usize, thread: &str, target: &str) {
    let mut messages: Vec<_> = s.messages.values().filter(|m| m.thread == thread).collect();
    messages.sort_by_key(|m| m.id.parse::<u64>().ok());
    if messages.first().is_none_or(|m| m.no_sync || m.deleted) {
        return;
    }
    for msg in messages {
        enqueue(&mut s.extra.sync, cfg, &s.events[index], msg, target)
    }
}
/// Resolve configured destinations before appending any thread events.
fn routes_for(msg: &Message, options: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut routes = Vec::new();
    for (key, settings) in options {
        if !matches!(
            settings["platform"].as_str().unwrap_or(key),
            "slack" | "linear"
        ) || msg.from.as_deref() == Some(key.as_str())
        {
            continue;
        }
        for (name, channel) in settings["channels"].as_object().into_iter().flatten() {
            if channel != &msg.channel && channel["channel"] != msg.channel {
                continue;
            }
            let target = format!("{key}:{name}");
            if msg.origin["channel"] != target {
                routes.push(target);
            }
        }
    }
    routes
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
    // Attaching a target appends an event. Only process the events that
    // were already present at entry and borrow their message snapshots.
    let end = s.events.len();
    let first = end
        - s.events
            .iter()
            .rev()
            .take_while(|e| e.id.parse::<u64>().is_ok_and(|n| n > start))
            .count();
    let by = By::new(PRINCIPAL, None);
    for index in first..end {
        let event = &s.events[index];
        let payload = &event.payload;
        if event.kind == EventKind::ThreadSynced {
            if payload["kind"] == "channel" {
                let thread = required(payload, "thread")?.to_owned();
                let target = required(payload, "target")?.to_owned();
                backfill(s, &cfg, index, &thread, &target);
            }
            continue;
        }
        if !matches!(
            event.kind,
            EventKind::MessagePosted
                | EventKind::MessageEdited
                | EventKind::MessageDeleted
                | EventKind::ReactionAdded
                | EventKind::ReactionRemoved
        ) {
            continue;
        }
        let Some(msg) = &event.message else {
            continue;
        };
        if msg.no_sync || s.messages.get(msg.root_id()).is_some_and(|m| m.no_sync) {
            continue;
        }
        if event.kind == EventKind::MessagePosted && msg.is_root() {
            let thread = msg.thread.clone();
            let routes = routes_for(msg, options);
            for target in routes {
                let kind = if is_thread(&target) {
                    "thread"
                } else {
                    "channel"
                };
                if receipts::attach(s, Some(&by), &thread, &target, kind, "config")?
                    && kind == "channel"
                {
                    backfill(s, &cfg, index, &thread, &target);
                }
            }
            continue;
        }
        let targets = s.extra.sync["threads"][&msg.thread]["targets"].clone();
        for target in strings(&targets) {
            enqueue(&mut s.extra.sync, &cfg, event, msg, target)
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
    if options.is_null() || message.no_sync {
        return None;
    }
    let external = &s.extra.sync["threads"][thread]["external"][target];
    let copies = &s.extra.sync["copies"][id];
    let copy = copies
        .get(target)
        .or_else(|| external.as_str().and_then(|t| copies.get(t)))
        .unwrap_or(&Value::Null);
    let place = if row["event"] == "message.posted" {
        if copy.is_object() || message.deleted {
            return None;
        }
        if message.is_root() {
            target
        } else {
            let replying_to = message
                .reply_to
                .as_deref()
                .and_then(|other| s.extra.sync["copies"][other][target]["thread"].as_str());
            replying_to.or_else(|| external.as_str())?
        }
    } else {
        if matches!(row["event"].as_str(), Some("message.edited" | "files")) && message.deleted {
            return None;
        }
        copy["thread"].as_str()?
    };
    let mut job = row.clone();
    // The leased job is the wire payload consumed by provider adapters.
    job["message"] = json!(message);
    if message.text.contains("@[") {
        let mention = regex::Regex::new(r"@\[([^\]\s]+)\]").unwrap();
        let rendered = mention.replace_all(&message.text, |m: &regex::Captures<'_>| {
            let actor = &m[1];
            if actor.starts_with(&format!("{key}:user:"))
                && options["platform"].as_str().unwrap_or(key) == "slack"
            {
                return m[0].to_string();
            }
            if let Some(person) = s.actors.get(actor) {
                return person.name.clone();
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
    if s.extra.sync["outbox"].as_array().is_none_or(Vec::is_empty) {
        return None;
    }
    let cfg = config(s);
    let now = millis();
    let mut seen = HashSet::new();
    let mut index = 0;
    while let Some(row) = s.extra.sync["outbox"].get(index) {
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
        let queue = s.extra.sync["outbox"].as_array_mut()?;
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
pub async fn deliver(job: &Value) -> Result<Value> {
    providers::send(job).await
}

/// Uploading attachments is a separate job so a failed upload never re-posts the text.
/// The caller reads attachment bytes outside the board transaction and passes them in.
pub async fn deliver_with_files(job: &Value, files: &BTreeMap<String, Vec<u8>>) -> Result<Value> {
    if job["event"] != "files" {
        return deliver(job).await;
    }
    match providers::upload(job, files).await {
        Err(_) if job["attempt"].as_u64().unwrap_or_default() >= 4 => {
            let mut note = job.clone();
            note["event"] = json!("message.edited");
            note["noteFiles"] = json!(true);
            providers::send(&note).await?;
            Ok(Value::Null)
        }
        outcome => outcome,
    }
}

/// A stale completion cannot settle a lease issued to another worker.
pub fn settle(s: &mut State, job: &Value, result: Result<Value>) -> Result<()> {
    let Some(queue) = s.extra.sync["outbox"].as_array_mut() else {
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
        Err(error) if attempt < 5 => {
            let delay = retry_delay(attempt, &error);
            queue[index]["attempt"] = json!(attempt);
            queue[index]["lease"] = Value::Null;
            queue[index]["until"] = json!(millis() + delay.as_millis() as i64);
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
        if let Some(thread) = board_messages::lookup(s, id).map(|m| &m.thread) {
            for (_, place) in s.extra.sync["threads"][thread]["external"]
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
    pub async fn send(self) -> Value {
        let mut targets = Vec::new();
        for (external, options) in self.destinations {
            if providers::typing(&options, &external, self.status.as_deref())
                .await
                .is_ok()
            {
                targets.push(external)
            }
        }
        json!({"targets":targets})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_delay_grows_with_attempt_and_stays_bounded() {
        let mut previous_max = 0;
        for attempt in 1..=4u64 {
            let base = 1000u64 << (attempt - 1);
            let mut samples = Vec::new();
            for _ in 0..32 {
                let delay = backoff_delay(attempt).as_millis() as u64;
                assert!(delay >= base, "attempt={attempt} delay={delay}");
                assert!(delay <= base * 2, "attempt={attempt} delay={delay}");
                samples.push(delay);
            }
            let max = samples.iter().max().copied().unwrap();
            assert!(max >= base);
            if attempt > 1 {
                assert!(max >= previous_max);
            }
            previous_max = max;
        }
        for (attempt, base) in [(5u64, 16_000u64), (6, 30_000), (10, 30_000), (50, 30_000)] {
            for _ in 0..16 {
                let delay = backoff_delay(attempt).as_millis() as u64;
                assert!(delay >= base, "attempt={attempt} delay={delay}");
                assert!(delay <= base * 2, "attempt={attempt} delay={delay}");
            }
        }
    }

    #[test]
    fn retry_after_details_take_priority_over_backoff() {
        let error =
            Error::new(429, "ratelimited", "rate limited").with(json!({"retryAfterMs": 1000}));
        assert_eq!(retry_delay(1, &error), Duration::from_millis(1000));
        let capped = Error::new(429, "ratelimited", "rate limited")
            .with(json!({"retryAfterMs": 10_000_000}));
        assert_eq!(retry_delay(1, &capped), Duration::from_millis(300_000));
        let fallback = Error::new(429, "ratelimited", "rate limited");
        let delay = retry_delay(1, &fallback).as_millis();
        assert!((1000..=2000).contains(&delay));
    }
}
