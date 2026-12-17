use super::*;
use std::collections::{HashMap, HashSet};

fn repeated<'a>(r: &'a Request, key: &str) -> Result<Vec<&'a str>> {
    match &r.query[key] {
        Value::String(v) => Ok(vec![v]),
        Value::Array(values) => values
            .iter()
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| invalid(format!("{key} must be text")))
            })
            .collect(),
        Value::Null => Ok(vec![]),
        _ => Err(invalid(format!("{key} must be text"))),
    }
}
fn limit(r: &Request, default: usize) -> Result<usize> {
    match r.q("limit") {
        None => Ok(default),
        Some(n) => n
            .parse()
            .ok()
            .filter(|n| (1..=500).contains(n))
            .ok_or_else(|| invalid("limit must be between 1 and 500")),
    }
}
fn bad_cursor() -> Error {
    Error::new(400, "invalid_cursor", "invalid cursor for this board")
}
fn cursor(v: &str) -> Result<u64> {
    if v.len() > 16 || !v.bytes().all(|b| b.is_ascii_digit()) || (v.starts_with('0') && v != "0") {
        return Err(bad_cursor());
    }
    v.parse().map_err(|_| bad_cursor())
}
fn take_page<T>(list: &mut Vec<T>, after: Option<u64>, limit: usize) {
    if after.is_some() {
        list.truncate(limit)
    } else if list.len() > limit {
        list.drain(..list.len() - limit);
    }
}
pub(crate) fn channels(s: &State, r: &Request) -> Result<Value> {
    keys(&r.query, &["prefix", "after", "limit"])?;
    let n = limit(r, 100)?;
    let mut list = s
        .channels
        .iter()
        .filter(|(key, _)| {
            key.starts_with(r.q("prefix").unwrap_or(""))
                && r.q("after").is_none_or(|p| key.as_str() > p)
                && allowed(s, r, key, "read")
        })
        .map(|(_, v)| v)
        .take(n + 1)
        .collect::<Vec<_>>();
    let next = (list.len() > n).then(|| &list[n - 1].path).cloned();
    list.truncate(n);
    Ok(json!({"channels":list,"cursor":s.seq.to_string(),"next":next}))
}

pub(crate) fn directory<'a>(s: &'a State, r: &Request) -> Vec<(&'a str, &'a Actor)> {
    let all = views::reads_all(s, r);
    let mut visible = HashSet::from([r.actor()]);
    if !all {
        for message in s
            .messages
            .values()
            .filter(|m| allowed(s, r, m.channel.as_str(), "read"))
        {
            visible.insert(message.by.actor.as_str());
            visible.extend(message.reactions.values().flatten().map(String::as_str));
            for t in mentions::tokens(&message.text)
                .into_iter()
                .filter(|t| t.exact)
            {
                visible.insert(t.name);
            }
        }
    }
    s.actors
        .iter()
        .filter(|(id, _)| all || visible.contains(id.as_str()))
        .map(|(id, actor)| (id.as_str(), actor))
        .collect()
}
pub(crate) fn actors(s: &State, r: &Request) -> Result<Value> {
    keys(
        &r.query,
        &["prefix", "id", "handle", "bare", "after", "limit"],
    )?;
    let n = limit(r, 100)?;
    let ids = repeated(r, "id")?;
    let handles = repeated(r, "handle")?;
    let bare = repeated(r, "bare")?;
    if [&ids, &handles, &bare]
        .iter()
        .any(|v| v.len() > 100 || v.iter().any(|x| x.is_empty() || x.len() > 300))
    {
        return Err(invalid("invalid actor query"));
    }
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    if r.q("prefix")
        .is_some_and(|v| !(1..=300).contains(&v.encode_utf16().count()))
        || r.q("after")
            .is_some_and(|v| !(1..=4096).contains(&v.encode_utf16().count()))
    {
        return Err(invalid("invalid actor query"));
    }
    let prefix = r.q("prefix").unwrap_or("").to_lowercase();
    let named = !(ids.is_empty() && handles.is_empty() && bare.is_empty());
    let mut list = directory(s, r);
    if named {
        list.retain(|(id, actor)| {
            let handle = actor.handle.as_str();
            ids.contains(id)
                || handles.iter().any(|h| handle.eq_ignore_ascii_case(h))
                || handle.split_once('/').is_some_and(|(_, leaf)| {
                    !leaf.contains('/') && bare.iter().any(|b| leaf.eq_ignore_ascii_case(b))
                })
        });
    }
    list.sort_by_cached_key(|(id, actor)| {
        (
            actor
                .handle
                .to_lowercase()
                .encode_utf16()
                .collect::<Vec<_>>(),
            id.encode_utf16().collect::<Vec<_>>(),
        )
    });
    // Cursors encode the last visible actor's ID as big-endian UTF-16.
    // Resume from that position even if the caller changed the prefix.
    if let Some(after) = r.q("after") {
        let id = B64.decode(after).ok().and_then(|bytes| {
            let units = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect::<Vec<_>>();
            String::from_utf16(&units).ok()
        });
        let skip = list
            .iter()
            .position(|(found, _)| Some(*found) == id.as_deref())
            .ok_or_else(|| {
                Error::new(
                    400,
                    "invalid_cursor",
                    format!(
                        "after: {after} isn't where a page of actors ended: pass a page's next"
                    ),
                )
            })?
            + 1;
        list.drain(..skip);
    }
    list.retain(|(_, actor)| {
        let handle = actor.handle.to_lowercase();
        handle.starts_with(&prefix)
            && (named
                || handle.matches('/').count() <= 1
                || handle
                    .rsplit_once('/')
                    .is_some_and(|(base, _)| prefix.len() > base.len()))
    });
    let next = (list.len() > n).then(|| {
        B64.encode(
            list[n - 1]
                .0
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>(),
        )
    });
    list.truncate(n);
    let actors = list
        .into_iter()
        .map(|(id, actor)| {
            let mut view = json!(actor);
            if let Some(object) = view.as_object_mut() {
                object.remove("host");
            }
            view["id"] = json!(id);
            view
        })
        .collect::<Vec<_>>();
    Ok(json!({"actors":actors,"cursor":s.seq.to_string(),"next":next}))
}

pub(crate) fn messages(s: &State, r: &Request) -> Result<Value> {
    keys(&r.query, &["channel", "after", "limit"])?;
    let ch = channel(field(&r.query, "channel")?)?;
    let n = limit(r, 50)?;
    let after = r.q("after").map(cursor).transpose()?;
    let mut list = vec![];
    if allowed(s, r, ch, "read") {
        list = s
            .messages
            .values()
            .filter(|m| m.channel == ch && after.is_none_or(|a| seq(&m.id) > a))
            .collect();
        list.sort_by_key(|v| seq(&v.id));
        take_page(&mut list, after, n);
    }
    let stopped = if after.is_some() && list.len() == n {
        seq(&list[n - 1].id)
    } else {
        s.seq
    };
    Ok(json!({"messages":list,"cursor":stopped.to_string()}))
}

pub(crate) fn thread(s: &State, r: &Request, id: &str) -> Result<Value> {
    keys(&r.query, &["after", "limit"])?;
    let root = read(s, r, id)?.root_id();
    let after = r
        .q("after")
        .map(|id| {
            let message = lookup(s, id).ok_or_else(|| hidden(id))?;
            if message.root_id() != root {
                return Err(invalid(format!(
                    "after: {id} isn't a message of this thread"
                )));
            }
            cursor(&message.id)
        })
        .transpose()?;
    let mut replies = s
        .messages
        .values()
        .filter(|m| m.re.as_deref() == Some(root) && after.is_none_or(|a| seq(&m.id) > a))
        .collect::<Vec<_>>();
    replies.sort_by_key(|m| seq(&m.id));
    take_page(&mut replies, after, limit(r, usize::MAX)?);
    let schedules = schedules::for_thread(s, root);
    Ok(
        json!({"message":s.messages[root],"replies":replies,"cursor":s.seq.to_string(),"schedules":schedules}),
    )
}
pub(crate) fn in_channel(pattern: Option<&str>, channel: &str) -> bool {
    pattern.is_none_or(|value| match value.strip_suffix('/') {
        Some(name) => name == channel || channel.starts_with(value),
        None => value == channel,
    })
}
fn leads(name: &str, term: &str, under: bool) -> bool {
    let id = name.contains(':');
    let matches = |s: &str| {
        if id {
            s == name
        } else {
            s.eq_ignore_ascii_case(name)
        }
    };
    if matches(term) {
        return true;
    }
    if !under {
        return false;
    }
    let Some(prefix) = term.get(..name.len()) else {
        return false;
    };
    matches(prefix)
        && term[name.len()..].starts_with(if id && !name.contains('+') { '+' } else { '/' })
}
pub(crate) fn by(r: &Request, wanted: &str, actor: &str, handle: &str) -> bool {
    if wanted == "me" {
        return actor == r.actor();
    }
    let name = wanted
        .strip_suffix('/')
        .unwrap_or(wanted)
        .trim_start_matches('@');
    leads(name, actor, wanted.ends_with('/')) || leads(name, handle, wanted.ends_with('/'))
}
fn mention_terms(s: &State, r: &Request, wanted: &str) -> Vec<String> {
    if wanted == "me" {
        let me = s
            .actors
            .get(r.actor())
            .cloned()
            .unwrap_or_else(|| r.actor_view());
        return vec![r.actor().into(), me.handle];
    }
    let name = wanted.trim_end_matches('/').trim_start_matches('@');
    let mut out = vec![name.to_string()];
    if views::reads_all(s, r) {
        for (id, a) in &s.actors {
            let handle = a.handle.as_str();
            if id == name || handle.eq_ignore_ascii_case(name) {
                out.push(id.clone());
                out.push(handle.to_owned())
            }
        }
    }
    out
}

/// The filter shared by reads, long polls and registered watcher tails.
/// Matching a mutation checks both versions of its message.
pub struct Filter<'a> {
    req: &'a Request,
    text: Option<String>,
    mentions: Option<(Vec<String>, bool)>,
    labels: Vec<(&'a str, Option<&'a str>)>,
}
impl<'a> Filter<'a> {
    pub fn new(s: &State, r: &'a Request) -> Result<Self> {
        let mut labels = vec![];
        for filter in repeated(r, "label")? {
            let (k, val) = filter
                .split_once('=')
                .map_or((filter, None), |(k, v)| (k, Some(v)));
            if !k.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                || !k
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
                || filter.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
            {
                return Err(invalid(
                    "label filters look like key, key=value, or key=a|b",
                ));
            }
            labels.push((k, val));
        }
        if r.q("re")
            .is_some_and(|v| !(1..=128).contains(&v.encode_utf16().count()))
        {
            return Err(invalid("re must be 1 to 128 characters"));
        }
        if r.q("from")
            .is_some_and(|v| v.is_empty() || v.encode_utf16().count() > 165)
        {
            return Err(invalid("from must be 1 to 165 characters"));
        }
        if r.q("text")
            .is_some_and(|v| v.is_empty() || v.encode_utf16().count() > 200)
        {
            return Err(invalid("text must be 1 to 200 characters"));
        }
        Ok(Self {
            req: r,
            labels,
            text: r.q("text").map(str::to_lowercase),
            mentions: r
                .q("mentions")
                .map(|v| (mention_terms(s, r, v), v.ends_with('/'))),
        })
    }
    fn active(&self) -> bool {
        ["channel", "re", "by", "mentions", "from", "text", "label"]
            .iter()
            .any(|k| self.req.query.get(k).is_some())
    }
    pub fn watches(
        &self,
        before: Option<&Message>,
        after: &Message,
        root: Option<&Message>,
    ) -> bool {
        let ch = after.channel.as_str();
        self.matches(after, root, ch) || before.is_some_and(|m| self.matches(m, root, ch))
    }
    fn matches(&self, m: &Message, root: Option<&Message>, ch: &str) -> bool {
        let r = self.req;
        if !in_channel(r.q("channel"), ch)
            || r.q("re")
                .is_some_and(|id| m.id != id && m.re.as_deref() != Some(id))
        {
            return false;
        }
        if r.q("by").is_some_and(|name| {
            !by(
                r,
                name,
                &m.by.actor,
                m.author.as_ref().map_or("", |a| a.handle.as_str()),
            )
        }) {
            return false;
        }
        if r.q("from")
            .is_some_and(|v| m.from.as_deref().unwrap_or("board") != v)
        {
            return false;
        }
        let text = m.text.as_str();
        if self
            .text
            .as_ref()
            .is_some_and(|query| !text.to_lowercase().contains(query))
        {
            return false;
        }
        if let Some((terms, under)) = &self.mentions
            && !mentions::tokens(text)
                .iter()
                .any(|t| terms.iter().any(|term| leads(term, t.name, *under)))
        {
            return false;
        }
        self.labels.iter().all(|(key, test)| {
            let check = |v: &Message| {
                v.labels
                    .get(*key)
                    .is_some_and(|value| test.is_none_or(|set| set.split('|').any(|q| q == value)))
            };
            check(m) || root.is_some_and(check)
        })
    }
}

#[derive(Default)]
struct Activity<'a> {
    count: usize,
    last: Option<&'a Message>,
    matched: bool,
    at: u64,
}
impl<'a> Activity<'a> {
    fn update(&mut self, m: &'a Message) {
        let id = seq(&m.id);
        if m.is_root() || !m.deleted {
            self.at = self.at.max(id);
        }
        if !m.is_root() && !m.deleted {
            self.count += 1;
            if self.last.is_none_or(|last| seq(&last.id) < id) {
                self.last = Some(m)
            }
        }
    }
    fn view(&self, root: &Message) -> Value {
        json!({"message":root,"replies":self.count,"last":self.last})
    }
}
/// Summarize many roots with a single pass over the replies.
pub fn summaries(s: &State, ids: &[&str]) -> Vec<Value> {
    let mut data: HashMap<&str, Activity> = ids
        .iter()
        .filter_map(|id| s.messages.get(*id))
        .map(|m| (m.root_id(), Activity::default()))
        .collect();
    for m in s.messages.values() {
        if let Some(entry) = m.re.as_deref().and_then(|id| data.get_mut(id)) {
            entry.update(m)
        }
    }
    ids.iter()
        .map(|id| {
            let Some(m) = s.messages.get(*id) else {
                return Value::Null;
            };
            let root = m.root_id();
            data[root].view(&s.messages[root])
        })
        .collect()
}
pub fn summary(s: &State, id: &str) -> Value {
    let Some(m) = s.messages.get(id) else {
        return Value::Null;
    };
    let root = m.root_id();
    let mut entry = Activity::default();
    for reply in s
        .messages
        .values()
        .filter(|v| v.re.as_deref() == Some(root))
    {
        entry.update(reply)
    }
    entry.view(&s.messages[root])
}
pub(crate) fn threads(s: &State, r: &Request) -> Result<Value> {
    let filter = Filter::new(s, r)?;
    let n = limit(r, 50)?;
    let after = r.q("after").map(cursor).transpose()?;
    let before = r
        .q("before")
        .map(|v| {
            let (a, b) = v.split_once('.').ok_or_else(bad_cursor)?;
            Ok::<_, Error>((cursor(a)?, cursor(b)?))
        })
        .transpose()?;
    if before.is_some() && after.is_some() {
        return Err(invalid("use after or before, not both"));
    }
    let mut activity = HashMap::<&str, Activity>::new();
    for m in s.messages.values() {
        let ch = m.channel.as_str();
        if !in_channel(r.q("channel"), ch) || !allowed(s, r, ch, "read") {
            continue;
        }
        let id = m.root_id();
        let entry = activity.entry(id).or_default();
        entry.update(m);
        if !entry.matched {
            entry.matched = filter.matches(m, s.messages.get(id), ch)
        }
    }
    let mut order: Vec<_> = activity
        .into_iter()
        .filter_map(|(id, a)| {
            let m = s.messages.get(id)?;
            let position = (a.at, seq(&m.id));
            (a.matched && after.is_none_or(|v| a.at > v) && before.is_none_or(|v| position < v))
                .then_some((position, m, a))
        })
        .collect();
    order.sort_by_key(|v| v.0);
    let has_older = order.len() > n;
    take_page(&mut order, after, n);
    let mut result = json!({"cursor":s.seq.to_string()});
    if after.is_none() {
        result["older"] = if has_older {
            let (at, id) = order[0].0;
            json!(format!("{at}.{id}"))
        } else {
            Value::Null
        };
    } else if has_older {
        result["cursor"] = json!(order[n - 1].0.0.to_string());
    }
    result["threads"] = Value::Array(order.into_iter().map(|(_, m, a)| a.view(m)).collect());
    Ok(result)
}

/// Build a watcher payload with the same public event shape as the feed.
pub fn watcher_event(event: &Event, message: &Message) -> Value {
    visible_event(event, Some(message), false, false)
        .expect("only a historical read filters events")
}

// Retrospective reads only show data a message still carries. Do the checks
// against the typed message before making the response payload.
fn current_payload(
    event: &Event,
    message: &Message,
    words: bool,
    payload: &mut Value,
) -> Option<()> {
    if words
        && (message.deleted
            || event
                .message
                .as_ref()
                .is_none_or(|then| then.text != message.text))
    {
        return None;
    }
    match event.kind {
        EventKind::LabelsChanged => {
            if let Some(set) = payload["set"].as_object_mut() {
                set.retain(|key, value| {
                    message
                        .labels
                        .get(key)
                        .is_some_and(|s| Some(s.as_str()) == value.as_str())
                });
            }
        }
        EventKind::ReactionAdded | EventKind::ReactionRemoved => {
            if !message
                .reactions
                .get(string(&payload["emoji"]))
                .is_some_and(|ids| ids.iter().any(|id| id == string(&payload["by"]["actor"])))
            {
                return None;
            }
        }
        EventKind::MessageSynced | EventKind::MessageFilesSynced if message.deleted => return None,
        EventKind::MessageSyncFailed
            if message
                .undelivered
                .get(string(&payload["target"]))
                .map(String::as_str)
                != payload["error"].as_str() =>
        {
            return None;
        }
        EventKind::TaskFailed
            if message
                .task
                .as_ref()
                .and_then(|task| task.reason.as_deref())
                != payload["reason"].as_str() =>
        {
            return None;
        }
        EventKind::TaskBlocked
            if message
                .task
                .as_ref()
                .and_then(|task| task.blocked.as_ref())
                .map(|hold| hold.reason.as_str())
                != payload["reason"].as_str() =>
        {
            return None;
        }
        _ => {}
    }
    if payload.get("text").is_some() {
        payload["text"] = json!(message.text)
    }
    if payload.get("blocks").is_some() {
        payload["blocks"] = json!(message.blocks)
    }
    if payload.get("attachments").is_some() {
        payload["attachments"] = json!(message.attachments)
    }
    if payload.get("links").is_some() {
        payload["links"] = json!(message.links)
    }
    if payload.get("labels").is_some() {
        payload["labels"] = json!(message.labels)
    }
    Some(())
}

fn visible_event(
    event: &Event,
    current: Option<&Message>,
    last: bool,
    words: bool,
) -> Option<Value> {
    let mut out = json!({"cursor":event.cursor,"type":event.kind,"createdAt":event.created_at,"payload":event.payload});
    if let Some(payload) = out["payload"].as_object_mut() {
        payload.remove("token");
        payload.remove("along");
        payload.remove("mentions");
    }
    if let Some(actor) = &event.actor {
        out["actor"] = json!(actor)
    }
    if let Some(now) = current {
        if event.kind == EventKind::MessagePosted {
            out["payload"]["channel"] = json!(now.channel)
        }
        if last {
            current_payload(event, now, words, &mut out["payload"])?;
            out["message"] = json!(now);
        } else {
            let snapshot = event.message.as_ref().unwrap_or(now);
            out["message"] = json!(snapshot);
            if snapshot.channel != now.channel {
                out["message"]["channel"] = json!(now.channel)
            }
        }
    }
    Some(out)
}

pub(crate) fn events(s: &State, r: &Request) -> Result<Value> {
    check_wait(r)?;
    let filter = Filter::new(s, r)?;
    let all = flag(r, "all")?;
    let last = r
        .q("last")
        .map(|v| {
            v.parse::<usize>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| invalid("last must be between 1 and 100"))
        })
        .transpose()?;
    if last.is_some() && (r.q("after").is_some() || r.q("wait").is_some()) {
        return Err(invalid("last cannot be combined with wait or after"));
    }
    let start = r
        .q("after")
        .map(cursor)
        .transpose()?
        .unwrap_or(if last.is_some() {
            s.seq.saturating_sub(200 * 10)
        } else {
            s.seq
        });
    if start >= s.seq {
        return Ok(json!({"cursor":s.seq.to_string(),"events":[]}));
    }
    let end = if last.is_some() {
        s.seq
    } else {
        (start + 200).min(s.seq)
    };
    let mut history = HashMap::new();
    let reads_all = views::reads_all(s, r);
    let mut selected = std::collections::VecDeque::new();
    let filtered = filter.active();
    let words = filter.text.is_some() || filter.mentions.is_some();
    let from = if filtered { 0 } else { start as usize };
    for e in s.events.iter().take(end as usize).skip(from) {
        let snapshot = e.message.as_ref();
        let before = snapshot
            .filter(|_| filtered)
            .and_then(|m| history.insert(m.id.as_str(), m));
        if seq(&e.cursor) <= start {
            continue;
        }
        if !all
            && matches!(
                e.kind,
                EventKind::ActorSeen
                    | EventKind::MessageSynced
                    | EventKind::MessageFilesSynced
                    | EventKind::TaskRenewed
            )
        {
            continue;
        }
        let current = snapshot.and_then(|m| s.messages.get(&m.id));
        if let (Some(now), Some(m)) = (current, snapshot) {
            if !allowed(s, r, &now.channel, "read") {
                continue;
            }
            let root = m.re.as_deref().and_then(|id| history.get(id).copied());
            if !filter.matches(m, root, &now.channel)
                && !before.is_some_and(|v| filter.matches(v, root, &now.channel))
            {
                continue;
            }
        } else {
            let moved = e.kind == EventKind::ChannelRenamed
                && ["from", "to"]
                    .iter()
                    .all(|k| allowed(s, r, string(&e.payload[*k]), "read"));
            if !all || filtered || (!moved && !reads_all) {
                continue;
            }
        }
        if last == Some(selected.len()) {
            selected.pop_front();
        }
        selected.push_back((e, current));
    }
    let events: Vec<_> = selected
        .into_iter()
        .filter_map(|(e, current)| visible_event(e, current, last.is_some(), words))
        .collect();
    Ok(json!({"events":events,"cursor":end.to_string()}))
}
