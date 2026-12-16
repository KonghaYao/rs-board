use super::*;

pub(super) fn events(s: &State, key: &str, b: &Value) -> Vec<Value> {
    let data = &b["data"];
    let issue = if b["type"] == "Issue" {
        data
    } else {
        &data["issue"]
    };
    let number = string(&issue["identifier"]).to_uppercase();
    let uuid = issue["id"]
        .as_str()
        .or_else(|| data["issueId"].as_str())
        .unwrap_or_default();
    let team = number
        .split_once('-')
        .map(|(team, _)| team)
        .or_else(|| issue["team"]["key"].as_str());
    let mut events = Vec::new();
    let Some(team) = team.filter(|_| !uuid.is_empty()) else {
        return events;
    };
    let channel = format!("{key}:{team}");
    let thread = format!("{channel}:{uuid}");
    let actor = if b["actor"].is_object() {
        author(key, &b["actor"])
    } else {
        author(key, &data["user"])
    };
    let action = string(&b["action"]);
    let mut labels = json!({"issue":number});
    let mut own = Vec::new();
    let mut unset = Vec::new();
    if let Some(state) = nonempty(&issue["state"], &["type", "name"]) {
        labels["state"] = json!(state.to_lowercase())
    }
    if let Some(priority) = issue["priorityLabel"]
        .as_str()
        .filter(|n| *n != "No priority" && issue["priority"] != 0)
    {
        labels["priority"] = json!(providers::slug(priority))
    } else {
        unset.push("priority")
    }
    if let Some(project) = issue["project"]["name"].as_str() {
        labels["project"] = json!(providers::slug(project))
    } else if issue["projectId"].is_null() {
        unset.push("project")
    }
    if let Some(name) = nonempty(&issue["assignee"], &["displayName", "name"]) {
        tag(&mut labels, "assignee", name);
        own.push("assignee.")
    } else if issue["assigneeId"].is_null() {
        own.push("assignee.")
    }
    if let Some(tags) = issue["labels"].as_array() {
        own.push("tag.");
        for label in tags {
            tag(&mut labels, "tag", string(&label["name"]))
        }
    }
    let title = format!("{number}: {}", string(&issue["title"]));
    if b["type"] == "Issue" && matches!(action, "create" | "update")
        || b["type"] == "Comment" && action == "create" && receipts::owner(s, &thread).is_none()
    {
        let edited = action == "update";
        let kind = if edited {
            "issue.updated"
        } else if b["type"] == "Comment" {
            "issue.commented"
        } else {
            "issue.created"
        };
        let create = !edited || b["actor"]["type"] == "user" && issue["archivedAt"].is_null();
        events.push(json!({"kind":"lifecycle","type":kind,"channel":channel,"thread":thread,"title":title,"url":issue["url"],"body":issue["description"],"author":actor,"labels":labels,"unset":unset,"owns":own,"reply":null,"createRoot":create,"retitled":edited}));
    }
    if b["type"] == "Comment" {
        let kind = match action {
            "create" => "message",
            "update" => "edited",
            "remove" => "deleted",
            _ => return events,
        };
        let sub = data["parentId"]
            .as_str()
            .map(|parent| format!("{thread}:c:{parent}"));
        events.push(json!({"kind":kind,"thread":thread,"channel":channel,"message":data["id"],"subthread":sub,"parent":data["parentId"],"text":data["body"],"author":actor,"isRoot":false}));
    }
    events
}
