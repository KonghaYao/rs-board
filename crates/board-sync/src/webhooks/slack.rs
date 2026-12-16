use super::*;

pub(super) fn event(s: &State, key: &str, b: &Value) -> Option<Value> {
    let event = &b["event"];
    let reaction = matches!(
        event["type"].as_str(),
        Some("reaction_added" | "reaction_removed")
    );
    let item = if reaction { &event["item"] } else { event };
    let channel = format!("{key}:{}", item["channel"].as_str()?);
    let (kind, message) = match (event["type"].as_str()?, event["subtype"].as_str()) {
        ("message", Some("message_changed")) => ("edited", &event["message"]),
        ("message", Some("message_deleted")) => ("deleted", &event["previous_message"]),
        ("message", Some("channel_join" | "channel_leave" | "message_replied")) => return None,
        ("message" | "app_mention", _) => ("message", event),
        _ if reaction => ("reaction", item),
        _ => return None,
    };
    let ts = message["ts"]
        .as_str()
        .or_else(|| event["deleted_ts"].as_str())?;
    let thread = message["thread_ts"]
        .as_str()
        .map(|root| format!("{channel}:{root}"))
        .or_else(|| thread_of(s, &channel, ts).map(str::to_owned))
        .unwrap_or_else(|| format!("{channel}:{ts}"));
    let user = nonempty(message, &["user", "bot_id"])
        .or_else(|| event["user"].as_str())
        .unwrap_or("unknown");
    let name = nonempty(message, &["username"])
        .or_else(|| message["bot_profile"]["name"].as_str())
        .unwrap_or(user);
    let actor = author(
        key,
        &json!({"id":user,"name":name,"isBot":message["bot_id"].is_string()}),
    );
    let mut row =
        json!({"kind":kind,"channel":channel,"thread":thread,"message":ts,"author":actor});
    if reaction {
        row["emoji"] = event["reaction"].clone();
        row["added"] = json!(event["type"] == "reaction_added");
    } else if kind != "deleted" {
        let text = providers::slack_text(key, string(&message["text"]));
        if let Some(files) = message["files"].as_array() {
            row["files"] = json!(files)
        }
        if text.trim().is_empty()
            && !row["files"]
                .as_array()
                .is_some_and(|files| !files.is_empty())
        {
            return None;
        }
        row["text"] = json!(text);
        row["isRoot"] = json!(message["thread_ts"].as_str().is_none_or(|root| root == ts));
        row["subthread"] = Value::Null;
        row["context"] = Value::Null;
    }
    Some(row)
}
