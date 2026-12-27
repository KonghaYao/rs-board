use super::{render::*, *};
use axum::{http::Uri, response::Redirect};
use std::fmt::Write;

pub(super) async fn page(s: &Session, uri: Uri) -> Result<Response> {
    if let Some(id) = uri.path().strip_prefix("/t/") {
        return Ok(Redirect::to(&format!("/activity?thread={}", enc(id))).into_response());
    }
    if uri.path() == "/schedules" {
        return Ok(Redirect::to("/settings/schedules").into_response());
    }
    if s.writer().is_err() {
        let me = s.get("/me").await.unwrap_or_default();
        let page = Page::new(s, uri, field(&me, "actor"), Value::Null);
        let form=page.form(&[],r#"<label>profile<input name="profile" placeholder="your name" required></label><button name="action" value="profile">continue</button>"#);
        return Ok(shell(
            s,
            &me,
            &format!(r#"<main class="notice"><h1>Who are you posting as?</h1>{form}</main>"#),
        ));
    }
    let (me, channels, follows, unread, actors) = tokio::join!(
        s.get("/me"),
        s.get("/channels?limit=500"),
        s.get("/me/inbox/follows"),
        s.get("/me/inbox?unread=true"),
        s.get("/actors?limit=500")
    );
    let me = me.unwrap_or_else(|e| e.json());
    let mut page = Page::new(s, uri, field(&me, "actor"), follows.unwrap_or_default());
    for actor in list(&actors.unwrap_or_default(), "actors") {
        if let (Some(id), Some(handle)) = (actor["id"].as_str(), actor["handle"].as_str()) {
            page.handles.insert(id.to_string(), handle.to_string());
        }
    }
    let mut body = page.sidebar(
        &me,
        &channels.unwrap_or_default(),
        &unread.unwrap_or_default(),
    );
    if me["error"].is_object() {
        write!(body,r#"<main class="notice">{}<p>Check the board address and profile, then refresh.</p></main>"#,text(&me["error"],"message")).unwrap();
    } else {
        let (content, thread) = tokio::join!(page.content(), page.thread());
        body += &content.unwrap_or_else(|e| notice("main", &e));
        body += &thread.unwrap_or_else(|e| notice("aside", &e));
    }
    Ok(shell(s, &me, &body))
}
fn notice(tag: &str, e: &Error) -> String {
    format!(
        r#"<{tag}><div class="notice"><b>{}</b><p>{}</p><p>{}</p><a href="/activity">back to activity</a></div></{tag}>"#,
        esc(&e.code),
        esc(&e.message),
        text(&e.details, "hint")
    )
}
fn top(title: &str, subtitle: &str, tools: &str) -> String {
    format!(
        r##"<header class="top"><a class="mobile" href="#nav" aria-label="Open sidebar">☰</a>
<strong>{}</strong><span>{}</span><div class="end">{tools}</div></header>"##,
        esc(title),
        esc(subtitle)
    )
}

impl Page<'_> {
    fn sidebar(&self, me: &Value, channels: &Value, inbox: &Value) -> String {
        let base = url::Url::parse(&self.session.inspector.base).ok();
        let host = base
            .as_ref()
            .map(|url| &url[url::Position::BeforeHost..url::Position::AfterPort])
            .unwrap_or("board");
        let path = base.as_ref().map(url::Url::path).unwrap_or_default();
        let mut result = format!(
            r##"<nav id="nav"><header class="top"><a href="/"><b>{}</b><small>{}</small></a><a class="end mobile" href="#root">×</a></header>
<div class="scroll"><form method="get" action="/activity" class="search"><input aria-label="Search messages" name="text" placeholder="search…" value="{}"></form>"##,
            esc(host),
            esc(path),
            esc(self.q("text"))
        );
        let unread = inbox["unread"].as_u64().unwrap_or(0);
        let channels_unread = list(inbox, "items")
            .iter()
            .map(|i| field(&i["first"], "channel"))
            .collect::<HashSet<_>>();
        for (link, title) in [
            ("/", "inbox"),
            ("/activity", "activity"),
            ("/tasks", "tasks"),
            ("/projects", "projects"),
        ] {
            let count = if link == "/" && unread > 0 {
                format!("<b>{unread}</b>")
            } else {
                String::new()
            };
            let mark = if self.path == link
                || (link == "/projects" && self.path.starts_with("/projects/"))
            {
                "current"
            } else {
                ""
            };
            write!(
                result,
                r#"<a class="entry {mark}" href="{link}">{title}{count}</a>"#
            )
            .unwrap();
        }
        write!(result,r#"<details class="new"><summary>channels<span>＋</span></summary>{}</details>"#,
            self.form(&[],r#"<input name="channel" placeholder="name or path" aria-label="Channel name" required><button name="action" value="channel">create</button>"#)).unwrap();
        let mut options = String::from(r#"<datalist id="channels">"#);
        for entry in list(channels, "channels") {
            let channel = field(entry, "path");
            let current = if self.path.strip_prefix("/c/") == Some(channel) {
                "current"
            } else {
                ""
            };
            let unread = if channels_unread.contains(channel) {
                "<b>●</b>"
            } else {
                ""
            };
            write!(
                result,
                r#"<a class="entry {current}" href="/c/{}"><span>#{}</span>{unread}</a>"#,
                enc(channel),
                esc(channel)
            )
            .unwrap();
            write!(options, r#"<option value="{}"></option>"#, esc(channel)).unwrap();
        }
        result += &options;
        result +=
            r#"</datalist></div><footer><a class="entry" href="/settings/access">⚙ settings</a>"#;
        let profile=self.form(&[],&format!(r#"<label>profile<input name="profile" placeholder="none" value="{}"></label>
<label>avatar<input name="avatar" placeholder="https://…"></label><button name="action" value="profile">switch</button>"#,text(me,"profile")));
        write!(
            result,
            r#"<details><summary>as {} <span>⌃</span></summary>{profile}</details></footer></nav>"#,
            text(me, "handle")
        )
        .unwrap();
        result
    }

    fn query(&self, keys: &[&str]) -> String {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &self.params {
            if keys.contains(&k.as_str()) {
                q.append_pair(k, v);
            }
        }
        q.finish()
    }
    fn filters(&self, keys: &[&str]) -> String {
        let mut html = String::from(
            r#"<details class="filters"><summary>filters</summary><form method="get">"#,
        );
        for &key in keys {
            let hint = if key == "label" { "key=value" } else { key };
            write!(
                html,
                r#"<label>{key}<input name="{key}" value="{}" placeholder="{hint}"></label>"#,
                esc(self.q(key))
            )
            .unwrap();
        }
        write!(
            html,
            r#"<button>apply</button> <a href="{}">clear</a></form></details>"#,
            esc(self.uri.path())
        )
        .unwrap();
        html
    }
    async fn content(&self) -> Result<String> {
        let s = self.session;
        let mut content = String::new();
        let mut compose = String::new();
        let mut controls = format!(r#"<a href="{}" title="Refresh">↻</a>"#, self.here(&[]));
        let mut sub = "";
        let title = match self.path.as_str() {
            "/" | "/inbox" => {
                let mut tabs = String::from(r#"<div class="tabs">"#);
                for k in ["all", "unread", "read", "snoozed"] {
                    let link = if k == "all" {
                        "/".to_string()
                    } else {
                        format!("/?{k}=true")
                    };
                    let current = if self.here(&[]) == link {
                        "current"
                    } else {
                        ""
                    };
                    write!(tabs, r#"<a class="{current}" href="{link}">{k}</a>"#).unwrap()
                }
                content += &tabs;
                content += "</div>";
                let query = self.query(&["unread", "read", "snoozed", "label", "before"]);
                let inbox = s.get(&format!("/me/inbox?{query}")).await?;
                if list(&inbox, "items").is_empty() {
                    content += r#"<div class="empty"><b>Nothing in your inbox</b><p>Mentions, assignments and messages you follow appear here.</p><a href="/activity">view activity ↗</a></div>"#
                }
                for item in list(&inbox, "items") {
                    let id = item["message"]
                        .as_str()
                        .unwrap_or_else(|| field(item, "thread"));
                    let unread = item["unread"].as_u64().unwrap_or(0);
                    let mut controls = if unread > 0 {
                        button("read", &format!("mark read · {unread}"))
                    } else {
                        button("unread", "mark unread")
                    };
                    if item["snoozed"].is_string() {
                        controls += &button("wake", "wake")
                    } else {
                        controls += r#"<select name="minutes" aria-label="Snooze duration"><option value="60">1h</option><option value="240">4h</option><option value="1440">1d</option></select>"#;
                        controls += &button("snooze", "snooze")
                    }
                    controls += &button("remove", "remove");
                    let reasons = list(item, "reasons")
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" · ");
                    content += &line(&reasons);
                    content += &self.message(&item["last"], None, false);
                    content += &self.form(&[("id", id)], &controls);
                }
                content += &self.older(&inbox);
                "inbox".into()
            }
            "/projects" => {
                content = self.projects(&self.query(&["state", "q"])).await?;
                "projects".into()
            }
            path if path.starts_with("/projects/") => {
                content = self.project(&path["/projects/".len()..]).await?;
                "projects".into()
            }
            "/tasks" => {
                let keys = ["channel", "state", "label", "by", "owner", "for", "needs"];
                controls += &self.filters(&keys);
                let mut q = self.query(&keys);
                if self.q("state").is_empty() {
                    q += "&state=open"
                }
                let data = s.get(&format!("/tasks?latest=true&limit=500&{q}")).await?;
                for row in list(&data, "tasks") {
                    content += &self.message(&row["message"], row["replies"].as_u64(), false);
                }
                if content.is_empty() {
                    content += r#"<div class="empty">No matching tasks.</div>"#
                }
                compose = self.compose(self.q("channel"), "");
                "tasks".into()
            }
            "/activity" => {
                let keys = ["text", "label", "by", "from", "mentions", "channel"];
                controls += &self.filters(&keys);
                let data = s
                    .get(&format!("/events?last=100&{}", self.query(&keys)))
                    .await?;
                let mut seen = HashSet::new();
                let mut rows = vec![];
                for event in list(&data, "events").iter().rev() {
                    let m = &event["message"];
                    if m.is_object() && seen.insert(field(m, "id")) {
                        rows.push(m)
                    }
                }
                rows.reverse();
                content = self.feed(&rows);
                compose = self.compose("", "");
                sub = "the latest across every channel";
                "activity".into()
            }
            path if path.starts_with("/c/") => {
                let channel = &path[3..];
                controls += &self.follow("channel", channel);
                controls += &self.filters(&["text", "label", "by", "from", "mentions"]);
                controls+=&format!(r#"<details class="filters"><summary>rename</summary>{}</details>"#,
                    self.form(&[("from",channel)],r#"<input name="channel" placeholder="new name" required><button name="action" value="rename">rename</button>"#));
                let query = self.query(&["text", "label", "by", "from", "mentions", "before"]);
                let data = s
                    .get(&format!("/threads?channel={}&{query}", enc(channel)))
                    .await?;
                content += &self.older(&data);
                for row in list(&data, "threads").iter().rev() {
                    content += &self.message(&row["message"], row["replies"].as_u64(), false);
                    if row["last"].is_object() {
                        content += &format!(
                            r#"<div class="preview">{}</div>"#,
                            self.message(&row["last"], None, false)
                        )
                    }
                }
                if content.is_empty() {
                    content += r#"<div class="empty">No matching threads.</div>"#
                }
                compose = self.compose(channel, "");
                format!("#{channel}")
            }
            path if path.starts_with("/settings") => {
                let name = path.split('/').nth(2).unwrap_or("access");
                content = self.settings(name).await?;
                format!("settings / {name}")
            }
            _ => {
                content += r#"<div class="empty">Nothing here. <a href="/activity">view activity ↗</a></div>"#;
                "board".into()
            }
        };
        let header = top(&title, sub, &controls);
        Ok(format!(
            r#"<main>{header}<div class="scroll feed">{content}</div>{compose}</main>"#
        ))
    }

    fn older(&self, data: &Value) -> String {
        let before = field(data, "older");
        if before.is_empty() {
            String::new()
        } else {
            format!(
                r#"<a class="older" href="{}">older</a>"#,
                self.here(&[("before", before)])
            )
        }
    }
    fn feed(&self, rows: &[&Value]) -> String {
        if rows.is_empty() {
            return r#"<div class="empty">No messages yet.</div>"#.to_string();
        }
        let mut day = "";
        let mut html = String::new();
        for m in rows {
            let date = field(m, "createdAt").get(..10).unwrap_or("");
            if date != day {
                html += &line(date);
                day = date
            }
            html += &self.message(m, None, false)
        }
        html
    }

    async fn thread(&self) -> Result<String> {
        let id = self.q("thread");
        if id.is_empty() {
            return Ok(String::new());
        }
        let query = self.query(&["after"]);
        let data = self
            .session
            .get(&format!("/messages/{}?limit=500&{query}", enc(id)))
            .await?;
        let root = &data["message"];
        let id = field(root, "id");
        let controls = format!(
            r#"{}<a href="{}" aria-label="Close thread">×</a>"#,
            self.follow("thread", id),
            self.here(&[("thread", ""), ("message", ""), ("after", "")])
        );
        let header = top(
            "thread",
            &format!("in #{}", field(root, "channel")),
            &controls,
        );
        let mut result = format!(
            r#"<aside>{header}<div class="scroll feed">{}"#,
            self.message(root, None, true)
        );
        let replies = list(&data, "replies");
        if !replies.is_empty() {
            result += &line(&format!("{} replies", replies.len()))
        }
        for m in replies {
            result += &self.message(m, None, true)
        }
        if replies.len() == 500 {
            write!(
                result,
                r#"<a href="{}">read replies from the start</a> · <a href="{}">next</a>"#,
                self.here(&[("after", id)]),
                self.here(&[("after", field(&replies[499], "id"))])
            )
            .unwrap()
        }
        for schedule in list(&data, "schedules") {
            result += &self.schedule(schedule)
        }
        result += "</div>";
        result += &self.compose("", id);
        Ok(result + "</aside>")
    }

    fn schedule(&self, item: &Value) -> String {
        let mut html = format!(
            r#"<div class="item"><b>#{}</b> · {} · {}<p>{}</p>"#,
            text(item, "channel"),
            text(item, "state"),
            text(item, "next"),
            text(item, "text")
        );
        if item["state"] == "pending" {
            html += &self.form(
                &[("id", field(item, "id"))],
                &button("unschedule", "cancel schedule"),
            )
        }
        html + "</div>"
    }

    async fn settings(&self, name: &str) -> Result<String> {
        let mut html = String::from(r#"<div class="tabs">"#);
        for path in [
            "access",
            "schemas",
            "schedules",
            "watchers",
            "sync",
            "actors",
        ] {
            let active = if name == path { "current" } else { "" };
            write!(
                html,
                r#"<a class="{active}" href="/settings/{path}">{path}</a>"#
            )
            .unwrap();
        }
        html += "</div>";
        let endpoint = match name {
            "access" => "/grants",
            "sync" => "/syncs",
            "schemas" => "/schemas",
            "schedules" => "/schedules?all=true",
            "watchers" => "/watchers",
            "actors" => "/actors?limit=500",
            _ => "/",
        };
        let data = match self.session.get(endpoint).await {
            Ok(data) => data,
            Err(e) => {
                return Ok(html + &format!(r#"<div class="notice">{}</div>"#, esc(&e.message)));
            }
        };
        match name {
            "schedules" => {
                if list(&data, "schedules").is_empty() {
                    html += r#"<div class="empty">No scheduled messages.</div>"#
                }
                for item in list(&data, "schedules") {
                    html += &self.schedule(item)
                }
            }
            "schemas" => {
                html += r#"<details class="item"><summary>＋ register a schema</summary>"#;
                html+=&self.form(&[],r#"<input name="name" placeholder="name" required><input name="version" type="number" min="1" value="1" required>
<input name="description" placeholder="description"><textarea name="schema" rows="5" aria-label="JSON schema" required>{"type":"object","properties":{}}</textarea><button name="action" value="schema">register</button>"#);
                html += "</details>";
                for schema in list(&data, "schemas") {
                    write!(
                        html,
                        r#"<details class="item"><summary>{} · v{} · {}</summary>{}</details>"#,
                        text(schema, "name"),
                        schema["version"].as_u64().unwrap_or_default(),
                        text(schema, "description"),
                        raw(schema)
                    )
                    .unwrap()
                }
            }
            "access" => {
                html += r#"<details class="item"><summary>＋ new grant</summary>"#;
                html+=&self.form(&[],r#"<textarea name="grant" rows="5" aria-label="Grant" required>{"principals":[{"kind":"everyone"}],"can":{"dev":["read"]}}</textarea><button name="action" value="grant">create</button>"#);
                html += "</details>";
                for grant in list(&data, "grants") {
                    write!(
                        html,
                        r#"<details class="item"><summary>grant {}</summary>{}"#,
                        text(grant, "id"),
                        raw(grant)
                    )
                    .unwrap();
                    html+=&self.form(&[("id",field(grant,"id"))],r#"<textarea name="grant" rows="3" aria-label="Update grant" placeholder="add, remove or can as JSON"></textarea>
<label><input type="checkbox" name="lockMeOut">allow lockout</label><button name="action" value="update">update</button><button name="action" value="revoke">revoke</button>"#);
                    html += "</details>"
                }
            }
            "actors" => {
                for actor in list(&data, "actors") {
                    write!(html,r#"<div class="item"><a href="/activity?by={}">@{}</a> · <code>{}</code></div>"#,enc(field(actor,"id")),text(actor,"handle"),text(actor,"id")).unwrap()
                }
            }
            _ => html += &raw(&data),
        }
        Ok(html)
    }
}
