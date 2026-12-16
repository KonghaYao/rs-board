use super::*;

fn ci(s: &State, key: &str, b: &Value) -> Vec<Value> {
    let run = &b["workflow_run"];
    let result = string(&run["conclusion"]);
    if b["action"] != "completed"
        || !matches!(
            result,
            "failure" | "timed_out" | "action_required" | "startup_failure" | "success"
        )
    {
        return Vec::new();
    }
    let repo = string(&b["repository"]["full_name"]);
    let channel = format!("{key}:{repo}");
    let file = string(&run["path"]).rsplit('/').next().unwrap_or_default();
    let slug = providers::slug(file.trim_end_matches(".yml").trim_end_matches(".yaml"));
    if slug.is_empty() {
        return Vec::new();
    }
    let failed = result != "success";
    let mut events = Vec::new();
    for pr in run["pull_requests"].as_array().into_iter().flatten() {
        let n = id(&pr["number"]);
        let thread = format!("{channel}:{n}");
        if pr["head"]["sha"] != run["head_sha"] {
            continue;
        }
        let Some(root) = receipts::locate(s, &thread, None) else {
            continue;
        };
        if s.messages[&root]["labels"]["head"].is_string()
            && s.messages[&root]["labels"]["head"] != run["head_sha"]
        {
            continue;
        }
        let label: String = format!("ci.{}-{n}.{slug}", id(&b["repository"]["id"]))
            .chars()
            .take(64)
            .collect();
        let mut e = json!({"kind":"lifecycle","type":if failed{"ci.failed"}else{"ci.passed"},"channel":channel,"thread":thread,"author":author(key,&json!({"id":"actions","login":"GitHub Actions","type":"Bot"})),"createRoot":false,"labels":{},"unset":[],"title":format!("PR #{n}"),"url":format!("https://github.com/{repo}/pull/{n}")});
        if failed {
            e["labels"][label] = json!(result);
            let verdict = if result == "failure" {
                "failed".to_owned()
            } else {
                result.replace('_', " ")
            };
            let short: String = string(&run["head_sha"]).chars().take(7).collect();
            let url = run["html_url"]
                .as_str()
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            e["reply"] = json!(format!(
                "{} {verdict} on {}#{n} at {short}{url}",
                string(&run["name"]),
                repo.rsplit('/').next().unwrap_or(repo)
            ));
        } else {
            e["unset"] = json!([label])
        }
        events.push(e)
    }
    events
}

pub(super) fn events(s: &State, key: &str, b: &Value, typ: &str) -> Vec<Value> {
    if typ == "workflow_run" {
        return ci(s, key, b);
    }
    let mut events = Vec::new();
    let action = string(&b["action"]);
    let repo = string(&b["repository"]["full_name"]);
    let item = if b["pull_request"].is_object() {
        &b["pull_request"]
    } else {
        &b["issue"]
    };
    let pr = b["pull_request"].is_object() || item["pull_request"].is_object();
    let number = id(&item["number"]);
    if number.is_empty() || repo.is_empty() {
        return events;
    }
    let channel = format!("{key}:{repo}");
    let thread = if pr {
        format!("{channel}:{number}")
    } else {
        format!("{channel}:issue:{number}")
    };
    let who = &b["sender"];
    let login = who["login"].as_str().unwrap_or("someone");
    let prefix = if pr { "pr" } else { "issue" };
    let title = format!(
        "{} #{number}: {}",
        if pr { "PR" } else { "Issue" },
        string(&item["title"])
    );
    let mut tags = json!({});
    let mut owns = Vec::new();
    for (field, prefix, name) in [
        ("labels", "tag", "name"),
        ("assignees", "assignee", "login"),
    ] {
        if let Some(items) = item[field].as_array() {
            owns.push(format!("{prefix}."));
            for row in items {
                tag(&mut tags, prefix, string(&row[name]))
            }
        }
    }
    let mut root = json!({"kind":"lifecycle","type":format!("{prefix}.{action}"),"channel":channel,"thread":thread,"title":title,"url":item["html_url"],"author":author(key,who),"labels":tags,"unset":[],"owns":owns,"reply":null,"createRoot":false});
    let open = |e: &mut Value| {
        e["createRoot"] = json!(true);
        e["labels"][prefix] = json!(format!("{repo}#{number}"));
        e["labels"]["state"] = json!(if item["draft"] == true {
            "draft"
        } else {
            item["state"].as_str().unwrap_or("open")
        });
        if let Some(sha) = item["head"]["sha"].as_str() {
            e["labels"]["head"] = json!(sha)
        }
    };
    match typ {
        "issues" | "pull_request" => match action {
            "opened" | "reopened" | "ready_for_review" => {
                open(&mut root);
                if action == "ready_for_review" {
                    root["type"] = json!("pr.ready")
                }
                if action == "reopened" {
                    root["reply"] = json!(format!("reopened by {login}"))
                }
            }
            "edited" if b["changes"].get("title").is_some() => root["retitled"] = json!(true),
            "closed" => {
                let state = if item["merged"] == true {
                    "merged"
                } else {
                    "closed"
                };
                root["labels"]["state"] = json!(state);
                root["reply"] = json!(format!("{state} by {login}"));
            }
            "synchronize" => {
                root["type"] = json!("pr.synchronized");
                if let Some(sha) = item["head"]["sha"].as_str() {
                    root["labels"]["head"] = json!(sha)
                }
                root["owns"].as_array_mut().unwrap().push(json!(format!(
                    "ci.{}-{number}.",
                    id(&b["repository"]["id"])
                )));
            }
            "converted_to_draft" => {
                root["labels"]["state"] = json!("draft");
                root["type"] = json!("pr.draft")
            }
            "labeled" | "unlabeled" | "assigned" | "unassigned" => {}
            _ => return events,
        },
        "pull_request_review" => {
            root["type"] = json!(format!("review.{action}"));
            if action == "dismissed" {
                root["unset"] = json!(["review"])
            } else if action == "submitted" {
                let state = string(&b["review"]["state"]).to_lowercase();
                let mut text = Vec::new();
                if matches!(state.as_str(), "approved" | "changes_requested") {
                    root["labels"]["review"] = json!(state);
                    text.push(format!("{} by {login}", state.replace('_', " ")));
                }
                if let Some(body) = nonempty(&b["review"], &["body"]) {
                    text.push(body.into())
                }
                if text.is_empty() {
                    return events;
                }
                root["reply"] = json!(text.join("\n\n"));
            } else {
                return events;
            }
        }
        "issue_comment" | "pull_request_review_comment" => {
            let comment = &b["comment"];
            let message = id(&comment["id"]);
            let kind = match action {
                "created" => "message",
                "edited" => "edited",
                "deleted" => "deleted",
                _ => return events,
            };
            if message.is_empty()
                || (kind != "deleted" && string(&comment["body"]).trim().is_empty())
            {
                return events;
            }
            if kind == "message" && receipts::owner(s, &thread).is_none() {
                open(&mut root);
                root["type"] = json!(format!("{prefix}.commented"));
                root["author"] = author(key, &item["user"]);
                events.push(root);
            }
            let mut row = json!({"kind":kind,"channel":channel,"thread":thread,"message":message,"author":author(key,&comment["user"]),"text":comment["body"],"isRoot":false,"subthread":null,"context":null});
            if typ == "pull_request_review_comment" {
                let parent = id(&comment["in_reply_to_id"]);
                let anchor = if parent.is_empty() { &message } else { &parent };
                row["subthread"] = json!(format!("{thread}:rc:{anchor}"));
                if !parent.is_empty() {
                    row["parent"] = json!(parent)
                }
                let line = comment["line"]
                    .as_u64()
                    .map(|n| format!(":{n}"))
                    .unwrap_or_default();
                row["context"] = json!(format!("{}{line}", string(&comment["path"])));
            }
            events.push(row);
            return events;
        }
        _ => return events,
    }
    events.push(root);
    events
}
