//! Project stored snapshots for the caller who is reading them. A link may
//! outlive the reader's access to the channel where the linked message lives.
use super::*;

pub(crate) fn reads_all(s: &State, r: &Request) -> bool {
    allowed(s, r, "*", "read") && s.channels.keys().all(|c| allowed(s, r, c, "read"))
}

fn carries(message: &Value, id: &str) -> bool {
    let has = |v: &Value| v["id"] == id;
    message["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .any(has)
        || message["links"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|link| {
                link["snapshot"]["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|f| has(&f["attachment"]))
            })
}

/// Shared by reads and writes, including a file carried in a link snapshot.
pub fn attachment_readable(s: &State, r: &Request, id: &str) -> bool {
    s.extra["uploadedBy"][id] == r.principal()
        || reads_all(s, r)
        || s.messages.values().any(|m| {
            m["deleted"] != true && carries(m, id) && allowed(s, r, string(&m["channel"]), "read")
        })
}

/// Only descend into protocol containers, leaving user data, block values
/// and schemas unchanged even if they have properties named "links".
pub fn project(s: &State, r: &Request, doc: &mut Value) {
    if !reads_all(s, r) {
        project_nested(s, r, doc);
    }
}
fn project_nested(s: &State, r: &Request, doc: &mut Value) {
    if let Some(items) = doc.as_array_mut() {
        for item in items {
            project_nested(s, r, item)
        }
        return;
    }
    let Some(obj) = doc.as_object_mut() else {
        return;
    };
    if let Some(links) = obj.get_mut("links").and_then(Value::as_array_mut) {
        for link in links {
            let Some(id) = link["message"].as_str() else {
                continue;
            };
            if !s
                .messages
                .get(id)
                .is_some_and(|m| allowed(s, r, string(&m["channel"]), "read"))
            {
                *link = json!({"url":link["url"],"message":null,"snapshot":null,"unavailable":"not_readable"});
            }
        }
    }
    for (k, v) in obj {
        match k.as_str() {
            "message" | "messages" | "replies" | "threads" | "thread" | "first" | "last"
            | "before" | "events" | "event" | "payload" | "tasks" | "task" | "item" | "items"
            | "matches" | "match" | "root" => project_nested(s, r, v),
            _ => {}
        }
    }
}
