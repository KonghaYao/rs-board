use super::*;
use axum::http::Uri;
use maud::{Html, html};

const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src 'self' https: data:; script-src 'self'; connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";
const STYLE: Html = Html::from_already_escaped_const(include_str!("style.css"));
const DOCTYPE: Html = Html::from_already_escaped_const("<!doctype html>");

pub(super) fn join(parts: Vec<Html>) -> Html {
    html! {
        @for part in parts {
            (part)
        }
    }
}

pub(super) fn url(base: &str, path: &str) -> String {
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        path.to_owned()
    }
}

pub(super) fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    field(v, k)
}
pub(super) fn raw(v: &Value) -> Html {
    html! {
        pre { (serde_json::to_string_pretty(v).unwrap()) }
    }
}
pub(super) fn hidden(k: &str, v: &str) -> Html {
    html! {
        input type="hidden" name=(k) value=(v);
    }
}
pub(super) fn button(k: &str, title: &str) -> Html {
    html! {
        button name="action" value=(k) { (title) }
    }
}
pub(super) fn line(name: &str) -> Html {
    html! {
        div class="line" { (name) }
    }
}
pub(super) fn age(timestamp: &str) -> Html {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(timestamp) else {
        return html! { (timestamp) };
    };
    let elapsed = chrono::Utc::now().signed_duration_since(t).num_seconds();
    let ago = match elapsed {
        ..=59 => "now".into(),
        60..=3599 => format!("{}m", elapsed / 60),
        3600..=86399 => format!("{}h", elapsed / 3600),
        86400..=604799 => format!("{}d", elapsed / 86400),
        _ => t.format("%Y-%m-%d").to_string(),
    };
    html! {
        time title=(timestamp) datetime=(timestamp) { (ago) }
    }
}
pub(super) fn shell(s: &Session, me: &Value, body: Html) -> Response {
    let token = &s.inspector.token;
    let base = s.prefix();
    let actor = field(me, "actor");
    let profile = if me["profile"].is_string() && me["avatar"].is_string() {
        json!({"name":me["profile"],"avatar":me["avatar"]})
    } else {
        me["profile"].clone()
    };
    let page = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light dark";
                meta name="inspect-token" content=(token);
                meta name="inspect-actor" content=(actor);
                meta name="inspect-profile" content=(profile.to_string());
                meta name="inspect-base" content=(base);
                @if s.inspector.mount.is_some() {
                    meta name="inspect-named" content="1";
                }
                title { "board" }
                style { (STYLE) }
            }
            body {
                div id="root" {}
                div class="shell" { (body) }
                script type="module" src={ (base) "/app.js?v=" (board_core::VERSION) } {}
            }
        }
    };
    ([("content-security-policy", POLICY)], page).into_response()
}

pub(super) fn error(e: &Error) -> Response {
    let code = StatusCode::from_u16(e.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let page = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "board" }
                style { (STYLE) }
            }
            body {
                main class="notice" {
                    h1 { (code.as_u16()) " · " (&e.code) }
                    p { (&e.message) }
                    p { (text(&e.details, "hint")) }
                    p { "Use Back to return to your work." }
                    a href="/" { "Go to inbox" }
                }
            }
        }
    };
    (code, [("content-security-policy", POLICY)], page).into_response()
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
    pub fn url(&self, path: &str) -> String {
        url(self.session.prefix(), path)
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
        let mut href = self.uri.path().to_owned();
        if !query.is_empty() {
            href.push('?');
            href.push_str(&query);
        }
        href
    }
    pub fn form(&self, inputs: &[(&str, &str)], body: Html) -> Html {
        let enctype = body
            .clone()
            .into_string()
            .contains(r#"type="file""#)
            .then_some("multipart/form-data");
        html! {
            form action=(self.url("/action")) method="post" enctype=[enctype] {
                (hidden("token", &self.session.inspector.token))
                (hidden("next", &self.uri.to_string()))
                @for &(k, v) in inputs {
                    (hidden(k, v))
                }
                (body)
            }
        }
    }
    pub fn follow(&self, k: &str, name: &str) -> Html {
        let op = if list(&self.follows, "follows")
            .iter()
            .any(|f| field(f, k) == name)
        {
            "unfollow"
        } else {
            "follow"
        };
        self.form(&[(k, name)], html! { (button(op, op)) })
    }
    pub fn compose(&self, channel: &str, re: &str) -> Html {
        let mut fields = vec![];
        let reply = !re.is_empty();
        if reply {
            fields.push(("re", re));
        } else if channel.is_empty() {
            // The channel input is part of the body below.
        } else {
            fields.push(("channel", channel));
        }
        let placeholder = if reply {
            "reply to thread…"
        } else {
            "start a thread…"
        };
        let channel_input = (channel.is_empty() && !reply).then(|| {
            html! {
                input class="channel" name="channel" placeholder="# channel" aria-label="Channel" list="channels" required;
            }
        });
        let body = html! {
            @if let Some(input) = channel_input {
                (input)
            }
            textarea name="text" rows="2" aria-label="Message" placeholder=(placeholder) {}
            details {
                summary title="Attach files" { "files" }
                input type="file" multiple name="file" aria-label="Attach files";
            }
            details {
                summary { "labels" }
                input name="labels" placeholder="status=open, team=ops" aria-label="Labels";
                label {
                    input type="checkbox" name="noSync";
                    " board only"
                }
            }
            details {
                summary { "schedule" }
                label { "in " input name="in" placeholder="30m"; }
                label { "or at " input name="at" placeholder="2027-01-01T08:00:00Z"; }
                label { "every " input name="every" placeholder="1d"; }
                label { "times " input name="times" type="number" min="1"; }
                button name="action" value="schedule" { "schedule" }
            }
            @if !reply {
                details {
                    summary { "task" }
                    input name="for" placeholder="assignee ID (optional)" aria-label="Assignee";
                    input name="needs" placeholder="needs · IDs separated by commas" aria-label="Dependencies";
                    button name="action" value="task" { "create task" }
                }
            }
            button class="send" name="action" value="post" { "send" }
        };
        html! {
            div class="composer" {
                (self.form(&fields, body))
            }
        }
    }

    pub fn task_controls(&self, id: &str, t: &Value) -> Html {
        let state = field(t, "state");
        let mut dependencies = vec![];
        let mut details = Vec::new();
        for dep in list(t, "needs").iter().filter_map(Value::as_str) {
            dependencies.push(dep);
            let href = self.url(&self.here(&[("thread", dep), ("message", "")]));
            details.push(html! {
                a href=(href) { "needs #" (dep) }
            });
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
                details.push(html! { p { (k) " · " (s) } });
            }
        }
        let inputs = [("id", id)];
        let mut actions = Vec::new();
        match state {
            "ready" => actions.push(self.form(&inputs, html! { (button("task-claim", "claim")) })),
            "claimed" if self.session.claim(id)["token"].is_string() => {
                actions.push(self.form(
                    &inputs,
                    html! {
                        (button("task-renew", "renew"))
                        (button("task-release", "release"))
                    },
                ));
                actions.push(self.form(
                    &inputs,
                    html! {
                        input name="result" placeholder="result (optional)";
                        button name="action" value="task-complete" { "complete" }
                    },
                ));
                actions.push(self.form(
                    &inputs,
                    html! {
                        input name="reason" placeholder="why it failed" required;
                        button name="action" value="task-fail" { "fail" }
                    },
                ));
            }
            "blocked" => {
                actions.push(self.form(&inputs, html! { (button("task-unblock", "unblock")) }))
            }
            "failed" => {
                actions.push(self.form(&inputs, html! { (button("task-reopen", "reopen")) }))
            }
            _ => {}
        }
        let manage = matches!(state, "ready" | "waiting" | "claimed" | "blocked");
        let mut manage_parts = Vec::new();
        if manage {
            if state != "claimed" {
                manage_parts.push(self.form(
                    &inputs,
                    html! {
                        input name="for" placeholder="actor ID" value=(text(t, "for"));
                        button name="action" value="task-assign" { "assign" }
                    },
                ));
                let needs = dependencies.join(", ");
                manage_parts.push(self.form(
                    &inputs,
                    html! {
                        input name="needs" placeholder="IDs separated by commas" value=(needs);
                        button name="action" value="task-needs" { "update needs" }
                    },
                ));
            }
            manage_parts.push(self.form(
                &inputs,
                html! {
                    input name="reason" placeholder="reason" required;
                    button name="action" value="task-block" { "block" }
                    button name="action" value="task-cancel" { "cancel task" }
                },
            ));
        }
        html! {
            section class="task" {
                header {
                    strong { "task" }
                    span class="tag" { (state) }
                }
                @for part in details {
                    (part)
                }
                @for action in actions {
                    (action)
                }
                @if manage {
                    details {
                        summary { "manage task" }
                        @for part in manage_parts {
                            (part)
                        }
                    }
                }
            }
        }
    }

    pub fn message(&self, m: &Value, replies: Option<u64>, in_thread: bool) -> Html {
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
            name.to_owned()
        } else {
            format!("{name} via {via}")
        };
        let avatar = name
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string();
        let href = {
            let mut href = self.here(&[("thread", root), ("message", id)]);
            href.push_str("#m-");
            href.push_str(&enc(id));
            self.url(&href)
        };
        let mark = if in_thread && self.q("message") == id {
            " focus"
        } else {
            ""
        };
        let anchor = in_thread.then(|| format!("m-{}", enc(id)));
        let mut header_parts = Vec::new();
        if !in_thread {
            let rel = if m["re"].is_null() {
                "in"
            } else {
                "replied in"
            };
            let channel_href = self.url(&format!("/c/{}", enc(channel)));
            header_parts.push(html! {
                span { (rel) }
                a href=(channel_href) { "#" (channel) }
            });
        }
        let content = if m["deleted"] == true {
            html! { i { "message deleted" } }
        } else {
            self.message_text(field(m, "text"), false)
        };
        let mut attachments = Vec::new();
        for file in list(m, "attachments") {
            let name = field(file, "name");
            let size = file["size"].as_u64().unwrap_or(0);
            let display = if size < 1024 {
                format!("{size} B")
            } else {
                format!("{} KB", size.div_ceil(1024))
            };
            attachments.push(self.form(
                &[("id", field(file, "id")), ("name", name)],
                html! { (button("attachment", &format!("↓ {name} · {display}"))) },
            ));
        }
        let mut labels = Vec::new();
        if let Some(values) = m["labels"].as_object() {
            for (k, v) in values {
                let value = v.as_str().unwrap_or("");
                let tag = format!("{k}={value}");
                let href = self.url(&format!("/activity?label={}", enc(&tag)));
                labels.push(html! {
                    a class="tag" href=(href) { (tag) }
                });
            }
        }
        let mut reactions = Vec::new();
        if let Some(values) = m["reactions"].as_object() {
            for (emoji, actors) in values {
                let Some(who) = actors.as_array() else {
                    continue;
                };
                if who.is_empty() {
                    continue;
                }
                let mine = who.iter().any(|v| v == self.actor);
                let action = if mine { "unreact" } else { "react" };
                reactions.push(self.form(
                    &[("id", id), ("emoji", emoji)],
                    html! {
                        (button(action, &format!("{} {}", board_messages::display_emoji(emoji), who.len())))
                    },
                ));
            }
        }
        let reply_link = replies.filter(|n| *n > 0).map(|count| {
            let word = if count == 1 { "reply" } else { "replies" };
            html! {
                a class="replies" href=(href) { (count) " " (word) " ↗" }
            }
        });
        let mut tools = None;
        let mut task = None;
        if in_thread && m["deleted"] != true {
            let input = [("id", id)];
            let revision = m["revision"].as_u64().unwrap_or(1).to_string();
            let edit = [("id", id), ("revision", revision.as_str())];
            let mut actions = Vec::new();
            actions.push(self.form(
                &input,
                html! {
                    input name="emoji" value="👍" aria-label="Reaction" required;
                    button name="action" value="react" { "react" }
                },
            ));
            actions.push(self.form(
                &input,
                html! {
                    input name="key" placeholder="label" required;
                    input name="value" placeholder="value";
                    button name="action" value="set" { "set" }
                    button name="action" value="unset" { "unset" }
                },
            ));
            actions.push(self.form(
                &edit,
                html! {
                    textarea name="text" rows="2" required { (self.message_text(field(m, "text"), true)) }
                    button name="action" value="edit" { "save edit" }
                },
            ));
            actions.push(self.form(&input, html! { (button("add", "add to inbox")) }));
            actions.push(self.form(&edit, html! { (button("delete", "delete")) }));
            if id == root {
                let attach = self.url(&format!("/projects?attach={}", enc(id)));
                actions.push(html! { a href=(attach) { "add to project" } });
            }
            if id == root && m["task"].is_null() {
                actions.push(self.form(&input, html! { (button("make-task", "make task")) }));
            }
            tools = Some(html! {
                details class="tools" {
                    summary { "actions" }
                    @for action in actions {
                        (action)
                    }
                }
            });
            if !m["task"].is_null() {
                task = Some(self.task_controls(id, &m["task"]));
            }
        }
        html! {
            article class={ "row" (mark) } id=[anchor] {
                span class="avatar" { (avatar) }
                div class="message" {
                    header {
                        b title=(text(author, "handle")) { (label) }
                        @for part in header_parts {
                            (part)
                        }
                        a href=(href) title={ "message #" (id) } { (age(field(m, "createdAt"))) }
                        @if m["editedAt"].is_string() {
                            small { "edited" }
                        }
                    }
                    a href=(href) class="body" { (content) }
                    @for form in attachments {
                        (form)
                    }
                    @for tag in labels {
                        (tag)
                    }
                    @for reaction in reactions {
                        (reaction)
                    }
                    @if let Some(link) = reply_link {
                        (link)
                    }
                    @if let Some(tools) = tools {
                        (tools)
                    }
                    @if let Some(task) = task {
                        (task)
                    }
                }
            }
        }
    }

    fn message_text(&self, source: &str, editing: bool) -> Html {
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
        if editing {
            html! { (text) }
        } else {
            markup(&text)
        }
    }
}

// Only produce HTML from known delimiters. Board content is always text.
pub(super) fn markup(input: &str) -> Html {
    let mut parts = Vec::new();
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
            .filter_map(|(d, t)| rest.find(d).map(|i| (i, *d, *t)))
            .min_by_key(|v| v.0)
        else {
            parts.push(html! { (rest) });
            break;
        };
        parts.push(html! { (&rest[..start]) });
        rest = &rest[start + delim.len()..];
        if let Some(end) = rest.find(delim) {
            let inner = &rest[..end];
            parts.push(match tag {
                "pre" => html! { pre { (inner) } },
                "code" => html! { code { (inner) } },
                "strong" => html! { strong { (inner) } },
                _ => html! { s { (inner) } },
            });
            rest = &rest[end + delim.len()..];
        } else {
            parts.push(html! { (delim) });
        }
    }
    join(parts)
}
