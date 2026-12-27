use super::*;
use axum::{http::Uri, response::Html};
use std::fmt::Write;

const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' https: data:; script-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

fn meta_attribute(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars() {
        if matches!(c, '&' | '<' | '>' | '"' | '\'') {
            write!(out, "&#{};", c as u32).unwrap()
        } else {
            out.push(c)
        }
    }
    out
}

pub(super) fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
pub(super) fn text(v: &Value, k: &str) -> String {
    esc(field(v, k))
}
pub(super) fn raw(v: &Value) -> String {
    format!(
        "<pre>{}</pre>",
        esc(&serde_json::to_string_pretty(v).unwrap())
    )
}
pub(super) fn hidden(k: &str, v: &str) -> String {
    format!(
        r#"<input type="hidden" name="{}" value="{}">"#,
        esc(k),
        esc(v)
    )
}
pub(super) fn button(k: &str, title: &str) -> String {
    format!(
        r#"<button name="action" value="{}">{}</button>"#,
        esc(k),
        esc(title)
    )
}
pub(super) fn line(name: &str) -> String {
    format!(r#"<div class="line">{}</div>"#, esc(name))
}
pub(super) fn age(timestamp: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(timestamp) else {
        return esc(timestamp);
    };
    let elapsed = chrono::Utc::now().signed_duration_since(t).num_seconds();
    let ago = match elapsed {
        ..=59 => "now".into(),
        60..=3599 => format!("{}m", elapsed / 60),
        3600..=86399 => format!("{}h", elapsed / 3600),
        86400..=604799 => format!("{}d", elapsed / 86400),
        _ => t.format("%Y-%m-%d").to_string(),
    };
    format!(
        r#"<time title="{0}" datetime="{0}">{ago}</time>"#,
        esc(timestamp)
    )
}
pub(super) fn shell(s: &Session, me: &Value, body: &str) -> Response {
    let token = &s.inspector.token;
    let base = meta_attribute(s.prefix());
    let actor = meta_attribute(field(me, "actor"));
    let version = board_core::VERSION;
    let named = if s.inspector.mount.is_some() {
        r#"<meta name="inspect-named" content="1">"#
    } else {
        ""
    };
    let body = body
        .replace(r#"href="/"#, &format!("href=\"{base}/"))
        .replace(r#"action="/"#, &format!("action=\"{base}/"));
    let profile = if me["profile"].is_string() && me["avatar"].is_string() {
        json!({"name":me["profile"],"avatar":me["avatar"]})
    } else {
        me["profile"].clone()
    };
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<meta name="inspect-token" content="{token}">
<meta name="inspect-actor" content="{actor}">
<meta name="inspect-profile" content="{}">
<meta name="inspect-base" content="{base}">
{named}
<title>board</title>
<style>{}</style></head>
<body><div id="root"></div><div class="shell">{body}</div><script type="module" src="{base}/app.js?v={version}"></script></body></html>"#,
        meta_attribute(&profile.to_string()),
        include_str!("style.css")
    );
    ([("content-security-policy", POLICY)], Html(html)).into_response()
}

pub(super) fn error(e: &Error) -> Response {
    let code = StatusCode::from_u16(e.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let html = format!(
        r#"<!doctype html><html lang="en"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>board</title><style>{}</style></head><body><main class="notice"><h1>{} · {}</h1><p>{}</p>
<p>{}</p><p>Use Back to return to your work.</p><a href="/">Go to inbox</a></main></body></html>"#,
        include_str!("style.css"),
        code.as_u16(),
        esc(&e.code),
        esc(&e.message),
        text(&e.details, "hint")
    );
    (code, [("content-security-policy", POLICY)], Html(html)).into_response()
}

pub(super) struct Page<'a> {
    pub session: &'a Session,
    pub uri: Uri,
    pub path: String,
    pub params: Vec<(String, String)>,
    pub actor: &'a str,
    pub follows: Value,
    pub handles: HashMap<String, String>,
}

impl<'a> Page<'a> {
    pub fn new(session: &'a Session, uri: Uri, actor: &'a str, follows: Value) -> Self {
        let path = percent_decode_str(uri.path())
            .decode_utf8_lossy()
            .into_owned();
        let params = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .filter(|(_, v)| !v.is_empty())
            .collect();
        Self {
            session,
            uri,
            path,
            params,
            actor,
            follows,
            handles: HashMap::new(),
        }
    }
    pub fn q(&self, k: &str) -> &str {
        self.params
            .iter()
            .find(|(key, _)| k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
    pub fn here(&self, replace: &[(&str, &str)]) -> String {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &self.params {
            if !replace.iter().any(|(key, _)| key == k) {
                q.append_pair(k, v);
            }
        }
        for (k, v) in replace {
            if !v.is_empty() {
                q.append_pair(k, v);
            }
        }
        let query = q.finish();
        let mut href = esc(self.uri.path());
        if !query.is_empty() {
            href.push('?');
            href.push_str(&esc(&query))
        }
        href
    }
    pub fn form(&self, inputs: &[(&str, &str)], body: &str) -> String {
        let mut inner = hidden("token", &self.session.inspector.token);
        inner.push_str(&hidden("next", &self.uri.to_string()));
        for (k, v) in inputs {
            inner.push_str(&hidden(k, v))
        }
        let attr = if body.contains("type=\"file\"") {
            " enctype=\"multipart/form-data\""
        } else {
            ""
        };
        format!(r#"<form action="/action" method="post"{attr}>{inner}{body}</form>"#)
    }
    pub fn follow(&self, k: &str, name: &str) -> String {
        let op = if list(&self.follows, "follows")
            .iter()
            .any(|f| field(f, k) == name)
        {
            "unfollow"
        } else {
            "follow"
        };
        self.form(&[(k, name)], &button(op, op))
    }
    pub fn compose(&self, channel: &str, re: &str) -> String {
        let mut fields = vec![];
        let mut inner = String::new();
        let reply = !re.is_empty();
        if reply {
            fields.push(("re", re));
        } else if channel.is_empty() {
            inner.push_str(r##"<input class="channel" name="channel" placeholder="# channel" aria-label="Channel" list="channels" required>"##);
        } else {
            fields.push(("channel", channel));
        }
        let placeholder = if reply {
            "reply to thread…"
        } else {
            "start a thread…"
        };
        write!(inner,r#"<textarea name="text" rows="2" aria-label="Message" placeholder="{placeholder}"></textarea>
<details><summary title="Attach files">files</summary><input type="file" multiple name="file" aria-label="Attach files"></details>
<details><summary>labels</summary><input name="labels" placeholder="status=open, team=ops" aria-label="Labels">
<label><input type="checkbox" name="noSync"> board only</label></details>
<details><summary>schedule</summary>
<label>in <input name="in" placeholder="30m"></label><label>or at <input name="at" placeholder="2027-01-01T08:00:00Z"></label>
<label>every <input name="every" placeholder="1d"></label><label>times <input name="times" type="number" min="1"></label>
<button name="action" value="schedule">schedule</button></details>"#).unwrap();
        if !reply {
            inner.push_str(r#"<details><summary>task</summary><input name="for" placeholder="assignee ID (optional)" aria-label="Assignee">
<input name="needs" placeholder="needs · IDs separated by commas" aria-label="Dependencies">
<button name="action" value="task">create task</button></details>"#);
        }
        inner.push_str(r#"<button class="send" name="action" value="post">send</button>"#);
        format!(
            r#"<div class="composer">{}</div>"#,
            self.form(&fields, &inner)
        )
    }

    pub fn task_controls(&self, id: &str, t: &Value) -> String {
        let state = field(t, "state");
        let mut out = format!(
            r#"<section class="task"><header><strong>task</strong><span class="tag">{}</span></header>"#,
            esc(state)
        );
        let mut dependencies = vec![];
        for dep in list(t, "needs").iter().filter_map(Value::as_str) {
            dependencies.push(dep);
            write!(
                out,
                r#"<a href="{}">needs #{}</a>"#,
                self.here(&[("thread", dep), ("message", "")]),
                esc(dep)
            )
            .unwrap()
        }
        for (k, v) in [
            ("for", &t["for"]),
            ("result", &t["result"]),
            ("reason", &t["reason"]),
            ("blocked", &t["blocked"]["reason"]),
            ("claimed by", &t["claim"]["actor"]),
            ("until", &t["claim"]["until"]),
        ] {
            if let Some(s) = v.as_str() {
                write!(out, "<p>{k} · {}</p>", esc(s)).unwrap();
            }
        }
        let inputs = [("id", id)];
        match state {
            "ready" => out += &self.form(&inputs, &button("task-claim", "claim")),
            "claimed" if self.session.claim(id)["token"].is_string() => {
                out += &self.form(
                    &inputs,
                    &(button("task-renew", "renew") + &button("task-release", "release")),
                );
                out+=&self.form(&inputs,r#"<input name="result" placeholder="result (optional)"><button name="action" value="task-complete">complete</button>"#);
                out+=&self.form(&inputs,r#"<input name="reason" placeholder="why it failed" required><button name="action" value="task-fail">fail</button>"#);
            }
            "blocked" => out += &self.form(&inputs, &button("task-unblock", "unblock")),
            "failed" => out += &self.form(&inputs, &button("task-reopen", "reopen")),
            _ => {}
        }
        if matches!(state, "ready" | "waiting" | "claimed" | "blocked") {
            out += r#"<details><summary>manage task</summary>"#;
            if state != "claimed" {
                out+=&self.form(&inputs,&format!(r#"<input name="for" placeholder="actor ID" value="{}"><button name="action" value="task-assign">assign</button>"#,text(t,"for")));
                out+=&self.form(&inputs,&format!(r#"<input name="needs" placeholder="IDs separated by commas" value="{}"><button name="action" value="task-needs">update needs</button>"#,esc(&dependencies.join(", "))));
            }
            out+=&self.form(&inputs,r#"<input name="reason" placeholder="reason" required><button name="action" value="task-block">block</button><button name="action" value="task-cancel">cancel task</button>"#);
            out += "</details>";
        }
        out + "</section>"
    }

    pub fn message(&self, m: &Value, replies: Option<u64>, in_thread: bool) -> String {
        let id = field(m, "id");
        let channel = field(m, "channel");
        let root = m["re"].as_str().unwrap_or(id);
        let author = &m["author"];
        let name = author["name"]
            .as_str()
            .or_else(|| author["handle"].as_str())
            .unwrap_or_else(|| field(&m["by"], "actor"));
        let via = field(&author["via"], "name");
        let label = if via.is_empty() {
            esc(name)
        } else {
            format!("{} via {}", esc(name), esc(via))
        };
        let avatar = esc(&name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string());
        let mut href = self.here(&[("thread", root), ("message", id)]);
        href.push_str("#m-");
        href.push_str(&enc(id));
        let mark = if in_thread && self.q("message") == id {
            " focus"
        } else {
            ""
        };
        let anchor = if in_thread {
            format!(r#" id="m-{}""#, enc(id))
        } else {
            String::new()
        };
        let mut row = format!(
            r#"<article class="row{mark}"{anchor}><span class="avatar">{avatar}</span><div class="message">
<header><b title="{}">{label}</b>"#,
            text(author, "handle")
        );
        if !in_thread {
            let rel = if m["re"].is_null() {
                "in"
            } else {
                "replied in"
            };
            write!(
                row,
                r#"<span>{rel}</span><a href="/c/{}">#{}</a>"#,
                enc(channel),
                esc(channel)
            )
            .unwrap()
        }
        write!(
            row,
            r#"<a href="{href}" title="message #{}">{}</a>"#,
            esc(id),
            age(field(m, "createdAt"))
        )
        .unwrap();
        if m["editedAt"].is_string() {
            row += "<small>edited</small>"
        }
        row += "</header>";
        let content = if m["deleted"] == true {
            "<i>message deleted</i>".to_string()
        } else {
            self.message_text(field(m, "text"), false)
        };
        write!(row, r#"<a href="{href}" class="body">{content}</a>"#).unwrap();
        for file in list(m, "attachments") {
            let name = field(file, "name");
            let size = file["size"].as_u64().unwrap_or(0);
            let display = if size < 1024 {
                format!("{size} B")
            } else {
                format!("{} KB", size.div_ceil(1024))
            };
            row += &self.form(
                &[("id", field(file, "id")), ("name", name)],
                &button("attachment", &format!("↓ {name} · {display}")),
            );
        }
        if let Some(labels) = m["labels"].as_object() {
            for (k, v) in labels {
                let value = v.as_str().unwrap_or("");
                let label = format!("{k}={value}");
                write!(
                    row,
                    r#"<a class="tag" href="/activity?label={}">{}</a>"#,
                    enc(&label),
                    esc(&label)
                )
                .unwrap()
            }
        }
        if let Some(reactions) = m["reactions"].as_object() {
            for (emoji, actors) in reactions {
                let Some(who) = actors.as_array() else {
                    continue;
                };
                if who.is_empty() {
                    continue;
                }
                let mine = who.iter().any(|v| v == self.actor);
                let action = if mine { "unreact" } else { "react" };
                row += &self.form(
                    &[("id", id), ("emoji", emoji)],
                    &button(
                        action,
                        &format!("{} {}", board_messages::display_emoji(emoji), who.len()),
                    ),
                );
            }
        }
        if let Some(count) = replies.filter(|n| *n > 0) {
            let word = if count == 1 { "reply" } else { "replies" };
            write!(
                row,
                r#"<a class="replies" href="{href}">{count} {word} ↗</a>"#
            )
            .unwrap()
        }
        if in_thread && m["deleted"] != true {
            row += r#"<details class="tools"><summary>actions</summary>"#;
            let input = [("id", id)];
            row+=&self.form(&input,r#"<input name="emoji" value="👍" aria-label="Reaction" required><button name="action" value="react">react</button>"#);
            row+=&self.form(&input,r#"<input name="key" placeholder="label" required><input name="value" placeholder="value">
<button name="action" value="set">set</button><button name="action" value="unset">unset</button>"#);
            let revision = m["revision"].as_u64().unwrap_or(1).to_string();
            let edit = [("id", id), ("revision", revision.as_str())];
            row+=&self.form(&edit,&format!(r#"<textarea name="text" rows="2" required>{}</textarea><button name="action" value="edit">save edit</button>"#,self.message_text(field(m,"text"),true)));
            row += &self.form(&input, &button("add", "add to inbox"));
            row += &self.form(&edit, &button("delete", "delete"));
            if id == root {
                write!(
                    row,
                    r#"<a href="/projects?attach={}">add to project</a>"#,
                    enc(id)
                )
                .unwrap();
            }
            if id == root && m["task"].is_null() {
                row += &self.form(&input, &button("make-task", "make task"))
            }
            row += "</details>";
            if !m["task"].is_null() {
                row += &self.task_controls(id, &m["task"])
            }
        }
        row + "</div></article>"
    }

    fn message_text(&self, source: &str, editing: bool) -> String {
        let mut text = String::with_capacity(source.len());
        let mut at = 0;
        for token in board_access::mentions::tokens(source) {
            if token.exact
                && let Some(handle) = self.handles.get(token.name)
            {
                text.push_str(&source[at..token.start]);
                text.push('@');
                text.push_str(handle);
                at = token.end;
            }
        }
        text.push_str(&source[at..]);
        if editing { esc(&text) } else { markup(&text) }
    }
}

// Only produce HTML from known delimiters. Board content is always text.
pub(super) fn markup(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    let pairs = [
        ("\x60\x60\x60", "pre"),
        ("\x60", "code"),
        ("**", "strong"),
        ("~~", "s"),
    ];
    while !rest.is_empty() {
        let Some((start, delim, tag)) = pairs
            .iter()
            .filter_map(|(d, t)| rest.find(d).map(|i| (i, *d, t)))
            .min_by_key(|v| v.0)
        else {
            out += &esc(rest);
            break;
        };
        out += &esc(&rest[..start]);
        rest = &rest[start + delim.len()..];
        if let Some(end) = rest.find(delim) {
            write!(out, "<{tag}>{}</{tag}>", esc(&rest[..end])).unwrap();
            rest = &rest[end + delim.len()..];
        } else {
            out += delim
        }
    }
    out
}
