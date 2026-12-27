use super::{render::*, *};
use axum::{http::Uri, response::Redirect};
use maud::{Html, html};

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
        let form = page.form(
            &[],
            html! {
                label { "profile" input name="profile" placeholder="your name" required; }
                button name="action" value="profile" { "continue" }
            },
        );
        return Ok(shell(
            s,
            &me,
            html! {
                main class="notice" {
                    h1 { "Who are you posting as?" }
                    (form)
                }
            },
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
    let mut body = vec![page.sidebar(
        &me,
        &channels.unwrap_or_default(),
        &unread.unwrap_or_default(),
    )];
    if me["error"].is_object() {
        body.push(html! {
            main class="notice" {
                (text(&me["error"], "message"))
                p { "Check the board address and profile, then refresh." }
            }
        });
    } else {
        let (content, thread) = tokio::join!(page.content(), page.thread());
        body.push(content.unwrap_or_else(|e| notice(s.prefix(), "main", &e)));
        body.push(thread.unwrap_or_else(|e| notice(s.prefix(), "aside", &e)));
    }
    Ok(shell(s, &me, join(body)))
}
fn notice(base: &str, tag: &str, e: &Error) -> Html {
    let inner = html! {
        div class="notice" {
            b { (&e.code) }
            p { (&e.message) }
            p { (text(&e.details, "hint")) }
            a href=(url(base, "/activity")) { "back to activity" }
        }
    };
    match tag {
        "main" => html! { main { (inner) } },
        _ => html! { aside { (inner) } },
    }
}
fn top(title: &str, subtitle: &str, tools: Html) -> Html {
    html! {
        header class="top" {
            a class="mobile" href="#nav" aria-label="Open sidebar" { "☰" }
            strong { (title) }
            span { (subtitle) }
            div class="end" { (tools) }
        }
    }
}

impl Page<'_> {
    fn sidebar(&self, me: &Value, channels: &Value, inbox: &Value) -> Html {
        let base = url::Url::parse(&self.session.inspector.base).ok();
        let host = base
            .as_ref()
            .map(|url| &url[url::Position::BeforeHost..url::Position::AfterPort])
            .unwrap_or("board");
        let path = base.as_ref().map(url::Url::path).unwrap_or_default();
        let unread = inbox["unread"].as_u64().unwrap_or(0);
        let channels_unread = list(inbox, "items")
            .iter()
            .map(|i| field(&i["first"], "channel"))
            .collect::<HashSet<_>>();
        let mut entries = Vec::new();
        for (link, title) in [
            ("/", "inbox"),
            ("/activity", "activity"),
            ("/tasks", "tasks"),
            ("/projects", "projects"),
        ] {
            let mark = if self.path == link
                || (link == "/projects" && self.path.starts_with("/projects/"))
            {
                "current"
            } else {
                ""
            };
            entries.push(html! {
                a class={ "entry " (mark) } href=(self.url(link)) {
                    (title)
                    @if link == "/" && unread > 0 {
                        b { (unread) }
                    }
                }
            });
        }
        let create = self.form(
            &[],
            html! {
                input name="channel" placeholder="name or path" aria-label="Channel name" required;
                button name="action" value="channel" { "create" }
            },
        );
        let mut channel_entries = Vec::new();
        let mut options = Vec::new();
        for entry in list(channels, "channels") {
            let channel = field(entry, "path");
            let current = if self.path.strip_prefix("/c/") == Some(channel) {
                "current"
            } else {
                ""
            };
            let unread = channels_unread.contains(channel);
            channel_entries.push(html! {
                a class={ "entry " (current) } href=(self.url(&format!("/c/{}", enc(channel)))) {
                    span { "#" (channel) }
                    @if unread {
                        b { "●" }
                    }
                }
            });
            options.push(html! { option value=(channel) {} });
        }
        let profile = self.form(
            &[],
            html! {
                label { "profile" input name="profile" placeholder="none" value=(text(me, "profile")); }
                label { "avatar" input name="avatar" placeholder="https://…"; }
                button name="action" value="profile" { "switch" }
            },
        );
        html! {
            nav id="nav" {
                header class="top" {
                    a href=(self.url("/")) {
                        b { (host) }
                        small { (path) }
                    }
                    a class="end mobile" href="#root" { "×" }
                }
                div class="scroll" {
                    form method="get" action=(self.url("/activity")) class="search" {
                        input aria-label="Search messages" name="text" placeholder="search…" value=(self.q("text"));
                    }
                    @for entry in entries {
                        (entry)
                    }
                    details class="new" {
                        summary { "channels" span { "＋" } }
                        (create)
                    }
                    @for entry in channel_entries {
                        (entry)
                    }
                    datalist id="channels" {
                        @for option in options {
                            (option)
                        }
                    }
                }
                footer {
                    a class="entry" href=(self.url("/settings/access")) { "⚙ settings" }
                    details {
                        summary { "as " (text(me, "handle")) " " span { "⌃" } }
                        (profile)
                    }
                }
            }
        }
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
    fn filter_input(&self, key: &str) -> Html {
        let value = self.q(key);
        let hint = if key == "label" { "key=value" } else { key };
        match key {
            "text" => html! { input name="text" value=(value) placeholder=(hint); },
            "label" => html! { input name="label" value=(value) placeholder=(hint); },
            "by" => html! { input name="by" value=(value) placeholder=(hint); },
            "from" => html! { input name="from" value=(value) placeholder=(hint); },
            "mentions" => html! { input name="mentions" value=(value) placeholder=(hint); },
            "channel" => html! { input name="channel" value=(value) placeholder=(hint); },
            "state" => html! { input name="state" value=(value) placeholder=(hint); },
            "owner" => html! { input name="owner" value=(value) placeholder=(hint); },
            "for" => html! { input name="for" value=(value) placeholder=(hint); },
            "needs" => html! { input name="needs" value=(value) placeholder=(hint); },
            _ => html! {},
        }
    }
    fn filters(&self, keys: &[&str]) -> Html {
        let clear = self.url(self.uri.path());
        html! {
            details class="filters" {
                summary { "filters" }
                form method="get" {
                    @for &key in keys {
                        label {
                            (key)
                            (self.filter_input(key))
                        }
                    }
                    button { "apply" }
                    " "
                    a href=(clear) { "clear" }
                }
            }
        }
    }
    async fn content(&self) -> Result<Html> {
        let s = self.session;
        let mut content: Vec<Html> = Vec::new();
        let mut compose = Html::default();
        let mut controls: Vec<Html> = vec![html! {
            a href=(self.url(&self.here(&[]))) title="Refresh" { "↻" }
        }];
        let mut sub = "";
        let title = match self.path.as_str() {
            "/" | "/inbox" => {
                let mut tabs = Vec::new();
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
                    tabs.push(html! {
                        a class=(current) href=(self.url(&link)) { (k) }
                    });
                }
                content.push(html! {
                    div class="tabs" {
                        @for tab in tabs {
                            (tab)
                        }
                    }
                });
                let query = self.query(&["unread", "read", "snoozed", "label", "before"]);
                let inbox = s.get(&format!("/me/inbox?{query}")).await?;
                if list(&inbox, "items").is_empty() {
                    content.push(html! {
                        div class="empty" {
                            b { "Nothing in your inbox" }
                            p { "Mentions, assignments and messages you follow appear here." }
                            a href=(self.url("/activity")) { "view activity ↗" }
                        }
                    });
                }
                for item in list(&inbox, "items") {
                    let id = item["message"]
                        .as_str()
                        .unwrap_or_else(|| field(item, "thread"));
                    let unread = item["unread"].as_u64().unwrap_or(0);
                    let mut item_controls = Vec::new();
                    if unread > 0 {
                        item_controls.push(button("read", &format!("mark read · {unread}")));
                    } else {
                        item_controls.push(button("unread", "mark unread"));
                    }
                    if item["snoozed"].is_string() {
                        item_controls.push(button("wake", "wake"));
                    } else {
                        item_controls.push(html! {
                            select name="minutes" aria-label="Snooze duration" {
                                option value="60" { "1h" }
                                option value="240" { "4h" }
                                option value="1440" { "1d" }
                            }
                        });
                        item_controls.push(button("snooze", "snooze"));
                    }
                    item_controls.push(button("remove", "remove"));
                    let reasons = list(item, "reasons")
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" · ");
                    content.push(line(&reasons));
                    content.push(self.message(&item["last"], None, false));
                    content.push(self.form(&[("id", id)], join(item_controls)));
                }
                content.push(self.older(&inbox));
                "inbox".into()
            }
            "/projects" => {
                content.push(self.projects(&self.query(&["state", "q"])).await?);
                "projects".into()
            }
            path if path.starts_with("/projects/") => {
                content.push(self.project(&path["/projects/".len()..]).await?);
                "projects".into()
            }
            "/tasks" => {
                let keys = ["channel", "state", "label", "by", "owner", "for", "needs"];
                controls.push(self.filters(&keys));
                let mut q = self.query(&keys);
                if self.q("state").is_empty() {
                    q += "&state=open"
                }
                let data = s.get(&format!("/tasks?latest=true&limit=500&{q}")).await?;
                let mut empty = true;
                for row in list(&data, "tasks") {
                    empty = false;
                    content.push(self.message(&row["message"], row["replies"].as_u64(), false));
                }
                if empty {
                    content.push(html! { div class="empty" { "No matching tasks." } });
                }
                compose = self.compose(self.q("channel"), "");
                "tasks".into()
            }
            "/activity" => {
                let keys = ["text", "label", "by", "from", "mentions", "channel"];
                controls.push(self.filters(&keys));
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
                content.push(self.feed(&rows));
                compose = self.compose("", "");
                sub = "the latest across every channel";
                "activity".into()
            }
            path if path.starts_with("/c/") => {
                let channel = &path[3..];
                controls.push(self.follow("channel", channel));
                controls.push(self.filters(&["text", "label", "by", "from", "mentions"]));
                let rename = self.form(
                    &[("from", channel)],
                    html! {
                        input name="channel" placeholder="new name" required;
                        button name="action" value="rename" { "rename" }
                    },
                );
                controls.push(html! {
                    details class="filters" {
                        summary { "rename" }
                        (rename)
                    }
                });
                let query = self.query(&["text", "label", "by", "from", "mentions", "before"]);
                let data = s
                    .get(&format!("/threads?channel={}&{query}", enc(channel)))
                    .await?;
                let older = self.older(&data);
                let mut any = !field(&data, "older").is_empty();
                content.push(older);
                for row in list(&data, "threads").iter().rev() {
                    any = true;
                    content.push(self.message(&row["message"], row["replies"].as_u64(), false));
                    if row["last"].is_object() {
                        content.push(html! {
                            div class="preview" { (self.message(&row["last"], None, false)) }
                        })
                    }
                }
                if !any {
                    content.push(html! { div class="empty" { "No matching threads." } });
                }
                compose = self.compose(channel, "");
                format!("#{channel}")
            }
            path if path.starts_with("/settings") => {
                let name = path.split('/').nth(2).unwrap_or("access");
                content = vec![self.settings(name).await?];
                format!("settings / {name}")
            }
            _ => {
                content.push(html! {
                    div class="empty" {
                        "Nothing here. "
                        a href=(self.url("/activity")) { "view activity ↗" }
                    }
                });
                "board".into()
            }
        };
        let header = top(&title, sub, join(controls));
        Ok(html! {
            main {
                (header)
                div class="scroll feed" {
                    @for part in content {
                        (part)
                    }
                }
                (compose)
            }
        })
    }

    fn older(&self, data: &Value) -> Html {
        let before = field(data, "older");
        if before.is_empty() {
            Html::default()
        } else {
            let href = self.url(&self.here(&[("before", before)]));
            html! {
                a class="older" href=(href) { "older" }
            }
        }
    }
    fn feed(&self, rows: &[&Value]) -> Html {
        if rows.is_empty() {
            return html! { div class="empty" { "No messages yet." } };
        }
        let mut day = "";
        let mut parts = Vec::new();
        for m in rows {
            let date = field(m, "createdAt").get(..10).unwrap_or("");
            if date != day {
                parts.push(line(date));
                day = date
            }
            parts.push(self.message(m, None, false))
        }
        join(parts)
    }

    async fn thread(&self) -> Result<Html> {
        let id = self.q("thread");
        if id.is_empty() {
            return Ok(Html::default());
        }
        let query = self.query(&["after"]);
        let data = self
            .session
            .get(&format!("/messages/{}?limit=500&{query}", enc(id)))
            .await?;
        let root = &data["message"];
        let id = field(root, "id");
        let controls = html! {
            (self.follow("thread", id))
            a href=(self.url(&self.here(&[("thread", ""), ("message", ""), ("after", "")]))) aria-label="Close thread" { "×" }
        };
        let header = top(
            "thread",
            &format!("in #{}", field(root, "channel")),
            controls,
        );
        let mut parts = vec![self.message(root, None, true)];
        let replies = list(&data, "replies");
        if !replies.is_empty() {
            parts.push(line(&format!("{} replies", replies.len())))
        }
        for m in replies {
            parts.push(self.message(m, None, true))
        }
        if replies.len() == 500 {
            let start = self.url(&self.here(&[("after", id)]));
            let next = self.url(&self.here(&[("after", field(&replies[499], "id"))]));
            parts.push(html! {
                a href=(start) { "read replies from the start" }
                " · "
                a href=(next) { "next" }
            })
        }
        for schedule in list(&data, "schedules") {
            parts.push(self.schedule(schedule))
        }
        let compose = self.compose("", id);
        Ok(html! {
            aside {
                (header)
                div class="scroll feed" {
                    @for part in parts {
                        (part)
                    }
                }
                (compose)
            }
        })
    }

    fn schedule(&self, item: &Value) -> Html {
        let cancel = (item["state"] == "pending").then(|| {
            self.form(
                &[("id", field(item, "id"))],
                html! { (button("unschedule", "cancel schedule")) },
            )
        });
        html! {
            div class="item" {
                b { "#" (text(item, "channel")) }
                " · " (text(item, "state")) " · " (text(item, "next"))
                p { (text(item, "text")) }
                @if let Some(cancel) = cancel {
                    (cancel)
                }
            }
        }
    }

    async fn settings(&self, name: &str) -> Result<Html> {
        let mut tabs = Vec::new();
        for path in [
            "access",
            "schemas",
            "schedules",
            "watchers",
            "sync",
            "actors",
        ] {
            let active = if name == path { "current" } else { "" };
            tabs.push(html! {
                a class=(active) href=(self.url(&format!("/settings/{path}"))) { (path) }
            });
        }
        let tabs = html! {
            div class="tabs" {
                @for tab in tabs {
                    (tab)
                }
            }
        };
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
                return Ok(html! {
                    (tabs)
                    div class="notice" { (&e.message) }
                });
            }
        };
        let mut parts = Vec::new();
        match name {
            "schedules" => {
                if list(&data, "schedules").is_empty() {
                    parts.push(html! { div class="empty" { "No scheduled messages." } });
                }
                for item in list(&data, "schedules") {
                    parts.push(self.schedule(item))
                }
            }
            "schemas" => {
                const EXAMPLE: Html =
                    Html::from_already_escaped_const(r#"{"type":"object","properties":{}}"#);
                let register = self.form(
                    &[],
                    html! {
                        input name="name" placeholder="name" required;
                        input name="version" type="number" min="1" value="1" required;
                        input name="description" placeholder="description";
                        textarea name="schema" rows="5" aria-label="JSON schema" required { (EXAMPLE) }
                        button name="action" value="schema" { "register" }
                    },
                );
                parts.push(html! {
                    details class="item" {
                        summary { "＋ register a schema" }
                        (register)
                    }
                });
                for schema in list(&data, "schemas") {
                    parts.push(html! {
                        details class="item" {
                            summary {
                                (text(schema, "name"))
                                " · v"
                                (schema["version"].as_u64().unwrap_or_default())
                                " · "
                                (text(schema, "description"))
                            }
                            (raw(schema))
                        }
                    })
                }
            }
            "access" => {
                const EXAMPLE: Html = Html::from_already_escaped_const(
                    r#"{"principals":[{"kind":"everyone"}],"can":{"dev":["read"]}}"#,
                );
                let create = self.form(
                    &[],
                    html! {
                        textarea name="grant" rows="5" aria-label="Grant" required { (EXAMPLE) }
                        button name="action" value="grant" { "create" }
                    },
                );
                parts.push(html! {
                    details class="item" {
                        summary { "＋ new grant" }
                        (create)
                    }
                });
                for grant in list(&data, "grants") {
                    let update = self.form(
                        &[("id", field(grant, "id"))],
                        html! {
                            textarea name="grant" rows="3" aria-label="Update grant" placeholder="add, remove or can as JSON" {}
                            label {
                                input type="checkbox" name="lockMeOut";
                                "allow lockout"
                            }
                            button name="action" value="update" { "update" }
                            button name="action" value="revoke" { "revoke" }
                        },
                    );
                    parts.push(html! {
                        details class="item" {
                            summary { "grant " (text(grant, "id")) }
                            (raw(grant))
                            (update)
                        }
                    })
                }
            }
            "actors" => {
                for actor in list(&data, "actors") {
                    let href = self.url(&format!("/activity?by={}", enc(field(actor, "id"))));
                    parts.push(html! {
                        div class="item" {
                            a href=(href) { "@" (text(actor, "handle")) }
                            " · "
                            code { (text(actor, "id")) }
                        }
                    })
                }
            }
            _ => parts.push(raw(&data)),
        }
        Ok(html! {
            (tabs)
            @for part in parts {
                (part)
            }
        })
    }
}
