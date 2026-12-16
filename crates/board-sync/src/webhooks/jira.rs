//! Jira's native webhook payloads. An issue keeps its thread when its displayed
//! key changes. The webhook's site is the source channel.
use super::*;
use providers::slug;

fn actor(key: &str, user: &Value) -> Value {
    let name = string(&user["displayName"]).trim();
    let name = if name.is_empty() { "unknown" } else { name };
    let id = user["accountId"].as_str().unwrap_or("unknown");
    let handle = slug(name);
    json!({"id":format!("{key}:user:{id}"),"name":name,"handle":if handle.is_empty(){id}else{&handle},"avatar":user["avatarUrls"]["48x48"],"isBot":user["accountType"]=="app"})
}
fn document(node: &Value) -> String {
    let kind = string(&node["type"]);
    if kind == "text" {
        return string(&node["text"]).to_owned();
    }
    if kind == "hardBreak" {
        return "\n".into();
    }
    let children: Vec<_> = node["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(document)
        .collect();
    if kind == "doc" {
        return children
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    if children.is_empty() {
        return nonempty(&node["attrs"], &["text", "url"])
            .unwrap_or_default()
            .to_owned();
    }
    children.join(if matches!(kind, "paragraph" | "heading" | "codeBlock") {
        ""
    } else {
        "\n"
    })
}
fn text(body: &Value) -> Option<String> {
    let value = body
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| document(body));
    (!value.trim().is_empty()).then(|| value.trim().into())
}
fn link(issue: &Value) -> Option<String> {
    let url = url::Url::parse(issue["self"].as_str()?).ok()?;
    if url.host_str()? == "api.atlassian.com" {
        return None;
    }
    Some(format!(
        "{}/browse/{}",
        url.origin().ascii_serialization(),
        issue["key"].as_str()?
    ))
}
fn value(input: &Value) -> String {
    let Some(raw) = input.as_str().filter(|s| !s.is_empty()) else {
        return "none".into();
    };
    let mut shown: String = raw.chars().take(200).collect();
    if shown.len() < raw.len() {
        shown.push('…')
    }
    shown
}
fn changes(items: &Value) -> (Option<String>, bool) {
    let mut lines = Vec::new();
    let mut retitled = false;
    for item in items.as_array().into_iter().flatten() {
        let Some(field) = item["field"].as_str() else {
            continue;
        };
        if matches!(field, "Key" | "summary" | "description") {
            retitled = true
        }
        if field == "description" {
            lines.push("description changed".into())
        } else {
            lines.push(format!(
                "{field}: {} → {}",
                value(&item["fromString"]),
                value(&item["toString"])
            ))
        }
    }
    ((!lines.is_empty()).then(|| lines.join("\n")), retitled)
}
fn properties(fields: &Value, number: &str) -> (Value, Vec<&'static str>, Vec<&'static str>) {
    let mut labels = json!({"issue":number});
    let mut unset = Vec::new();
    let mut owns = Vec::new();
    if let Some(state) = match string(&fields["status"]["statusCategory"]["key"]) {
        "new" => Some("unstarted"),
        "indeterminate" => Some("started"),
        "done" => Some("completed"),
        _ => None,
    } {
        labels["state"] = json!(state)
    }
    for field in ["status", "priority"] {
        let name = slug(string(&fields[field]["name"]));
        if !name.is_empty() {
            labels[field] = json!(name.chars().take(256).collect::<String>())
        } else if field == "priority" && fields.get(field).is_some_and(Value::is_null) {
            unset.push(field)
        }
    }
    if let Some(tags) = fields["labels"].as_array() {
        owns.push("tag.");
        for label in tags {
            tag(&mut labels, "tag", string(label))
        }
    }
    if let Some(assignee) = fields.get("assignee") {
        owns.push("assignee.");
        tag(&mut labels, "assignee", string(&assignee["displayName"]));
    }
    (labels, unset, owns)
}

/// Translate an unwrapped Jira issue or comment webhook. A comment on an
/// unseen issue imports the issue first. This function performs no I/O.
pub fn jira_events(key: &str, site: &str, payload: &Value) -> Vec<Value> {
    let issue = &payload["issue"];
    let number = string(&issue["key"]);
    let uuid = id(&issue["id"]);
    if uuid.is_empty() || number.is_empty() {
        return Vec::new();
    }
    let channel = format!("{key}:{site}");
    let thread = format!("{channel}:{uuid}");
    let fields = &issue["fields"];
    let (labels, unset, owns) = properties(fields, number);
    let about = |typ: &str, who: &Value, reply: Option<String>, create: bool, retitled: bool| {
        let title = format!("{number}: {}", string(&fields["summary"]));
        json!({"kind":"lifecycle","channel":channel,"thread":thread,"type":typ,"title":title.trim(),
        "url":link(issue),"body":text(&fields["description"]),"labels":labels,"unset":unset,"owns":owns,
        "author":actor(key,who),"reply":reply,"createRoot":create,"retitled":retitled})
    };
    let user = &payload["user"];
    let kind = string(&payload["webhookEvent"]);
    match kind {
        "jira:issue_created" => vec![about("issue.created", user, None, true, false)],
        "jira:issue_updated" => {
            let (description, retitled) = changes(&payload["changelog"]["items"]);
            vec![about("issue.updated", user, description, true, retitled)]
        }
        "jira:issue_deleted" => {
            let reply = format!("deleted by {}", string(&actor(key, user)["name"]));
            vec![about("issue.deleted", user, Some(reply), false, false)]
        }
        "comment_created" | "comment_updated" | "comment_deleted" => {
            let comment = &payload["comment"];
            let message = id(&comment["id"]);
            if message.is_empty() {
                return Vec::new();
            }
            let user = if kind == "comment_updated" && comment["updateAuthor"].is_object() {
                &comment["updateAuthor"]
            } else {
                &comment["author"]
            };
            let mut row = json!({"channel":channel,"thread":thread,"subthread":null,"message":message,"author":actor(key,user)});
            if kind == "comment_deleted" {
                row["kind"] = json!("deleted");
                return vec![row];
            }
            let Some(body) = text(&comment["body"]) else {
                return Vec::new();
            };
            row["text"] = json!(body);
            if kind == "comment_created" {
                row["kind"] = json!("message");
                row["isRoot"] = json!(false);
                row["context"] = Value::Null;
                vec![about("issue.commented", user, None, true, false), row]
            } else {
                row["kind"] = json!("edited");
                vec![row]
            }
        }
        _ => Vec::new(),
    }
}
