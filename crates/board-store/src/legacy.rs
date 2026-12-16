//! One-way import of a local Board 0.86 SQLite log. Keep the old tables intact.
//! A transaction records both the materialized view and all imported cursor rows.
use super::*;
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
fn message(s: &mut State, mut m: Value, live: bool) -> Value {
    refs(&mut m);
    let actor = m["by"]["actor"].as_str().unwrap_or_default();
    m["author"] = s.actors.get(actor).cloned().unwrap_or(Value::Null);
    m["blocks"] =
        json!(board_access::blocks(s, m["text"].as_str().unwrap_or_default()).unwrap_or_default());
    let id = m["id"].as_str().unwrap_or_default().to_owned();
    if let Some(t) = m.get_mut("task").filter(|t| t.is_object()) {
        refs(t);
        t["assignedBy"] = t["assigner"]["author"].clone();
        t["needsBy"] = t["needsSetter"]["author"].clone();
        t.as_object_mut().unwrap().remove("assigner");
        t.as_object_mut().unwrap().remove("needsSetter");
        if let Some(claim) = t.get_mut("claim").and_then(Value::as_object_mut) {
            let digest = claim.remove("token");
            if live
                && let Some(expires) = t["claim"]["until"]
                    .as_str()
                    .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            {
                s.extra["tasks"]["leases"][&id] =
                    json!({"epoch":t["epoch"],"digest":digest,"until":expires.timestamp_millis()});
            }
        }
    }
    m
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
            s.extra["uploadedBy"][&id] = json!(owner);
            s.attachments.insert(id, doc);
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
        let kind: String = row.get(1).map_err(io)?;
        let mut payload: Value =
            serde_json::from_str(&row.get::<_, String>(2).map_err(io)?).map_err(io)?;
        let event_id: Option<String> = row.get(3).map_err(io)?;
        let at = stamp(row.get(4).map_err(io)?);
        refs(&mut payload);
        if kind == "actor.seen" {
            let id = payload["actor"].as_str().unwrap_or_default().to_owned();
            let mut actor = payload.clone();
            actor.as_object_mut().unwrap().remove("actor");
            s.actors.insert(id, actor);
        }
        if kind == "task.claimed" {
            payload.as_object_mut().unwrap().remove("token");
        }
        if kind == "channel.created" {
            let path = payload["channel"].as_str().unwrap_or_default();
            s.channels.insert(
                path.to_owned(),
                json!({"path":path,"messages":0,"threads":0,"lastIndex":0}),
            );
        }
        if kind == "channel.renamed" {
            let from = payload["from"].as_str().unwrap_or_default();
            let to = payload["to"].as_str().unwrap_or_default();
            s.channels.remove(from);
            s.channels.insert(
                to.into(),
                json!({"path":to,"messages":0,"threads":0,"lastIndex":0}),
            );
        }
        let m = versions
            .remove(&idx)
            .map(|v| message(s, v, false))
            .unwrap_or(Value::Null);
        let by = payload["by"].clone();
        let mut actor = s
            .actors
            .get(by["actor"].as_str().unwrap_or_default())
            .cloned()
            .unwrap_or(Value::Null);
        if actor.is_object() {
            actor["id"] = by["actor"].clone()
        }
        if kind == "message.posted"
            && let Some(key) = event_id
        {
            let mut prior = json!({"message":cursor,"request":payload,"actor":by["actor"]});
            if m["blind"] == true {
                prior["initial"] = m.clone()
            }
            s.extra["messages"]["posts"][&key] = prior;
        }
        if kind == "task.created"
            && let Some(key) = m["thread"].as_str().filter(|k| k.starts_with("key:"))
        {
            s.extra["tasks"]["posts"][key] = json!({"by":by,"original":m});
        }
        s.seq = idx;
        s.events.push(json!({"id":cursor,"cursor":cursor,"at":at,"createdAt":at,"type":kind,"payload":payload,"by":by,"actor":actor,"message":m}));
    }
    let mut stmt = db
        .prepare("SELECT data FROM board_messages ORDER BY id")
        .map_err(io)?;
    let mut rows = stmt.query([]).map_err(io)?;
    while let Some(row) = rows.next().map_err(io)? {
        let v: Value = serde_json::from_str(&row.get::<_, String>(0).map_err(io)?).map_err(io)?;
        let m = message(s, v, true);
        let id = m["id"].as_str().unwrap_or_default();
        let path = m["channel"].as_str().unwrap_or_default();
        let channel = s
            .channels
            .entry(path.into())
            .or_insert_with(|| json!({"path":path,"messages":0,"threads":0,"lastIndex":0}));
        channel["messages"] = json!(channel["messages"].as_u64().unwrap_or_default() + 1);
        if m["re"].is_null() {
            channel["threads"] = json!(channel["threads"].as_u64().unwrap_or_default() + 1)
        }
        channel["lastIndex"] = json!(id.parse::<u64>().map_err(io)?);
        s.messages.insert(id.into(), m);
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
            s.extra["sync"]["registrations"][&owner] = payload["sync"].clone();
            s.extra["watch"]["registry"][&owner] = payload;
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
    if !db.table_exists(None, "a2_events").map_err(io)? {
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
