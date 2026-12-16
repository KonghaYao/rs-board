use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_core::millis;
use chrono::{DateTime, SecondsFormat, Utc};
use rand::{RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

fn generated() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(super) fn lease_ms(b: &Value) -> Result<i64> {
    let Some(v) = b.get("lease") else {
        return Ok(900_000);
    };
    let seconds = v
        .as_f64()
        .filter(|s| (30.0..=3600.0).contains(s))
        .ok_or_else(|| bad("lease: a lease is 30 to 3600 seconds"))?;
    Ok((seconds * 1000.0) as i64)
}

pub(super) fn supplied(b: &Value) -> Result<Option<&str>> {
    let Some(v) = b.get("token") else {
        return Ok(None);
    };
    let token = str_of(v);
    if token.len() != 43
        || !token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(bad("a claim token is 32 bytes in base64url: 43 characters"));
    }
    Ok(Some(token))
}

fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("current time plus one hour")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn matches_secret(s: &State, id: &str, token: &str) -> bool {
    let lease = &s.extra["tasks"]["leases"][id];
    let digest = hex::encode(Sha256::digest(token));
    lease["epoch"] == s.messages[id]["task"]["epoch"]
        && bool::from(str_of(&lease["digest"]).as_bytes().ct_eq(digest.as_bytes()))
}

pub(super) fn lapsed(s: &State, id: &str) -> bool {
    let lease = &s.extra["tasks"]["leases"][id];
    let task = &s.messages[id]["task"];
    task["state"] == "claimed"
        && (lease["epoch"] != task["epoch"] || lease["until"].as_i64().unwrap_or(0) <= millis())
}

pub(super) fn expire(s: &mut State, id: &str) {
    let epoch = s.messages[id]["task"]["epoch"].clone();
    change(
        s,
        id,
        "task.expired",
        json!({"state":"ready","claim":null}),
        json!({"epoch":epoch}),
        None,
    );
}

/// Expire current leases in deadline order. A changed epoch or a renewal supersedes
/// the previous deadline in the same transaction, so stale timers cannot take a task.
pub fn tick(s: &mut State) {
    let at = millis();
    let mut due: Vec<_> = s.extra["tasks"]["leases"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, lease)| {
            let until = lease["until"].as_i64()?;
            if until > at {
                return None;
            }
            let root = s.messages.get(id)?;
            (root["task"]["state"] == "claimed" && root["task"]["epoch"] == lease["epoch"])
                .then(|| (until, index(id), id.clone()))
        })
        .collect();
    due.sort_unstable();
    for (_, _, id) in due {
        expire(s, &id);
    }
}

/// The proof, not the actor that presents it, identifies a live claim.
pub(super) fn fenced(s: &State, id: &str, b: &Value) -> Result<()> {
    let token = str_of(&b["token"]);
    if token.is_empty()
        || token.encode_utf16().count() > 128
        || b["epoch"].as_u64().unwrap_or(0) == 0
    {
        return Err(bad("a claim is its positive epoch and its token"));
    }
    let task = &s.messages[id]["task"];
    if task["state"] != "claimed"
        || task["epoch"] != b["epoch"]
        || lapsed(s, id)
        || !matches_secret(s, id, token)
    {
        return Err(conflict(
            "claim_lost",
            format!("this claim on #{id} is over: claim it again"),
        ));
    }
    Ok(())
}

pub(super) fn renew(s: &mut State, r: &Request, id: &str) -> Result<Value> {
    let ms = millis() + lease_ms(&r.body)?;
    let until = iso(ms);
    s.extra["tasks"]["leases"][id]["until"] = json!(ms);
    let mut claim = s.messages[id]["task"]["claim"].clone();
    claim["until"] = json!(until);
    change(
        s,
        id,
        "task.renewed",
        json!({"claim":claim}),
        json!({"epoch":r.body["epoch"],"until":until}),
        Some(r),
    );
    Ok(json!({"task":s.messages[id],"until":until}))
}

pub(super) fn existing(s: &State, id: &str, token: &str) -> Option<Value> {
    let root = &s.messages[id];
    let t = &root["task"];
    if t["state"] != "claimed" || lapsed(s, id) || !matches_secret(s, id, token) {
        return None;
    }
    Some(json!({"epoch":t["epoch"],"until":t["claim"]["until"],"token":token}))
}

fn assigned(r: &Request, t: &Value) -> bool {
    let Some(target) = t["for"].as_str() else {
        return true;
    };
    t["owner"] == r.principal()
        && r.actor() != r.principal()
        && (target == r.actor()
            || target
                .strip_prefix(r.actor())
                .is_some_and(|rest| rest.starts_with('/') && !rest.contains(':')))
}

pub(super) fn claim(s: &mut State, r: &Request, id: &str) -> Result<Value> {
    let duration = lease_ms(&r.body)?;
    let secret = supplied(&r.body)?;
    let root = &s.messages[id];
    if let Some(existing) = secret.and_then(|token| existing(s, id, token)) {
        return Ok(json!({"task":root,"claim":existing}));
    }
    let t = &root["task"];
    let state = str_of(&t["state"]);
    match state {
        "waiting" => {
            let waits = prerequisites(t).join(", #");
            return Err(conflict(
                "task_waiting",
                format!("#{id} waits for #{waits}"),
            ));
        }
        "blocked" => {
            return Err(conflict(
                "task_blocked",
                format!(
                    "#{id} is held for a person: {}",
                    str_of(&t["blocked"]["reason"])
                ),
            ));
        }
        "ready" | "claimed" => {}
        _ => return Err(finished(id, state)),
    }
    if !assigned(r, t) {
        return Err(conflict(
            "task_assigned",
            format!("#{id} is assigned to {}", str_of(&t["for"])),
        ));
    }
    let epoch = t["epoch"].as_u64().unwrap_or(0) + 1;
    if state == "claimed" {
        if !lapsed(s, id) {
            return Err(conflict(
                "task_claimed",
                format!("#{id} is claimed until {}", str_of(&t["claim"]["until"])),
            ));
        }
        s.seen(r);
        expire(s, id);
    }
    let token = secret.map(str::to_owned).unwrap_or_else(generated);
    let end = millis() + duration;
    let until = iso(end);
    let digest = hex::encode(Sha256::digest(&token));
    s.extra["tasks"]["leases"][id] = json!({"epoch":epoch,"until":end,"digest":digest});
    change(
        s,
        id,
        "task.claimed",
        json!({"state":"claimed","epoch":epoch,"claim":{"actor":r.actor(),"until":until}}),
        json!({"epoch":epoch,"until":until}),
        Some(r),
    );
    Ok(json!({"task":s.messages[id],"claim":{"epoch":epoch,"until":until,"token":token}}))
}

fn valid_channel(path: &str) -> bool {
    path.len() <= 2048
        && path
            .split('/')
            .all(|part| valid_kind(part) && !part.contains('.'))
}

pub(super) fn next(s: &mut State, r: &Request) -> Result<Value> {
    let b = &r.body;
    lease_ms(b)?;
    supplied(b)?;
    let channel = str_of(&b["channel"]);
    let path = channel.strip_suffix('/').unwrap_or(channel);
    if !valid_channel(path) {
        return Err(bad("invalid channel path"));
    }
    if let Some(wait) = b.get("wait")
        && !wait.as_f64().is_some_and(|v| (0.0..=300.0).contains(&v))
    {
        return Err(bad("wait: expected 0 to 300 seconds"));
    }
    let mut owners = HashSet::from([r.principal()]);
    if let Some(from) = b.get("from") {
        let list = from
            .as_array()
            .ok_or_else(|| bad("from: expected owner IDs"))?;
        if list.len() > 32 {
            return Err(bad("from: a claim takes tasks from at most 32 owners"));
        }
        for value in list {
            let owner = str_of(value);
            if owner.is_empty() || owner.encode_utf16().count() > 256 {
                return Err(bad("from: invalid owner"));
            }
            if owner.chars().any(char::is_whitespace)
                || !owner
                    .split_once(':')
                    .is_some_and(|(provider, who)| !provider.is_empty() && !who.is_empty())
            {
                return Err(Error::new(
                    400,
                    "invalid_from",
                    format!(
                        "from: {owner} is a handle, which several can share: name the owner by ID"
                    ),
                ));
            }
            owners.insert(owner);
        }
    }
    if path == channel {
        require(s, r, path, "label")?;
    }
    if path != channel
        && !board_access::summary(s, r)
            .as_object()
            .into_iter()
            .flatten()
            .any(|(_, permissions)| {
                permissions == "all"
                    || permissions
                        .as_array()
                        .is_some_and(|values| values.iter().any(|v| v == "label"))
            })
    {
        return Err(Error::new(
            403,
            "forbidden",
            "this token can't label anywhere, so it can't claim a task",
        ));
    }
    let labels = if let Some(label) = b.get("label") {
        let entries = label
            .as_object()
            .ok_or_else(|| bad("label: expected a label map"))?;
        if entries.iter().any(|(k, v)| {
            !valid_kind(k)
                || matches!(k.as_str(), "prototype" | "constructor")
                || k.len() > 64
                || !v
                    .as_str()
                    .is_some_and(|text| text.encode_utf16().count() <= 256 && !text.contains('\0'))
        }) {
            return Err(bad("label: expected label keys and string values"));
        }
        Some(entries)
    } else {
        None
    };
    // An exact assignment wins even if the pool has an older task. A parent
    // profile can claim a descendant's task by ID, never automatically.
    let id = s
        .messages
        .iter()
        .filter_map(|(id, m)| {
            let t = &m["task"];
            if !query::in_channel(channel, channel_of(m))
                || m["deleted"] == true
                || (t["state"] != "ready" && !lapsed(s, id))
                || !allowed(s, r, channel_of(m), "label")
                || labels.is_some_and(|entries| entries.iter().any(|(k, v)| &m["labels"][k] != v))
            {
                return None;
            }
            let mine = t["for"] == r.actor() && t["owner"] == r.principal();
            if !mine && (!t["for"].is_null() || !owners.contains(str_of(&t["owner"]))) {
                return None;
            }
            Some((!mine, index(id)?, id))
        })
        .min()
        .map(|(_, _, id)| id.clone());
    match id {
        Some(id) => claim(s, r, &id),
        None => Ok(json!({"task":null})),
    }
}
