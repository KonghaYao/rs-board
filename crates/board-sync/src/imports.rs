//! Imported writes use the message engine. Platform IDs remain scoped to one
//! registration and one thread; imports the board received directly use the
//! platform identity itself rather than an integration's profile.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

fn identity(s: &State, r: &Request, user: &Value, from: &str, own: bool) -> Result<(Value, Value)> {
    let author = required(user, "id")?;
    let key = key_of(author);
    if !author.contains(':')
        || (!from.is_empty() && key != from)
        || matches!(key, "local" | "board" | "oidc")
        || author.starts_with("github:repo:")
        || s.actors
            .get(author)
            .is_some_and(|v| v["kind"] != "external")
    {
        return Err(forbidden(format!("{author} isn't a user of this sync")));
    }
    let platform = provider(s, r, key, own)?;
    let id = if own {
        author.to_owned()
    } else {
        format!("{}+{author}", r.principal())
    };
    let handle = required(user, "handle")?;
    let mut avatar = user["avatar"]
        .as_str()
        .filter(|s| url::Url::parse(s).is_ok_and(|url| url.scheme() == "https"));
    if avatar.is_none() {
        avatar = s.actors.get(&id).and_then(|a| a["avatar"].as_str())
    }
    let mut view = json!({"kind":"external","platform":platform,"name":required(user,"name")?,"avatar":avatar,"handle":handle});
    if let Some(person) = user["person"].as_str() {
        if person.contains('+') {
            return Err(bad("a person is a principal, never one of its profiles"));
        }
        view["person"] = json!(person);
    }
    let by = if own {
        json!({"actor":id,"principal":author,"profile":null})
    } else {
        let principal = r.principal();
        let via = s
            .actors
            .get(principal)
            .and_then(|a| a["handle"].as_str())
            .unwrap_or_else(|| principal.rsplit(':').next().unwrap_or(principal));
        let mut slug = providers::slug(handle);
        if slug.is_empty() {
            slug = providers::slug(author.split_once(':').unwrap().1)
        }
        let room = 127usize.saturating_sub(via.chars().count()).max(1);
        let shortened: String = slug.chars().take(room).collect();
        let name = shortened.trim_matches(['-', '_', '.']);
        view["handle"] = json!(format!("{via}/{name}"));
        view["via"] = json!({"name":via,"environment":null});
        if !principal.starts_with("board:") {
            view["verified"] = json!(true)
        }
        json!({"actor":id,"principal":principal,"profile":author})
    };
    Ok((by, view))
}

fn remember(s: &mut State, by: &Value, view: &Value, first_only: bool) {
    let actor = by["actor"].as_str().unwrap();
    if s.actors
        .get(actor)
        .is_some_and(|old| first_only || old == view)
    {
        return;
    }
    s.actors.insert(actor.to_owned(), view.clone());
    for msg in s
        .messages
        .values_mut()
        .filter(|v| v["by"]["actor"] == actor)
    {
        msg["author"] = view.clone();
    }
    s.emit("actor.seen", json!({"id":actor,"actor":view}), by);
}

fn translated(s: &State, r: &Request, text: &str) -> String {
    let mentions = regex::Regex::new(r"@\[([^\]\s]+)\]").unwrap();
    let rewritten = mentions.replace_all(text, |m: &regex::Captures<'_>| {
        if registration(s, r.principal(), key_of(&m[1])).is_some() {
            format!("@[{}+{}]", r.principal(), &m[1])
        } else {
            m[0].to_owned()
        }
    });
    if rewritten.encode_utf16().count() <= 10000 {
        rewritten.into_owned()
    } else {
        text.to_owned()
    }
}

fn links(s: &State, r: &Request, incoming: &Value, carried: usize) -> Result<Value> {
    let mut rows = incoming.as_array().cloned().unwrap_or_default();
    let mut files = BTreeSet::new();
    if rows.len() > 10 {
        return Err(bad("at most 10 links"));
    }
    for row in &mut rows {
        if let Some(linked) = row["message"]
            .as_str()
            .and_then(|id| board_messages::lookup(s, id))
            .filter(|m| m["deleted"] != true && may(s, r, m, "read"))
        {
            row["message"] = linked["id"].clone();
            let author = linked["author"]
                .get("name")
                .unwrap_or(&linked["by"]["actor"]);
            let linked_files: Vec<_> = linked["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| json!({"name":f["name"],"url":null}))
                .collect();
            row["snapshot"] = json!({"author":author,"text":linked["text"],"createdAt":linked["createdAt"],"files":linked_files});
            row["unavailable"] = Value::Null;
            continue;
        }
        row["message"] = Value::Null;
        if let Some(copies) = row
            .get_mut("snapshot")
            .and_then(|v| v.get_mut("files"))
            .and_then(Value::as_array_mut)
        {
            for file in copies {
                if let Some(id) = file["attachment"].as_str() {
                    let item = s
                        .attachments
                        .get(id)
                        .filter(|_| board_messages::attachment_readable(s, r, id))
                        .ok_or_else(|| {
                            Error::new(404, "attachment_not_found", "no such attachment")
                        })?;
                    files.insert(id.to_string());
                    file["attachment"] = json!({"id":item["id"],"name":item["name"],"type":item["type"],"size":item["size"]});
                }
            }
        }
    }
    if carried + files.len() > 10 {
        return Err(bad(
            "links: a message carries at most 10 files, its links' among them",
        ));
    }
    Ok(json!(rows))
}

fn validate_origin(s: &State, origin: &Value, from: &str, thread: Option<&str>) -> Result<()> {
    if origin.is_null() {
        return Ok(());
    }
    let ext = required(origin, "thread")?;
    let message = required(origin, "message")?;
    let precise = origin["subthread"].as_str().unwrap_or(ext);
    if from.is_empty()
        || ["channel", "thread", "subthread"]
            .iter()
            .filter_map(|k| origin[*k].as_str())
            .any(|place| key_of(place) != from)
    {
        return Err(bad("an import's platform locations belong to its sync key"));
    }
    if origin["subthread"].is_string() && !precise.starts_with(&format!("{ext}:")) {
        return Err(bad("an import's subthread is in its thread"));
    }
    match receipts::owner(s, ext) {
        Some(owner) if Some(owner) != thread => {
            return Err(taken(format!(
                "{ext} is already synced with another thread"
            )));
        }
        None if thread.is_some() => {
            return Err(Error::new(
                409,
                "not_synced",
                format!("{ext} isn't synced with this thread"),
            ));
        }
        _ => {}
    }
    if receipts::locate(s, precise, Some(message)).is_some() {
        return Err(taken("that platform message is already on the board"));
    }
    Ok(())
}

fn import_id(principal: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("board-sync\u{1f}{id}").as_bytes());
    format!("sync:{principal}:{}", hex::encode(&digest[..16]))
}
pub(crate) fn posted<'a>(s: &'a State, r: &Request, id: &str) -> Option<&'a str> {
    s.extra["sync"]["posts"][r.principal()][id]
        .as_str()
        .or_else(|| s.extra["messages"]["posts"][import_id(r.principal(), id)]["message"].as_str())
}

pub(crate) fn apply(s: &mut State, r: &Request, own: bool) -> Result<Value> {
    let body = &r.body;
    let op = required(body, "op")?;
    let from = body["from"].as_str().unwrap_or_default();
    let origin = &body["origin"];
    if let Some(source) = body.get("source") {
        provider(s, r, required(source, "key")?, own)?;
    }
    let (by, actor) = identity(s, r, &body["author"], from, own)?;
    let mut req = r.clone();
    req.by = by;
    req.admin = true;
    let mut text = body["text"].as_str().unwrap_or("").to_string();
    if !own {
        text = translated(s, r, &text)
    }
    req.body["text"] = json!(text);
    let mut met = Vec::new();
    if body["mentioned"]
        .as_array()
        .is_some_and(|users| users.len() > 50)
    {
        return Err(bad("at most 50 mentioned users"));
    }
    for user in body["mentioned"].as_array().into_iter().flatten() {
        let (by, mut view) = identity(s, r, user, from, own)?;
        view.as_object_mut().unwrap().remove("person");
        let named = by["actor"].as_str().unwrap();
        if text.contains(&format!("@[{named}]")) {
            met.push((by, view))
        }
    }
    if op == "post" {
        if body["channel"].is_string() == body["re"].is_string() {
            return Err(bad("an import needs channel or re"));
        }
        let root = if let Some(re) = body["re"].as_str() {
            Some(
                board_messages::lookup(s, re)
                    .filter(|m| may(s, r, m, "read"))
                    .ok_or_else(missing)?,
            )
        } else {
            None
        };
        let channel = required(root.unwrap_or(body), "channel")?;
        if !allowed(s, r, channel, "sync") {
            return Err(forbidden(format!("this token can't sync in {channel}")));
        }
        if let Some(id) = body["id"].as_str() {
            if let Some(existing) = posted(s, r, id) {
                let re = root.and_then(|m| m["re"].as_str().or_else(|| m["id"].as_str()));
                let reply_to = root
                    .filter(|m| !m["re"].is_null())
                    .and_then(|m| m["id"].as_str());
                // A retry still names the same place and author after an edit.
                if s.messages.get(existing).is_some_and(|m| {
                    m["channel"] == channel
                        && m["by"]["actor"] == req.actor()
                        && m["re"].as_str() == re
                        && m["replyTo"].as_str() == reply_to
                }) {
                    return Ok(json!({"message":existing}));
                }
                return Err(Error::new(
                    409,
                    "duplicate_id",
                    "that id was already used for a different write",
                ));
            }
            if id.is_empty() || id.encode_utf16().count() > 200 || id.contains('\0') {
                return Err(bad("invalid import id"));
            }
            req.body["id"] = if own {
                json!(id)
            } else {
                json!(import_id(r.principal(), id))
            };
        }
        validate_origin(s, origin, from, root.and_then(|m| m["thread"].as_str()))?;
        for item in body["attachments"].as_array().into_iter().flatten() {
            let id = item
                .as_str()
                .ok_or_else(|| bad("attachment must be an ID"))?;
            if !board_messages::attachment_readable(s, r, id) {
                return Err(Error::new(
                    404,
                    "attachment_not_found",
                    "no such attachment",
                ));
            }
        }
        req.body["links"] = links(
            s,
            r,
            &body["links"],
            body["attachments"].as_array().map_or(0, Vec::len),
        )?;
        remember(s, &req.by, &actor, false);
        for (by, user) in met {
            remember(s, &by, &user, true)
        }
        let message = board_messages::import(s, &req, origin, from)?;
        let id = required(&message, "id")?;
        let thread = required(&message, "thread")?;
        if let Some(source_id) = body["id"].as_str() {
            s.extra["sync"]["posts"][r.principal()][source_id] = json!(id)
        }
        if let Some(target) = origin["thread"].as_str() {
            if message["re"].is_null() {
                receipts::attach(s, &req.by, thread, target, "thread", "config", false)?;
            }
            let precise = origin["subthread"].as_str().unwrap_or(target);
            let external = required(origin, "message")?;
            receipts::copy(
                s,
                id,
                target,
                precise,
                external,
                (!own).then_some(r.principal()),
            );
            s.extra["sync"]["byMessage"][target][external] = json!(id);
        }
        return Ok(json!({"message":id}));
    }
    if origin.is_object() == body["message"].is_string() {
        return Err(bad("a change names its message by origin or message"));
    }
    let id = if let Some(id) = body["message"].as_str() {
        Some(id.into())
    } else {
        receipts::locate(s, required(origin, "thread")?, origin["message"].as_str())
    };
    let Some((id, message)) = id
        .as_deref()
        .and_then(|id| s.messages.get(id).map(|m| (id, m)))
        .filter(|(_, m)| may(s, r, m, "sync"))
    else {
        return Ok(json!({"message":null}));
    };
    if matches!(op, "edit" | "delete") && origin.is_null() && message["by"]["actor"] != req.actor()
    {
        return Err(forbidden(format!("only the author can {op} a message")));
    }
    let carried = message["attachments"].as_array().map_or(0, Vec::len);
    remember(s, &req.by, &actor, false);
    for (by, user) in met {
        remember(s, &by, &user, true)
    }
    if op == "links" {
        let values = links(s, r, &body["links"], carried)?;
        let m = s.messages.get_mut(id).unwrap();
        m["links"] = values.clone();
        m["version"] = json!(s.seq + 1);
        let thread = m["thread"].clone();
        s.emit(
            "message.linked",
            json!({"id":id,"thread":thread,"by":req.by,"links":values,"from":body["from"]}),
            &req.by,
        );
    } else {
        let action = match op {
            "edit" | "delete" | "labels" => op,
            "react" => "reactions",
            _ => return Err(bad("unknown import op")),
        };
        req.path = format!("/messages/{id}/{action}");
        board_messages::change_import(s, &req, from)?;
    }
    Ok(json!({"message":id}))
}
