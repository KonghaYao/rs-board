//! Personal state is folded as the reader visits. Neither following nor
//! reading should publish anything into the shared board log.
use crate::{
    allowed, fields, forbidden,
    grants::{channel, covers},
    invalid, items, missing,
};
use board_core::{Error, Request, Result, State, millis, now};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const REASONS: [&str; 5] = ["mention", "task", "thread", "channel", "added"];
const UNREAD_MAX: usize = 1000;
const PAGE: usize = 200;
const LOOK_MAX: usize = 500;

#[derive(Serialize, Deserialize, Default)]
struct Reader {
    taken: usize,
    follow_order: u64,
    channels: BTreeMap<String, Follow>,
    threads: BTreeMap<String, Follow>,
    left: BTreeSet<String>,
    entries: BTreeMap<String, Item>,
    changes: Vec<Change>,
}
#[derive(Serialize, Deserialize)]
struct Follow {
    by: String,
    at: String,
    order: u64,
}
#[derive(Serialize, Deserialize, Default)]
struct Item {
    thread: String,
    message: Option<String>,
    channel: String,
    read: u64,
    unread: Vec<u64>,
    task: Option<(String, u64)>,
    reasons: Vec<String>,
    snoozed: Option<String>,
    at: String,
    order: u64,
    version: u64,
    change: String,
    came: Option<(String, u64)>,
}
#[derive(Serialize, Deserialize, Default)]
struct Change {
    id: String,
    removal: Option<(String, Option<String>, String)>,
}

fn order(id: &str) -> u64 {
    id.parse().unwrap_or(0)
}
fn number(v: &Value) -> u64 {
    v.as_str().map_or_else(|| v.as_u64().unwrap_or(0), order)
}
fn thread(m: &Value) -> &str {
    m["re"]
        .as_str()
        .or_else(|| m["id"].as_str())
        .unwrap_or_default()
}
fn last<'a>(s: &'a State, root: &str) -> Option<&'a Value> {
    s.messages
        .values()
        .filter(|m| m["re"] == root && m["deleted"] != true)
        .max_by_key(|m| number(&m["id"]))
        .or_else(|| s.messages.get(root))
}
fn not_found(id: &str) -> Error {
    Error::new(
        404,
        "message_not_found",
        format!("message not found: #{id}"),
    )
}
fn readable<'a>(s: &'a State, r: &Request, id: &str) -> Result<&'a Value> {
    s.messages
        .get(id)
        .filter(|m| {
            m["channel"]
                .as_str()
                .is_some_and(|c| allowed(s, r, c, "read"))
        })
        .ok_or_else(|| not_found(id))
}
fn cursor(value: Option<&str>, default: u64) -> Result<u64> {
    let Some(v) = value else { return Ok(default) };
    if v.is_empty() || v.len() > 15 || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::new(
            400,
            "invalid_cursor",
            format!("{v} isn't a cursor of this inbox"),
        ));
    }
    Ok(order(v))
}
fn page(r: &Request) -> Result<(u64, usize)> {
    let limit = r
        .q("limit")
        .unwrap_or("50")
        .parse::<usize>()
        .ok()
        .filter(|v| (1..=500).contains(v))
        .ok_or_else(|| invalid("limit must be between 1 and 500"))?;
    let before = cursor(r.q("before"), u64::MAX).map_err(|err| {
        if r.path.ends_with("/follows") {
            Error::new(
                400,
                "invalid_cursor",
                format!(
                    "{} isn't a page of follows on this board",
                    r.q("before").unwrap_or_default()
                ),
            )
        } else {
            err
        }
    })?;
    Ok((before, limit))
}

impl Follow {
    fn view(&self, kind: &str, id: &str) -> Value {
        json!({(kind):id,"at":self.at,"by":self.by})
    }
}
impl Item {
    fn merge(&mut self, reasons: &[&str]) {
        self.reasons = REASONS
            .iter()
            .copied()
            .filter(|p| reasons.contains(p) || self.reasons.iter().any(|s| s == *p))
            .map(String::from)
            .collect();
    }
    fn unread(&self) -> bool {
        self.task.is_some() || !self.unread.is_empty()
    }
    fn view(&self, s: &State, r: &Request) -> Option<Value> {
        let first = readable(s, r, &self.thread).ok()?;
        let last = match &self.message {
            Some(id) => s.messages.get(id).filter(|m| m["deleted"] != true)?,
            None => last(s, &self.thread)?,
        };
        Some(
            json!({"reader":r.actor(),"thread":self.thread,"message":self.message,"first":first,"last":last,"reasons":self.reasons,
            "unread":self.unread.len(),"unreadFrom":self.unread.first().map(u64::to_string),"unreadTask":self.task.as_ref().map(|v|&v.0),
            "snoozed":self.snoozed,"at":self.at,"version":self.version}),
        )
    }
}
impl Reader {
    fn change(&mut self, id: &str, kind: &str) {
        self.changes.push(Change {
            id: id.to_owned(),
            removal: None,
        });
        let version = self.changes.len() as u64;
        let item = self.entries.get_mut(id).unwrap();
        item.change = kind.to_owned();
        item.version = version;
    }
    fn read(&mut self, id: &str, through: u64) {
        if let Some(item) = self.entries.get_mut(id)
            && through > item.read
        {
            item.read = through;
            item.unread.retain(|n| *n > through);
            if item.task.as_ref().is_some_and(|(_, at)| *at <= through) {
                item.task = None
            }
            self.change(id, "read")
        }
    }
    fn join(&mut self, id: &str, by: &str, at: &str) {
        self.follow_order += 1;
        self.threads.insert(
            id.to_owned(),
            Follow {
                by: by.into(),
                at: at.into(),
                order: self.follow_order,
            },
        );
        self.left.remove(id);
    }
    fn follows(&self, s: &State, r: &Request) -> Result<Value> {
        fields(&r.query, &["before", "limit"])?;
        let (before, limit) = page(r)?;
        let mut follows = Vec::new();
        if r.q("before").is_none() {
            for (c, f) in &self.channels {
                if allowed(s, r, c.trim_end_matches('/'), "read") {
                    follows.push(f.view("channel", c))
                }
            }
        }
        let mut threads: Vec<_> = self
            .threads
            .iter()
            .filter(|(_, f)| f.order < before)
            .collect();
        threads.sort_by_key(|(_, f)| std::cmp::Reverse(f.order));
        let mut older = None;
        let mut reached = 0;
        let mut listed = 0;
        for (looked, (id, f)) in threads.into_iter().enumerate() {
            if listed == limit || looked == LOOK_MAX {
                older = Some(reached.to_string());
                break;
            }
            reached = f.order;
            if readable(s, r, id).is_ok() {
                follows.push(f.view("thread", id));
                listed += 1;
            }
        }
        Ok(json!({"follows":follows,"older":older}))
    }
    fn follow(&mut self, s: &State, r: &Request, on: bool) -> Result<Value> {
        if r.body.as_object().is_none_or(|o| o.len() != 1) {
            return Err(invalid("name a channel or a thread"));
        }
        if let Some(path) = r.body["channel"].as_str() {
            let base = path.strip_suffix('/').unwrap_or(path);
            if !channel(base) {
                return Err(invalid("invalid channel path"));
            }
            if !allowed(s, r, base, "read") {
                return Err(forbidden(format!("this token can't read {base}")));
            }
            if !on {
                return Ok(json!({"unfollowed":self.channels.remove(path).is_some()}));
            }
            let entry = self.channels.entry(path.into()).or_insert_with(|| {
                self.follow_order += 1;
                Follow {
                    by: "asked".into(),
                    at: now(),
                    order: self.follow_order,
                }
            });
            Ok(json!({"follow":entry.view("channel",path)}))
        } else {
            let id = r.body["thread"]
                .as_str()
                .ok_or_else(|| invalid("name a channel or a thread"))?;
            let root = thread(readable(s, r, id)?);
            if !on {
                self.threads.remove(root);
                return Ok(json!({"unfollowed":self.left.insert(root.into())}));
            }
            if !self.threads.contains_key(root) {
                self.join(root, "asked", &now())
            }
            Ok(json!({"follow":self.threads[root].view("thread",root)}))
        }
    }
}
pub(super) fn handle(s: &mut State, r: &Request) -> Result<Value> {
    if r.headers["x-board-can"].is_string() && r.by["profile"].is_null() {
        return Err(forbidden(
            "a caller narrowed with `can` has the inbox of the profile it writes as, and this one names none: its principal's inbox isn't its to read",
        ));
    }
    let mut reader: Reader = match s.extra["access"]["readers"].get(r.actor()) {
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| Error::new(500, "inbox_error", e.to_string()))?,
        None => Reader::default(),
    };
    reader.take_in(s, r);
    let answer = match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/me/inbox") => {
            reader.wake();
            reader.list(s, r)
        }
        ("GET", "/me/inbox/events") => {
            reader.wake();
            reader.events(s, r)
        }
        ("POST", "/me/inbox" | "/me/inbox/read" | "/me/inbox/remove" | "/me/inbox/snooze") => {
            reader.write(s, r)
        }
        ("GET", "/me/inbox/follows") => reader.follows(s, r),
        ("POST", "/me/inbox/follow") => reader.follow(s, r, true),
        ("POST", "/me/inbox/unfollow") => reader.follow(s, r, false),
        _ => Err(missing()),
    }?;
    s.extra["access"]["readers"][r.actor()] = json!(reader);
    Ok(answer)
}

impl Reader {
    /// Fold the shared log at the actor's permissions. x-board-can scopes the
    /// view of that inbox without losing arrivals on less restricted clients.
    fn take_in(&mut self, s: &State, r: &Request) {
        let mut reader = r.clone();
        reader.headers = json!({});
        let me = r.actor();
        for (index, event) in s.events.iter().enumerate().skip(self.taken) {
            let p = &event["payload"];
            let kind = event["type"].as_str().unwrap_or_default();
            if kind == "channel.renamed" {
                let mut moved = false;
                for item in self.entries.values_mut() {
                    if p["from"] == item.channel {
                        item.channel = p["to"].as_str().unwrap_or_default().to_owned();
                        moved = true;
                    }
                }
                if moved {
                    self.changes.push(Change::default())
                }
                continue;
            }
            if !matches!(
                kind,
                "message.posted" | "task.created" | "task.assigned" | "task.ready"
            ) {
                continue;
            }
            let msg = &event["message"];
            let root = if kind == "message.posted" {
                thread(msg)
            } else {
                p["id"].as_str().unwrap_or_default()
            };
            let Some(current) = s.messages.get(root) else {
                continue;
            };
            let at = event["at"].as_str().unwrap_or_default();
            let seq = number(&event["id"]);
            let mine = event["by"]["actor"] == me || p["by"]["actor"] == me;
            let mut reasons = vec![];
            let task = match kind {
                "message.posted" => {
                    if mine {
                        self.join(root, "posted", at);
                        self.read(root, seq);
                        continue;
                    }
                    let text = p["text"].as_str().unwrap_or_default();
                    if crate::mentions::tokens(text)
                        .into_iter()
                        .any(|tok| tok.exact && tok.name == me)
                    {
                        reasons.push("mention")
                    }
                    None
                }
                "task.created" | "task.assigned" => {
                    if mine || p["for"] != me || current["task"].is_null() {
                        continue;
                    }
                    reasons.push("task");
                    Some("assigned")
                }
                "task.ready" => {
                    if current["task"].is_null() {
                        continue;
                    }
                    if index > 0 {
                        let prev = &s.events[index - 1];
                        if matches!(
                            prev["type"].as_str(),
                            Some("task.created" | "task.needs_changed" | "task.unblocked")
                        ) && prev["payload"]["id"] == root
                            && (prev["by"]["actor"] == me || prev["payload"]["by"]["actor"] == me)
                        {
                            continue;
                        }
                    }
                    if p["for"] == me {
                        reasons.push("task")
                    }
                    Some("ready")
                }
                _ => continue,
            };
            let path = msg["channel"]
                .as_str()
                .or_else(|| p["channel"].as_str())
                .unwrap_or_default();
            if task != Some("assigned") {
                if self.threads.contains_key(root) {
                    reasons.push("thread")
                }
                if !self.left.contains(root) && self.channels.keys().any(|c| covers(c, path)) {
                    reasons.push("channel")
                }
            }
            if reasons.is_empty()
                || !current["channel"]
                    .as_str()
                    .is_some_and(|c| allowed(s, &reader, c, "read"))
            {
                continue;
            }
            self.arrive(root, path, seq, at, &reasons, task);
            if reasons.contains(&"mention") && !self.threads.contains_key(root) {
                self.join(root, "mentioned", at)
            }
        }
        self.taken = s.events.len();
    }

    fn arrive(
        &mut self,
        root: &str,
        path: &str,
        seq: u64,
        at: &str,
        reasons: &[&str],
        task: Option<&str>,
    ) {
        let item = self.entries.entry(root.to_owned()).or_insert_with(|| Item {
            thread: root.to_owned(),
            channel: path.to_owned(),
            read: seq.saturating_sub(1),
            ..Item::default()
        });
        if seq > item.read {
            if let Some(news) = task {
                item.task = Some((news.into(), seq))
            } else if !item.unread.contains(&seq) {
                item.unread.push(seq);
                if item.unread.len() > UNREAD_MAX {
                    item.unread.remove(0);
                }
            }
        }
        item.merge(reasons);
        item.snoozed = None;
        item.at = at.into();
        item.order = self.changes.len() as u64 + 1;
        item.came = Some(("arrived".into(), item.order));
        self.change(root, "arrived");
    }

    fn wake(&mut self) {
        let stamp = now();
        let mut due: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(id, item)| {
                item.snoozed
                    .as_ref()
                    .filter(|until| *until <= &stamp)
                    .map(|until| (until.clone(), item.order, id.clone()))
            })
            .collect();
        due.sort();
        for (_, _, id) in due {
            let item = self.entries.get_mut(&id).unwrap();
            item.snoozed = None;
            item.at = stamp.clone();
            item.order = self.changes.len() as u64 + 1;
            item.came = Some(("woke".into(), item.order));
            self.change(&id, "woke")
        }
    }

    fn list(&self, s: &State, r: &Request) -> Result<Value> {
        fields(
            &r.query,
            &["before", "limit", "read", "unread", "snoozed", "label"],
        )?;
        static FILTER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^[a-z0-9][a-z0-9_.-]*(=.*)?$").unwrap()
        });
        if items(&r.query["label"])
            .iter()
            .any(|s| !s.as_str().is_some_and(|s| FILTER.is_match(s)))
        {
            return Err(invalid(
                "label filters look like key, key=value, or key=a|b",
            ));
        }
        let (before, limit) = page(r)?;
        let flag = |name| match r.q(name) {
            Some("1" | "true") => Ok(true),
            None | Some("0" | "false") => Ok(false),
            _ => Err(invalid(format!("{name} is a flag"))),
        };
        let (unread, read, snoozed) = (flag("unread")?, flag("read")?, flag("snoozed")?);
        if unread && read {
            return Err(invalid(
                "`unread` and `read` contradict each other: pass one",
            ));
        }
        let mut count = 0;
        let mut ordered: Vec<_> = self
            .entries
            .values()
            .filter(|item| {
                if !allowed(s, r, &item.channel, "read") {
                    return false;
                }
                let news = item.unread();
                let sleeping = item.snoozed.is_some();
                if !sleeping && news {
                    count += 1
                }
                item.order < before && sleeping == snoozed && (!unread || news) && (!read || !news)
            })
            .collect();
        ordered.sort_by_key(|item| std::cmp::Reverse(item.order));
        let mut list = vec![];
        let mut older = None;
        let mut reached = 0;
        for (looked, item) in ordered.into_iter().enumerate() {
            if list.len() == limit || looked == LOOK_MAX {
                older = Some(reached.to_string());
                break;
            }
            reached = item.order;
            let Some(view) = item.view(s, r) else {
                continue;
            };
            let labels = &view["first"]["labels"];
            if items(&r.query["label"])
                .iter()
                .filter_map(Value::as_str)
                .all(|filter| {
                    if let Some((key, values)) = filter.split_once('=') {
                        values.split('|').any(|v| labels[key] == v)
                    } else {
                        labels.get(filter).is_some()
                    }
                })
            {
                list.push(view)
            }
        }
        Ok(
            json!({"cursor":self.changes.len().to_string(),"items":list,"older":older,"unread":count}),
        )
    }

    fn events(&self, s: &State, r: &Request) -> Result<Value> {
        fields(&r.query, &["after", "wait"])?;
        if let Some(wait) = r.q("wait")
            && !wait
                .parse::<f64>()
                .is_ok_and(|value| (0.0..=300.).contains(&value))
        {
            return Err(invalid("wait must be between 0 and 300 seconds"));
        }
        let head = self.changes.len() as u64;
        let from = cursor(r.q("after"), head)?.min(head);
        let end = (from + PAGE as u64).min(head);
        let mut changed = BTreeMap::new();
        for n in from..end {
            let entry = &self.changes[n as usize];
            if !entry.id.is_empty() {
                changed.insert(&entry.id, (n + 1, entry));
            }
        }
        let mut told = BTreeMap::new();
        for (key, (index, change)) in changed {
            if let Some(item) = self.entries.get(key) {
                let Some(view) = item.view(s, r) else {
                    continue;
                };
                let (at, kind) = item
                    .came
                    .as_ref()
                    .filter(|(_, at)| *at > from && *at <= end)
                    .map_or((index, &item.change), |(kind, at)| (*at, kind));
                told.insert(
                    at,
                    json!({"type":"inbox.item","cursor":at.to_string(),"change":kind,"item":view}),
                );
            } else if let Some((thread, message, channel)) = &change.removal
                && allowed(s, r, channel, "read")
            {
                told.insert(index,json!({"type":"inbox.removed","cursor":index.to_string(),"version":index,"thread":thread,"message":message,"reader":r.actor()}));
            }
        }
        Ok(json!({"cursor":end.to_string(),"events":told.into_values().collect::<Vec<_>>()}))
    }

    fn write(&mut self, s: &State, r: &Request) -> Result<Value> {
        match r.path.as_str() {
            "/me/inbox/read" => {
                fields(&r.body, &["id", "unread"])?;
                if r.body.get("unread").is_some_and(|v| !v.is_boolean()) {
                    return Err(invalid("unread: expected a boolean"));
                }
            }
            "/me/inbox/snooze" => fields(&r.body, &["id", "until"])?,
            _ => fields(&r.body, &["id"])?,
        }
        let id = r.body["id"]
            .as_str()
            .filter(|s| (1..=128).contains(&s.encode_utf16().count()))
            .ok_or_else(|| invalid("name a message by its id"))?;
        let m = readable(s, r, id)?;
        let root = thread(m);
        let add = r.path == "/me/inbox";
        let key = if add || self.entries.contains_key(id) {
            id
        } else {
            root
        };
        let absent = || Error::new(404, "not_in_inbox", format!("#{id} isn't in this inbox"));
        match r.path.as_str() {
            "/me/inbox" => {
                if root != id && m["deleted"] == true {
                    return Err(not_found(id));
                }
                let last_id = if root == id {
                    number(&last(s, root).unwrap_or(m)["id"])
                } else {
                    order(id)
                };
                let item = self.entries.entry(id.to_owned()).or_insert_with(|| Item {
                    thread: root.to_owned(),
                    message: (root != id).then(|| id.to_owned()),
                    channel: m["channel"].as_str().unwrap_or_default().to_owned(),
                    read: last_id.saturating_sub(1),
                    unread: vec![last_id],
                    at: now(),
                    order: self.changes.len() as u64 + 1,
                    ..Item::default()
                });
                item.merge(&["added"]);
                self.change(id, "added")
            }
            "/me/inbox/remove" => {
                let Some(old) = self.entries.remove(key) else {
                    return Ok(json!({"removed":false}));
                };
                self.changes.push(Change {
                    id: key.into(),
                    removal: Some((old.thread, old.message, old.channel)),
                });
                return Ok(json!({"removed":true}));
            }
            "/me/inbox/read" => {
                let item = self.entries.get_mut(key).ok_or_else(absent)?;
                let num = order(id);
                if r.body["unread"] == true {
                    let mut unread = vec![];
                    if item.message.is_none() {
                        unread.extend(
                            s.messages
                                .values()
                                .filter(|v| {
                                    thread(v) == root
                                        && v["deleted"] != true
                                        && v["by"]["actor"] != r.actor()
                                })
                                .map(|v| number(&v["id"]))
                                .filter(|n| *n >= num),
                        );
                        unread.sort_unstable();
                    }
                    if unread.is_empty() {
                        unread.push(num)
                    }
                    if unread.len() > UNREAD_MAX {
                        unread.drain(..unread.len() - UNREAD_MAX);
                    }
                    item.read = num.saturating_sub(1);
                    item.unread = unread;
                    self.change(key, "unread")
                } else {
                    self.read(key, if id == root { s.seq.max(num) } else { num })
                }
            }
            "/me/inbox/snooze" => {
                let item = self.entries.get_mut(key).ok_or_else(absent)?;
                let until = r
                    .body
                    .get("until")
                    .ok_or_else(|| invalid("until is required"))?;
                item.snoozed = if until.is_null() {
                    None
                } else {
                    let instant = DateTime::parse_from_rfc3339(until.as_str().unwrap_or_default())
                        .map_err(|_| invalid("until: expected an instant"))?;
                    if instant.timestamp_millis() <= millis() {
                        return Err(invalid("until: a snooze ends later than now"));
                    }
                    Some(
                        instant
                            .to_utc()
                            .to_rfc3339_opts(SecondsFormat::Millis, true),
                    )
                };
                self.change(key, if until.is_null() { "woke" } else { "snoozed" })
            }
            _ => return Err(missing()),
        }
        Ok(json!({"item":self.entries[key].view(s,r).ok_or_else(absent)?}))
    }
}

/// Import follows independently of reader changes. log.taken belongs to
/// following, while each reader event occupies a cursor, even a stale wake.
pub(super) fn replay(s: &mut State, key: &str, kind: &str, idx: u64, p: &Value, at: i64) {
    use crate::legacy::iso;
    let Some((session, actor)) = key.split_once(':') else {
        return;
    };
    let slot = &mut s.extra["access"]["readers"][actor];
    let mut reader: Reader = serde_json::from_value(slot.take()).unwrap_or_default();
    let root = number(&p["thread"]).to_string();
    let channel = p["channel"].as_str().unwrap_or_default();
    if session == "following" {
        let when = iso(p["when"].as_i64().unwrap_or(at));
        match kind {
            "channel.followed" => {
                reader.channels.insert(
                    channel.into(),
                    Follow {
                        by: "asked".into(),
                        at: when,
                        order: idx,
                    },
                );
            }
            "channel.unfollowed" => {
                reader.channels.remove(channel);
            }
            "thread.followed" | "thread.posted" => {
                let reason = if kind == "thread.posted" {
                    "posted"
                } else {
                    p["by"].as_str().unwrap_or("asked")
                };
                reader.threads.insert(
                    root.clone(),
                    Follow {
                        by: reason.into(),
                        at: when,
                        order: idx,
                    },
                );
                reader.left.remove(&root);
            }
            "thread.unfollowed" => {
                reader.threads.remove(&root);
                reader.left.insert(root);
            }
            "log.taken" => {
                let through = number(&p["through"]);
                reader.taken = reader
                    .taken
                    .max(s.events.partition_point(|ev| number(&ev["id"]) <= through))
            }
            _ => {}
        }
        reader.follow_order = idx;
    } else if session == "reader" {
        let msg = (!p["message"].is_null()).then(|| number(&p["message"]).to_string());
        let id = msg.as_ref().unwrap_or(&root).clone();
        let fill = |reader: &mut Reader, end: u64| {
            if reader.changes.len() < (end as usize) {
                reader.changes.resize_with(end as usize, Change::default)
            }
        };
        fill(&mut reader, idx.saturating_sub(1));
        match kind {
            "channel.renamed" => {
                for item in reader.entries.values_mut() {
                    if p["from"] == item.channel {
                        item.channel = p["to"].as_str().unwrap_or_default().into()
                    }
                }
            }
            "item.arrived" => {
                let reasons: Vec<_> = items(&p["reasons"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                reader.arrive(
                    &root,
                    channel,
                    number(&p["arrived"]),
                    &iso(p["at"].as_i64().unwrap_or(at)),
                    &reasons,
                    p["task"].as_str(),
                );
            }
            "item.added" => {
                let last = number(&p["last"]);
                let entry = reader.entries.entry(id.clone()).or_insert_with(|| Item {
                    thread: root,
                    message: msg,
                    channel: channel.into(),
                    read: last.saturating_sub(1),
                    unread: vec![last],
                    order: idx,
                    at: iso(at),
                    ..Item::default()
                });
                entry.merge(&["added"]);
                reader.change(&id, "added")
            }
            "item.removed" => {
                reader.entries.remove(&id);
                reader.changes.push(Change {
                    id,
                    removal: Some((root, msg, channel.into())),
                })
            }
            "item.read" => reader.read(&id, number(&p["through"])),
            "item.unread" => {
                if let Some(item) = reader.entries.get_mut(&id) {
                    item.read = number(&p["from"]).saturating_sub(1);
                    item.unread = items(&p["unread"]).iter().map(number).collect();
                    reader.change(&id, "unread")
                }
            }
            "item.snoozed" => {
                if let Some(item) = reader.entries.get_mut(&id) {
                    item.snoozed = p["until"].as_i64().map(iso);
                    reader.change(
                        &id,
                        if p["until"].is_null() {
                            "woke"
                        } else {
                            "snoozed"
                        },
                    )
                }
            }
            "item.woke" => {
                if let Some(item) = reader.entries.get_mut(&id)
                    && item.snoozed == p["until"].as_i64().map(iso)
                {
                    item.snoozed = None;
                    item.at = iso(at);
                    item.order = idx;
                    item.came = Some(("woke".into(), idx));
                    reader.change(&id, "woke")
                }
            }
            _ => {}
        }
        fill(&mut reader, idx);
    }
    *slot = json!(reader);
}
