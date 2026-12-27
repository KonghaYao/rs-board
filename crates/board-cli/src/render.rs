//! Human output is kept separate from machine-readable results.
use super::*;
use board_messages::display_emoji;
use std::collections::HashMap;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn terminal(s: &str) -> String {
    s.replace("\r\n", "\n")
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            '\0'..='\x1f' => char::from_u32(c as u32 + 0x2400).unwrap(),
            '\x7f' => '␡',
            '\u{80}'..='\u{9f}' => '�',
            _ => c,
        })
        .collect()
}
fn inline(s: &str) -> String {
    terminal(s).replace('\n', "␊").replace('\t', "␉")
}
pub fn shell(s: &str) -> String {
    if s.starts_with('<')
        && s.ends_with('>')
        && s.len() > 2
        && s[1..s.len() - 1]
            .chars()
            .all(|c| c.is_ascii_uppercase() || c == '_')
    {
        return s.into();
    }
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
    {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}
pub fn rerun(a: &Args, option: &str, value: &str) -> String {
    next_command(a, option, value, false)
}

fn next_command(a: &Args, option: &str, value: &str, wait_for_read: bool) -> String {
    let inbox = a.cmd == "inbox" && option == "after" && !a.has("wait");
    let remove_limits = inbox || option == "limit" || wait_for_read;
    let replaced = format!("--{option}");
    let cut = a.raw.iter().position(|v| v == "--").unwrap_or(a.raw.len());
    let mut it = a.raw[..cut].iter();
    let mut args = vec!["vb".into()];
    let mut change_verb = wait_for_read;
    while let Some(word) = it.next() {
        let (key, separate) = word
            .split_once('=')
            .map_or((word.as_str(), true), |(k, _)| (k, false));
        if key == replaced
            || inbox && key == "--label"
            || remove_limits && matches!(key, "--limit" | "-n")
        {
            if separate {
                it.next();
            }
        } else if (remove_limits && word.starts_with("-n"))
            || (inbox && matches!(key, "--unread" | "--read" | "--snoozed"))
        {
            continue;
        } else if change_verb && word == "read" {
            args.push("wait".into());
            change_verb = false;
        } else {
            args.push(shell(word));
        }
    }
    if inbox {
        args.push("--wait 30m".into())
    }
    args.push(format!("--{option} {}", shell(value)));
    args.extend(a.raw[cut..].iter().map(|s| shell(s)));
    args.join(" ")
}

fn actor_with(a: &Value, id: &str) -> String {
    let mut who = a["name"].as_str().unwrap_or(id).to_owned();
    if let Some((_, p)) = id.rsplit_once('+')
        && !p.contains(':')
        && let Some((_, tail)) = p.split_once('/')
    {
        who.push_str(&format!("/{tail}"))
    }
    if let Some(v) = a["via"]["name"].as_str() {
        who.push_str(&format!(" via {v}"));
        if let Some(e) = a["via"]["environment"]
            .as_str()
            .filter(|e| *e != "production")
        {
            who.push_str(&format!(" ({e})"))
        }
    }
    who
}
pub fn actor(a: &Value) -> String {
    actor_with(a, a["id"].as_str().unwrap_or(str_at(a, "actor")))
}
fn author(m: &Value) -> String {
    actor_with(&m["author"], str_at(&m["by"], "actor"))
}
pub fn left(iso: &str) -> i64 {
    iso.parse::<DateTime<Utc>>()
        .map(|t| (t - Utc::now()).num_milliseconds())
        .unwrap_or_default()
}
pub fn ago(iso: &str) -> String {
    let s = (-left(iso) + 500).max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}
fn span(mut sec: i64) -> String {
    if sec <= 0 {
        return "0s".into();
    }
    let mut s = String::new();
    for (unit, n) in [("d", 86400), ("h", 3600), ("m", 60), ("s", 1)] {
        if sec >= n {
            s.push_str(&format!("{}{unit}", sec / n));
            sec %= n
        }
    }
    s
}
pub fn lease_left(iso: &str) -> String {
    let ms = left(iso);
    span(if ms < 60000 {
        (ms + 999) / 1000
    } else {
        (ms + 30000) / 60000 * 60
    })
}
fn pad(s: &str, width: usize) -> String {
    let used = UnicodeWidthStr::width(s);
    format!("{s}{}", " ".repeat(width.saturating_sub(used)))
}
pub fn table(rows: Vec<Vec<String>>) -> String {
    let widths = (0..rows.first().map(Vec::len).unwrap_or(0))
        .map(|i| {
            rows.iter()
                .map(|r| UnicodeWidthStr::width(r[i].as_str()))
                .max()
                .unwrap_or(0)
        })
        .collect::<Vec<_>>();
    rows.iter()
        .map(|r| {
            r.iter()
                .zip(&widths)
                .map(|(s, &width)| pad(s, width))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub fn fit(s: &str, max: usize) -> String {
    if UnicodeWidthStr::width(s) <= max {
        s.into()
    } else {
        let budget = max.saturating_sub(1);
        let mut used = 0;
        let mut kept = String::new();
        for ch in s.chars() {
            let width = UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + width > budget {
                break;
            }
            used += width;
            kept.push(ch);
        }
        format!("{kept}…")
    }
}
fn text(m: &Value) -> String {
    if m["deleted"] == true {
        return "(message removed)".into();
    }
    let mut value = str_at(m, "text").to_owned();
    for block in items(m, "blocks") {
        let schema = format!("{}@{}", str_at(block, "schema"), block["version"]);
        let pattern = format!(
            r"(?ms)^ {{0,3}}(?:\x60{{3,}}|~{{3,}})json#{}[ \t]*\r?\n.*?^ {{0,3}}(?:\x60{{3,}}|~{{3,}})[ \t]*\r?$",
            regex::escape(&schema)
        );
        if let Ok(re) = regex::Regex::new(&pattern) {
            value = re
                .replace(
                    &value,
                    regex::NoExpand(&format!("data {schema} · {}", block["data"])),
                )
                .into_owned();
        }
    }
    value
}
pub fn first(m: &Value, max: usize) -> String {
    first_with_handles(m, max, &HashMap::new())
}
fn first_with_handles(m: &Value, max: usize, handles: &HashMap<String, String>) -> String {
    let mut owned = text(m);
    for (id, handle) in handles {
        owned = owned.replace(&format!("@[{id}]"), &format!("@{handle}"));
    }
    let value = owned.trim();
    if value.is_empty() {
        return match items(m, "attachments").len() {
            0 => "(no text)".into(),
            1 => "(1 file)".into(),
            n => format!("({n} files)"),
        };
    }
    let first = value.lines().next().unwrap_or_default();
    fit(
        &if value.contains('\n') {
            format!("{} …", first.trim_end())
        } else {
            first.into()
        },
        max,
    )
}
fn labels(m: &Value, hide: bool) -> String {
    m["labels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !hide || !k.starts_with("board."))
        .map(|(k, v)| format!("{k}={}", inline(v.as_str().unwrap_or(""))))
        .collect::<Vec<_>>()
        .join(" ")
}
fn head(m: &Value, reply: bool, channel: bool, full: bool) -> String {
    let mut h = format!("{}#{}  ", if reply { "  ↳ " } else { "" }, str_at(m, "id"));
    if channel {
        h.push_str(&format!("{}  ", str_at(m, "channel")))
    }
    h.push_str(&format!("{} · {}", author(m), ago(str_at(m, "createdAt"))));
    if full {
        if !m["editedAt"].is_null() {
            h.push_str(" (edited)")
        }
        if let Some(s) = m["schedule"]["id"].as_str() {
            h.push_str(&format!(" · scheduled {s}"))
        }
    }
    let pairs = labels(m, false);
    if !pairs.is_empty() {
        h.push_str(&format!("  [{pairs}]"))
    }
    h
}
fn reactions(m: &Value, names: Option<&HashMap<String, String>>) -> String {
    m["reactions"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(emoji, v)| {
            let ids = v.as_array().map(Vec::as_slice).unwrap_or_default();
            let list = if let Some(names) = names {
                let mut list = ids
                    .iter()
                    .take(3)
                    .filter_map(Value::as_str)
                    .map(|id| names.get(id).map(String::as_str).unwrap_or(id))
                    .collect::<Vec<_>>()
                    .join(", ");
                if ids.len() > 3 {
                    list.push_str(&format!(" +{}", ids.len() - 3))
                }
                list
            } else {
                ids.len().to_string()
            };
            format!("{} {list}", display_emoji(emoji))
        })
        .collect::<Vec<_>>()
        .join("   ")
}
fn file(f: &Value) -> String {
    let n = f["size"].as_u64().unwrap_or(0);
    let size = if n < 1024 {
        format!("{n} B")
    } else if n < 1048576 {
        format!("{} KB", (n + 512) / 1024)
    } else {
        format!("{:.1} MB", n as f64 / 1048576.)
    };
    format!(
        "file {} · {} · {size} · {}",
        str_at(f, "name"),
        str_at(f, "type"),
        str_at(f, "id")
    )
}
fn deps(task: &Value) -> String {
    items(task, "needs")
        .iter()
        .filter_map(Value::as_str)
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(" ")
}
fn task_note(t: &Value) -> &str {
    match str_at(t, "state") {
        "completed" => str_at(t, "result"),
        "blocked" => str_at(&t["blocked"], "reason"),
        "canceled" | "failed" => str_at(t, "reason"),
        _ => "",
    }
}
fn task_details(m: &Value, names: &HashMap<String, String>) -> String {
    let task = &m["task"];
    let state = str_at(task, "state");
    let mut list = vec![state.into()];
    if state == "claimed" {
        let owner = str_at(&task["claim"], "actor");
        list[0] = format!(
            "claimed by {}",
            names.get(owner).map(String::as_str).unwrap_or(owner)
        );
        let until = str_at(&task["claim"], "until");
        list.push(if left(until) > 0 {
            format!("{} left", lease_left(until))
        } else {
            "its lease ran out".into()
        })
    }
    if let Some(kind) = task["blocked"]["kind"].as_str() {
        list.push(kind.into())
    }
    let note = task_note(task);
    if !note.is_empty() {
        list.push(fit(note.trim().lines().next().unwrap_or_default(), 60))
    }
    if !items(task, "needs").is_empty() {
        list.push(format!("needs {}", deps(task)))
    }
    if let Some(who) = task["for"].as_str() {
        list.push(format!("for {}", who.rsplit('+').next().unwrap_or(who)))
    }
    if task["owner"] != m["by"]["principal"] {
        let who = str_at(task, "owner");
        list.push(format!(
            "owner {}",
            names.get(who).map(String::as_str).unwrap_or(who)
        ))
    }
    list.join(" · ")
}
pub async fn thread(api: &Api, doc: &Value, with_schedules: bool) -> String {
    let mut names = HashMap::new();
    let mut handles = HashMap::new();
    let mut wanted = std::collections::BTreeSet::new();
    let mentions = regex::Regex::new(r"@\[([^\]\s]+)\]").unwrap();
    let messages = std::iter::once(&doc["message"])
        .chain(items(doc, "replies"))
        .collect::<Vec<_>>();
    for m in &messages {
        let id = str_at(&m["by"], "actor").to_owned();
        names.insert(id.clone(), author(m));
        if let Some(h) = m["author"]["handle"].as_str() {
            handles.insert(id, h.to_owned());
        }
        for group in m["reactions"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
        {
            wanted.extend(
                group
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(3)
                    .filter_map(Value::as_str)
                    .map(String::from),
            )
        }
        for c in mentions.captures_iter(str_at(m, "text")) {
            wanted.insert(c[1].to_owned());
        }
        if let Some(id) = m["task"]["claim"]["actor"].as_str() {
            wanted.insert(id.into());
        }
        if let Some(id) = m["task"]["owner"].as_str() {
            wanted.insert(id.into());
        }
    }
    let q = wanted
        .into_iter()
        .filter(|id| !names.contains_key(id))
        .map(|id| ("id".into(), id))
        .collect::<Vec<_>>();
    if !q.is_empty()
        && let Ok(doc) = api.get("/actors", &q).await
    {
        for a in items(&doc, "actors") {
            names.insert(str_at(a, "id").to_owned(), actor(a));
            handles.insert(str_at(a, "id").to_owned(), str_at(a, "handle").into());
        }
    }
    let mut lines = vec![];
    for (idx, m) in messages.iter().enumerate() {
        let pad = if idx == 0 { "      " } else { "    " };
        lines.push(head(m, idx > 0, false, true));
        let mut body = text(m);
        for (who, handle) in &handles {
            body = body.replace(&format!("@[{who}]"), &format!("@{handle}"))
        }
        lines.extend(body.split('\n').map(|s| format!("{pad}{s}")));
        if !m["task"].is_null() {
            lines.push(format!("{pad}task  {}", task_details(m, &names)))
        }
        for a in items(m, "attachments") {
            lines.push(format!("{pad}{}", file(a)))
        }
        for link in items(m, "links").iter().filter(|_| m["deleted"] != true) {
            let snapshot = &link["snapshot"];
            let url = str_at(link, "url");
            if snapshot.is_null() {
                if link["unavailable"] != "preview_removed" {
                    lines.push(format!(
                        "{pad}↪ {url} (couldn't read it: {})",
                        link["unavailable"].as_str().unwrap_or("unknown")
                    ))
                }
                continue;
            }
            let msg = link["message"]
                .as_str()
                .map(|s| format!(" · #{s}"))
                .unwrap_or_default();
            lines.push(format!(
                "{pad}↪ {}{msg} · {url}",
                str_at(snapshot, "author")
            ));
            let body = str_at(snapshot, "text").trim();
            lines.extend(body.lines().take(12).map(|l| format!("{pad}> {l}")));
            if body.lines().count() > 12 {
                lines.push(format!("{pad}> …"))
            }
            for f in items(snapshot, "files") {
                let line = if f["attachment"].is_object() {
                    file(&f["attachment"])
                } else {
                    format!("file {} {}", str_at(f, "name"), str_at(f, "url"))
                };
                lines.push(format!("{pad}> {}", line.trim_end()))
            }
        }
        let reacts = reactions(m, Some(&names));
        if !reacts.is_empty() {
            lines.push(format!("{pad}{reacts}"))
        }
        for (to, why) in m["undelivered"].as_object().into_iter().flatten() {
            lines.push(format!(
                "{pad}✗ didn't reach {to}: {}",
                why.as_str().unwrap_or_default()
            ))
        }
    }
    if with_schedules {
        for s in items(doc, "schedules") {
            lines.push(format!("  {}", schedule(s).replace('\n', "\n  ")))
        }
    }
    lines.join("\n")
}
pub async fn summaries(a: &Args, page: &Value, more: bool, searched: bool, api: &Api) -> String {
    let target = a.arg(0).unwrap_or("all channels");
    let threads = items(page, "threads");
    let n = threads.len();
    let cursor = str_at(page, "cursor");
    let mut lines = vec![format!(
        "{target} · {n} {} · cursor {cursor}",
        if n == 1 { "thread" } else { "threads" }
    )];
    let mut handles = HashMap::new();
    let mut wanted = std::collections::BTreeSet::new();
    let mentions = regex::Regex::new(r"@\[([^\]\s]+)\]").unwrap();
    for s in threads {
        for m in [&s["message"], &s["last"]] {
            if let Some(handle) = m["author"]["handle"].as_str() {
                handles.insert(str_at(&m["by"], "actor").to_string(), handle.to_string());
            }
        }
        let msg = &s["message"];
        if msg["deleted"] != true {
            for matched in mentions.captures_iter(str_at(msg, "text")) {
                wanted.insert(matched[1].to_string());
            }
        }
    }
    let q = wanted
        .into_iter()
        .filter(|k| !handles.contains_key(k))
        .map(|k| ("id".to_string(), k))
        .collect::<Vec<_>>();
    for query in q.chunks(100) {
        if let Ok(actors) = api.get("/actors", query).await {
            for actor in items(&actors, "actors") {
                handles.insert(
                    str_at(actor, "id").to_string(),
                    str_at(actor, "handle").to_string(),
                );
            }
        }
    }
    for s in threads {
        let m = &s["message"];
        let mut lineset = vec![
            head(m, false, a.pos.is_empty() || target.ends_with('/'), false),
            format!("      {}", first_with_handles(m, 74, &handles)),
        ];
        let counted = reactions(m, None);
        if !counted.is_empty() {
            lineset.push(format!("      {counted}"))
        }
        let last = &s["last"];
        lineset.push(if last.is_null() {
            "      no replies".into()
        } else {
            format!(
                "      {} {} · last #{} {} · {}",
                s["replies"],
                if s["replies"] == 1 {
                    "reply"
                } else {
                    "replies"
                },
                str_at(last, "id"),
                author(last),
                ago(str_at(last, "createdAt"))
            )
        });
        lines.push(lineset.join("\n"))
    }
    let scanned = page["scanned"].as_u64();
    if let Some(n) = scanned {
        let noun = if n == 1 { "thread" } else { "threads" };
        lines.push(format!("(looked through {n} {noun}, at the first and latest message of each: a match under a newer reply is not found)"));
    }
    let limit = a
        .get("limit")
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(50);
    let larger = || rerun(a, "limit", &(limit.saturating_mul(2).min(500)).to_string());
    if page["more"] == true && a.has("after") {
        lines.push(format!("more since then: {}", rerun(a, "after", cursor)));
    } else if more && a.has("after") && !threads.is_empty() {
        let latest = &threads[n - 1];
        if ["re", "by", "mentions", "source", "text"]
            .iter()
            .any(|k| a.has(k))
        {
            lines.push(if limit < 500 {
                format!("more since then: {}", larger())
            } else {
                "(more not shown: 500 is the most a read lists, so narrow it with --label)".into()
            })
        } else {
            let latest = if latest["last"].is_null() {
                &latest["message"]
            } else {
                &latest["last"]
            };
            lines.push(format!(
                "more since then: {}",
                rerun(a, "after", str_at(latest, "id"))
            ));
        }
    } else {
        if more {
            let command = if let Some(older) = page["older"].as_str() {
                rerun(a, "before", older)
            } else if limit < 500 {
                larger()
            } else {
                "500 is the most a read lists, so read one channel and page back with --before, or narrow it with --label".into()
            };
            lines.push(format!("(older not shown: {command})"));
        }
        if !a.has("before") {
            lines.push(format!(
                "new since then: {}",
                next_command(a, "after", cursor, scanned.is_some() || searched)
            ));
        }
    }
    lines.join("\n\n")
}
pub fn tasks(tasks: &[Value]) -> String {
    let mut rows = vec![];
    for t in tasks {
        let m = t.get("message").unwrap_or(t);
        let task = &m["task"];
        let state = str_at(task, "state");
        let mut note = task_note(task)
            .trim()
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned();
        if note.is_empty() {
            note = labels(m, true);
            if state == "waiting" && !items(task, "needs").is_empty() {
                note = format!("{note}  needs {}", deps(task)).trim().to_owned()
            }
        }
        rows.push(vec![
            format!("#{}", str_at(m, "id")),
            format!("{state:9}"),
            pad(&first(m, 40), 30),
            note,
        ]);
    }
    let widest = rows
        .iter()
        .map(|r| UnicodeWidthStr::width(r[..3].join("  ").as_str()))
        .max()
        .unwrap_or_default();
    let room = 78usize.saturating_sub(widest).max(20);
    for (row, t) in rows.iter_mut().zip(tasks) {
        let msg = t.get("message").unwrap_or(t);
        if !task_note(&msg["task"]).is_empty() {
            row[3] = fit(&row[3], room)
        }
    }
    table(rows)
}
pub fn typing(typing: &[Value]) -> String {
    if typing.is_empty() {
        return "no one is typing".into();
    }
    table(
        typing
            .iter()
            .map(|v| {
                vec![
                    format!("#{}", str_at(v, "thread")),
                    str_at(v, "channel").into(),
                    format!("@{}", inline(str_at(&v["actor"], "handle"))),
                    inline(str_at(v, "status")),
                ]
            })
            .collect(),
    )
}
pub fn follow(f: &Value) -> String {
    f["channel"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| str_at(f, "thread").to_string())
}
pub fn follows(v: &[Value]) -> String {
    table(
        v.iter()
            .map(|f| {
                vec![
                    if f["thread"].is_string() {
                        format!("#{}", follow(f))
                    } else {
                        follow(f)
                    },
                    str_at(f, "by").into(),
                ]
            })
            .collect(),
    )
}
pub fn inbox(list: &[Value], me: Option<&Value>) -> String {
    let mut handles = HashMap::new();
    if let Some(who) = me {
        handles.insert(str_at(who, "actor").into(), str_at(who, "handle").into());
    }
    for row in list {
        for m in [&row["first"], &row["last"]] {
            if let Some(handle) = m["author"]["handle"].as_str() {
                handles.insert(str_at(&m["by"], "actor").into(), handle.into());
            }
        }
    }
    let mut rows = vec![];
    for row in list {
        let mut note = vec![
            items(row, "reasons")
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", "),
        ];
        if let Some(s) = row["unreadTask"].as_str() {
            note.push(s.to_owned())
        }
        if let Some(count) = row["unread"].as_u64().filter(|n| *n > 0) {
            note.push(format!("{count} new"))
        }
        if let Some(when) = row["snoozed"].as_str() {
            note.push(format!("back in {}", lease_left(when)))
        }
        let msg = if row["message"].is_null() {
            &row["first"]
        } else {
            &row["last"]
        };
        let id = row["message"].as_str().unwrap_or(str_at(row, "thread"));
        let snippet = format!("{}: {}", author(msg), first_with_handles(msg, 80, &handles));
        rows.push(vec![
            format!("#{id}"),
            str_at(&row["first"], "channel").into(),
            snippet,
            note.join(" · "),
        ]);
    }
    let used = 6 + [0, 1, 3]
        .iter()
        .map(|&i| {
            rows.iter()
                .map(|r| UnicodeWidthStr::width(r[i].as_str()))
                .max()
                .unwrap_or(0)
        })
        .sum::<usize>();
    for row in &mut rows {
        row[2] = fit(&row[2], 80usize.saturating_sub(used).max(24))
    }
    table(rows)
}
pub fn schedule(s: &Value) -> String {
    let place = s["re"]
        .as_str()
        .map(|s| format!("#{s}"))
        .unwrap_or_else(|| format!("new thread in {}", str_at(s, "channel")));
    let mut parts = vec![format!("{}  {place}", str_at(s, "id"))];
    if let Some(ms) = s["every"].as_i64() {
        parts.push(format!("every {}", span((ms + 500) / 1000)));
        parts.push(if !s["times"].is_null() {
            format!("{} times", s["times"])
        } else if let Some(u) = s["until"].as_str() {
            format!("until {u}")
        } else {
            "until canceled".into()
        })
    } else {
        parts.push("once".into())
    }
    parts.push(match str_at(s, "state") {
        "pending" => {
            let next = str_at(s, "next");
            let ms = left(next);
            let due = if ms <= 0 {
                "due".into()
            } else {
                format!(
                    "in {}",
                    span(if ms < 60000 {
                        (ms + 999) / 1000
                    } else {
                        (ms + 59999) / 60000 * 60
                    })
                )
            };
            format!("next {due} ({next})")
        }
        "canceled" => match str_at(&s["canceled"], "reason") {
            "thread_deleted" => "ended: the thread was deleted",
            "dropped" => "ended: the board dropped it",
            "revoked" => "ended: its creator can no longer post it",
            _ => "canceled",
        }
        .into(),
        _ => "done".into(),
    });
    if s["sent"].as_u64().unwrap_or(0) > 0 {
        parts.push(format!("{} sent", s["sent"]))
    }
    let n = items(s, "attachments").len();
    if n > 0 {
        parts.push(format!("{n} {}", if n == 1 { "file" } else { "files" }))
    }
    parts.push(format!("by {}", author(s)));
    let said = str_at(s, "text");
    format!(
        "{}\n    {}",
        parts.join(" · "),
        if said.is_empty() {
            "(no text)".into()
        } else {
            said.replace('\n', "\n    ")
        }
    )
}
pub fn event(e: &Value) -> String {
    let m = &e["message"];
    let kind = str_at(e, "type");
    let p = &e["payload"];
    if m.is_null() {
        return format!("#{}  {kind}", str_at(e, "cursor"));
    }
    let mut place = str_at(m, "channel").to_owned();
    if let Some(root) = m["re"].as_str() {
        place.push_str(&format!(" ↳ #{root}"))
    }
    let description = match kind {
        "message.posted" => format!(
            "{}: {}{}",
            author(m),
            text(m),
            items(m, "attachments")
                .iter()
                .map(|f| format!(" · file {}", str_at(f, "name")))
                .collect::<String>()
        ),
        "message.edited" => format!("{} (edited): {}", author(m), text(m)),
        "message.deleted" => "(message removed)".into(),
        "message.linked" => {
            let names = items(m, "links")
                .iter()
                .map(|v| {
                    v["message"]
                        .as_str()
                        .map(|id| format!("#{id}"))
                        .unwrap_or_else(|| str_at(v, "url").to_owned())
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "↪ links {}",
                if names.is_empty() { "nothing" } else { &names }
            )
        }
        "reaction.added" | "reaction.removed" => format!(
            "{} {} by {}",
            display_emoji(str_at(p, "emoji")),
            &kind[9..],
            event_actor(e)
        ),
        "labels.changed" => {
            let mut changes = p["set"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect::<Vec<_>>();
            changes.extend(
                items(p, "unset")
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|k| format!("-{k}")),
            );
            format!(
                "labels {}{}",
                changes.join(" "),
                if !e["actor"].is_null() {
                    format!(" by {}", event_actor(e))
                } else {
                    String::new()
                }
            )
        }
        "message.sync_failed" => format!(
            "✗ didn't reach {}: {}",
            str_at(p, "target"),
            str_at(p, "error")
        ),
        _ if kind.starts_with("task.") => {
            let by = if e["actor"].is_object() {
                format!(" by {}", actor(&e["actor"]))
            } else {
                String::new()
            };
            let assignee = p["for"].as_str().and_then(|id| id.rsplit('+').next());
            let dependencies = deps(p);
            match &kind[5..] {
                "ready" => "task ready".into(),
                "expired" => "task lease ran out".into(),
                "assigned" => match assignee {
                    Some(who) => format!("task assigned to {who}{by}"),
                    None => format!("task unassigned{by}"),
                },
                "created" => {
                    let mut row = format!("task created{by}");
                    if !dependencies.is_empty() {
                        row.push_str(&format!(" · needs {dependencies}"))
                    }
                    if let Some(who) = assignee {
                        row.push_str(&format!(" · for {who}"))
                    }
                    row
                }
                "needs_changed" => format!(
                    "task needs {}{by}",
                    if dependencies.is_empty() {
                        "nothing"
                    } else {
                        &dependencies
                    }
                ),
                op => {
                    let mut row = format!("task {op}{by}");
                    for key in ["kind", "result", "reason"] {
                        if let Some(note) = p[key].as_str().and_then(|s| s.trim().lines().next()) {
                            row.push_str(&format!(" · {}", fit(note, 60)))
                        }
                    }
                    row
                }
            }
        }
        _ => return format!("#{}  {kind}", str_at(e, "cursor")),
    };
    format!("#{}  {place}  {description}", str_at(m, "id"))
}

fn event_actor(event: &Value) -> String {
    let mut actor = event["actor"].clone();
    if actor.is_null() {
        return str_at(&event["payload"]["by"], "actor").into();
    }
    actor["via"] = Value::Null;
    actor_with(&actor, str_at(&actor, "id"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_aligns_by_terminal_display_width() {
        let rows = vec![
            vec!["名字".into(), "x".into()],
            vec!["ab".into(), "y".into()],
        ];
        assert_eq!(table(rows), "名字  x\nab    y");
    }

    #[test]
    fn fit_counts_display_width_and_keeps_ellipsis() {
        assert_eq!(fit("你好", 4), "你好");
        assert_eq!(fit("你好世界", 5), "你好…");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("", 0), "");
    }
}
