//! Server-rendered project library. All writes go through the inspector's
//! authenticated form handler, including when JavaScript is disabled.
use super::{render::*, *};
use std::fmt::Write;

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

fn metadata(p: &Value) -> String {
    let submit = if p.is_null() {
        button("project-create", "create project")
    } else {
        button("project-edit", "save changes")
    };
    format!(
        r#"<label>Project name<input name="name" maxlength="160" required value="{}"></label>
<label>Description<textarea name="description" rows="2">
{}</textarea></label>
<label>Project instructions<textarea name="instructions" rows="4">
{}</textarea></label>{submit}"#,
        text(p, "name"),
        text(p, "description"),
        text(p, "instructions")
    )
}

fn globs(resource: &Value) -> String {
    list(resource, "globs")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

fn resource_fields(kind: &str, r: &Value) -> String {
    let mut form = hidden("kind", kind);
    if !r.is_null() {
        form += &hidden("resource", field(r, "id"));
    }
    if matches!(kind, "note" | "rule" | "link") {
        write!(
            form,
            r#"<label>Name<input name="name" maxlength="160" required value="{}"></label>"#,
            text(r, "name")
        )
        .unwrap();
    }
    if matches!(kind, "thread" | "attachment") {
        write!(form, r#"<label>Display name · optional<input name="name" maxlength="160" placeholder="use source name" value="{}"></label>"#,text(r, "customName")).unwrap();
    }
    let value = text(r, "value");
    match kind {
        "rule" | "note" => {
            write!(form, r#"<label>Content<textarea name="value" rows="5" required>
{value}</textarea></label>"#).unwrap();
            if kind == "rule" {
                write!(form, r#"<label>Path patterns · one per line, optional<textarea rows="2" name="globs" placeholder="src/**/*.rs">
{}</textarea></label>"#,esc(&globs(r))).unwrap();
            }
        }
        "link" => write!(form, r#"<label>URL<input name="value" type="url" placeholder="https://…" value="{value}" required></label>"#).unwrap(),
        "thread" => write!(form, r#"<label>Root message ID<input name="value" placeholder="42" value="{value}" required></label>
<small>You can also open a thread and choose actions → add to project.</small>"#).unwrap(),
        "attachment" => {
            if !r.is_null() {
                form += &hidden("current", field(r, "value"));
                form += "<small>Leave both file fields blank to keep the current file.</small>";
            }
            form += r#"<label>Upload a Board file · up to 4 MiB<input name="file" type="file"></label>
<label>Or link an existing attachment ID<input name="value"></label>
<small>Board file permissions still apply. Removing the reference keeps the file.</small>"#;
        }
        _ => return String::new(),
    }
    form + &button(
        "project-resource",
        if r.is_null() {
            "add resource"
        } else {
            "save resource"
        },
    )
}

impl Page<'_> {
    fn project_form(&self, p: &Value, body: &str) -> String {
        self.form(
            &[
                ("id", field(p, "id")),
                ("ifVersion", &p["version"].to_string()),
            ],
            body,
        )
    }

    fn pin(&self, p: &Value) -> String {
        let action = if p["pinned"] == true { "unpin" } else { "pin" };
        self.project_form(p, &button(&format!("project-{action}"), action))
    }

    pub(super) async fn projects(&self, query: &str) -> Result<String> {
        let data = self.session.get(&format!("/projects?{query}")).await?;
        let rows = list(&data, "projects");
        let attach = self.q("attach");
        let search = self.q("q");
        let state = if self.q("state").is_empty() {
            "active"
        } else {
            self.q("state")
        };
        let mut out = String::from(r#"<div class="projects">"#);
        if !attach.is_empty() {
            write!(out,r#"<p>Choose a project for thread <a href="/activity?thread={}">#{}</a>. <a href="/projects">cancel</a></p>"#, enc(attach), esc(attach)).unwrap();
        }
        let open = if rows.is_empty() && search.is_empty() && state == "active" {
            " open"
        } else {
            ""
        };
        write!(out,r#"<details class="project-editor"{open}><summary>＋ new project</summary>{}</details>"#,self.form(&[("attach", attach)], &metadata(&Value::Null))).unwrap();
        write!(out,r#"<form class="project-bar" method="get" action="/projects">{}{}<input name="q" type="search" aria-label="Search projects" value="{}" placeholder="search projects…"><button>search</button></form>
<div class="tabs">"#,hidden("state",state),hidden("attach",attach),esc(search)).unwrap();
        for label in ["active", "archived", "all"] {
            let class = if state == label { "current" } else { "" };
            write!(
                out,
                r#"<a class="{class}" href="{}">{label}</a>"#,
                self.here(&[("state", label)])
            )
            .unwrap();
        }
        out += "</div>";
        if rows.is_empty() {
            if !search.is_empty() {
                write!(out,
                    r#"<div class="empty">No matching projects. <a href="{}">clear search</a></div>"#,
                    self.here(&[("q", "")])
                ).unwrap();
            } else if state == "archived" {
                out += r#"<div class="empty">No archived projects.</div>"#
            } else {
                out += r#"<div class="empty"><b>Keep related work together</b><p>Create a project to collect instructions, notes, rules, links, files and discussions.</p></div>"#
            };
        }
        for p in rows {
            let id = segment(field(p, "id"))?;
            let pin = if p["pinned"] == true { "★ " } else { "" };
            let archived = if p["archived"] == true {
                " · archived"
            } else {
                ""
            };
            let action = if attach.is_empty() {
                self.pin(p)
            } else if editable(p) {
                let form = hidden("kind", "thread")
                    + &hidden("value", attach)
                    + &hidden("openProject", "yes")
                    + &button("project-resource", "add thread");
                self.project_form(p, &form)
            } else {
                String::new()
            };
            write!(out,r#"<article class="project-entry"><div class="project-bar"><a href="/projects/{id}"><strong>{pin}{}</strong></a>{action}</div>
<p>{}</p><small>{}{archived} · {} resources · updated {}</small></article>"#,text(p,"name"),text(p,"description"),text(p,"role"),p["resourceCount"].as_u64().unwrap_or(0),age(field(p,"updatedAt"))).unwrap();
        }
        Ok(out + "</div>")
    }

    pub(super) async fn project(&self, id: &str) -> Result<String> {
        let data = self
            .session
            .get(&format!("/projects/{}", segment(id)?))
            .await?;
        let p = &data["project"];
        let owner = field(p, "role") == "owner";
        let archived = p["archived"] == true;
        let mut out = format!(
            r#"<div class="projects"><a href="/projects">← all projects</a>
<div class="project-bar"><h1>{}</h1>{}</div>
<small>{} · {} · updated {}</small><p class="body">{}</p>"#,
            text(p, "name"),
            self.pin(p),
            text(p, "role"),
            esc(id),
            age(field(p, "updatedAt")),
            text(p, "description")
        );
        if archived {
            out += r#"<p class="tag">Archived · resources are read-only</p>"#;
        }
        if editable(p) {
            let attach = self.q("attach");
            if !attach.is_empty() {
                let link = hidden("kind", "thread")
                    + &hidden("value", attach)
                    + &hidden("openProject", "yes")
                    + &button("project-resource", &format!("add thread #{attach}"));
                out += &self.project_form(p, &link);
            }
            write!(
                out,
                r#"<details class="project-editor"><summary>edit project</summary>{}</details>"#,
                self.project_form(p, &metadata(p))
            )
            .unwrap();
        }
        if !field(p, "instructions").is_empty() {
            write!(
                out,
                r#"<h2>Instructions</h2><p class="body">{}</p>"#,
                text(p, "instructions")
            )
            .unwrap();
        }
        let resources = list(p, "resources");
        write!(out, "<h2>Resources · {}</h2>", resources.len()).unwrap();
        if editable(p) {
            out += r#"<div class="project-bar">"#;
            for (kind, label) in [
                ("note", "note"),
                ("rule", "rule"),
                ("link", "link"),
                ("thread", "thread"),
                ("attachment", "file"),
            ] {
                write!(out,r#"<details name="new-resource" class="project-editor"><summary>＋ {label}</summary>{}</details>"#,self.project_form(p,&resource_fields(kind,&Value::Null))).unwrap()
            }
            out += "</div>";
        }
        if resources.is_empty() {
            out += "<p><small>No resources yet.</small></p>";
        }
        for r in resources {
            out += &self.project_resource(p, r);
            if !self.q("move").is_empty()
                && editable(p)
                && r["kind"] != "unavailable"
                && self.q("move") == field(r, "id")
            {
                out += &self.move_picker(p, r).await;
            }
        }
        if owner {
            out += &self.sharing(p);
            let verb = if archived { "restore" } else { "archive" };
            write!(out,r#"<div class="project-bar">{}<small>Archiving keeps resources and members.</small></div>"#, self.project_form(p,&button(&format!("project-{verb}"),&format!("{verb} project")))).unwrap();
        } else {
            write!(out, "<p><small>Owner · {}</small></p>", text(p, "owner")).unwrap();
        }
        Ok(out + "</div>")
    }

    // Load choices only for the selected resource. A failed list request must
    // not prevent reading the source project or removing a stale reference.
    async fn move_picker(&self, p: &Value, r: &Value) -> String {
        let mut out = format!(
            r#"<section id="move-resource"><a href="{}">cancel</a>"#,
            self.here(&[("move", "")])
        );
        let Ok(data) = self.session.get("/projects").await else {
            return out + "<p>Could not load projects. Refresh to retry.</p></section>";
        };
        let mut choices = String::new();
        for target in list(&data, "projects") {
            if !editable(target) || p["id"] == target["id"] {
                continue;
            }
            let (Ok(id), Some(version)) =
                (segment(field(target, "id")), target["version"].as_u64())
            else {
                continue;
            };
            write!(choices, r#"<label><input type="radio" name="destination" value="{id}:{version}" required> {} <small>{id}</small></label>"#, text(target,"name")).unwrap();
        }
        if choices.is_empty() {
            return out
                + r#"<p>No other active projects you can edit. <a href="/projects">Create a project</a></p></section>"#;
        }
        let body = format!(
            r#"{}<fieldset><legend>Move “{}” to</legend>{choices}</fieldset>
<p>Members of the destination project will see this resource. Linked threads and files keep their Board permissions.</p>{}"#,
            hidden("resource", field(r, "id")),
            text(r, "name"),
            button("project-move", "move resource")
        );
        out += &self.project_form(p, &body);
        out + "</section>"
    }

    fn sharing(&self, p: &Value) -> String {
        let mut out = format!(
            r#"<details class="project-entry"><summary>sharing &amp; members</summary>
<p>Owner · {}</p><small>Access applies to the entire Board account, including all its profiles. Linked threads and files keep their Board permissions.</small>"#,
            text(p, "owner")
        );
        for (principal, role) in p["members"].as_object().into_iter().flatten() {
            let remove = hidden("principal", principal)
                + &hidden("role", "remove")
                + &button("project-members", "remove");
            write!(
                out,
                r#"<div class="project-bar"><span>{} · {}</span>{}</div>"#,
                esc(principal),
                esc(role.as_str().unwrap_or("")),
                self.project_form(p, &remove)
            )
            .unwrap();
        }
        out += &self.project_form(p,r#"<label>Account ID<input name="principal" required placeholder="tailscale:user:lee@example.org"></label>
<select name="role" aria-label="Role"><option value="viewer">viewer</option><option value="editor">editor</option></select>
<button name="action" value="project-members">add or update</button>"#);
        out + "</details>"
    }

    fn project_resource(&self, p: &Value, r: &Value) -> String {
        let name = text(r, "name");
        let kind = field(r, "kind");
        let value = field(r, "value");
        let mut out = format!(
            r#"<article class="project-entry"><span class="tag">{}</span> "#,
            esc(kind)
        );
        match kind {
            "note" | "rule" => {
                write!(out, r#"<strong>{name}</strong>"#).unwrap();
                for line in globs(r).lines() {
                    write!(out, " <code>{}</code>", esc(line)).unwrap();
                }
                write!(out, r#"<p class="body">{}</p>"#, esc(value)).unwrap();
            }
            "thread" => write!(
                out,
                r#"<a href="{}">#{} · {name} ↗</a>"#,
                self.here(&[("thread", value), ("after", ""), ("message", "")]),
                esc(value)
            )
            .unwrap(),
            "attachment" => {
                out += &self.form(
                    &[
                        ("id", value),
                        (
                            "name",
                            r["sourceName"].as_str().unwrap_or_else(|| field(r, "name")),
                        ),
                    ],
                    &button("attachment", &format!("↓ {}", field(r, "name"))),
                )
            }
            "link"
                if url::Url::parse(value).is_ok_and(|u| matches!(u.scheme(), "https" | "http")) =>
            {
                write!(out, r#"<a href="{}" rel="noreferrer noopener" target="_blank">{name} ↗</a> <small>{}</small>"#,esc(value),esc(value)).unwrap();
            }
            _ => out += "Source unavailable or access restricted.",
        }
        if editable(p) {
            out += r#"<div class="project-bar">"#;
            let edit = resource_fields(kind, r);
            if !edit.is_empty() {
                write!(
                    out,
                    r#"<details class="project-editor"><summary>edit</summary>{}</details>"#,
                    self.project_form(p, &edit)
                )
                .unwrap();
            }
            if kind != "unavailable" {
                write!(
                    out,
                    r#"<span><a href="{}#move-resource">move</a></span>"#,
                    self.here(&[
                        ("move", field(r, "id")),
                        ("thread", ""),
                        ("message", ""),
                        ("after", "")
                    ])
                )
                .unwrap();
            }
            let remove =
                hidden("resource", field(r, "id")) + &button("project-remove", "confirm removal");
            write!(
                out,
                r#"<details><summary>remove</summary>{}</details></div>"#,
                self.project_form(p, &remove)
            )
            .unwrap();
        }
        out + "</article>"
    }
}
