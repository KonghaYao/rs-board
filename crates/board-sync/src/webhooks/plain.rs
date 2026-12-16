use super::*;
pub(super) fn events(s: &State, key: &str, b: &Value) -> Vec<Value> {
    let data = &b["payload"];
    let item = &data["thread"];
    let mut events = Vec::new();
    let Some(uuid) = item["id"].as_str() else {
        return events;
    };
    let channel = format!("{key}:{}", string(&b["workspaceId"]));
    let thread = format!("{channel}:{uuid}");
    let typ = string(&b["type"]);
    let kind = match typ {
        "thread.thread_created" => Some(("thread.created", "createdBy")),
        "thread.thread_status_transitioned" => Some(("thread.status_changed", "statusChangedBy")),
        "thread.thread_labels_changed" => Some(("thread.labels_changed", "updatedBy")),
        "thread.thread_priority_changed" => Some(("thread.priority_changed", "updatedBy")),
        _ => None,
    };
    if kind.is_some() || receipts::owner(s, &thread).is_none() {
        let (typ, by) = kind.unwrap_or(("thread.created", "createdBy"));
        let mut labels = json!({"plain.case":uuid});
        let mut unset = Vec::new();
        for (key, field) in [
            ("plain.ref", "ref"),
            ("plain.external", "externalId"),
            ("plain.status", "status"),
        ] {
            if let Some(value) = item[field].as_str() {
                labels[key] = if field == "status" {
                    json!(value.to_lowercase())
                } else {
                    json!(value)
                }
            } else if field == "externalId" {
                unset.push(key)
            }
        }
        if let Some(priority) = item["priority"]
            .as_u64()
            .and_then(|p| ["urgent", "high", "normal", "low"].get(p as usize))
        {
            labels["priority"] = json!(priority);
        } else {
            unset.push("priority")
        }
        if let Some(tier) = item["tier"]["name"].as_str() {
            labels["tier"] = json!(providers::slug(tier))
        } else {
            unset.push("tier")
        }
        for label in item["labels"].as_array().into_iter().flatten() {
            tag(&mut labels, "tag", string(&label["labelType"]["name"]))
        }
        let title = format!(
            "{}: {}",
            item["ref"].as_str().unwrap_or(uuid),
            string(&item["title"])
        );
        events.push(json!({"kind":"lifecycle","type":typ,"channel":channel,"thread":thread,"title":title,"url":item["url"],"body":nonempty(item,&["description","previewText"]),"author":author(key,&item[by]),"labels":labels,"unset":unset,"owns":["tag."],"reply":null,"createRoot":typ=="thread.created"}))
    }
    let Some((field, context)) = [
        ("email", "email"),
        ("chat", "chat"),
        ("slackMessage", "slack"),
        ("discordMessage", "discord"),
        ("msTeamsMessage", "ms_teams"),
        ("note", "note"),
    ]
    .into_iter()
    .find(|(field, _)| data[*field].is_object()) else {
        return events;
    };
    let said = &data[field];
    let Some(message) = said["timelineEntryId"].as_str() else {
        return events;
    };
    let text = nonempty(
        said,
        &[
            "markdownContent",
            "markdown",
            "resolvedText",
            "text",
            "textContent",
        ],
    )
    .unwrap_or_default();
    if text.is_empty() && said["attachments"].is_null() {
        return events;
    }
    let user = if item["customer"]["id"].is_string()
        && said["createdBy"]["customerId"] == item["customer"]["id"]
    {
        &item["customer"]
    } else {
        &said["createdBy"]
    };
    events.push(json!({"kind":"message","thread":thread,"channel":channel,"message":message,"context":context,"subthread":null,"text":providers::slack_text(key,text),"author":author(key,user),"isRoot":false,"files":said["attachments"]}));
    events
}
