//! Usage diagnostics generated from the command table.
use super::{Args, Fault, TABLE, Value, entries, name, options, spec};
use serde_json::json;

fn distance(a: &str, b: &str) -> usize {
    let a = a.to_lowercase().chars().collect::<Vec<_>>();
    let b = b.to_lowercase().chars().collect::<Vec<_>>();
    let mut prev = (0..=b.len()).collect::<Vec<_>>();
    let mut before = prev.clone();
    let mut row = prev.clone();
    for (i, x) in a.iter().enumerate() {
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            row[j + 1] = (row[j] + 1)
                .min(prev[j + 1] + 1)
                .min(prev[j] + usize::from(x != y));
            if i > 0 && j > 0 && a[i - 1] == *y && b[j - 1] == *x {
                row[j + 1] = row[j + 1].min(before[j - 1] + 1)
            }
        }
        std::mem::swap(&mut before, &mut prev);
        std::mem::swap(&mut row, &mut prev)
    }
    prev[b.len()]
}
fn closest<'a>(s: &str, candidates: impl Iterator<Item = &'a Value>) -> Option<&'a str> {
    candidates
        .map(name)
        .filter_map(|word| {
            let max = if s.chars().count() >= 6 { 2 } else { 1 };
            if s.len().abs_diff(word.len()) > max {
                return None;
            }
            let d = distance(s, word);
            (d <= max && d != 0).then_some((d, word))
        })
        .min_by_key(|t| t.0)
        .map(|t| t.1)
}
// Point common names at the local command and show the needed arguments.
fn other_name(word: &str) -> Option<(&'static str, &'static [&'static str])> {
    Some(match word.to_ascii_lowercase().as_str() {
        "search" | "find" | "grep" => (
            "Search is a filter on read",
            &["vb", "read", "<CHANNEL>", "--text", "<PHRASE>"],
        ),
        "threads" => (
            "List a channel's threads with read",
            &["vb", "read", "<CHANNEL>"],
        ),
        "messages" | "thread" | "show" | "get" | "view" | "history" => {
            ("Read one thread, every message", &["vb", "read", "<ID>"])
        }
        "send" | "create" => (
            "Start a thread with post",
            &["vb", "post", "<CHANNEL>", "<TEXT>"],
        ),
        "comment" | "answer" => ("Reply in a thread", &["vb", "reply", "<ID>", "<TEXT>"]),
        "remove" => ("Delete a message", &["vb", "delete", "<ID>"]),
        "cancel" | "unschedule" => (
            "Cancel a schedule",
            &["vb", "schedule", "cancel", "<SCHEDULE>"],
        ),
        "remind" => (
            "Post later with schedule",
            &["vb", "schedule", "<TARGET>", "<TEXT>", "--in", "<DURATION>"],
        ),
        "attach" | "upload" => (
            "Attach a file to a post",
            &["vb", "post", "<TARGET>", "<TEXT>", "--attach", "<FILE>"],
        ),
        "claim" => (
            "Hold a task with tasks claim",
            &["vb", "tasks", "claim", "<ID>"],
        ),
        "assign" => (
            "Keep a task for one of its owner's profiles",
            &["vb", "tasks", "assign", "<ID>", "<PROFILE>"],
        ),
        "tag" | "labels" => (
            "Set labels on a message",
            &["vb", "label", "<ID>", "<KEY=VALUE>"],
        ),
        "mentions" => (
            "Mentions are a filter on read and wait",
            &["vb", "read", "--mentions"],
        ),
        "watch" | "follow" | "subscribe" | "listen" => (
            "Block for the next match with wait, or follow live with tail",
            &["vb", "wait", "<CHANNEL>", "--after", "<CURSOR>"],
        ),
        "users" | "members" => ("See who is on the board", &["vb", "actors"]),
        "me" => ("See who you are", &["vb", "whoami"]),
        _ => return None,
    })
}

pub fn command(a: &Args, token: &str) -> Fault {
    let cmd = a.cmd.as_str();
    let gone = || Fault::new("unknown_command", format!("\x60vb {token}\x60 is gone."), 2);
    match (cmd, token) {
        ("", "stuck") => return gone(),
        ("", "update") => {
            return gone()
                .next(
                    "Reply in the thread you're working in",
                    &["vb", "reply", "<ID>", "<TEXT>"],
                )
                .next(
                    "Or post where it fits",
                    &["vb", "post", "<CHANNEL>", "<TEXT>"],
                );
        }
        ("", "link" | "use") => {
            return gone().next(
                "Pass the board's URL",
                &["vb", "read", "dev", "--url", "<URL>"],
            );
        }
        ("hooks", _) => {
            return Fault::new(
                "unknown_command",
                format!(
                    "\x60{}\x60 is gone. Turn-end hooks were removed.",
                    format!("vb hooks {token}").trim_end()
                ),
                2,
            )
            .next("Clear an earlier install", &["vb", "hooks", "uninstall"]);
        }
        _ => {}
    }
    let known = spec(cmd)
        .map(|v| entries(v, "subcommands"))
        .unwrap_or_else(|| entries(&TABLE, "commands"));
    let guess = closest(token, known.iter());
    let mut message = format!(
        "Unknown command {token} for {}.",
        format!("vb {cmd}").trim_end()
    );
    let alternative = if cmd.is_empty() {
        other_name(token)
    } else {
        None
    };
    if let Some(guess) = guess
        && alternative.is_none()
    {
        message.push_str(&format!(" Did you mean {guess}?"))
    }
    let mut f = Fault::new("unknown_command", message, 2);
    if cmd == "inbox" && guess.is_none() {
        let mut argv = vec!["vb", "sources", token, "events"];
        if let Some(channel) = a.arg(1) {
            argv.push(channel)
        }
        if let Some(limit) = a.get("limit") {
            argv.extend(["--limit", limit])
        }
        for key in ["url", "as"] {
            if let Some(v) = a.get(key) {
                argv.extend([if key == "url" { "--url" } else { "--as" }, v])
            }
        }
        f = f.next("For a sync entry's raw events", &argv)
    }
    if cmd.is_empty() {
        if let Some((why, argv)) = alternative {
            f = f.next(why, argv)
        }
        f.next("See all commands", &["vb", "--help"])
    } else {
        f.next("See how to use it", &["vb", cmd, "--help"])
    }
}
pub fn option(a: &Args, token: &str) -> Fault {
    let cmd = a.cmd.as_str();
    let text = matches!(cmd, "post" | "reply" | "schedule" | "edit");
    let key = token.split_once('=').map(|(s, _)| s).unwrap_or(token);
    let create = a.arg(0) == Some("create");
    let unknown = |m: &str| Fault::new("unknown_option", m, 2);
    if key == "--text" && text {
        return Fault::new("invalid_arguments",format!("--text is a filter for read, tail, and wait. {cmd} takes its text as an argument, in quotes."),2).next("See how to use it",&["vb",cmd,"--help"]);
    }
    if key == "--attach" && cmd == "edit" {
        return unknown("edit can't attach files: reply with the file instead.").next(
            "Reply with it",
            &["vb", "reply", "<ID>", "<TEXT>", "--attach", "<FILE>"],
        );
    }
    if key == "--text-file" && cmd == "tasks" && create {
        let mut f = unknown("--text-file is gone from tasks create.");
        f.doc["hint"] =
            json!("Pass the text, or - to read it from stdin: --file there is a plan of several");
        return f;
    }
    let argv = || {
        std::iter::once("vb")
            .chain(a.raw.iter().map(String::as_str))
            .collect::<Vec<_>>()
    };
    if (key == "--text-file" && text) || (key == "--tasks-file" && cmd == "tasks" && create) {
        let mut words = argv().into_iter().map(String::from).collect::<Vec<_>>();
        if let Some(w) = words.iter_mut().find(|word| word.as_str() == token) {
            *w = token.replacen(key, "--file", 1)
        }
        return unknown(&format!("{key} is --file now.")).next(
            "Run it with --file",
            &words.iter().map(String::as_str).collect::<Vec<_>>(),
        );
    }
    if key == "--schema" && cmd == "schemas" && create {
        let mut words = argv();
        let index = words.iter().position(|s| *s == token).unwrap_or_default();
        let joined = token.split_once('=');
        let Some(v) = joined
            .map(|(_, s)| s)
            .or_else(|| words.get(index + 1).copied())
        else {
            return unknown("--schema is --file now, or --data for JSON written inline.");
        };
        let next = if v == "-" || v.starts_with('@') {
            "--file"
        } else {
            "--data"
        };
        let value = v.strip_prefix('@').unwrap_or(v);
        words.splice(
            index..index + if joined.is_some() { 1 } else { 2 },
            [next, value],
        );
        return unknown(&format!("--schema is {next} now."))
            .next(&format!("Run it with {next}"), &words);
    }
    let word = if token.contains(char::is_whitespace) {
        json!(token).to_string()
    } else {
        key.into()
    };
    let mut location = vec!["vb"];
    if !cmd.is_empty() {
        location.push(cmd)
    }
    if !a.sub.is_empty() && matches!(cmd, "tasks" | "inbox" | "projects") {
        location.push(&a.sub)
    }
    let mut headline = format!("Unknown option {word} for {}.", location.join(" "));
    let guess = spec(cmd).and_then(|c| closest(key.trim_start_matches('-'), options(c)));
    if let Some(guess) = guess
        && key.starts_with("--")
        && !token.contains(char::is_whitespace)
    {
        headline.push_str(&format!(" Did you mean --{guess}?"))
    }
    let mut issue = unknown(&headline);
    if text && !key.starts_with("--") && a.pos.len() == 1 {
        let mut words = argv();
        if let Some(pos) = words.iter().position(|s| *s == token) {
            words.insert(pos, "--");
            issue = issue.next("If that's the text, put it after --", &words)
        }
    }
    location.push("--help");
    issue.next("See all options", &location)
}

pub fn arity(a: &Args, fallback: &str, missing: bool) -> Fault {
    let cmd = a.cmd.as_str();
    let sub = a.sub.as_str();
    let first = a.arg(0).unwrap_or_default();
    let second = a.arg(1).unwrap_or_default();
    let third = a.arg(2).unwrap_or_default();
    let (code, msg) = if missing {
        let msg = match (cmd, sub) {
            ("schemas", "create" | "inspect") => {
                format!("Missing the schema to {sub}: its name and version, like sandbox@1.")
            }
            ("channels", "rename") if !first.is_empty() => {
                format!("Missing {first}'s new path, such as dev/alarms.")
            }
            ("channels", "create" | "rename") => {
                format!("Missing the channel to {sub}, such as dev/alerts.")
            }
            ("grants", "explain") => {
                "Missing the channel to explain, such as security/incidents.".into()
            }
            ("grants", "update" | "revoke") => "Missing the grant: its ID, such as g1.".into(),
            ("tasks", "create") => {
                "Missing a channel to start a task in, or a thread's ID to make one of.".into()
            }
            ("tasks", "claim" | "run") if a.has("ready") => {
                "Missing the channel to claim a task in.".into()
            }
            ("tasks", "claim") => {
                "Missing the task to claim: its ID, or --ready and a channel.".into()
            }
            ("tasks", "run") => {
                "Missing the task to run it on: its ID, or --ready and a channel.".into()
            }
            ("tasks", "fail") if !first.is_empty() => "Missing why it failed, in a line.".into(),
            ("tasks", "cancel") if !first.is_empty() => "Missing why, in a line.".into(),
            ("tasks", "block") if !first.is_empty() => {
                "Missing what you need from a person, in a line.".into()
            }
            ("sources", "read" | "join") => {
                format!("Missing the channel, thread, or link to {sub}.")
            }
            ("sync", "remove") => {
                "Missing the sync to remove: its ID, as \x60vb syncs\x60 shows it.".into()
            }
            ("download", _) => {
                "Missing the attachment to download: the ID \x60vb read\x60 shows on a file line."
                    .into()
            }
            ("schedule", "cancel") => "Missing the schedule to cancel, such as s12.".into(),
            _ => format!("Missing argument. Usage: vb {fallback}"),
        };
        ("missing_arguments", msg)
    } else {
        let msg = match (cmd, sub) {
            ("channels", "create") => {
                format!("channels create takes one channel: {second} is one too many.")
            }
            ("channels", "rename") => format!(
                "channels rename takes a channel and its new path: {third} is one too many."
            ),
            ("channels", _) => format!("channels list takes one prefix: {second} is one too many."),
            ("actors", _) => format!("actors takes one prefix: {second} is one too many."),
            ("typing", "list") => {
                format!("typing list takes one channel: {second} is one too many.")
            }
            ("conformance", _) => {
                "conformance takes no arguments: pass its channel with --channel.".into()
            }
            ("serve", _) => {
                "serve takes no arguments: pass its port with --port, and its directory with --dir."
                    .into()
            }
            ("inspect", _) => "inspect takes no arguments: pass its port with --port.".into(),
            ("read" | "wait" | "tail", _) => {
                format!("{cmd} takes one channel: {second} is one too many.")
            }
            ("post" | "reply" | "schedule" | "edit", "") => {
                if let Some(schema) = a.get("schema") {
                    return Fault::new(
                        "invalid_arguments",
                        format!(
                            "With --schema, the text is {schema}'s JSON alone, and {third} is one too many. To say something with the data, leave out --schema and put the JSON in the text in a \x60\x60\x60json#{schema} fence."
                        ),
                        2,
                    );
                }
                if third
                    .split_once('=')
                    .is_some_and(|(key, _)| !key.is_empty() && !key.contains(char::is_whitespace))
                {
                    if cmd == "edit" {
                        return Fault::new(
                            "invalid_arguments",
                            format!("{third} looks like a label, and edit changes only the text."),
                            2,
                        )
                        .next("Label the message", &["vb", "label", first, third]);
                    }
                    format!("{third} looks like a label, and {cmd} takes labels with --label.")
                } else {
                    format!(
                        "{cmd} takes one text, and {third} is one too many. Quote the whole message to keep it together."
                    )
                }
            }
            _ => format!("Too many arguments. Usage: vb {fallback}"),
        };
        ("invalid_arguments", msg)
    };
    Fault::new(code, msg, 2).next("See how to use it", &["vb", cmd, "--help"])
}
