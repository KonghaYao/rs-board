//! Recent public activity in reverse cursor order. Never forward arbitrary
//! payloads, linked snapshots, attachment data, or private claim records.
use super::*;
use board_core::EventKind;

pub(super) fn preview(m: &Message) -> Value {
    let mut labels = json!({});
    if let Some(kind) = m.labels.get("kind") {
        labels["kind"] = json!(kind);
    }
    json!({
        "id":m.id, "thread":m.root_id(), "channel":m.channel,
        "by":{"actor":m.by.actor}, "createdAt":m.created_at, "labels":labels,
        "text":m.text.chars().take(400).collect::<String>(),
    })
}

pub(super) fn list(s: &State, r: &Request) -> Result<Value> {
    let channel = r
        .q("channel")
        .filter(|c| !c.is_empty())
        .ok_or_else(|| bad("expected channel"))?;
    let thread = r.q("id");
    if thread.is_some_and(|id| index(id).unwrap_or(0) == 0) {
        return Err(bad("expected thread id"));
    }
    let limit = r
        .q("limit")
        .unwrap_or("25")
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=100).contains(n))
        .ok_or_else(|| bad("limit must be between 1 and 100"))?;
    let before = match r.q("before") {
        Some(cursor) => index(cursor).ok_or_else(|| bad("invalid cursor"))?,
        None => u64::MAX,
    };
    let end = s
        .events
        .partition_point(|e| index(&e.cursor).is_some_and(|n| n < before));
    let mut events = Vec::<Value>::new();
    let mut older = Value::Null;
    for e in s.events[..end].iter().rev() {
        if !(e.kind.is_task() && e.kind != EventKind::TaskRenewed
            || matches!(
                e.kind,
                EventKind::MessagePosted | EventKind::MessageEdited | EventKind::MessageDeleted
            ))
        {
            continue;
        }
        let Some(m) = &e.message else { continue };
        if !query::in_channel(channel, &m.channel)
            || thread.is_some_and(|id| id != m.root_id())
            || !allowed(s, r, &m.channel, "read")
        {
            continue;
        }
        let Some(now) = s.messages.get(&m.id) else {
            continue;
        };
        if now.channel != m.channel || (now.deleted && e.kind != EventKind::MessageDeleted) {
            continue;
        }
        if events.len() == limit {
            older = events[limit - 1]["cursor"].clone();
            break;
        }
        let mut message = preview(m);
        let mut payload = json!({"id":m.id,"thread":m.root_id()});
        if let Some(t) = &m.task {
            message["task"] = json!({"epoch":t.epoch,"state":t.state});
            payload["epoch"] = json!(t.epoch);
        }
        for key in ["reason", "result", "previousResult"] {
            if let Some(text) = e.payload[key].as_str() {
                payload[key] = json!(text);
            }
        }
        events.push(json!({
            "cursor":e.cursor, "type":e.kind, "at":e.at, "by":e.by.as_ref().map(|b| json!({"actor":b.actor})),
            "message":message, "payload":payload,
        }));
    }
    Ok(json!({"events":events,"older":older}))
}
