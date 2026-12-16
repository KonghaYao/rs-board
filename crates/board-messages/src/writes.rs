use super::*;
use std::collections::HashSet;
use uuid::Uuid;

fn validate_label(name: &str, field: &str) -> Result<()> {
    if name.len() > 64
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
    {
        return Err(invalid(format!(
            "{field}: {} isn't a label key: one is 1 to 64 lowercase letters, numbers, ., _, and -, starting with a letter or number",
            json!(name)
        )));
    }
    if matches!(name, "prototype" | "constructor") {
        return Err(invalid(format!("{field}: label key is a reserved name")));
    }
    if field != "if" && name.starts_with("board.") {
        return Err(Error::new(
            400,
            "reserved_label",
            format!(
                "{name} is the board's own label: only its task writes set labels under board."
            ),
        ));
    }
    Ok(())
}
fn labels(v: Option<&Value>, field: &str) -> Result<Value> {
    let condition = field == "if";
    let Some(v) = v else { return Ok(json!({})) };
    let obj = v
        .as_object()
        .ok_or_else(|| invalid("labels must be a map of strings"))?;
    if condition && obj.len() > 16 {
        return Err(invalid("at most 16 label conditions"));
    }
    for (k, x) in obj {
        validate_label(k, field)?;
        if condition && x.is_null() {
            continue;
        }
        let value = x
            .as_str()
            .ok_or_else(|| invalid(format!("{field}.{k}: a label value must be a string")))?;
        let n = value.encode_utf16().count();
        if n > 256 {
            return Err(invalid(format!(
                "{field}.{k}: a label value is at most 256 characters, and this one has {n}"
            )));
        }
        if value.contains('\0') {
            return Err(invalid(format!(
                "{field}.{k}: label value has a NUL character or a lone surrogate"
            )));
        }
        if !condition && value.chars().any(char::is_control) {
            return Err(invalid(format!(
                "{field}.{k}: label value has a control character"
            )));
        }
    }
    Ok(v.clone())
}

pub(crate) fn author(s: &mut State, r: &Request) -> Value {
    let mut actor = s.ensure_actor(r);
    if let Some(obj) = actor.as_object_mut() {
        obj.remove("id");
        obj.remove("host");
    }
    actor
}

pub fn mentions(s: &State, r: &Request, text: &str) -> (String, Vec<Value>) {
    if !text.contains('@') {
        return (text.into(), vec![]);
    }
    let actors = reads::directory(s, r);
    let target = r.body["re"]
        .as_str()
        .or_else(|| r.path.strip_prefix("/messages/")?.split('/').next());
    let here = target
        .and_then(|id| lookup(s, id))
        .filter(|m| allowed(s, r, string(&m["channel"]), "read"))
        .map(|m| &m["thread"]);
    let participants = here
        .map(|thread| {
            s.messages
                .values()
                .filter(|m| m["thread"] == *thread)
                .map(|m| string(&m["by"]["actor"]))
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    mentions::settle(text, &actors.iter().collect::<Vec<_>>(), &participants)
}

fn check_text(text: &str, allow_empty: bool) -> Result<()> {
    if text.contains('\0') || (!allow_empty && text.trim().is_empty()) {
        return Err(invalid("message text is empty or contains NUL"));
    }
    if text.encode_utf16().count() > 10_000 {
        return Err(Error::new(
            400,
            "text_too_long",
            "A message's text is at most 10,000 characters.",
        ));
    }
    Ok(())
}

fn prepare_text(
    s: &State,
    r: &Request,
    text: &str,
    allow_empty: bool,
    source: bool,
    preserve: bool,
) -> Result<(String, Vec<Value>, Vec<Value>)> {
    check_text(text, allow_empty)?;
    if source {
        return Ok((text.to_owned(), vec![], vec![]));
    }
    let (text, names) = if preserve {
        (text.to_owned(), vec![])
    } else {
        mentions(s, r, text)
    };
    check_text(&text, allow_empty)?;
    let blocks = board_access::blocks(s, &text)?;
    Ok((text, names, blocks))
}

fn client_id(r: &Request, internal: bool) -> Result<Option<&str>> {
    if r.body.get("id").is_none() {
        return Ok(None);
    }
    let key = field(&r.body, "id")?;
    if key.encode_utf16().count() > 200 || key.contains('\0') {
        return Err(invalid("invalid client ID"));
    }
    if !internal
        && (Uuid::parse_str(key).is_ok_and(|v| v.get_version_num() == 8)
            || key.starts_with("sync:")
            || (key.starts_with("key:")
                && !key
                    .strip_prefix(&format!("key:{}:", r.principal()))
                    .is_some_and(|suffix| {
                        suffix.len() == 32
                            && suffix
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    })))
    {
        return Err(invalid("reserved client ID"));
    }
    Ok(Some(key))
}

pub fn prepare(
    s: &State,
    r: &Request,
    source: bool,
    preserve: bool,
) -> Result<(Value, Vec<Value>)> {
    prepare_write(s, r, source, preserve, false)
}

// Imports carry the platform actor in by. The sync adapter already checked
// the caller's channel access before substituting the platform identity.
fn prepare_write(
    s: &State,
    r: &Request,
    source: bool,
    preserve: bool,
    imported: bool,
) -> Result<(Value, Vec<Value>)> {
    let b = &r.body;
    let (ch, re, to, thread) = match (b.get("channel"), b.get("re")) {
        (Some(_), None) => {
            let ch = channel(field(b, "channel")?)?;
            (
                ch,
                None,
                None,
                b["id"]
                    .as_str()
                    .map_or_else(|| Uuid::new_v4().to_string(), str::to_owned),
            )
        }
        (None, Some(_)) => {
            let reply = field(b, "re")?;
            let target = if imported {
                lookup(s, reply).ok_or_else(|| hidden(reply))?
            } else {
                read(s, r, reply)?
            };
            let root = root_id(target);
            let reply = string(&target["id"]);
            (
                string(&target["channel"]),
                Some(root),
                (root != reply).then_some(reply),
                string(&target["thread"]).to_owned(),
            )
        }
        _ => return Err(invalid("a post needs channel, a reply needs re")),
    };
    let tags = labels(b.get("labels"), "labels")?;
    if !imported {
        require(s, r, ch, "post")?;
        if tags.as_object().is_some_and(|m| !m.is_empty()) {
            require(s, r, ch, "label")?
        }
    }
    let mut attachments = vec![];
    if let Some(input) = b.get("attachments") {
        let files = input
            .as_array()
            .ok_or_else(|| invalid("attachments must be an array"))?;
        if files.len() > 10 {
            return Err(invalid("a message carries at most 10 files"));
        }
        let mut attached = HashSet::new();
        for item in files {
            let id = item
                .as_str()
                .or_else(|| item["id"].as_str().filter(|_| source))
                .ok_or_else(|| invalid("attachment must be an ID"))?;
            if !attached.insert(id) {
                continue;
            }
            let file = s
                .attachments
                .get(id)
                .filter(|_| imported || attachment_readable(s, r, id))
                .ok_or_else(|| {
                    Error::new(
                        404,
                        "attachment_not_found",
                        format!("no such attachment: {id}"),
                    )
                })?;
            attachments
                .push(json!({"id":id,"type":file["type"],"name":file["name"],"size":file["size"]}));
        }
    }
    let input = b
        .get("text")
        .map(|v| v.as_str().ok_or_else(|| invalid("text must be a string")))
        .transpose()?
        .unwrap_or("");
    let (text, names, blocks) =
        prepare_text(s, r, input, !attachments.is_empty(), source, preserve)?;
    let no_sync = b
        .get("noSync")
        .map(|v| v.as_bool().ok_or_else(|| invalid("noSync must be boolean")))
        .transpose()?
        .unwrap_or(false);
    let mut m = json!({"channel":ch,"text":text,"re":re,"replyTo":to,"thread":thread,
        "labels":tags,"reactions":{},"by":r.by,"noSync":no_sync,"origin":null,
        "from":null,"createdAt":now(),"editedAt":null,"deleted":false,"undelivered":{},
        "attachments":attachments,"links":[],"blocks":blocks});
    if !imported && !allowed(s, r, ch, "read") {
        m["blind"] = json!(true)
    }
    Ok((m, names))
}

pub fn post(s: &mut State, r: &Request) -> Result<Value> {
    create(s, r, None, None).map(|mut v| v["message"].take())
}

pub fn import(s: &mut State, r: &Request, origin: &Value, from: &str) -> Result<Value> {
    create(s, r, Some((origin, from)), None).map(|mut v| v["message"].take())
}

fn existing(s: &State, r: &Request, key: &str) -> Option<Value> {
    let record = &s.extra["messages"]["posts"][key];
    if record["actor"] != r.actor() {
        return None;
    }
    let m = s.messages.get(record["message"].as_str()?)?;
    if allowed(s, r, string(&m["channel"]), "read") {
        Some(m.clone())
    } else if m["blind"] == true {
        Some(record["initial"].clone())
    } else {
        None
    }
}

pub(crate) fn posted(s: &State, r: &Request, key: &str) -> Result<Value> {
    existing(s, r, key)
        .map(|m| json!({"message":m}))
        .ok_or_else(|| Error::new(404, "post_not_found", "no post of yours has that id"))
}

pub(crate) fn create(
    s: &mut State,
    r: &Request,
    source: Option<(&Value, &str)>,
    schedule: Option<Value>,
) -> Result<Value> {
    let b = &r.body;
    let key = client_id(r, source.is_some() || schedule.is_some())?;
    let (mut m, mut names) = prepare_write(
        s,
        r,
        source.is_some_and(|(_, f)| !f.is_empty()),
        schedule.is_some(),
        source.is_some(),
    )?;
    if let Some(key) = key
        && !s.extra["messages"]["posts"][key].is_null()
    {
        // Only the author's post at the same destination is a retry. Edits
        // can have changed the text and labels since it first landed.
        if let Some(message) = existing(s, r, key)
            && ["channel", "re", "replyTo"]
                .iter()
                .all(|field| m[*field] == message[*field])
        {
            if m["text"] != message["text"] && !names.is_empty() {
                let present = mentions::tokens(string(&message["text"]))
                    .into_iter()
                    .filter(|mention| mention.exact)
                    .map(|mention| mention.name)
                    .collect::<HashSet<_>>();
                for name in &mut names {
                    if name["actor"]["id"]
                        .as_str()
                        .is_some_and(|id| !present.contains(id))
                    {
                        let candidate = name["actor"].take();
                        name["candidates"] = json!([candidate]);
                    }
                }
            }
            typing::stop(s, root_id(&message), r.actor());
            return Ok(answer(json!({"message":message}), names));
        }
        return Err(conflict(
            "duplicate_id",
            "that id was already used for a different write",
        ));
    }
    if let Some(after) = b.get("after") {
        let after = after
            .as_str()
            .ok_or_else(|| invalid("after must be a message ID"))?;
        if m["re"].is_null()
            || s.messages
                .get(after)
                .is_none_or(|other| other["thread"] != m["thread"])
        {
            return Err(Error::new(
                400,
                "invalid_after",
                "after must be a message in this thread",
            ));
        }
        let after_position = after.parse::<u64>().unwrap_or(0);
        if let Some(newer) = s
            .messages
            .values()
            .filter(|v| v["thread"] == m["thread"] && seq(&v["id"]) > after_position)
            .min_by_key(|v| seq(&v["id"]))
        {
            return Err(conflict(
                "newer_message",
                format!("#{} came after #{after}", string(&newer["id"])),
            ));
        }
    }
    if let Some((origin, from)) = source {
        m["origin"] = origin.clone();
        if !from.is_empty() {
            m["from"] = json!(from)
        }
        if b["links"].is_array() {
            m["links"] = b["links"].clone()
        }
    }
    if let Some(schedule) = schedule {
        m["schedule"] = schedule
    }
    let version = s.seq + 1;
    let id = version.to_string();
    m["id"] = json!(id);
    m["version"] = json!(version);
    m["revision"] = json!(version);
    m["author"] = author(s, r);
    let ch = string(&m["channel"]);
    let index = s.channels.entry(ch.to_owned()).or_insert_with(|| empty(ch));
    index["lastIndex"] = json!(version);
    index["messages"] = json!(index["messages"].as_u64().unwrap_or_default() + 1);
    if m["re"].is_null() {
        index["threads"] = json!(index["threads"].as_u64().unwrap_or_default() + 1)
    }
    if let Some(key) = key {
        let mut record = json!({"message":id,"request":b,"actor":r.actor()});
        if m["blind"] == true {
            record["initial"] = m.clone()
        }
        s.extra["messages"]["posts"][key] = record;
    }
    let mut payload = json!({"id":id});
    for f in ["attachments", "links", "schedule", "blind"] {
        if !m[f].is_null() && !m[f].as_array().is_some_and(Vec::is_empty) {
            payload[f] = m[f].clone()
        }
    }
    s.messages.insert(id, m.clone());
    s.emit("message.posted", payload, &r.by);
    if let Some(root) = m["re"].as_str() {
        typing::stop(s, root, r.actor())
    }
    Ok(answer(json!({"message":m}), names))
}

fn empty(path: &str) -> Value {
    json!({"path":path,"lastIndex":0,"messages":0,"threads":0})
}

pub(crate) fn create_channel(s: &mut State, r: &Request) -> Result<Value> {
    keys(&r.body, &["path"])?;
    let path = channel(field(&r.body, "path")?)?;
    require(s, r, path, "read")?;
    require(s, r, path, "post")?;
    if let Some(entry) = s.channels.get(path) {
        return Ok(json!({"created":false,"channel":entry}));
    }
    let entry = empty(path);
    s.channels.insert(path.into(), entry.clone());
    s.emit("channel.created", json!({"channel":path,"by":r.by}), &r.by);
    Ok(json!({"channel":entry,"created":true}))
}
pub(crate) fn rename(s: &mut State, r: &Request) -> Result<Value> {
    keys(&r.body, &["from", "to"])?;
    let from = channel(field(&r.body, "from")?)?;
    let to = channel(field(&r.body, "to")?)?;
    require(s, r, from, "manage")?;
    require(s, r, to, "manage")?;
    let mut entry =
        s.channels.get(from).cloned().ok_or_else(|| {
            Error::new(404, "channel_not_found", format!("unknown channel: {from}"))
        })?;
    if from == to {
        return Err(invalid("the new path must be different"));
    }
    if s.channels.contains_key(to) {
        return Err(conflict(
            "channel_exists",
            format!("channel {to} already exists"),
        ));
    }
    board_access::rename_by(s, r, from, to)?;
    s.channels.remove(from);
    entry["path"] = json!(to);
    s.channels.insert(to.into(), entry.clone());
    for m in s.messages.values_mut().filter(|m| m["channel"] == from) {
        m["channel"] = json!(to)
    }
    schedules::rename(s, from, to);
    s.emit(
        "channel.renamed",
        json!({"from":from,"to":to,"by":r.by}),
        &r.by,
    );
    Ok(json!({"channel":entry}))
}

fn change_labels(m: &mut Value, b: &Value, payload: &mut Value) -> Result<()> {
    if b.get("set").is_none() && b.get("unset").is_none() {
        return Err(invalid("pass set or unset"));
    }
    let expected = labels(b.get("if"), "if")?;
    let set = labels(b.get("set"), "set")?;
    let unset = b.get("unset").cloned().unwrap_or(json!([]));
    let remove = unset
        .as_array()
        .ok_or_else(|| invalid("unset must be a list of labels"))?;
    for key in remove {
        validate_label(string(key), "unset")?
    }
    let mut conditions = expected.as_object().unwrap().iter().collect::<Vec<_>>();
    conditions.sort_unstable_by_key(|(key, _)| *key);
    for (key, wanted) in conditions {
        if &m["labels"][key] != wanted {
            let detail = if wanted.is_null() {
                format!("{key} is set")
            } else if m["labels"].get(key).is_none() {
                format!("{key} isn't set")
            } else {
                format!("{key} isn't {}", string(wanted))
            };
            return Err(conflict("label_conflict", detail));
        }
    }
    let label_map = m["labels"].as_object_mut().unwrap();
    label_map.extend(set.as_object().unwrap().clone());
    for key in remove {
        label_map.remove(string(key));
    }
    payload["set"] = set;
    payload["unset"] = unset;
    Ok(())
}

fn reaction(m: &mut Value, b: &Value, r: &Request, payload: &mut Value) -> Result<&'static str> {
    let emoji = normalize_emoji(field(b, "emoji")?).ok_or_else(|| invalid("invalid emoji name"))?;
    let remove = b
        .get("remove")
        .map(|v| v.as_bool().ok_or_else(|| invalid("remove must be boolean")))
        .transpose()?
        .unwrap_or(false);
    let mut ids = m["reactions"][&emoji]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if remove {
        ids.retain(|id| id != r.actor())
    } else if !ids.iter().any(|id| id == r.actor()) {
        ids.push(json!(r.actor()))
    }
    if ids.is_empty() {
        m["reactions"].as_object_mut().unwrap().remove(&emoji);
    } else {
        m["reactions"][&emoji] = Value::Array(ids)
    }
    payload["emoji"] = json!(emoji);
    Ok(if remove {
        "reaction.removed"
    } else {
        "reaction.added"
    })
}

/// An edit by the message's creator can supersede a task another actor put
/// on that root. Fence a live claim in the same transaction as the edit.
fn task_transition(s: &mut State, r: &Request, m: &mut Value, deleted: bool, external: bool) {
    let task = &m["task"];
    let Some(state) = task["state"].as_str() else {
        return;
    };
    let mine = owned(r, &json!({"principal":task["owner"],"actor":task["by"]}));
    let id = string(&m["id"]).to_owned();
    let mut payload = json!({"by":r.by,"id":id,"thread":m["thread"]});
    let next = if deleted {
        if matches!(state, "completed" | "canceled") {
            return;
        }
        payload["reason"] = json!("deleted");
        m["task"]["reason"] = json!("deleted");
        m["task"]["blocked"] = Value::Null;
        "canceled"
    } else {
        if (mine && !external) || !matches!(state, "ready" | "waiting" | "claimed") {
            return;
        }
        payload["kind"] = json!("edited");
        payload["reason"] = json!("its text was edited by someone who does not own the task");
        m["task"]["blocked"] = json!({"kind":"edited","reason":payload["reason"]});
        "blocked"
    };
    if let Some(leases) = s.extra["tasks"]["leases"].as_object_mut() {
        leases.remove(&id);
    }
    m["version"] = json!(s.seq + 1);
    m["task"]["claim"] = Value::Null;
    m["task"]["state"] = json!(next);
    m["labels"]["board.task"] = json!(next);
    s.messages.insert(id, m.clone());
    s.emit(&format!("task.{next}"), payload, &r.by);
}

pub fn change_import(s: &mut State, r: &Request, from: &str) -> Result<Value> {
    change(s, r, Some(from))
}

pub(crate) fn change(s: &mut State, r: &Request, source: Option<&str>) -> Result<Value> {
    let from = source.unwrap_or_default();
    let (id, action) = r
        .path
        .trim_matches('/')
        .strip_prefix("messages/")
        .and_then(|p| p.split_once('/'))
        .ok_or_else(|| hidden(""))?;
    let b = &r.body;
    let mut m = lookup(s, id).cloned().ok_or_else(|| hidden(id))?;
    let stable_id = string(&m["id"]).to_owned();
    let id = stable_id.as_str();
    let ch = string(&m["channel"]);
    let readable = source.is_some() || allowed(s, r, ch, "read");
    let external = !from.is_empty();
    let changes = matches!(action, "edit" | "delete");
    if changes {
        let mine = owned(r, &m["by"]) || source.is_some();
        if !readable && (!mine || m["blind"] != true) {
            return Err(hidden(id));
        }
        if !mine {
            return Err(Error::new(
                403,
                "forbidden",
                "only the author can edit or delete a message",
            ));
        }
        if source.is_none() {
            require(s, r, ch, "post")?;
        }
        if let Some(revision) = b.get("revision") {
            if !revision.as_u64().is_some_and(|n| n > 0) {
                return Err(invalid("revision must be a positive integer"));
            }
            if m["revision"] != *revision {
                return Err(conflict(
                    "revision_conflict",
                    if m["deleted"] == true {
                        format!("#{id} was deleted since revision {revision}")
                    } else {
                        format!(
                            "#{id} was edited since revision {revision}: it's at {}",
                            m["revision"]
                        )
                    },
                ));
            }
        }
    } else if source.is_none() {
        if !readable {
            return Err(hidden(id));
        }
        require(
            s,
            r,
            ch,
            if action == "reactions" {
                "react"
            } else {
                "label"
            },
        )?;
    }
    if m["deleted"] == true {
        if action == "delete" {
            return Ok(json!({"ok":true}));
        }
        return Err(Error::new(400, "message_deleted", "message was deleted"));
    }
    let mut payload = json!({"id":id,"thread":m["thread"],"by":r.by});
    if action != "labels" {
        payload["from"] = json!(external.then_some(from))
    }
    let mut names = vec![];
    let kind = match action {
        "edit" => {
            let (text, found, blocks) =
                prepare_text(s, r, field(b, "text")?, false, external, false)?;
            names = found;
            m["text"] = json!(text);
            m["blocks"] = json!(blocks);
            m["editedAt"] = json!(now());
            payload["text"] = json!(text);
            if external && b["links"].is_array() {
                m["links"] = b["links"].clone()
            }
            "message.edited"
        }
        "delete" => {
            task_transition(s, r, &mut m, true, external);
            m["deleted"] = json!(true);
            m["text"] = json!("");
            for key in ["reactions", "labels"] {
                m[key] = json!({})
            }
            for key in ["blocks", "attachments", "links"] {
                m[key] = json!([])
            }
            if m["re"].is_null() {
                schedules::drop_thread(s, id, &r.by)
            }
            "message.deleted"
        }
        "labels" => {
            change_labels(&mut m, b, &mut payload)?;
            "labels.changed"
        }
        "reactions" => reaction(&mut m, b, r, &mut payload)?,
        _ => return Err(Error::new(404, "not_found", "unknown message action")),
    };
    m["version"] = json!(s.seq + 1);
    if changes {
        m["revision"] = m["version"].clone()
    }
    s.messages.insert(id.into(), m.clone());
    s.emit(kind, payload, &r.by);
    if action == "edit" {
        task_transition(s, r, &mut m, false, external)
    }
    Ok(answer(json!({"ok":true}), names))
}
