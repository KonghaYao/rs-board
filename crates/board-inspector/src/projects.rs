//! Server-rendered project library. All writes go through the inspector's
//! authenticated form handler, including when JavaScript is disabled.
use super::{render::*, *};
use maud::{Html, html};

pub(super) fn segment(id: &str) -> Result<&str> {
    if !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Ok(id)
    } else {
        Err(Error::new(
            400,
            "invalid_id",
            "invalid project or resource ID",
        ))
    }
}

pub(super) fn editable(p: &Value) -> bool {
    p["archived"] == false && matches!(field(p, "role"), "owner" | "editor")
}

fn metadata(p: &Value) -> Html {
    html! {
        label { "Project name" input name="name" maxlength="160" required value=(text(p, "name")); }
        label { "Description" textarea name="description" rows="2" { "\n" (text(p, "description")) } }
        label {
            "Project instructions"
            textarea name="instructions" rows="4" { "\n" (text(p, "instructions")) }
        }
        @if p.is_null() {
            (button("project-create", "create project"))
        } @else {
            (button("project-edit", "save changes"))
        }
    }
}

fn globs(resource: &Value) -> String {
    list(resource, "globs")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

const KINDS: [(&str, &str); 5] = [
    ("note", "note"),
    ("rule", "rule"),
    ("link", "link"),
    ("thread", "thread"),
    ("attachment", "file"),
];

fn resource_fields(kind: &str, r: &Value) -> Html {
    let value = text(r, "value");
    let submit = if r.is_null() {
        "add resource"
    } else {
        "save resource"
    };
    html! {
        (hidden("kind", kind))
        @if !r.is_null() {
            (hidden("resource", field(r, "id")))
        }
        @if matches!(kind, "thread" | "attachment") {
            label {
                "Display name · optional"
                input name="name" maxlength="160" placeholder="use source name" value=(text(r, "customName"));
            }
        } @else {
            label { "Name" input name="name" maxlength="160" required value=(text(r, "name")); }
        }
        @match kind {
            "rule" | "note" => {
                label { "Content" textarea name="value" rows="5" required { "\n" (value) } }
                @if kind == "rule" {
                    label {
                        "Path patterns · one per line, optional"
                        textarea rows="2" name="globs" placeholder="src/**/*.rs" { "\n" (globs(r)) }
                    }
                }
            }
            "link" => label { "URL" input name="value" type="url" placeholder="https://…" value=(value) required; },
            "thread" => {
                label { "Root message ID" input name="value" placeholder="42" value=(value) required; }
                small { "You can also open a thread and choose actions → add to project." }
            }
            "attachment" => {
                @if !r.is_null() {
                    (hidden("current", value))
                    small { "Leave both file fields blank to keep the current file." }
                }
                label { "Upload a Board file · up to 4 MiB" input name="file" type="file"; }
                label { "Or link an existing attachment ID" input name="value"; }
                small { "Board file permissions still apply. Removing the reference keeps the file." }
            }
            _ => {}
        }
        (button("project-resource", submit))
    }
}

impl Page<'_> {
    fn project_form(&self, p: &Value, body: Html) -> Html {
        self.form(
            &[
                ("id", field(p, "id")),
                ("ifVersion", &p["version"].to_string()),
            ],
            body,
        )
    }

    fn pin(&self, p: &Value) -> Html {
        let action = if p["pinned"] == true { "unpin" } else { "pin" };
        self.project_form(p, button(&format!("project-{action}"), action))
    }

    fn attach_thread(&self, p: &Value, attach: &str, label: &str) -> Html {
        self.project_form(
            p,
            html! {
                (hidden("kind", "thread"))
                (hidden("value", attach))
                (hidden("openProject", "yes"))
                (button("project-resource", label))
            },
        )
    }

    pub(super) async fn projects(&self, query: &str) -> Result<Html> {
        let data = self.session.get(&format!("/projects?{query}")).await?;
        let rows = list(&data, "projects");
        let attach = self.q("attach");
        let search = self.q("q");
        let state = match self.q("state") {
            "" => "active",
            value => value,
        };
        let open = rows.is_empty() && search.is_empty() && state == "active";
        let library = self.url("/projects");
        Ok(html! {
            div class="projects" {
                @if !attach.is_empty() {
                    p {
                        "Choose a project for thread "
                        a href=(self.url(&format!("/activity?thread={}", enc(attach)))) { "#" (attach) }
                        ". " a href=(library) { "cancel" }
                    }
                }
                details class="project-editor" open[open] {
                    summary { "＋ new project" }
                    (self.form(&[("attach", attach)], metadata(&Value::Null)))
                }
                form class="project-bar" method="get" action=(library) {
                    (hidden("state", state))
                    (hidden("attach", attach))
                    input name="q" type="search" aria-label="Search projects" value=(search) placeholder="search projects…";
                    button { "search" }
                }
                div class="tabs" {
                    @for label in ["active", "archived", "all"] {
                        a class=[(state == label).then_some("current")] href=(self.url(&self.here(&[("state", label)]))) {
                            (label)
                        }
                    }
                }
                @if rows.is_empty() {
                    div class="empty" {
                        @if !search.is_empty() {
                            "No matching projects. "
                            a href=(self.url(&self.here(&[("q", "")]))) { "clear search" }
                        } @else if state == "archived" {
                            "No archived projects."
                        } @else {
                            b { "Keep related work together" }
                            p { "Create a project to collect instructions, notes, rules, links, files and discussions." }
                        }
                    }
                }
                @for p in rows {
                    @let id = segment(field(p, "id"))?;
                    article class="project-entry" {
                        div class="project-bar" {
                            a href={ (library) "/" (id) } {
                                strong {
                                    @if p["pinned"] == true { "★ " }
                                    (text(p, "name"))
                                }
                            }
                            @if attach.is_empty() {
                                (self.pin(p))
                            } @else if editable(p) {
                                (self.attach_thread(p, attach, "add thread"))
                            }
                        }
                        p { (text(p, "description")) }
                        small {
                            (text(p, "role"))
                            @if p["archived"] == true { " · archived" }
                            " · " (p["resourceCount"].as_u64().unwrap_or(0))
                            " resources · updated " (age(field(p, "updatedAt")))
                        }
                    }
                }
            }
        })
    }

    pub(super) async fn project(&self, id: &str) -> Result<Html> {
        let data = self
            .session
            .get(&format!("/projects/{}", segment(id)?))
            .await?;
        let p = &data["project"];
        let owner = field(p, "role") == "owner";
        let archived = p["archived"] == true;
        let attach = self.q("attach");
        let resources = list(p, "resources");
        let mut entries = Vec::new();
        for r in resources {
            entries.push(self.project_resource(p, r));
            if !self.q("move").is_empty()
                && editable(p)
                && r["kind"] != "unavailable"
                && self.q("move") == field(r, "id")
            {
                entries.push(self.move_picker(p, r).await);
            }
        }
        Ok(html! {
            div class="projects" {
                a href=(self.url("/projects")) { "← all projects" }
                div class="project-bar" {
                    h1 { (text(p, "name")) }
                    (self.pin(p))
                }
                small { (text(p, "role")) " · " (id) " · updated " (age(field(p, "updatedAt"))) }
                p class="body" { (text(p, "description")) }
                @if archived {
                    p class="tag" { "Archived · resources are read-only" }
                }
                @if editable(p) {
                    @if !attach.is_empty() {
                        (self.attach_thread(p, attach, &format!("add thread #{attach}")))
                    }
                    details class="project-editor" {
                        summary { "edit project" }
                        (self.project_form(p, metadata(p)))
                    }
                }
                @if !field(p, "instructions").is_empty() {
                    h2 { "Instructions" }
                    p class="body" { (text(p, "instructions")) }
                }
                h2 { "Resources · " (resources.len()) }
                @if editable(p) {
                    div class="project-bar" {
                        @for (kind, label) in KINDS {
                            details name="new-resource" class="project-editor" {
                                summary { "＋ " (label) }
                                (self.project_form(p, resource_fields(kind, &Value::Null)))
                            }
                        }
                    }
                }
                @if resources.is_empty() { p { small { "No resources yet." } } }
                (join(entries))
                @if owner {
                    (self.sharing(p))
                    div class="project-bar" {
                        @let verb = if archived { "restore" } else { "archive" };
                        (self.project_form(p, button(&format!("project-{verb}"), &format!("{verb} project"))))
                        small { "Archiving keeps resources and members." }
                    }
                } @else {
                    p { small { "Owner · " (text(p, "owner")) } }
                }
            }
        })
    }

    // Load choices only for the selected resource. A failed list request must
    // not prevent reading the source project or removing a stale reference.
    async fn move_picker(&self, p: &Value, r: &Value) -> Html {
        let data = self.session.get("/projects").await;
        let mut choices = Vec::new();
        if let Ok(data) = &data {
            for target in list(data, "projects") {
                if !editable(target) || p["id"] == target["id"] {
                    continue;
                }
                let (Ok(id), Some(version)) =
                    (segment(field(target, "id")), target["version"].as_u64())
                else {
                    continue;
                };
                choices.push(html! {
                    label {
                        input type="radio" name="destination" value={ (id) ":" (version) } required;
                        " " (text(target, "name")) " " small { (id) }
                    }
                });
            }
        }
        html! {
            section id="move-resource" {
                a href=(self.url(&self.here(&[("move", "")]))) { "cancel" }
                @if data.is_err() {
                    p { "Could not load projects. Refresh to retry." }
                } @else if choices.is_empty() {
                    p {
                        "No other active projects you can edit. "
                        a href=(self.url("/projects")) { "Create a project" }
                    }
                } @else {
                    (self.project_form(p, html! {
                        (hidden("resource", field(r, "id")))
                        fieldset {
                            legend { "Move “" (text(r, "name")) "” to" }
                            (join(choices))
                        }
                        p { "Members of the destination project will see this resource. Linked threads and files keep their Board permissions." }
                        (button("project-move", "move resource"))
                    }))
                }
            }
        }
    }

    fn sharing(&self, p: &Value) -> Html {
        html! {
            details class="project-entry" {
                summary { "sharing & members" }
                p { "Owner · " (text(p, "owner")) }
                small { "Access applies to the entire Board account, including all its profiles. Linked threads and files keep their Board permissions." }
                @for (principal, role) in p["members"].as_object().into_iter().flatten() {
                    div class="project-bar" {
                        span { (principal) " · " (role.as_str().unwrap_or("")) }
                        (self.project_form(p, html! {
                            (hidden("principal", principal))
                            (hidden("role", "remove"))
                            (button("project-members", "remove"))
                        }))
                    }
                }
                (self.project_form(p, html! {
                    label { "Account ID" input name="principal" required placeholder="tailscale:user:lee@example.org"; }
                    select name="role" aria-label="Role" {
                        option value="viewer" { "viewer" }
                        option value="editor" { "editor" }
                    }
                    (button("project-members", "add or update"))
                }))
            }
        }
    }

    fn project_resource(&self, p: &Value, r: &Value) -> Html {
        let name = text(r, "name");
        let kind = field(r, "kind");
        let value = field(r, "value");
        html! {
            article class="project-entry" {
                span class="tag" { (kind) } " "
                @match kind {
                    "note" | "rule" => {
                        strong { (name) }
                        @for line in globs(r).lines() { " " code { (line) } }
                        p class="body" { (value) }
                    }
                    "thread" => {
                        @let href = self.here(&[("thread", value), ("after", ""), ("message", "")]);
                        a href=(self.url(&href)) { "#" (value) " · " (name) " ↗" }
                    }
                    "attachment" => {
                        @let source_name = r["sourceName"].as_str().unwrap_or(name);
                        (self.form(&[("id", value), ("name", source_name)], button("attachment", &format!("↓ {name}"))))
                    }
                    "link" if url::Url::parse(value).is_ok_and(|u| matches!(u.scheme(), "https" | "http") && u.username().is_empty() && u.password().is_none()) => {
                        a href=(value) rel="noreferrer noopener" target="_blank" { (name) " ↗" }
                        " " small { (value) }
                    }
                    _ => { "Source unavailable or access restricted." }
                }
                @if editable(p) {
                    div class="project-bar" {
                        @if KINDS.iter().any(|(k, _)| *k == kind) {
                            details class="project-editor" {
                                summary { "edit" }
                                (self.project_form(p, resource_fields(kind, r)))
                            }
                        }
                        @if kind != "unavailable" {
                            @let href = self.here(&[("move", field(r, "id")), ("thread", ""), ("message", ""), ("after", "")]);
                            span { a href={ (self.url(&href)) "#move-resource" } { "move" } }
                        }
                        details {
                            summary { "remove" }
                            (self.project_form(p, html! {
                                (hidden("resource", field(r, "id")))
                                (button("project-remove", "confirm removal"))
                            }))
                        }
                    }
                }
            }
        }
    }
}
