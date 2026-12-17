//! One-way import of a local Board 0.86 SQLite log. Keep the old tables intact.
//! A transaction records both the materialized view and all imported cursor rows.
use super::*;
use board_core::{By, Channel, EventKind, Lease, Message, TaskPost, decode};
use chrono::{DateTime, SecondsFormat};
use serde_json::json;
use std::collections::BTreeMap;

fn stamp(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn wire_id(v: &mut Value) {
    if v.is_number() {
        *v = json!(v.to_string())
    }
}
fn member(v: &mut Value, key: &str) {
    if let Some(val) = v.get_mut(key) {
        wire_id(val)
    }
}
fn refs(v: &mut Value) {
    for key in ["id", "re", "replyTo", "message"] {
        member(v, key)
    }
    if let Some(needs) = v.get_mut("needs").and_then(Value::as_array_mut) {
        for need in needs {
            wire_id(need)
        }
    }
    if let Some(links) = v.get_mut("links").and_then(Value::as_array_mut) {
        for link in links {
            member(link, "message")
        }
    }
}
fn message(s: &mut State, mut raw: Value, live: bool) -> Result<Message> {
    refs(&mut raw);
    if let Some(task) = raw.get_mut("task").filter(|t| t.is_object()) {
        refs(task);
        // A2 stores the author together with the index where it set this field.
        for (from, to) in [("assigner", "assignedBy"), ("needsSetter", "needsBy")] {
            if let Some(mut change) = task.as_object_mut().unwrap().remove(from) {
                task[to] = change["author"].take();
            }
        }
    }
    let mut msg: Message = decode(raw).map_err(io)?;
    msg.author = s.actors.get(&msg.by.actor).cloned();
    msg.blocks = board_access::blocks(s, &msg.text).unwrap_or_default();
    if let Some(task) = &mut msg.task
        && let Some(claim) = &mut task.claim
    {
        // The digest only belongs in the private lease index, never on a
        // message or on an event snapshot, even for a historical claim.
        let token = claim.rest.remove("token");
        if live
            && let Some(Value::String(digest)) = token
            && let Ok(expires) = DateTime::parse_from_rfc3339(&claim.until)
        {
            s.extra.tasks.set_lease(
                &msg.id,
                Lease {
                    epoch: task.epoch,
                    digest,
                    until: expires.timestamp_millis(),
                    ..Lease::default()
                },
            );
        }
    }
    Ok(msg)
}
fn attachments(s: &mut State, dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let path = entry.map_err(io)?.path();
        if path.extension().and_then(|v| v.to_str()) != Some("json") {
            continue;
        }
        let mut doc: Value =
            serde_json::from_slice(&std::fs::read(&path).map_err(io)?).map_err(io)?;
        let Some(id) = doc["id"].as_str().map(str::to_string) else {
            continue;
        };
        if path.file_stem().and_then(|v| v.to_str()) == Some(&id) {
            let owner = doc.as_object_mut().unwrap().remove("uploadedBy");
            s.extra.uploaded_by[&id] = json!(owner);
            s.attachments.insert(id, decode(doc).map_err(io)?);
        }
    }
    Ok(())
}

fn legacy_log(db: &Connection, s: &mut State) -> Result<()> {
    let mut versions = BTreeMap::new();
    let mut stmt = db
        .prepare("SELECT log_index,data FROM board_versions ORDER BY log_index")
        .map_err(io)?;
    let mut rows = stmt.query([]).map_err(io)?;
    while let Some(row) = rows.next().map_err(io)? {
        let idx: u64 = row.get(0).map_err(io)?;
        versions.insert(
            idx,
            serde_json::from_str::<Value>(&row.get::<_, String>(1).map_err(io)?).map_err(io)?,
        );
    }
    let mut stmt=db.prepare("SELECT idx,event_type,payload,event_id,created_at FROM a2_events WHERE session_id=?1 ORDER BY idx").map_err(io)?;
    let mut rows = stmt.query(["board\x1fboard"]).map_err(io)?;
    while let Some(row) = rows.next().map_err(io)? {
        let idx: u64 = row.get(0).map_err(io)?;
        let cursor = idx.to_string();
        let kind = EventKind::from(row.get::<_, String>(1).map_err(io)?.as_str());
        let mut payload: Value =
            serde_json::from_str(&row.get::<_, String>(2).map_err(io)?).map_err(io)?;
        let event_id: Option<String> = row.get(3).map_err(io)?;
        let at = stamp(row.get(4).map_err(io)?);
        refs(&mut payload);
        match kind {
            EventKind::ActorSeen => {
                let id = payload["actor"].as_str().unwrap_or_default().to_owned();
                let mut actor = payload.clone();
                actor.as_object_mut().unwrap().remove("actor");
                s.actors.insert(id, decode(actor).map_err(io)?);
            }
            EventKind::TaskClaimed => {
                payload.as_object_mut().unwrap().remove("token");
            }
            EventKind::ChannelCreated => {
                let path = payload["channel"].as_str().unwrap_or_default();
                s.channels.insert(path.to_owned(), Channel::new(path));
            }
            EventKind::ChannelRenamed => {
                let from = payload["from"].as_str().unwrap_or_default();
                let to = payload["to"].as_str().unwrap_or_default();
                s.channels.remove(from);
                s.channels.insert(to.into(), Channel::new(to));
            }
            _ => {}
        }
        let msg = versions
            .remove(&idx)
            .map(|raw| message(s, raw, false))
            .transpose()?;
        let by: Option<By> = decode(payload["by"].clone()).map_err(io)?;
        let actor = by.as_ref().and_then(|author| s.event_actor(author));
        if kind == EventKind::MessagePosted
            && let Some(key) = event_id
        {
            let mut prior = json!({"message":cursor,"request":payload,"actor":by.as_ref().map(|author| &author.actor)});
            if let Some(m) = msg.as_ref().filter(|m| m.blind == Some(true)) {
                prior["initial"] = json!(m)
            }
            s.extra.messages["posts"][&key] = prior;
        }
        if kind == EventKind::TaskCreated
            && let Some(m) = msg.as_ref().filter(|m| m.thread.starts_with("key:"))
        {
            s.extra.tasks.posts.insert(
                m.thread.clone(),
                TaskPost {
                    by: by.clone().unwrap_or_else(|| m.by.clone()),
                    original: m.clone(),
                    ..TaskPost::default()
                },
            );
        }
        s.seq = idx;
        s.events.push(Event {
            id: cursor.clone(),
            cursor,
            created_at: at.clone(),
            at,
            kind,
            payload,
            by,
            actor,
            message: msg,
            ..Event::default()
        });
    }
    // A2 changes the indexed channel on rename but leaves the historical
    // JSON document untouched. Older stores may lack the indexed column.
    let mut stmt = db
        .prepare("SELECT * FROM board_messages ORDER BY id")
        .map_err(io)?;
    let channel_column = stmt.column_index("channel").ok();
    let mut rows = stmt.query([]).map_err(io)?;
    while let Some(row) = rows.next().map_err(io)? {
        let raw = serde_json::from_str(&row.get::<_, String>("data").map_err(io)?).map_err(io)?;
        let mut msg = message(s, raw, true)?;
        if let Some(col) = channel_column
            && let Some(path) = row.get::<_, Option<String>>(col).map_err(io)?
        {
            msg.channel = path;
        }
        let channel = s
            .channels
            .entry(msg.channel.clone())
            .or_insert_with(|| Channel::new(&msg.channel));
        channel.messages += 1;
        if msg.is_root() {
            channel.threads += 1;
        }
        channel.last_index = msg.id.parse().map_err(io)?;
        s.messages.insert(msg.id.clone(), msg);
    }
    Ok(())
}

fn auxiliary(db: &Connection, s: &mut State, schemas: bool) -> Result<()> {
    let mut stmt=db.prepare("SELECT session_id,idx,event_type,payload,created_at FROM a2_events WHERE session_id != ?1 AND (session_id = ?2) = ?3 ORDER BY session_id,idx").map_err(io)?;
    let mut rows = stmt
        .query(params![
            "board\x1fboard",
            "board-schemas\x1fschemas",
            schemas
        ])
        .map_err(io)?;
    while let Some(row) = rows.next().map_err(io)? {
        let session: String = row.get(0).map_err(io)?;
        let idx: u64 = row.get(1).map_err(io)?;
        let kind: String = row.get(2).map_err(io)?;
        let mut payload: Value =
            serde_json::from_str(&row.get::<_, String>(3).map_err(io)?).map_err(io)?;
        let at: i64 = row.get(4).map_err(io)?;
        if kind == "watchers.registered" {
            let owner = payload["owner"].as_str().unwrap_or_default().to_owned();
            payload.as_object_mut().unwrap().remove("principal");
            s.extra.sync["registrations"][&owner] = payload["sync"].clone();
            s.extra.watch["registry"][&owner] = payload;
        } else if session.starts_with("board-schedules\x1f") {
            board_messages::replay_schedule(s, &kind, idx, &payload, at);
        } else if session.starts_with("board-readers\x1f")
            || session.starts_with("board-access\x1f")
            || schemas
        {
            board_access::replay(s, &session, &kind, idx, &payload, at);
        }
    }
    Ok(())
}

pub(super) fn import(db: &mut Connection, dir: &Path) -> Result<()> {
    let has_events: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='a2_events' COLLATE NOCASE)",
            [],
            |row| row.get(0),
        )
        .map_err(io)?;
    if !has_events {
        return Ok(());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io)?;
    let rev: i64 = tx
        .query_row("SELECT revision FROM board_state WHERE id=1", [], |r| {
            r.get(0)
        })
        .map_err(io)?;
    if rev != 0 {
        return Ok(());
    }
    let mut state = State::default();
    attachments(&mut state, dir)?;
    auxiliary(&tx, &mut state, true)?;
    legacy_log(&tx, &mut state)?;
    board_sync::replay(&mut state)?;
    auxiliary(&tx, &mut state, false)?;
    for event in std::mem::take(&mut state.events) {
        tx.execute(
            "INSERT INTO board_events VALUES (?1,?2)",
            params![sequence(&event)?, serde_json::to_vec(&event).map_err(io)?],
        )
        .map_err(io)?;
    }
    tx.execute(
        "UPDATE board_state SET revision=1,body=?1 WHERE id=1",
        [encode(&mut state)?],
    )
    .map_err(io)?;
    tx.commit().map_err(io)
}
