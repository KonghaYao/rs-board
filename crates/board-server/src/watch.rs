//! The registrant pulls matches and acknowledges each lease. Ordering is per watcher and thread.
use board_core::{Error, Event, EventKind, Message, Request, Result, State, millis};
use board_messages::{Filter, project, watcher_event};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;
fn bad(code: &str, msg: &str) -> Error {
    Error::new(400, code, msg)
}
fn hash(watch: &Value, sync: &Value) -> String {
    let mut terms: Vec<_> = watch
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| json!([k, v["tail"]]))
        .collect();
    terms.sort_by(|a, b| text(&a[0]).encode_utf16().cmp(text(&b[0]).encode_utf16()));
    let mut keys: Vec<_> = sync
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| json!([v["key"], v["platform"]]))
        .collect();
    keys.sort_by(|a, b| text(&a[0]).encode_utf16().cmp(text(&b[0]).encode_utf16()));
    if !keys.is_empty() {
        terms.push(json!(["sync", keys]));
    }
    hex::encode(Sha256::digest(json!(terms).to_string()))[..32].to_owned()
}

const LEASE_MS: i64 = 300_000;
const TRIES: u64 = 5;
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn forbidden(message: &str) -> Error {
    Error::new(403, "forbidden", message)
}
fn invalid(message: &str) -> Error {
    bad("invalid_request", message)
}
fn invalid_tail(id: &str, message: &str) -> Error {
    bad("bad_watcher", &format!("watch {id}: {message}"))
}

// Match the CLI's quoting rules, including unquoted "#12" as a message
// reference rather than the beginning of a shell comment.
fn words(input: &str) -> std::result::Result<Vec<String>, String> {
    let mut args = vec![];
    let mut word = None::<String>;
    let mut quote = None;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if quote == Some(c) {
            quote = None;
            continue;
        }
        if quote.is_none() && c.is_whitespace() {
            if let Some(w) = word.take() {
                args.push(w)
            }
            continue;
        }
        let target = word.get_or_insert_with(String::new);
        if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c)
        } else if c == '\\' && quote != Some('\'') {
            target.push(chars.next().unwrap_or(c))
        } else {
            target.push(c)
        }
    }
    if let Some(q) = quote {
        return Err(format!("unterminated {q}"));
    }
    if let Some(w) = word {
        args.push(w)
    }
    Ok(args)
}

fn parse_tail(id: &str, tail: &str) -> Result<Value> {
    let fail = |message: &str| invalid_tail(id, message);
    let mut args = words(tail).map_err(|m| fail(&m))?.into_iter().peekable();
    let mut channels = vec![];
    let mut query = json!({});
    let mut labels = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--" {
            channels.extend(args);
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            channels.push(arg);
            continue;
        }
        let Some(long) = arg.strip_prefix("--") else {
            return Err(fail(&format!(
                "{} isn't a filter",
                arg.chars().take(2).collect::<String>()
            )));
        };
        let (name, given) = long
            .split_once('=')
            .map_or((long, None), |(k, v)| (k, Some(v)));
        if name == "all" {
            if given.is_some() {
                return Err(fail("--all takes no value"));
            }
            query["all"] = json!("1");
            continue;
        }
        if !matches!(name, "re" | "by" | "label" | "text" | "source" | "mentions") {
            return Err(fail(&format!("--{name} isn't a filter")));
        }
        let value = if let Some(v) = given {
            v.to_owned()
        } else if name == "mentions"
            && args
                .peek()
                .is_none_or(|v| v.starts_with('-') || v != "me" && !v.contains('@'))
        {
            "me".to_owned()
        } else {
            args.next()
                .filter(|v| !v.starts_with('-') || v == "-")
                .ok_or_else(|| fail(&format!("--{name} needs a value")))?
        };
        if name == "label" {
            labels.push(value);
            continue;
        }
        if value.is_empty() {
            continue;
        }
        let value = match name {
            "re" => value.strip_prefix('#').unwrap_or(&value),
            "mentions" | "by" => value.strip_prefix('@').unwrap_or(&value),
            _ => &value,
        };
        query[if name == "source" { "from" } else { name }] = json!(value);
    }
    if channels.len() > 1 {
        return Err(fail(&format!(
            "expected one channel, got: {}",
            channels.join(" ")
        )));
    }
    if let Some(ch) = channels.first().filter(|v| !v.is_empty()) {
        query["channel"] = json!(ch)
    }
    if !labels.is_empty() {
        query["label"] = json!(labels)
    }
    if query["mentions"] == "me" {
        return Err(fail("a watcher has no \"me\": use --mentions @handle"));
    }
    Ok(query)
}

struct Tail<'a> {
    id: &'a str,
    actor: String,
    query: Request,
}
fn tails<'a>(owner: &str, watch: &'a Value) -> Result<Vec<Tail<'a>>> {
    let mut parsed = vec![];
    for (id, spec) in watch.as_object().into_iter().flatten() {
        let mut r = Request::new("GET", "/watchers").as_user(owner, None);
        r.query = parse_tail(id, text(&spec["tail"]))?;
        // A watcher has no caller. Its --by me looks up the literal handle.
        if r.query["by"] == "me" {
            r.query["by"] = json!("@me");
        }
        parsed.push(Tail {
            id,
            actor: format!("{owner}+{}", id.to_ascii_lowercase()),
            query: r,
        });
    }
    Ok(parsed)
}
fn sync_delivery(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::MessagePosted
            | EventKind::MessageEdited
            | EventKind::MessageDeleted
            | EventKind::LabelsChanged
            | EventKind::ReactionAdded
            | EventKind::ReactionRemoved
            | EventKind::ThreadSynced
    )
}
fn receipt(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::MessageSynced | EventKind::MessageFilesSynced | EventKind::TaskRenewed
    )
}

fn match_id(owner: &str, watcher: &str, event: &Event) -> String {
    let key = format!("@{owner}/{watcher}");
    let hash = Sha256::digest(json!(["board-watch", key, event.id]).to_string());
    let mut raw = [0; 16];
    raw.copy_from_slice(&hash[..16]);
    raw[6] = (raw[6] & 15) | 128;
    raw[8] = (raw[8] & 63) | 128;
    Uuid::from_bytes(raw).to_string()
}

pub fn observe(s: &mut State, start: u64) {
    let Some(registry) = s.extra.watch["registry"].as_object() else {
        return;
    };
    if s.seq <= start || registry.is_empty() {
        return;
    }
    let mut ready = vec![];
    let events = &s.events[start as usize..];
    // Retrieve pre-change versions only for rows involved in this append.
    let mut needed = HashSet::new();
    for e in events {
        let Some(m) = &e.message else { continue };
        if e.kind != EventKind::MessagePosted {
            needed.insert(m.id.as_str());
        }
        if let Some(root) = m.re.as_deref() {
            needed.insert(root);
        }
    }
    let mut prior: HashMap<&str, &Message> = HashMap::new();
    if !needed.is_empty() {
        for e in s.events[..start as usize].iter().rev() {
            if let Some(m) = &e.message
                && needed.remove(m.id.as_str())
            {
                prior.insert(&m.id, m);
                if needed.is_empty() {
                    break;
                }
            }
        }
    }
    for (owner, reg) in registry {
        let who = Request::default().as_user(owner, None);
        let compiled = tails(owner, &reg["watch"]).unwrap_or_default();
        let filters = compiled
            .iter()
            .filter_map(|w| Some((w, Filter::new(s, &w.query).ok()?)))
            .collect::<Vec<_>>();
        let sync = reg["sync"].as_array().is_some_and(|list| !list.is_empty());
        if !sync && filters.is_empty() {
            continue;
        }
        let mut history = prior.clone();
        for e in events {
            let delivered = sync_delivery(&e.kind);
            let receipt = receipt(&e.kind);
            if !delivered && !receipt && !e.kind.is_task() && e.kind != EventKind::MessageSyncFailed
            {
                continue;
            }
            let snapshot = if e.kind == EventKind::ThreadSynced {
                board_messages::lookup(s, text(&e.payload["thread"]))
            } else {
                e.message.as_ref()
            };
            let Some(msg) = snapshot else {
                continue;
            };
            let before = history.insert(&msg.id, msg);
            let root = msg
                .re
                .as_deref()
                .and_then(|id| history.get(id).copied().or_else(|| s.messages.get(id)));
            let mut selected = vec![];
            if e.kind != EventKind::ThreadSynced
                && board_access::allowed(s, &who, &msg.channel, "read")
            {
                let scheduled = e.kind == EventKind::MessagePosted && msg.schedule.is_object();
                for (watch, filter) in &filters {
                    // Check the public author. A sync receipt can have a
                    // caller on the log record without being that caller's post.
                    if !scheduled && e.payload["by"]["actor"] == watch.actor {
                        continue;
                    }
                    if receipt && !watch.query.query["all"].is_string() {
                        continue;
                    }
                    if filter.watches(before, msg, root) {
                        selected.push(watch.id)
                    }
                }
            }
            if sync && delivered && board_access::allowed(s, &who, &msg.channel, "sync") {
                selected.push("@sync")
            }
            let Some((&last, others)) = selected.split_last() else {
                continue;
            };
            // Project the snapshot once per owner. Each delivery owns its copy,
            // with the last (usually only) delivery taking the original.
            let mut event = watcher_event(e, msg);
            project(s, &who, &mut event);
            let new_thread = e.kind == EventKind::MessagePosted && msg.is_root();
            let mut enqueue = |watcher: &str, event: Value| {
                let mut delivery = json!({
                    "owner": owner,
                    "id": match_id(owner, watcher, e),
                    "watcher": watcher,
                    "thread": msg.thread,
                    "event": null,
                    "attempt": 0,
                    "until": 0
                });
                delivery["event"] = event;
                ready.push((new_thread, delivery));
            };
            for watcher in others {
                enqueue(watcher, event.clone());
            }
            // The sync entry is appended last and alone gets the old labels.
            if last == "@sync"
                && e.kind == EventKind::LabelsChanged
                && let Some(old) = before
            {
                let mut snapshot = json!(old);
                project(s, &who, &mut snapshot);
                event["before"] = snapshot;
            }
            enqueue(last, event);
        }
    }
    if !ready.is_empty() {
        let queue = &mut s.extra.watch["queue"];
        if !queue.is_array() {
            *queue = json!([])
        }
        let queue = queue.as_array_mut().unwrap();
        // An occupied lane retains its place until its last delivery is
        // removed, even when new replies arrive behind other lanes.
        for (new_thread, entry) in ready {
            if !new_thread
                && let Some(last) = queue.iter().rposition(|other| {
                    other["owner"] == entry["owner"]
                        && other["watcher"] == entry["watcher"]
                        && other["thread"] == entry["thread"]
                })
            {
                queue.insert(last + 1, entry)
            } else {
                queue.push(entry)
            }
        }
    }
}

fn own_watchers(r: &Request) -> Result<()> {
    if r.headers.get("x-board-can").is_some() {
        return Err(forbidden(
            "this token is narrowed with x-board-can: registering and running watchers is its project's job",
        ));
    }
    Ok(())
}

fn has(perms: &Value, permission: &str) -> bool {
    perms
        .as_array()
        .is_some_and(|v| v.iter().any(|p| p == permission))
}

fn register(s: &mut State, r: &Request) -> Result<Value> {
    let body = &r.body;
    let Some(watchers) = body["watch"].as_object() else {
        return Err(invalid("watch: expected an object"));
    };
    if !body["url"].is_null() && !body["path"].is_null() {
        return Err(invalid("path: register a url or a path, not both"));
    }
    if !body["branch"].is_null() && body["path"].is_null() {
        return Err(invalid("branch: a branch goes with a path"));
    }
    let mut sync = body.get("sync").cloned().unwrap_or_else(|| json!([]));
    if sync.as_array().is_some_and(|a| a.len() > 32) {
        return Err(invalid("sync: Too big: expected array to have <=32 items"));
    }
    if !body["path"].is_null() {
        let path = text(&body["path"]);
        if !path.starts_with('/') || path.contains(['?', '#']) || path.encode_utf16().count() > 300
        {
            return Err(invalid(
                "path: a path starts with / and has no query or fragment",
            ));
        }
        if !body["branch"].is_null()
            && !(1..=255).contains(&text(&body["branch"]).encode_utf16().count())
        {
            return Err(invalid("branch: expected 1 to 255 characters"));
        }
        return Err(Error::new(
            501,
            "no_wake_by_path",
            "this board wakes nothing: register no path, and pull your matches",
        ));
    }
    if !body["url"].is_null() {
        let url = text(&body["url"]);
        if !url.starts_with("https://")
            || url::Url::parse(url).is_err()
            || url.encode_utf16().count() > 500
        {
            return Err(invalid("url: wake-ups go over https"));
        }
        return Err(Error::new(
            501,
            "no_wake_by_url",
            "this board wakes nothing: register no url, and pull your matches",
        ));
    }
    own_watchers(r)?;
    let permissions = board_access::summary(s, r);
    if !permissions
        .as_object()
        .is_some_and(|o| o.values().any(|p| has(p, "read")))
    {
        return Err(forbidden(
            "this token can't read anywhere, so a watcher it registers would see nothing",
        ));
    }
    board_sync::validate_registration(s, r, &sync)?;
    for entry in sync.as_array_mut().into_iter().flatten() {
        *entry = json!({"key":entry["key"],"platform":entry["platform"]});
    }
    if watchers.len() > 64 {
        return Err(bad(
            "too_many_watchers",
            "a registration holds at most 64 watchers",
        ));
    }
    let owner = r.principal();
    let mut watch = json!({});
    for (id, spec) in watchers {
        if id.encode_utf16().count() > 100
            || !spec["tail"].is_string()
            || text(&spec["tail"]).encode_utf16().count() > 1000
        {
            return Err(invalid(
                "watch: expected ids of at most 100 characters and tails of at most 1000 characters",
            ));
        }
        if id.len() > 32
            || !id.starts_with(|c: char| c.is_ascii_alphabetic())
            || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(invalid_tail(
                id,
                "ids start with a letter and use up to 32 letters, numbers, and hyphens",
            ));
        }
        watch[id] = json!({"tail":spec["tail"]});
    }
    for w in tails(owner, &watch)? {
        Filter::new(s, &w.query).map_err(|err| invalid_tail(w.id, &err.message))?;
    }
    let hash = hash(&watch, &sync);
    let current = &s.extra.watch["registry"][owner];
    if current["hash"] == hash {
        return Ok(current.clone());
    }
    let reg = json!({"owner":owner,"url":null,"watch":watch,"sync":sync,"hash":hash});
    s.extra.sync["registrations"][owner] = sync;
    s.extra.watch["registry"][owner] = reg.clone();
    Ok(reg)
}

// Queue history is private to the registration, separate from /events.
fn record_stop(s: &mut State, entry: &Value, failed: bool, reason: &str, now: i64) {
    let history = &mut s.extra.watch["history"][text(&entry["owner"])];
    if !history.is_array() {
        *history = json!([])
    }
    let row = if failed {
        json!({"type":"watch.failed","at":now,"payload":{"matched":entry["id"],"thread":entry["thread"],"error":reason}})
    } else {
        json!({"type":"watch.skipped","at":now,"payload":{"matched":entry["id"],"reason":reason}})
    };
    history.as_array_mut().unwrap().push(row);
}

fn pull(s: &mut State, r: &Request, now: i64) -> Result<Value> {
    let limit = r
        .q("limit")
        .unwrap_or("10")
        .parse::<usize>()
        .ok()
        .filter(|v| (1..=50).contains(v))
        .ok_or_else(|| invalid("limit: expected an integer between 1 and 50"))?;
    if !r
        .q("wait")
        .unwrap_or("0")
        .parse::<f64>()
        .is_ok_and(|v| (0.0..=25.0).contains(&v))
    {
        return Err(invalid("wait: expected a number between 0 and 25"));
    }
    own_watchers(r)?;
    let owner = r.principal();
    if s.extra.watch["registry"][owner].is_null() {
        return Err(Error::new(
            404,
            "no_registration",
            "this token has no watchers registered here",
        ));
    }
    let Some(old) = s
        .extra
        .watch
        .get_mut("queue")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
    else {
        return Ok(json!({"matches":[]}));
    };
    let mut lanes = HashSet::new();
    let mut retained = Vec::with_capacity(old.len());
    let mut answer = vec![];
    for mut entry in old {
        // A waiting or leased head also holds back the rest of this thread.
        if entry["owner"] != owner
            || answer.len() >= limit
            || !lanes.insert((
                text(&entry["watcher"]).to_owned(),
                text(&entry["thread"]).to_owned(),
            ))
            || entry["until"].as_i64().unwrap_or_default() > now
        {
            retained.push(entry);
            continue;
        }
        if entry["lease"].is_string() {
            let attempt = entry["attempt"].as_u64().unwrap_or_default() + 1;
            if attempt >= TRIES {
                record_stop(
                    s,
                    &entry,
                    true,
                    &format!("its lease ran out {attempt} times"),
                    now,
                );
                continue;
            }
            entry["attempt"] = json!(attempt)
        }
        let message = &entry["event"]["message"];
        let channel = s
            .messages
            .get(text(&message["id"]))
            .map(|m| m.channel.as_str())
            .unwrap_or_else(|| text(&message["channel"]));
        let action = if entry["watcher"] == "@sync" {
            "sync"
        } else {
            "read"
        };
        if !board_access::allowed(s, r, channel, action) {
            record_stop(
                s,
                &entry,
                false,
                "its registrant can't have it anymore",
                now,
            );
            continue;
        }
        let mut event = entry["event"].clone();
        event["message"]["channel"] = json!(channel);
        if event["type"] == "message.posted" {
            event["payload"]["channel"] = json!(channel)
        }
        if event["before"].is_object() {
            event["before"]["channel"] = json!(channel)
        }
        entry["lease"] = json!(Uuid::new_v4().simple().to_string());
        entry["until"] = json!(now + LEASE_MS);
        let mut item = json!({
            "id": entry["id"],
            "watcher": entry["watcher"],
            "thread": entry["thread"],
            "event": null,
            "attempt": entry["attempt"],
            "lease": entry["lease"]
        });
        item["event"] = event;
        answer.push(item);
        retained.push(entry);
    }
    s.extra.watch["queue"] = Value::Array(retained);
    let mut page = json!({});
    page["matches"] = Value::Array(answer);
    Ok(page)
}

fn ack(s: &mut State, r: &Request, id: &str, now: i64) -> Result<Value> {
    let body = &r.body;
    if !(1..=64).contains(&text(&body["lease"]).encode_utf16().count()) {
        return Err(invalid("lease: expected 1 to 64 characters"));
    }
    if body
        .get("error")
        .is_some_and(|v| !(1..=500).contains(&text(v).encode_utf16().count()))
    {
        return Err(invalid("error: expected 1 to 500 characters"));
    }
    if body.get("skip").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid("skip: expected a boolean"));
    }
    own_watchers(r)?;
    let missing = || {
        Error::new(
            404,
            "no_match",
            format!("no match {id} is waiting for this token"),
        )
    };
    let queue = s
        .extra
        .watch
        .get_mut("queue")
        .and_then(Value::as_array_mut)
        .ok_or_else(missing)?;
    let pos = queue
        .iter()
        .position(|item| item["owner"] == r.principal() && item["id"] == id)
        .ok_or_else(missing)?;
    let item = &mut queue[pos];
    if item["lease"] != body["lease"] {
        return Err(Error::new(
            409,
            "stale_lease",
            "that lease ran out, and the match was pulled again",
        ));
    }
    let attempt = item["attempt"].as_u64().unwrap_or_default() + 1;
    if body["skip"] != true && body["error"].is_string() && attempt < TRIES {
        item["attempt"] = json!(attempt);
        item["lease"] = Value::Null;
        item["until"] = json!(now + 1000 * (1_i64 << (attempt - 1)));
    } else {
        let entry = queue.remove(pos);
        if body["skip"] == true {
            record_stop(s, &entry, false, "its board skipped it", now)
        } else if let Some(message) = body["error"].as_str() {
            record_stop(s, &entry, true, message, now)
        }
    }
    Ok(json!({"ok":true}))
}

pub fn handle(s: &mut State, r: &Request) -> Result<Value> {
    match (
        r.method.as_str(),
        r.path
            .trim_matches('/')
            .split('/')
            .collect::<Vec<_>>()
            .as_slice(),
    ) {
        ("GET", ["watchers"]) => {
            let perms = board_access::summary(s, r);
            let all = has(&perms["*"], "manage")
                && perms
                    .as_object()
                    .is_some_and(|o| o.values().all(|p| has(p, "manage")));
            let mut list = s.extra.watch["registry"]
                .as_object()
                .into_iter()
                .flat_map(|o| o.values())
                .filter(|reg| all || reg["owner"] == r.principal())
                .collect::<Vec<_>>();
            list.sort_by_key(|item| text(&item["owner"]));
            Ok(json!({"watchers":list}))
        }
        ("POST", ["watchers"]) => register(s, r),
        ("GET", ["watchers", "matches"]) => pull(s, r, millis()),
        ("POST", ["watchers", "matches", id, "ack"]) => ack(s, r, id, millis()),
        _ => Err(Error::new(404, "not_found", "no such route")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const OWNER: &str = "local:user:ada";
    fn queued() -> Result<(State, Request)> {
        let mut state = State::default();
        let r = Request::new("GET", "/watchers/matches").as_user(OWNER, None);
        register(
            &mut state,
            &r.clone()
                .with_body(json!({"watch":{"review":{"tail":"prs"}}})),
        )?;
        let author = Request::new("POST", "/messages").as_user("local:user:ty", None);
        state.seen(&author);
        let msg = board_messages::handle(
            &mut state,
            &author
                .clone()
                .with_body(json!({"channel":"prs","text":"first"})),
        )?;
        board_messages::handle(
            &mut state,
            &author.with_body(json!({"re":msg["message"]["id"],"text":"second"})),
        )?;
        observe(&mut state, 0);
        Ok((state, r))
    }

    #[test]
    fn errors_retry_with_doubling_delays_then_the_next_message_runs() -> Result<()> {
        let (mut s, r) = queued()?;
        let mut now = 1;
        for n in 0..5 {
            let page = pull(&mut s, &r, now)?;
            let first = &page["matches"][0];
            assert_eq!(first["event"]["message"]["text"], "first");
            assert_eq!(first["attempt"], n);
            let failed = r
                .clone()
                .with_body(json!({"lease":first["lease"],"error":"boom"}));
            ack(&mut s, &failed, text(&first["id"]), now)?;
            if n < 4 {
                now += 1000 * (1 << n);
                assert_eq!(pull(&mut s, &r, now - 1)?["matches"], json!([]));
            }
        }
        assert_eq!(s.extra.watch["history"][OWNER][0]["type"], "watch.failed");
        assert_eq!(
            pull(&mut s, &r, now)?["matches"][0]["event"]["message"]["text"],
            "second"
        );
        Ok(())
    }

    #[test]
    fn abandoned_leases_count_against_the_same_attempt_limit() -> Result<()> {
        let (mut s, r) = queued()?;
        let page = pull(&mut s, &r, 0)?;
        let first = &page["matches"][0];
        assert_eq!(pull(&mut s, &r, LEASE_MS - 1)?["matches"], json!([]));
        for n in 1..5 {
            let page = pull(&mut s, &r, n * LEASE_MS)?;
            let next = &page["matches"][0];
            assert_eq!(next["id"], first["id"]);
            assert_ne!(next["lease"], first["lease"]);
            assert_eq!(next["attempt"], n);
            let stale = r.clone().with_body(json!({"lease":first["lease"]}));
            assert_eq!(
                ack(&mut s, &stale, text(&first["id"]), n * LEASE_MS)
                    .unwrap_err()
                    .code,
                "stale_lease"
            );
        }
        assert_eq!(pull(&mut s, &r, 5 * LEASE_MS)?["matches"], json!([]));
        assert_eq!(
            pull(&mut s, &r, 5 * LEASE_MS)?["matches"][0]["event"]["message"]["text"],
            "second"
        );
        Ok(())
    }

    #[test]
    fn only_the_owner_can_ack_and_skip_overrides_error() -> Result<()> {
        let (mut s, r) = queued()?;
        let page = pull(&mut s, &r, 0)?;
        let first = &page["matches"][0];
        let report = r
            .clone()
            .with_body(json!({"lease":first["lease"],"error":"removed","skip":true}));
        let foreign = report.clone().as_user("local:user:ty", None);
        assert_eq!(
            ack(&mut s, &foreign, text(&first["id"]), 1)
                .unwrap_err()
                .code,
            "no_match"
        );
        ack(&mut s, &report, text(&first["id"]), 1)?;
        assert_eq!(
            pull(&mut s, &r, 1)?["matches"][0]["event"]["message"]["text"],
            "second"
        );
        Ok(())
    }

    #[test]
    fn discarded_matches_stay_gone_after_access_returns() -> Result<()> {
        let (mut s, r) = queued()?;
        s.extra.access["grants"] =
            json!([{"principals":[{"kind":"all-users"}],"can":{"other":["read"]}}]);
        for _ in 0..2 {
            assert_eq!(pull(&mut s, &r, 1)?["matches"], json!([]))
        }
        assert_eq!(s.extra.watch["history"][OWNER][0]["type"], "watch.skipped");
        s.extra.access = Value::Null;
        assert!(board_access::allowed(&s, &r, "prs", "read"));
        assert_eq!(pull(&mut s, &r, 2)?["matches"], json!([]));
        Ok(())
    }

    #[test]
    fn quoted_flags_and_references_match_the_cli() -> Result<()> {
        assert_eq!(
            words(r#"dev --text "deploy failed" --label 'state=open|draft' a\ b"#).unwrap(),
            [
                "dev",
                "--text",
                "deploy failed",
                "--label",
                "state=open|draft",
                "a b"
            ]
        );
        assert_eq!(
            parse_tail("fix", "prs/ --label pr --mentions @ada --re #12 --all")?,
            json!({"channel":"prs/","label":["pr"],"mentions":"ada","re":"12","all":"1"})
        );
        assert_eq!(
            parse_tail("fix", "--label a --label=b dev --text=-1 --re 1 --re 2")?,
            json!({"label":["a","b"],"channel":"dev","text":"-1","re":"2"})
        );
        assert_eq!(
            parse_tail("fix", "-- --label")?,
            json!({"channel":"--label"})
        );
        assert_eq!(
            parse_tail("fix", "--mentions ada@example.test dev")?,
            json!({"channel":"dev","mentions":"ada@example.test"})
        );
        Ok(())
    }
}
