//! Fold events from the original standalone scheduler. Its log is independent
//! of the message log: schedule IDs are indices in that log, not message IDs.
use super::*;
use schedules::stamp;

fn reference(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.to_string()),
        Value::String(_) => v.clone(),
        _ => Value::Null,
    }
}
fn by(author: &Value) -> By {
    By {
        actor: string(&author["actor"]).into(),
        principal: string(&author["principal"]).into(),
        profile: author["profile"].as_str().map(str::to_owned),
        ..Default::default()
    }
}

pub fn replay_schedule(s: &mut State, kind: &str, idx: u64, payload: &Value, at: i64) {
    let data = &mut s.extra.messages;
    let through = data["scheduleSeq"].as_u64().unwrap_or_default();
    if idx <= through {
        return;
    }
    data["scheduleSeq"] = json!(idx);
    match kind {
        "schedule.created" => {
            let id = format!("s{idx}");
            let as_by = by(&payload["as"]["author"]);
            let mut actor = s
                .actors
                .get(&as_by.actor)
                .map_or_else(|| payload["as"]["actor"].clone(), |actor| json!(actor));
            if let Some(fields) = actor.as_object_mut() {
                fields.remove("id");
                fields.remove("host");
            }
            let re = reference(&payload["re"]);
            let channel = s
                .messages
                .get(string(&re))
                .map(|m| m.channel.as_str())
                .unwrap_or_else(|| string(&payload["channel"]));
            let first = stamp(payload["first"].as_i64().unwrap_or(at));
            let view = json!({"id":id,"channel":channel,"re":re,"text":payload["text"],
                 "labels":payload.get("labels").cloned().unwrap_or_else(||json!({})),
                 "noSync":payload["noSync"]==true,
                 "attachments":payload.get("attachments").cloned().unwrap_or_else(||json!([])),
                 "first":first,"next":first,"every":payload["every"],"times":payload["times"],
                 "until":payload["until"].as_i64().map(stamp),"sent":0,"last":null,
                 "state":"pending","canceled":null,"by":as_by,"author":actor,"createdAt":stamp(at)});
            data["schedules"][id] = json!({"view":view,"blind":payload["blind"]==true});
        }
        "schedule.canceled" | "schedule.fired" => {
            let id = format!("s{}", payload["id"]);
            let Some(view) = data
                .get_mut("schedules")
                .and_then(|jobs| jobs.get_mut(id))
                .and_then(|job| job.get_mut("view"))
            else {
                return;
            };
            if view["next"].is_null() {
                return;
            }
            if kind == "schedule.canceled" {
                schedules::end(view, &by(&payload["by"]), string(&payload["reason"]));
            } else if view["sent"] == payload["n"] {
                view["sent"] = json!(view["sent"].as_u64().unwrap_or_default() + 1);
                view["last"] = reference(&payload["message"]);
                view["next"] = json!(payload["next"].as_i64().map(stamp));
                if view["next"].is_null() {
                    view["state"] = json!("done")
                }
            }
        }
        _ => {}
    }
}
