//! Projection of thread targets and message copies, including grouped review threads.
use super::*;

fn root<'a>(s: &'a State, thread: &str) -> Option<&'a Value> {
    s.messages
        .values()
        .find(|m| m["thread"] == thread && m["re"].is_null())
}
pub(crate) fn owner<'a>(s: &'a State, external: &str) -> Option<&'a str> {
    s.extra["sync"]["byThread"][external].as_str()
}
pub(crate) fn locate(s: &State, external: &str, id: Option<&str>) -> Option<String> {
    match id {
        Some(id) => s.extra["sync"]["byMessage"][external][id]
            .as_str()
            .map(str::to_owned),
        None => root(s, owner(s, external)?)?["id"]
            .as_str()
            .map(str::to_owned),
    }
}

pub(crate) fn attach(
    s: &mut State,
    by: &Value,
    thread: &str,
    target: &str,
    kind: &str,
    cause: &str,
    emit: bool,
) -> Result<bool> {
    if !target.contains(':') || !matches!(kind, "thread" | "channel") {
        return Err(bad("a sync target needs a key and a target kind"));
    }
    if kind == "thread" && owner(s, target).is_some_and(|other| other != thread) {
        return Err(taken(format!(
            "{target} is already synced with another thread"
        )));
    }
    let sync = &mut s.extra["sync"];
    let state = &mut sync["threads"][thread];
    if strings(&state["targets"]).contains(&target) {
        return Ok(false);
    }
    if !state["targets"].is_array() {
        state["targets"] = json!([]);
        state["external"] = json!({});
    }
    state["targets"].as_array_mut().unwrap().push(json!(target));
    state["kinds"][target] = json!(kind);
    if kind == "thread" {
        state["external"][target] = json!(target);
        sync["byThread"][target] = json!(thread);
    }
    if emit {
        s.emit(
            "thread.synced",
            json!({"thread":thread,"target":target,"kind":kind,"cause":cause,"by":by}),
            by,
        );
    }
    Ok(true)
}

pub(crate) fn copy(
    s: &mut State,
    id: &str,
    target: &str,
    external: &str,
    message: &str,
    by: Option<&str>,
) {
    let sync = &mut s.extra["sync"];
    let mut copy = json!({"thread":external,"message":message});
    if let Some(by) = by {
        copy["by"] = json!(by)
    }
    sync["copies"][id][target] = copy;
    sync["byMessage"][external][message] = json!(id);
    let Some(msg) = s.messages.get(id) else {
        return;
    };
    let Some(thread) = msg["thread"].as_str() else {
        return;
    };
    let state = &mut sync["threads"][thread];
    if let Some(main) = state["external"][target].as_str().map(str::to_owned) {
        sync["byMessage"][main][message] = json!(id);
    } else if msg["re"].is_null() && state["kinds"][target] == "channel" {
        state["external"][target] = json!(external);
        sync["byThread"][external] = json!(thread);
    }
}

pub(crate) fn record(s: &mut State, r: &Request, own: bool) -> Result<Value> {
    let b = &r.body;
    let id = required(b, "message")?;
    let target = required(b, "target")?;
    let kind = required(b, "kind")?;
    let msg = board_messages::lookup(s, id)
        .filter(|m| may(s, r, m, "read"))
        .ok_or_else(missing)?;
    if !may(s, r, msg, "sync") {
        return Err(forbidden("this token can't sync in this channel"));
    }
    let thread = required(msg, "thread")?.to_owned();
    let resolved = required(msg, "id")?.to_owned();
    let id = resolved.as_str();
    if kind == "thread" {
        let attached = attach(
            s,
            &r.by,
            &thread,
            target,
            required(b, "targetKind")?,
            required(b, "cause")?,
            true,
        )?;
        return Ok(json!({"ok":true,"attached":attached}));
    }
    let key = key_of(target);
    provider(s, r, key, own)?;
    if !strings(&s.extra["sync"]["threads"][&thread]["targets"]).contains(&target) {
        return Err(Error::new(
            400,
            "not_a_target",
            format!("#{id}'s thread doesn't sync with {target}"),
        ));
    }
    let mut payload = json!({"id":id,"target":target,"thread":thread});
    if !own && kind != "failed" {
        payload["syncedBy"] = json!(r.principal())
    }
    let version = s.seq + 1;
    if kind == "failed" {
        if s.extra["sync"]["receipts"][id][target][kind] == true {
            return Ok(json!({"ok":true}));
        }
        payload["error"] = json!(required(b, "error")?);
        if let Some(m) = s.messages.get_mut(id) {
            m["undelivered"][target] = payload["error"].clone();
            m["version"] = json!(version);
        }
        s.extra["sync"]["receipts"][id][target][kind] = json!(true);
        s.emit("message.sync_failed", payload, &r.by);
        return Ok(json!({"ok":true}));
    }
    if kind == "message" {
        let external = &b["external"];
        let ext = required(external, "thread")?;
        let message = required(external, "message")?;
        if key_of(ext) != key {
            return Err(bad(format!(
                "a delivery to {target} lands under {key}, not in {ext}"
            )));
        }
        if owner(s, ext).is_some_and(|other| other != thread) {
            return Err(taken(format!(
                "{ext} is already synced with another thread"
            )));
        }
        if locate(s, ext, Some(message)).is_some_and(|other| other != id) {
            return Err(taken(format!(
                "{message} in {ext} is another board message's"
            )));
        }
        if s.extra["sync"]["receipts"][id][target][kind] == true {
            return Ok(json!({"ok":true}));
        }
        s.extra["sync"]["receipts"][id][target][kind] = json!(true);
        copy(s, id, target, ext, message, (!own).then_some(r.principal()));
        if let Some(m) = s.messages.get_mut(id) {
            if let Some(failures) = m["undelivered"].as_object_mut() {
                failures.remove(target);
            }
            m["version"] = json!(version);
        }
        let mut detail = payload.clone();
        detail["external"] = external.clone();
        s.emit("message.synced", detail, &r.by);
    } else if kind != "files" {
        return Err(bad("unknown receipt kind"));
    }
    if kind == "files" || b.get("files").is_some() {
        if kind == "files" && s.extra["sync"]["receipts"][id][target][kind] == true {
            return Ok(json!({"ok":true}));
        }
        if kind == "files" {
            s.extra["sync"]["receipts"][id][target][kind] = json!(true)
        }
        let stored = &mut s.extra["sync"]["copies"][id][target];
        if stored.is_object() && stored["by"] == payload["syncedBy"] {
            stored["files"] = b["files"].clone()
        }
        payload["files"] = b["files"].clone();
        s.emit("message.files_synced", payload, &r.by);
    }
    Ok(json!({"ok":true}))
}

pub(crate) fn thread(s: &State, r: &Request, key: &str) -> Result<Value> {
    let root = root(s, key)
        .filter(|m| may(s, r, m, "sync"))
        .ok_or_else(|| {
            Error::new(
                404,
                "thread_not_found",
                format!("no thread {key} on this board"),
            )
        })?;
    let state = &s.extra["sync"]["threads"][key];
    Ok(
        json!({"thread":key,"root":root["id"],"channel":root["channel"],"targets":state.get("targets").cloned().unwrap_or(json!([])),"external":state.get("external").cloned().unwrap_or(json!({}))}),
    )
}

pub(crate) fn find(s: &State, r: &Request) -> Value {
    let thread = r
        .q("thread")
        .and_then(|ext| owner(s, ext))
        .filter(|t| root(s, t).is_some_and(|m| may(s, r, m, "sync")));
    let id = if let (Some(ext), Some(id)) = (r.q("thread"), r.q("message")) {
        locate(s, ext, Some(id))
    } else {
        r.q("post")
            .and_then(|v| imports::posted(s, r, v).map(str::to_owned))
    };
    let message = id.filter(|id| s.messages.get(id).is_some_and(|m| may(s, r, m, "sync")));
    json!({"thread":thread,"message":message})
}

pub(crate) fn copies(s: &State, r: &Request) -> Result<Value> {
    let ids = strings(&r.query["message"]);
    if !(1..=100).contains(&ids.len()) {
        return Err(bad("provide 1 to 100 message IDs"));
    }
    let mut copies = json!({});
    for id in ids {
        if !s.messages.get(id).is_some_and(|m| may(s, r, m, "sync")) {
            continue;
        }
        copies[id] = json!({});
        for (target, copy) in s.extra["sync"]["copies"][id]
            .as_object()
            .into_iter()
            .flatten()
        {
            if copy["by"] == r.principal() {
                let mut mine = copy.clone();
                if let Some(map) = mine.as_object_mut() {
                    map.remove("by");
                }
                copies[id][target] = mine;
            }
        }
    }
    Ok(json!({"copies":copies}))
}

pub(crate) fn synced(s: &State, r: &Request, id: &str) -> Result<Value> {
    let m = board_messages::lookup(s, id)
        .filter(|m| may(s, r, m, "read"))
        .ok_or_else(missing)?;
    let state = &s.extra["sync"]["threads"][required(m, "thread")?];
    let copies = &s.extra["sync"]["copies"][required(m, "id")?];
    let mut targets = Vec::new();
    for target in strings(&state["targets"]) {
        let key = key_of(target);
        let external = &state["external"][target];
        let copy = copies
            .get(target)
            .or_else(|| external.as_str().and_then(|ext| copies.get(ext)))
            .unwrap_or(&Value::Null);
        let thread = copy.get("thread").unwrap_or(external);
        targets.push(json!({"target":target,"key":key,"thread":thread,"message":copy["message"],"url":null,"undelivered":m["undelivered"][target]}));
    }
    Ok(json!({"targets":targets}))
}
