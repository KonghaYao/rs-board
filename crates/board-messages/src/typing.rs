use super::*;
use sha2::{Digest, Sha256};

pub fn expire(s: &mut State) {
    let now = millis();
    if let Some(typing) = s
        .extra
        .get_mut("messages")
        .and_then(|m| m.get_mut("typing"))
        .and_then(Value::as_array_mut)
    {
        typing.retain(|e| e["until"].as_i64().is_some_and(|time| time > now));
    }
}

pub fn stop(s: &mut State, id: &str, actor: &str) {
    if let Some(typing) = s
        .extra
        .get_mut("messages")
        .and_then(|m| m.get_mut("typing"))
        .and_then(Value::as_array_mut)
    {
        typing.retain(|e| e["thread"] != id || e["actor"]["id"] != actor);
    }
}

pub fn start(s: &mut State, r: &Request, id: &str) -> Result<Value> {
    let target = read(s, r, id)?;
    if target["deleted"] == true {
        return Err(hidden(id));
    }
    require(s, r, string(&target["channel"]), "post")?;
    let root = root_id(target).to_owned();
    let lease = match r.body.get("lease") {
        None => 120,
        Some(v) => v
            .as_i64()
            .filter(|n| (1..=120).contains(n))
            .ok_or_else(|| invalid("lease should be 1 to 120 seconds"))?,
    };
    let mut actor = s
        .actors
        .get(r.actor())
        .cloned()
        .unwrap_or_else(|| r.actor_view());
    actor["id"] = json!(r.actor());
    let mut entry = json!({"actor":actor,"thread":root,"until":millis()+lease*1000});
    if let Some(v) = r.body.get("status") {
        let status = v
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.encode_utf16().count() <= 50)
            .ok_or_else(|| invalid("status must be 1 to 50 characters"))?;
        entry["status"] = json!(status);
    }
    expire(s);
    let value = &mut s.extra["messages"]["typing"];
    if value.is_null() {
        *value = json!([])
    }
    let list = value.as_array_mut().unwrap();
    if let Some(old) = list
        .iter_mut()
        .find(|e| e["thread"] == root && e["actor"]["id"] == r.actor())
    {
        *old = entry;
    } else {
        list.push(entry)
    }
    Ok(json!({"targets":[]}))
}
pub fn list(s: &mut State, r: &Request) -> Result<Value> {
    keys(&r.query, &["channel", "after", "wait"])?;
    check_wait(r)?;
    if let Some(ch) = r.q("channel") {
        channel(ch.strip_suffix('/').unwrap_or(ch))?;
    }
    expire(s);
    let mut result = vec![];
    for item in s.extra["messages"]["typing"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(target) = s.messages.get(string(&item["thread"])) else {
            continue;
        };
        let ch = string(&target["channel"]);
        if !reads::in_channel(r.q("channel"), ch) || !allowed(s, r, ch, "read") {
            continue;
        }
        let mut public = item.clone();
        public.as_object_mut().unwrap().remove("until");
        public["channel"] = json!(ch);
        result.push(public);
    }
    let cursor = hex::encode(Sha256::digest(serde_json::to_vec(&result).unwrap()));
    Ok(json!({"typing":result,"cursor":&cursor[..32]}))
}
