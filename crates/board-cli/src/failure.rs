//! Describe a remote error using the operation the person requested. The
//! board's own text remains detail, separate from local recovery commands.
use super::*;

pub fn doing(a: &Args) -> String {
    let cmd = a.cmd.as_str();
    let sub = a.sub.as_str();
    let target = a.arg(0).unwrap_or("the board");
    let other = a.arg(1).unwrap_or("it");
    let message = format!("#{}", id(target));
    let named = if is_ref(target) {
        message.as_str()
    } else {
        target
    };
    let whose = a
        .get("as")
        .map(|s| format!("{s}'s"))
        .unwrap_or_else(|| "your".into());
    match (cmd, sub) {
        ("read", _) if link(target) => "read that link".into(),
        ("read", _) => format!("read {named}"),
        ("post", _) if !is_ref(target) => format!("post to {target}"),
        ("post" | "reply", _) => format!("reply to {message}"),
        ("edit" | "delete" | "label", _) => format!("{cmd} {message}"),
        ("react", _) => format!("react to {message}"),
        ("typing", "list") => format!(
            "list who's typing{}",
            a.arg(0).map(|v| format!(" in {v}")).unwrap_or_default()
        ),
        ("typing", _) => format!("show typing in {message}"),
        ("sync", "remove") => format!("remove sync {target}"),
        ("sync", _) if a.pos.len() > 1 => format!("sync {target} with {other}"),
        ("sync", _) => format!("list where {message} is synced"),
        ("syncs", _) if !a.pos.is_empty() => format!("list {target}'s syncs"),
        ("schedule", "cancel") => format!("cancel schedule {target}"),
        ("schedule", _) => format!("schedule a message in {named}"),
        ("channels", "create" | "rename") => format!("{sub} {target}"),
        ("projects", "list") => "list projects".into(),
        ("projects", "add" | "update" | "remove") => {
            format!("{sub} a resource in project {target}")
        }
        ("projects", "move") => format!("move {other} from project {target}"),
        ("projects", "unshare") => format!("revoke access to project {target}"),
        ("projects", _) => format!("{sub} project {target}"),
        ("tasks", "") if !a.pos.is_empty() => format!("list tasks in {target}"),
        ("tasks", "claim" | "run") if a.has("ready") => format!("claim a task in {target}"),
        ("tasks", "claim" | "run") => format!("claim task {message}"),
        ("tasks", "create") if a.has("file") => format!("create tasks in {target}"),
        ("tasks", "create") if is_ref(target) => format!("make {message} a task"),
        ("tasks", "create") => format!("create a task in {target}"),
        ("tasks", "renew") => format!("renew the claim on task {message}"),
        ("tasks", "needs") => format!("change what task {message} needs"),
        ("tasks", _) if !sub.is_empty() => format!("{sub} task {message}"),
        ("grants", "create") => format!("create the grant{}", if a.has("file") { "s" } else { "" }),
        ("grants", "update" | "revoke") => format!("{sub} grant {target}"),
        ("grants", "explain") => format!("explain {target}"),
        ("schemas", "create") => format!("register schema {target}"),
        ("schemas", "inspect") => format!("read schema {target}"),
        ("sources", "events") => format!("read {target}'s events"),
        ("sources", "read" | "join") => format!("{sub} {other} on {target}"),
        ("download", _) => format!("download {target}"),
        ("inbox", "") => format!(
            "{} {whose} inbox",
            if a.has("wait") { "wait on" } else { "read" }
        ),
        ("inbox", "follows") => a
            .get("as")
            .map(|s| format!("list what {s} follows"))
            .unwrap_or_else(|| "list what you follow".into()),
        ("inbox", "add") => format!("add {named} to {whose} inbox"),
        ("inbox", "remove") => format!("remove {named} from {whose} inbox"),
        ("inbox", "mark") => format!(
            "mark {named} {}",
            if a.has("unread") { "unread" } else { "read" }
        ),
        ("inbox", _) => format!("{sub} {named}"),
        ("tail", _) => format!("follow {target}"),
        ("wait", _) => format!("wait on {target}"),
        ("whoami", _) => "reach the board".into(),
        ("conformance", _) => "check the board".into(),
        (
            "sources" | "schemas" | "grants" | "tasks" | "actors" | "channels" | "schedules"
            | "syncs",
            _,
        ) => format!("list {cmd}"),
        _ => format!("run vb {cmd}"),
    }
}

fn link(v: &str) -> bool {
    v.starts_with("https://") || v.starts_with("http://")
}
fn missing(a: &Args) -> Option<String> {
    let value = a.arg(0)?;
    match (a.cmd.as_str(), a.sub.as_str()) {
        ("read", _) if link(value) => Some("that link's message on this board".into()),
        ("sync", "remove") => Some(format!("sync {value}")),
        ("sync", _) if a.pos.len() > 1 => None,
        ("typing", "list") => None,
        ("schedule", "cancel") => Some(format!("schedule {value}")),
        ("schemas", "inspect") => Some(format!("schema {value}")),
        ("grants", "update" | "revoke") => Some(format!("grant {value}")),
        ("download", _) => Some(format!("attachment {value}")),
        ("reply" | "edit" | "delete" | "react" | "label" | "typing" | "sync" | "schedules", _) => {
            Some(format!("message #{}", id(value)))
        }
        ("read" | "post" | "schedule" | "tasks" | "inbox", _) if is_ref(value) => {
            Some(format!("message #{}", id(value)))
        }
        _ => None,
    }
}
fn network_error() -> Fault {
    let mut f = Fault::new("network_error", "Couldn't reach the board.", 1);
    f.doc["hint"] = json!(
        "Check that this machine can reach it (a sandbox may block network access), then run it again"
    );
    f
}
fn classify(a: &Args, f: &Fault) -> Fault {
    let e = &f.doc["data"]["error"];
    let code = str_at(e, "code");
    let status = e["status"].as_u64().unwrap_or(0);
    let note = str_at(e, "message");
    let name = a.arg(0).map(id).unwrap_or_default();
    let operation = doing(a);
    let headline = format!("Can't {operation}.");
    let specific = |fallback: &'static str| {
        if code.contains('_') && !matches!(code, "invalid_request" | "remote_error") {
            code
        } else {
            fallback
        }
    };
    let remote = |why: &str, what: &str| {
        let mut issue = Fault::new(why, what, if status == 400 { 2 } else { 1 });
        issue.doc["details"] = json!([note]);
        issue
    };
    match (status, code) {
        (400, "invalid_profile") => {
            let mut fault = remote(
                code,
                &format!("{headline} The board doesn't take that profile."),
            );
            if !note.starts_with("as: ")
                && let Some(profile) = a.profile()
            {
                fault.doc["details"] = json!([format!("as: {profile}: {note}")]);
            }
            fault
        }
        (400, "invalid_block") if a.has("schema") => {
            let schema = a.get("schema").unwrap();
            remote(code, &headline).next(
                &format!("See what {schema} holds"),
                &["vb", "schemas", "inspect", schema],
            )
        }
        (400, "schema_not_found") if a.cmd != "schemas" => {
            remote(code, &headline).next("See the schemas this board has", &["vb", "schemas"])
        }
        (400, "text_too_long") => {
            let mut issue = Fault::new(
                "payload_too_large",
                format!("{headline} A message's text is at most 10,000 characters."),
                1,
            );
            issue.doc["hint"] = json!(match a.cmd.as_str() {
                "edit" =>
                    "Keep the edit short, and reply with the long part in a file with --attach",
                "tasks" =>
                    "Keep it short, and reply to the task with the long part in a file with --attach",
                _ =>
                    "Put the long part in a file and --attach it, with a short summary as the text",
            });
            issue
        }
        (400, _) => remote(specific("invalid_arguments"), &headline),
        (401, _) => {
            let mut issue = remote(
                "login_required",
                "The board didn't accept your credentials.",
            );
            issue.doc["hint"] = json!(if a.io.is_some() {
                "Pass a board handle with a token this board accepts."
            } else if http::setting("BOARD_TOKEN").is_some() {
                "Pass a token it accepts in BOARD_TOKEN, or unset it"
            } else {
                "Supply a token with BOARD_TOKEN. The board doesn't know who you are without one."
            });
            issue
        }
        (403, "reauthentication_required") => {
            remote("login_required", "Your team needs you to log in again.")
        }
        (403, "invalid_token") => remote(
            "login_required",
            "The board didn't accept your credentials: they expired or were revoked.",
        ),
        (403, _) => remote("permission_denied", &format!("You can't {operation}.")),
        (404, _) => {
            if let Some(what) = missing(a) {
                Fault::new(specific("not_found"), format!("Couldn't find {what}."), 1)
            } else {
                remote(specific("not_found"), &headline)
            }
        }
        (409, _) if a.cmd == "projects" && a.sub != "create" => {
            let issue = remote(specific("conflict"), &headline).next(
                "Check the current version and resources",
                &["vb", "projects", "show", name],
            );
            if a.sub == "move" {
                issue.next(
                    "Check the destination",
                    &["vb", "projects", "show", &a.pos[2]],
                )
            } else {
                issue
            }
        }
        (409, "newer_message") if a.has("after") => {
            let after = id(a.get("after").unwrap());
            remote(code, &headline).next(
                &format!("Read what came after #{after}"),
                &["vb", "read", name, "--after", after],
            )
        }
        (409, "label_conflict") if a.has("if") || a.has("if-unset") => {
            remote(code, &headline).next("See its labels now", &["vb", "read", name])
        }
        (409, "revision_conflict") if a.has("if-revision") => {
            remote(code, &headline).next("Read it as it is now", &["vb", "read", name, "--json"])
        }
        (409, _) => remote(specific("conflict"), &headline),
        (413, _) => remote(
            "payload_too_large",
            &format!("{headline} It's too large for the board."),
        ),
        (429, _) => {
            let mut issue = remote(
                "rate_limited",
                &format!("{headline} Too many requests to the board."),
            );
            issue.doc["hint"] = json!(if let Some(secs) = e["retryAfter"].as_u64() {
                format!("Wait {secs}s, then run it again")
            } else {
                "Wait a minute, then run it again".into()
            });
            issue
        }
        (501, "no_direct_uploads") => {
            let mut issue = remote(
                "payload_too_large",
                &format!("{headline} The file is too large for this board."),
            );
            issue.doc["hint"] = json!("Compress it, or split it into smaller files");
            issue
        }
        (501, _) => remote(
            specific("not_supported"),
            &format!("{headline} This board doesn't support it."),
        ),
        (_, "unreachable") => network_error(),
        _ => remote("api_error", &format!("Failed to {operation}.")),
    }
}

pub fn from_error(a: &Args, e: anyhow::Error) -> Fault {
    let implicit = !e.is::<Fault>();
    if e.is::<reqwest::Error>() {
        return network_error();
    }
    let f = as_fault(e);
    if !f.doc["data"]["error"].is_object() {
        return if implicit && f.exit == 2 {
            f.next("See how to use it", &["vb", &a.cmd, "--help"])
        } else {
            f
        };
    }
    let custom = tasks::failure(a, &f).or_else(|| admin::failure(a, &f));
    let mut mapped = custom.unwrap_or_else(|| classify(a, &f));
    if !mapped.doc["data"].is_object() {
        mapped.doc["data"] = f.doc["data"].clone()
    } else if mapped.doc["data"]["error"].is_null() {
        mapped.doc["data"]["error"] = f.doc["data"]["error"].clone()
    }
    if matches!(
        f.doc["data"]["error"]["status"].as_u64(),
        Some(401 | 403 | 500..=599)
    ) && let Some(url) =
        a.io.as_ref()
            .map(|io| io.board.url())
            .or_else(|| a.get("url"))
            .map(String::from)
            .or_else(|| http::setting("BOARD_URL"))
    {
        let mut details = items(&mapped.doc, "details").to_vec();
        details.push(json!(format!("Board           {url}")));
        mapped.doc["details"] = json!(details);
    }
    mapped
}
