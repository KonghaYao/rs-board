//! Discovery and input checks share a closed set of fields. No arbitrary
//! path, command, identity, authorization header or claim token is forwarded.
use super::{Result, invalid};
use serde_json::{Map, Value, json};

struct Tool {
    name: &'static str,
    description: &'static str,
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

macro_rules! tool {
    ($name:literal, $help:literal, $required:expr, $optional:expr) => {
        Tool {
            name: $name,
            description: $help,
            required: &$required,
            optional: &$optional,
        }
    };
}

const TOOLS: &[Tool] = &[
    tool!(
        "channels",
        "List channels. Page with next as after. cursor is the current board event cursor.",
        [],
        ["prefix", "after", "limit"]
    ),
    tool!(
        "read",
        "Read one channel or thread by message id. Defaults to latest. Page from after=0 (channel) or the root id (thread), then use cursor or last reply id respectively.",
        [],
        ["channel", "id", "after", "limit"]
    ),
    tool!(
        "search",
        "Find threads containing text. Pass older as before to continue.",
        ["text"],
        ["channel", "by", "before", "limit"]
    ),
    tool!(
        "inbox",
        "List the current profile's inbox. Pass older as before to continue.",
        [],
        ["before", "limit", "unread"]
    ),
    tool!(
        "post",
        "Start a thread. Reuse id as a write key for retries.",
        ["channel", "text"],
        ["id", "labels"]
    ),
    tool!(
        "reply",
        "Reply to message re. Reuse id as a write key for retries.",
        ["re", "text"],
        ["id", "labels", "after"]
    ),
    tool!(
        "tasks",
        "List tasks, open by default. Page with cursor as after. Set overview for channel-wide counts and attention.",
        [],
        [
            "channel", "state", "assignee", "by", "needsId", "latest", "overview", "after", "limit"
        ]
    ),
    tool!(
        "activity",
        "Read recent channel activity, optionally for a thread id. Pass older as before for earlier events.",
        ["channel"],
        ["id", "before", "limit"]
    ),
    tool!(
        "task_create",
        "Create a task with optional prerequisite ids and assignee profile. Reuse id as a write key for retries.",
        ["channel", "text"],
        ["id", "assignee", "needs", "labels"]
    ),
    tool!(
        "task_update",
        "Assign to an assignee profile, unassign, replace needs, block or cancel with reason, unblock, reopen failed tasks or revise a completion with its epoch and reason.",
        ["id", "action"],
        ["assignee", "needs", "reason", "epoch"]
    ),
    tool!(
        "task_claim",
        "Host only. Claim a task by id. Keep proof secret.",
        ["id"],
        ["leaseSeconds"]
    ),
    tool!(
        "task_claim_ready",
        "Host only. Atomically claim the next eligible task or return task=null. Keep proof secret.",
        ["channel"],
        ["leaseSeconds", "labels"]
    ),
    tool!(
        "task_renew",
        "Host only. Renew or resume with private proof. Stop on claim_lost.",
        ["proof"],
        ["leaseSeconds"]
    ),
    tool!(
        "task_release",
        "Host only. Release a held task.",
        ["proof"],
        []
    ),
    tool!(
        "task_complete",
        "Host only. Complete a held task. Result up to 1000 UTF-16 units.",
        ["proof"],
        ["result"]
    ),
    tool!(
        "task_fail",
        "Host only. Fail a held task. Reason up to 1000 UTF-16 units.",
        ["proof", "reason"],
        []
    ),
    tool!(
        "task_block",
        "Host only. Block a held task for intervention.",
        ["proof", "reason"],
        []
    ),
    tool!(
        "events",
        "Read events after an event cursor. Start at 0. Save returned cursor even on an empty page.",
        ["after"],
        ["channel", "limit", "waitMs"]
    ),
    tool!(
        "wait",
        "Wait for events after an event cursor, up to waitMs (default 30000).",
        ["after"],
        ["channel", "limit", "waitMs"]
    ),
];

const ACTIONS: &[&str] = &[
    "assign", "unassign", "needs", "block", "unblock", "reopen", "revise", "cancel",
];
const STATES: &[&str] = &[
    "all",
    "open",
    "waiting",
    "ready",
    "claimed",
    "blocked",
    "completed",
    "failed",
    "canceled",
];

fn range(key: &str) -> Option<(u64, u64)> {
    match key {
        "limit" => Some((1, 100)),
        "epoch" => Some((1, 9_007_199_254_740_991)),
        "leaseSeconds" => Some((30, 3600)),
        "waitMs" => Some((0, 30000)),
        _ => None,
    }
}

fn field(key: &str) -> Value {
    if let Some((lo, hi)) = range(key) {
        return json!({"type":"integer","minimum":lo,"maximum":hi});
    }
    match key {
        "action" => json!({"type":"string","enum":ACTIONS}),
        "state" => json!({"type":"string","enum":STATES}),
        "unread" | "latest" | "overview" => json!({"type":"boolean"}),
        "needs" => json!({"type":"array","items":{"type":"string"}}),
        "labels" => json!({"type":"object","additionalProperties":{"type":"string"}}),
        _ => json!({"type":"string","minLength":1}),
    }
}

pub fn list() -> Vec<Value> {
    TOOLS.iter().map(|t| {
        let props = t.required.iter().chain(t.optional)
            .map(|&k| (k.to_owned(),field(k))).collect::<Map<_,_>>();
        json!({"name":t.name,"description":t.description,
            "inputSchema":{"type":"object","properties":props,"required":t.required,"additionalProperties":false}})
    }).collect()
}

fn valid(key: &str, value: &Value) -> bool {
    if let Some((lo, hi)) = range(key) {
        return value.as_u64().is_some_and(|n| (lo..=hi).contains(&n));
    }
    match key {
        "action" => value.as_str().is_some_and(|s| ACTIONS.contains(&s)),
        "state" => value.as_str().is_some_and(|s| STATES.contains(&s)),
        "unread" | "latest" | "overview" => value.is_boolean(),
        "needs" => value
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string)),
        "labels" => value
            .as_object()
            .is_some_and(|o| o.values().all(Value::is_string)),
        _ => value.as_str().is_some_and(|s| !s.is_empty()),
    }
}

pub(super) fn validate(name: &str, args: &Value) -> Result<()> {
    let t = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| invalid("unknown tool"))?;
    let fields = args
        .as_object()
        .ok_or_else(|| invalid("expected an arguments object"))?;
    for &k in t.required {
        if !fields.contains_key(k) {
            return Err(invalid(format!("missing {k}")));
        }
    }
    for (key, v) in fields {
        if !t.required.contains(&key.as_str()) && !t.optional.contains(&key.as_str()) {
            return Err(invalid("unknown argument"));
        }
        if !valid(key, v) {
            return Err(invalid(format!("invalid {key}")));
        }
    }
    if name == "read" && fields.contains_key("id") == fields.contains_key("channel") {
        return Err(invalid("specify exactly one of id and channel"));
    }
    if name == "task_update" {
        let expected: &[&str] = match args["action"].as_str() {
            Some("assign") => &["assignee"],
            Some("needs") => &["needs"],
            Some("block" | "cancel") => &["reason"],
            Some("revise") => &["epoch", "reason"],
            _ => &[],
        };
        if t.optional
            .iter()
            .any(|&f| fields.contains_key(f) != expected.contains(&f))
        {
            return Err(invalid("action arguments do not match"));
        }
    }
    Ok(())
}
