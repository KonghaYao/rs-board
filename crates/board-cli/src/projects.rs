//! Project operations share the HTTP and file providers used by messages.
use super::*;

pub async fn dispatch(a: &Args, api: &Api) -> Result<()> {
    let op = a.sub.as_str();
    if op == "list" {
        let doc = api.get("/projects", &query(a, &["state", "q"])).await?;
        let mut lines: Vec<_> = items(&doc, "projects").iter().map(summary).collect();
        if lines.is_empty() {
            lines.push("No matching projects.".into());
        }
        a.output(doc, lines.join("\n"));
        return Ok(());
    }

    let mut path = String::from("/projects");
    if op != "create" {
        path.push_str(&format!("/{}", segment(&a.pos[0])?));
    }
    if op == "show" {
        let doc = api.get(&path, &[]).await?;
        let text = details(&doc["project"]);
        a.output(doc, text);
        return Ok(());
    }

    let mut body = json!({});
    if let Some(version) = a.number("if-version")? {
        body["ifVersion"] = json!(version);
    }
    match op {
        "create" | "edit" => {
            if op == "create" {
                body["name"] = json!(a.pos[0]);
            } else {
                ensure!(
                    a.has("name") || a.has("description") || a.has("instructions"),
                    "Pass --name, --description or --instructions."
                );
            }
            a.copy_fields(&mut body, &["name", "description"]);
            if let Some(value) = a.get("instructions") {
                body["instructions"] = json!(text_input(a, value).await?);
            }
        }
        "archive" | "restore" | "pin" | "unpin" => path.push_str(&format!("/{op}")),
        "share" | "unshare" => {
            path.push_str("/members");
            body["principal"] = json!(a.pos[1]);
            let role = if op == "share" {
                let role = a.pos[2].as_str();
                ensure!(
                    matches!(role, "viewer" | "editor"),
                    "Choose viewer or editor."
                );
                role
            } else {
                "remove"
            };
            body["role"] = json!(role);
        }
        "move" => {
            path.push_str(&format!("/resources/{}/move", segment(&a.pos[1])?));
            body["destination"] = json!(segment(&a.pos[2])?);
            if let Some(version) = a.number("destination-version")? {
                body["destinationVersion"] = json!(version);
            }
        }
        "add" | "update" | "remove" => {
            let target = if op == "add" {
                None
            } else {
                Some(segment(&a.pos[1])?)
            };
            if op != "remove" {
                resource(a, api, &path, target, &mut body).await?;
            }
            path.push_str("/resources");
            if let Some(id) = target {
                path.push_str(&format!("/{id}"));
            }
            if op == "remove" {
                path.push_str("/remove");
            }
        }
        _ => anyhow::bail!("Unknown projects command {op}"),
    }
    let doc = api.post(&path, body).await?;
    let text = match op {
        "create" => str_at(&doc["project"], "id").to_owned(),
        "add" => str_at(&doc, "resourceId").to_owned(),
        "move" => format!("Moved {} to project {}.", a.pos[1], a.pos[2]),
        _ => summary(&doc["project"]),
    };
    a.output(doc, text);
    Ok(())
}

fn segment(id: &str) -> Result<&str> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "Use the project or resource ID from vb projects."
    );
    Ok(id)
}

async fn text_input(a: &Args, s: &str) -> Result<String> {
    if s == "-" {
        read_input(a, s).await
    } else {
        Ok(s.to_owned())
    }
}

async fn resource(
    a: &Args,
    api: &Api,
    path: &str,
    target: Option<&str>,
    body: &mut Value,
) -> Result<()> {
    let mut sources = a.flags.iter().filter(|(k, _)| {
        matches!(
            k.as_str(),
            "note" | "rule" | "link" | "thread" | "attachment" | "attach"
        )
    });
    let (kind, value) = sources
        .next()
        .context("Choose --note, --rule, --link, --thread, --attachment or --attach.")?;
    ensure!(sources.next().is_none(), "Choose one resource per command.");
    let name = a.arg(if target.is_some() { 2 } else { 1 });
    if let Some(name) = name {
        let name = name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 160 && !name.chars().any(char::is_control),
            "Use a single-line resource name of 1 to 160 characters."
        );
        body["name"] = json!(name);
    } else {
        ensure!(
            matches!(kind.as_str(), "thread" | "attachment" | "attach"),
            "Pass a resource name before --{kind}."
        );
    }
    if a.has("glob") {
        ensure!(kind == "rule", "--glob goes with --rule.");
        body["globs"] = json!(a.all("glob"));
    }
    body["kind"] = json!(if kind == "attach" { "attachment" } else { kind });
    body["value"] = match kind.as_str() {
        "note" | "rule" => json!(text_input(a, value).await?),
        "thread" => json!(id(value)),
        "attach" => {
            // An upload is a separate write. Check obvious failures before
            // reading the file or leaving an unreferenced Board attachment.
            let doc = api.get(path, &[]).await?;
            let p = &doc["project"];
            ensure!(
                matches!(str_at(p, "role"), "owner" | "editor") && p["archived"] == false,
                "Choose an active project you can edit."
            );
            if !body["ifVersion"].is_null() && body["ifVersion"] != p["version"] {
                return Err(Fault::new(
                    "project_conflict",
                    "The project changed before upload.",
                    1,
                )
                .next(
                    "Check the current version",
                    &["vb", "projects", "show", &a.pos[0]],
                )
                .into());
            }
            if let Some(rid) = target {
                ensure!(
                    items(p, "resources").iter().any(|r| r["id"] == rid),
                    "Unknown project resource."
                );
            }
            let mut files = json!({});
            api.attach(a, &mut files).await?;
            let id = files["attachments"][0]
                .as_str()
                .context("Missing attachment ID")?;
            a.project_upload.get_or_init(|| id.to_owned());
            json!(id)
        }
        _ => json!(value),
    };
    Ok(())
}

/// A lost response can mean the link was already committed. Keep the original
/// status and diagnostics and suggest checking the project before trying again.
pub fn recover_upload(a: &Args, mut fault: Fault) -> Fault {
    let Some(id) = a.project_upload.get() else {
        return fault;
    };
    fault.doc["data"]["attachmentId"] = json!(id);
    let mut retry = vec!["vb", "projects", &a.sub];
    let count = if a.sub == "update" { 2 } else { 1 };
    retry.extend(a.pos[..count].iter().map(String::as_str));
    retry.extend(["--attachment", id]);
    if a.has("if-version") {
        retry.extend(["--if-version", "<VERSION>"]);
    }
    if let Some(name) = a.arg(count) {
        retry.extend(["--", name]);
    }
    fault.next(
        "After checking the project on the same board, reuse the uploaded attachment if needed",
        &retry,
    )
}

fn summary(p: &Value) -> String {
    format!(
        "{}  {}{}{}  ({}, v{}, {} resource{})",
        str_at(p, "id"),
        if p["pinned"] == true { "★ " } else { "" },
        str_at(p, "name"),
        if p["archived"] == true {
            " [archived]"
        } else {
            ""
        },
        str_at(p, "role"),
        p["version"],
        p["resourceCount"],
        if p["resourceCount"] == 1 { "" } else { "s" },
    )
}

fn details(p: &Value) -> String {
    let mut lines = vec![summary(p), format!("Owner: {}", str_at(p, "owner"))];
    if let Some(members) = p["members"].as_object() {
        for (principal, role) in members {
            lines.push(format!(
                "Member: {principal} ({})",
                role.as_str().unwrap_or_default()
            ));
        }
    }
    for (key, label) in [
        ("description", "Description"),
        ("instructions", "Instructions"),
    ] {
        let value = str_at(p, key);
        if !value.is_empty() {
            lines.push(format!("{label}: {value}"));
        }
    }
    for r in items(p, "resources") {
        let mut line = format!(
            "{}  [{}] {}",
            str_at(r, "id"),
            str_at(r, "kind"),
            str_at(r, "name")
        );
        let globs = items(r, "globs")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if !globs.is_empty() {
            line.push_str(&format!(" ({})", globs.join(", ")));
        }
        lines.push(line);
        if let Some(value) = r["value"].as_str().filter(|s| !s.is_empty()) {
            lines.push(format!("  {}", value.replace('\n', "\n  ")));
        }
    }
    lines.join("\n")
}
