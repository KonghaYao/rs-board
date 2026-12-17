use super::*;
use board_core::Labels;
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
fn label_values<'a>(v: Option<&'a Value>, field: &str) -> Result<Vec<(&'a str, Option<&'a str>)>> {
    let condition = field == "if";
    let Some(v) = v else { return Ok(vec![]) };
    let obj = v
        .as_object()
        .ok_or_else(|| invalid("labels must be a map of strings"))?;
    if condition && obj.len() > 16 {
        return Err(invalid("at most 16 label conditions"));
    }
    let mut entries = Vec::with_capacity(obj.len());
    for (k, x) in obj {
        validate_label(k, field)?;
        if condition && x.is_null() {
            entries.push((k.as_str(), None));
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
        entries.push((k.as_str(), Some(value)));
    }
    Ok(entries)
}

fn labels(v: Option<&Value>, field: &str) -> Result<Labels> {
    Ok(label_values(v, field)?
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
        .collect())
}

pub(crate) fn author(s: &mut State, r: &Request) -> Actor {
    let mut actor = s.ensure_actor(r);
    actor.id = None;
    actor.host = None;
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
        .filter(|m| allowed(s, r, m.channel.as_str(), "read"))
        .map(|m| &m.thread);
    let participants = here
        .map(|thread| {
            s.messages
                .values()
                .filter(|m| m.thread == *thread)
                .map(|m| m.by.actor.as_str())
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    mentions::settle(text, &actors, &participants)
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
) -> Result<(Message, Vec<Value>)> {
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
) -> Result<(Message, Vec<Value>)> {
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
            let root = target.root_id();
            let reply = target.id.as_str();
            (
                target.channel.as_str(),
                Some(root),
                (root != reply).then_some(reply),
                target.thread.clone(),
            )
        }
        _ => return Err(invalid("a post needs channel, a reply needs re")),
    };
    let tags = labels(b.get("labels"), "labels")?;
    if !imported {
        require(s, r, ch, "post")?;
        if !tags.is_empty() {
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
            attachments.push(Attachment {
                id: id.to_owned(),
                media_type: file.media_type.clone(),
                name: file.name.clone(),
                size: file.size,
                ..Default::default()
            });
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
    let m = Message {
        channel: ch.into(),
        text,
        re: re.map(str::to_owned),
        reply_to: to.map(str::to_owned),
        thread,
        labels: tags,
        by: r.by.clone(),
        no_sync,
        created_at: now(),
        attachments,
        blocks,
        blind: (!imported && !allowed(s, r, ch, "read")).then_some(true),
        ..Default::default()
    };
    Ok((m, names))
}

/// The typed post used by task creation and the protocol wrapper.
pub fn post_with_mentions(s: &mut State, r: &Request) -> Result<(Message, Vec<Value>)> {
    deliver(s, r, None, None)
}

pub fn post(s: &mut State, r: &Request) -> Result<Value> {
    post_with_mentions(s, r).map(|(message, _)| json!(message))
}

/// A sync can use the new message directly without encoding a client response.
pub fn import_message(s: &mut State, r: &Request, origin: &Value, from: &str) -> Result<Message> {
    deliver(s, r, Some((origin, from)), None).map(|(message, _)| message)
}

pub fn import(s: &mut State, r: &Request, origin: &Value, from: &str) -> Result<Value> {
    import_message(s, r, origin, from).map(|message| json!(message))
}

// A post made without read access is replayable only as it originally
// landed. This is the one case where the message lives in an extra record.
fn existing(s: &State, r: &Request, key: &str) -> Option<Message> {
    let record = &s.extra.messages["posts"][key];
    if record["actor"] != r.actor() {
        return None;
    }
    let m = s.messages.get(record["message"].as_str()?)?;
    if allowed(s, r, &m.channel, "read") {
        Some(m.clone())
    } else if m.blind == Some(true) {
        decode(record["initial"].clone()).ok()
    } else {
        None
    }
}

pub(crate) fn posted(s: &State, r: &Request, key: &str) -> Result<Value> {
    existing(s, r, key)
        .map(|m| json!({"message":m}))
        .ok_or_else(|| Error::new(404, "post_not_found", "no post of yours has that id"))
}

pub(crate) fn create(s: &mut State, r: &Request) -> Result<Value> {
    let (message, names) = post_with_mentions(s, r)?;
    Ok(answer(json!({"message":message}), names))
}

pub(crate) fn deliver(
    s: &mut State,
    r: &Request,
    source: Option<(&Value, &str)>,
    schedule: Option<Value>,
) -> Result<(Message, Vec<Value>)> {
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
        && !s.extra.messages["posts"][key].is_null()
    {
        // Only the author's post at the same destination is a retry. Edits
        // can have changed the text and labels since it first landed.
        if let Some(message) = existing(s, r, key)
            && m.channel == message.channel
            && m.re == message.re
            && m.reply_to == message.reply_to
        {
            if m.text != message.text && !names.is_empty() {
                let present = mentions::tokens(&message.text)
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
            typing::stop(s, message.root_id(), r.actor());
            return Ok((message, names));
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
        if m.is_root()
            || s.messages
                .get(after)
                .is_none_or(|other| other.thread != m.thread)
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
            .filter(|v| v.thread == m.thread && seq(&v.id) > after_position)
            .min_by_key(|v| seq(&v.id))
        {
            return Err(conflict(
                "newer_message",
                format!("#{} came after #{after}", newer.id),
            ));
        }
    }
    if let Some((origin, from)) = source {
        m.origin = origin.clone();
        if !from.is_empty() {
            m.from = Some(from.to_owned())
        }
        if let Some(links) = b["links"].as_array() {
            m.links = links.clone()
        }
    }
    if let Some(schedule) = schedule {
        m.schedule = schedule
    }
    let version = s.seq + 1;
    let id = version.to_string();
    m.id = id.clone();
    m.version = version;
    m.revision = version;
    m.author = Some(author(s, r));
    let index = s
        .channels
        .entry(m.channel.clone())
        .or_insert_with(|| Channel::new(&m.channel));
    index.last_index = version;
    index.messages += 1;
    if m.is_root() {
        index.threads += 1
    }
    if let Some(key) = key {
        let mut record = json!({"message":id,"request":b,"actor":r.actor()});
        if m.blind == Some(true) {
            record["initial"] = json!(m)
        }
        s.extra.messages["posts"][key] = record;
    }
    let mut payload = json!({"id":id});
    if !m.attachments.is_empty() {
        payload["attachments"] = json!(m.attachments)
    }
    if !m.links.is_empty() {
        payload["links"] = json!(m.links)
    }
    if !m.schedule.is_null() {
        payload["schedule"] = m.schedule.clone()
    }
    if let Some(blind) = m.blind {
        payload["blind"] = json!(blind)
    }
    s.messages.insert(id, m.clone());
    s.emit(EventKind::MessagePosted, payload, &r.by);
    if let Some(root) = m.re.as_deref() {
        typing::stop(s, root, r.actor())
    }
    Ok((m, names))
}

pub(crate) fn create_channel(s: &mut State, r: &Request) -> Result<Value> {
    keys(&r.body, &["path"])?;
    let path = channel(field(&r.body, "path")?)?;
    require(s, r, path, "read")?;
    require(s, r, path, "post")?;
    if let Some(entry) = s.channels.get(path) {
        return Ok(json!({"created":false,"channel":entry}));
    }
    let entry = Channel::new(path);
    s.channels.insert(path.into(), entry.clone());
    s.emit(
        EventKind::ChannelCreated,
        json!({"channel":path,"by":r.by}),
        &r.by,
    );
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
    entry.path = to.into();
    s.channels.insert(to.into(), entry.clone());
    for m in s.messages.values_mut().filter(|m| m.channel == from) {
        m.channel = to.into()
    }
    schedules::rename(s, from, to);
    s.emit(
        EventKind::ChannelRenamed,
        json!({"from":from,"to":to,"by":r.by}),
        &r.by,
    );
    Ok(json!({"channel":entry}))
}

fn change_labels(m: &mut Message, b: &Value, payload: &mut Value) -> Result<()> {
    if b.get("set").is_none() && b.get("unset").is_none() {
        return Err(invalid("pass set or unset"));
    }
    let mut conditions = label_values(b.get("if"), "if")?;
    let set = labels(b.get("set"), "set")?;
    let unset = b.get("unset").cloned().unwrap_or(json!([]));
    let remove = unset
        .as_array()
        .ok_or_else(|| invalid("unset must be a list of labels"))?;
    for key in remove {
        validate_label(string(key), "unset")?
    }
    conditions.sort_unstable_by_key(|(key, _)| *key);
    for (key, wanted) in conditions {
        let held = m.labels.get(key).map(String::as_str);
        if held != wanted {
            let detail = match (held, wanted) {
                (_, None) => format!("{key} is set"),
                (None, _) => format!("{key} isn't set"),
                (Some(_), Some(value)) => format!("{key} isn't {value}"),
            };
            return Err(conflict("label_conflict", detail));
        }
    }
    payload["set"] = json!(set);
    m.labels.extend(set);
    for key in remove {
        m.labels.shift_remove(string(key));
    }
    payload["unset"] = unset;
    Ok(())
}

fn reaction(m: &mut Message, b: &Value, r: &Request, payload: &mut Value) -> Result<EventKind> {
    let emoji = normalize_emoji(field(b, "emoji")?).ok_or_else(|| invalid("invalid emoji name"))?;
    let remove = b
        .get("remove")
        .map(|v| v.as_bool().ok_or_else(|| invalid("remove must be boolean")))
        .transpose()?
        .unwrap_or(false);
    if remove {
        if let Some(ids) = m.reactions.get_mut(&emoji) {
            ids.retain(|actor| actor != r.actor());
            if ids.is_empty() {
                m.reactions.shift_remove(&emoji);
            }
        }
    } else {
        let ids = m.reactions.entry(emoji.clone()).or_default();
        if !ids.iter().any(|actor| actor == r.actor()) {
            ids.push(r.actor().into())
        }
    }
    payload["emoji"] = json!(emoji);
    Ok(if remove {
        EventKind::ReactionRemoved
    } else {
        EventKind::ReactionAdded
    })
}

/// An edit by the message's creator can supersede a task another actor put
/// on that root. Fence a live claim in the same transaction as the edit.
fn task_transition(s: &mut State, r: &Request, id: &str, deleted: bool, external: bool) {
    let Some(m) = s.messages.get_mut(id) else {
        return;
    };
    let Some(task) = &mut m.task else { return };
    let mut payload = json!({"by":r.by,"id":m.id,"thread":m.thread});
    let event = if deleted {
        if matches!(task.state, TaskState::Completed | TaskState::Canceled) {
            return;
        }
        payload["reason"] = json!("deleted");
        task.reason = Some("deleted".into());
        task.blocked = None;
        task.state = TaskState::Canceled;
        EventKind::TaskCanceled
    } else {
        let mine = owned(r, &task.owner, &task.by);
        if (mine && !external)
            || !matches!(
                task.state,
                TaskState::Ready | TaskState::Waiting | TaskState::Claimed
            )
        {
            return;
        }
        let reason = "its text was edited by someone who does not own the task";
        payload["kind"] = json!("edited");
        payload["reason"] = json!(reason);
        task.blocked = Some(Hold {
            kind: Some("edited".into()),
            reason: reason.into(),
            ..Default::default()
        });
        task.state = TaskState::Blocked;
        EventKind::TaskBlocked
    };
    s.extra.tasks.remove_lease(&m.id);
    m.version = s.seq + 1;
    task.claim = None;
    m.labels.insert("board.task".into(), task.state.to_string());
    s.emit(event, payload, &r.by);
}

pub fn change_import(s: &mut State, r: &Request, from: &str) -> Result<Value> {
    change(s, r, Some(from))
}

fn for_update<'a>(s: &'a mut State, id: &str) -> Result<&'a mut Message> {
    s.messages.get_mut(id).ok_or_else(|| hidden(id))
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
    let m = lookup(s, id).ok_or_else(|| hidden(id))?;
    let stable_id = m.id.clone();
    let id = stable_id.as_str();
    let ch = m.channel.as_str();
    let readable = source.is_some() || allowed(s, r, ch, "read");
    let external = !from.is_empty();
    let changes = matches!(action, "edit" | "delete");
    if changes {
        let mine = owned(r, &m.by.principal, &m.by.actor) || source.is_some();
        if !readable && (!mine || m.blind != Some(true)) {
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
            let revision = revision
                .as_u64()
                .filter(|&v| v > 0)
                .ok_or_else(|| invalid("revision must be a positive integer"))?;
            if m.revision != revision {
                return Err(conflict(
                    "revision_conflict",
                    if m.deleted {
                        format!("#{id} was deleted since revision {revision}")
                    } else {
                        format!(
                            "#{id} was edited since revision {revision}: it's at {}",
                            m.revision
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
    if m.deleted {
        if action == "delete" {
            return Ok(json!({"ok":true}));
        }
        return Err(Error::new(400, "message_deleted", "message was deleted"));
    }
    let mut payload = json!({"id":id,"thread":m.thread,"by":r.by});
    if action != "labels" {
        payload["from"] = json!(external.then_some(from))
    }
    let mut names = vec![];
    let kind = match action {
        "edit" => {
            let (text, found, blocks) =
                prepare_text(s, r, field(b, "text")?, false, external, false)?;
            names = found;
            let m = for_update(s, id)?;
            m.text = text;
            m.blocks = blocks;
            m.edited_at = Some(now());
            payload["text"] = json!(m.text);
            if external && let Some(links) = b["links"].as_array() {
                m.links = links.clone()
            }
            EventKind::MessageEdited
        }
        "delete" => {
            task_transition(s, r, id, true, external);
            let m = for_update(s, id)?;
            m.deleted = true;
            m.text.clear();
            m.reactions.clear();
            m.labels.clear();
            m.blocks.clear();
            m.attachments.clear();
            m.links.clear();
            if m.is_root() {
                schedules::drop_thread(s, id, &r.by)
            }
            EventKind::MessageDeleted
        }
        "labels" => {
            change_labels(for_update(s, id)?, b, &mut payload)?;
            EventKind::LabelsChanged
        }
        "reactions" => reaction(for_update(s, id)?, b, r, &mut payload)?,
        _ => return Err(Error::new(404, "not_found", "unknown message action")),
    };
    let next = s.seq + 1;
    let m = for_update(s, id)?;
    m.version = next;
    if changes {
        m.revision = next
    }
    let edited = kind == EventKind::MessageEdited;
    s.emit(kind, payload, &r.by);
    if edited {
        task_transition(s, r, id, false, external)
    }
    Ok(answer(json!({"ok":true}), names))
}
