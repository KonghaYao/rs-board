//! Schedules are tracked separately from the board log. Only a delivery emits
//! a message event. Advancing to the first future slot avoids catch-up floods.
use super::*;
use chrono::{DateTime, SecondsFormat, Utc};

const MAX_MS: i64 = 366 * 86_400_000;
pub(crate) fn stamp(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn instant(v: &Value) -> Result<i64> {
    DateTime::parse_from_rfc3339(string(v))
        .map(|v| v.timestamp_millis())
        .map_err(|_| invalid("expected a timestamp with a UTC offset"))
}
fn duration(v: &Value) -> Result<i64> {
    let raw = string(v);
    let unit = match raw.as_bytes().last() {
        Some(b's') => 1000.,
        Some(b'm') => 60_000.,
        Some(b'h') => 3_600_000.,
        Some(b'd') => 86_400_000.,
        _ => return Err(invalid("durations look like 30s, 30m, 12h, or 1d")),
    };
    let n = &raw[..raw.len() - 1];
    if n.starts_with('.') || n.ends_with('.') || !n.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return Err(invalid("invalid duration"));
    }
    let value = (n.parse::<f64>().map_err(|_| invalid("invalid duration"))? * unit).round() as i64;
    if value > MAX_MS {
        return Err(invalid("schedule reaches at most a year out"));
    }
    Ok(value)
}
fn advance(s: &mut State, events: u64) -> u64 {
    let seq = &mut s.extra["messages"]["scheduleSeq"];
    let next = seq.as_u64().unwrap_or_default() + events;
    *seq = json!(next);
    next
}
pub(crate) fn create(s: &mut State, r: &Request) -> Result<Value> {
    let b = &r.body;
    let at = millis();
    let every = b.get("every").map(duration).transpose()?;
    if every.is_some_and(|v| v < 60_000) {
        return Err(invalid("every must be at least 1m"));
    }
    let first = match (b.get("in"), b.get("at"), every) {
        (Some(v), None, _) => at + duration(v)?,
        (None, Some(v), _) => instant(v)?,
        (None, None, Some(v)) => at + v,
        _ => return Err(invalid("choose at, in, or every for the first send")),
    };
    if first < at - 60_000 || first > at + MAX_MS {
        return Err(invalid("first send must be within the next year"));
    }
    let stops = ["until", "times", "for"]
        .iter()
        .filter(|k| b.get(**k).is_some())
        .count();
    if stops > 1 || stops > 0 && every.is_none() {
        return Err(invalid("choose one stop for a repeating schedule"));
    }
    let until = if let Some(v) = b.get("for") {
        Some(first + duration(v)?)
    } else {
        b.get("until").map(instant).transpose()?
    };
    if until.is_some_and(|v| v < first || v > at + MAX_MS) {
        return Err(invalid("invalid stop date"));
    }
    let times = b
        .get("times")
        .map(|v| {
            v.as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("times must be a positive integer"))
        })
        .transpose()?;
    if let Some(id) = b["re"].as_str()
        && read(s, r, id)?["deleted"] == true
    {
        return Err(hidden(id));
    }
    let (m, names) = writes::prepare(s, r, false, false)?;
    let number = advance(s, 1);
    let id = format!("s{number}");
    let view = json!({"id":id,"channel":m["channel"],"re":m["re"],"text":m["text"],"labels":m["labels"],
        "noSync":m["noSync"],"attachments":m["attachments"],"first":stamp(first),"every":every,
        "until":until.map(stamp),"times":times,"sent":0,"next":stamp(first),"last":null,
        "state":"pending","canceled":null,"by":r.by,"author":writes::author(s,r),"createdAt":now()});
    let data = &mut s.extra["messages"];
    data["schedules"][&id] =
        json!({"view":view,"admin":r.admin,"scope":r.headers["x-board-can"],"blind":m["blind"]});
    Ok(answer(json!({"schedule":view}), names))
}

fn all(s: &State) -> impl Iterator<Item = &Value> {
    s.extra["messages"]["schedules"]
        .as_object()
        .into_iter()
        .flat_map(|obj| obj.values())
}
fn ordered(mut entries: Vec<&Value>) -> Vec<&Value> {
    entries.sort_by_key(|e| {
        string(&e["id"])
            .trim_start_matches('s')
            .parse::<u64>()
            .unwrap_or(0)
    });
    entries
}
pub(crate) fn for_thread<'a>(s: &'a State, root: &str) -> Vec<&'a Value> {
    ordered(
        all(s)
            .map(|entry| &entry["view"])
            .filter(|e| e["re"] == root && e["state"] == "pending")
            .collect(),
    )
}
fn owner(s: &State, r: &Request, record: &Value) -> bool {
    let v = &record["view"];
    let ch = string(&v["channel"]);
    owned(r, &v["by"])
        && allowed(s, r, ch, "post")
        && (record["blind"] == true || allowed(s, r, ch, "read"))
}
pub(crate) fn list(s: &State, r: &Request) -> Result<Value> {
    let include_all = flag(r, "all")?;
    let root = r
        .q("re")
        .map(|id| read(s, r, id).map(root_id))
        .transpose()?;
    let views = all(s)
        .filter_map(|record| {
            let v = &record["view"];
            let ch = string(&v["channel"]);
            if !allowed(s, r, ch, "read") && !owner(s, r, record) {
                return None;
            }
            if !include_all && v["state"] != "pending"
                || root.is_some_and(|id| v["re"] != id)
                || !reads::in_channel(r.q("channel"), ch)
            {
                return None;
            }
            if r.q("by").is_some_and(|n| {
                !reads::by(
                    r,
                    n,
                    string(&v["by"]["actor"]),
                    string(&v["author"]["handle"]),
                )
            }) {
                return None;
            }
            Some(v)
        })
        .collect();
    Ok(json!({"schedules":ordered(views)}))
}
pub(crate) fn end(v: &mut Value, by: &Value, reason: &str) {
    v["next"] = Value::Null;
    v["state"] = json!("canceled");
    v["canceled"] = json!({"by":by,"reason":reason});
}
pub(crate) fn cancel(s: &mut State, r: &Request, id: &str) -> Result<Value> {
    let record = &s.extra["messages"]["schedules"][id];
    let ch = string(&record["view"]["channel"]);
    if record.is_null() || !owner(s, r, record) && !allowed(s, r, ch, "read") {
        return Err(Error::new(
            404,
            "schedule_not_found",
            format!("schedule not found: {id}"),
        ));
    }
    if !owner(s, r, record) {
        require(s, r, ch, "manage")?;
    }
    let v = &mut s.extra["messages"]["schedules"][id]["view"];
    let canceled = v["state"] == "pending";
    if canceled {
        end(v, &r.by, "canceled")
    }
    let response = json!({"schedule":v,"canceled":canceled});
    if canceled {
        advance(s, 1);
    }
    Ok(response)
}

pub(crate) fn rename(s: &mut State, from: &str, to: &str) {
    if let Some(schedules) = s.extra["messages"]["schedules"].as_object_mut() {
        for record in schedules.values_mut() {
            let v = &mut record["view"];
            if v["channel"] == from && !v["re"].is_null() {
                v["channel"] = json!(to)
            }
        }
    }
}
pub(crate) fn drop_thread(s: &mut State, id: &str, by: &Value) {
    let mut canceled = 0;
    if let Some(schedules) = s.extra["messages"]["schedules"].as_object_mut() {
        for record in schedules.values_mut() {
            let v = &mut record["view"];
            if v["re"] == id && v["state"] == "pending" {
                canceled += 1;
                end(v, by, "thread_deleted")
            }
        }
    }
    if canceled > 0 {
        advance(s, canceled);
    }
}

fn fire(s: &mut State, record: &Value, at: i64, now: i64) {
    let view = &record["view"];
    let n = view["sent"].as_u64().unwrap_or_default();
    let id = string(&view["id"]);
    let mut send = Request::new("POST", "/messages");
    send.by = view["by"].clone();
    send.admin = record["admin"] == true;
    if !record["scope"].is_null() {
        send.headers["x-board-can"] = record["scope"].clone()
    }
    send.body = json!({"text":view["text"],"labels":view["labels"],"noSync":view["noSync"],
        "attachments":view["attachments"].as_array().into_iter().flatten().map(|v|&v["id"]).collect::<Vec<_>>()});
    let target = if view["re"].is_null() {
        "channel"
    } else {
        "re"
    };
    send.body[target] = view[target].clone();
    let sent = writes::create(s, &send, None, Some(json!({"id":id,"n":n})));
    advance(s, 1);
    let v = &mut s.extra["messages"]["schedules"][id]["view"];
    match sent {
        Ok(posted) => {
            v["sent"] = json!(n + 1);
            v["last"] = posted["message"]["id"].clone();
            let next = view["every"]
                .as_i64()
                .filter(|_| view["times"].as_u64().is_none_or(|max| n + 1 < max))
                .map(|step| at + step * (1 + ((now - at) / step).max(0)))
                .filter(|next| {
                    instant(&view["until"])
                        .ok()
                        .is_none_or(|until| *next <= until)
                });
            v["next"] = json!(next.map(stamp));
            if next.is_none() {
                v["state"] = json!("done")
            }
        }
        Err(e) => {
            let reason = match e.status {
                403 | 404 => "revoked",
                _ => "dropped",
            };
            end(
                v,
                &json!({"actor":"board:schedule","principal":"board:schedule","profile":null}),
                reason,
            );
        }
    }
}

pub(crate) fn tick(s: &mut State) {
    let time = millis();
    let mut due = all(s)
        .filter_map(|record| {
            let at = instant(&record["view"]["next"]).ok()?;
            (at <= time).then(|| (at, record.clone()))
        })
        .collect::<Vec<_>>();
    due.sort_by_key(|(at, _)| *at);
    for (at, record) in due {
        fire(s, &record, at, time)
    }
}
