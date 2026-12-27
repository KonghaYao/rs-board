//! Project commands share Board's snapshot transaction. Do not publish private
//! project content in the channel event log, watchers or provider sync.
use board_access::allowed;
use board_core::{Error, Project, ProjectRole, Request, Result, State, now};
use serde_json::{Value, json};
use uuid::Uuid;

mod resources;

fn invalid(message: impl Into<String>) -> Error {
    Error::new(400, "invalid_project", message)
}

fn missing() -> Error {
    Error::new(404, "project_not_found", "project not found")
}

fn forbidden() -> Error {
    Error::new(403, "forbidden", "insufficient project permissions")
}

fn fields(body: &Value, keys: &[&str]) -> Result<()> {
    for (key, value) in body
        .as_object()
        .ok_or_else(|| invalid("expected an object"))?
    {
        if !keys.contains(&key.as_str()) || value.is_null() {
            return Err(invalid(format!("invalid field: {key}")));
        }
    }
    Ok(())
}

fn string<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    body[key]
        .as_str()
        .ok_or_else(|| invalid(format!("{key} must be a string")))
}

fn name(input: &str) -> Result<String> {
    let input = input.trim();
    if input.is_empty() || input.chars().count() > 160 || input.chars().any(char::is_control) {
        return Err(invalid("use a single-line name of 1 to 160 characters"));
    }
    Ok(input.to_owned())
}

fn edit(project: &mut Project, body: &Value) -> Result<()> {
    fields(body, &["name", "description", "instructions"])?;
    if body == &json!({}) {
        return Err(invalid("supply a name, description or instructions"));
    }
    if body.get("name").is_some() {
        project.name = name(string(body, "name")?)?;
    }
    for (key, limit, out) in [
        ("description", 4096, &mut project.description),
        ("instructions", 65536, &mut project.instructions),
    ] {
        if body.get(key).is_some() {
            let value = string(body, key)?;
            if value.len() > limit || value.contains('\0') {
                return Err(invalid(format!(
                    "{key} must fit in {limit} bytes without NUL"
                )));
            }
            value.clone_into(out);
        }
    }
    Ok(())
}

fn create(s: &mut State, r: &Request) -> Result<Value> {
    let id = format!("proj_{}", Uuid::new_v4().simple());
    let created_at = now();
    let mut project = Project {
        id: id.clone(),
        name: String::new(),
        description: String::new(),
        instructions: String::new(),
        owner: r.principal().into(),
        members: Default::default(),
        resources: vec![],
        archived: false,
        version: 1,
        updated_at: created_at.clone(),
        created_at,
    };
    string(&r.body, "name")?;
    edit(&mut project, &r.body)?;
    s.extra.projects.records.insert(id.clone(), project);
    show(s, r, &id)
}

fn pinned(s: &State, r: &Request, id: &str) -> bool {
    s.extra
        .projects
        .pins
        .get(r.principal())
        .is_some_and(|ids| ids.contains(id))
}

fn summary(p: &Project, role: ProjectRole, pinned: bool) -> Value {
    json!({
        "id":p.id, "name":p.name, "description":p.description, "owner":p.owner,
        "archived":p.archived, "createdAt":p.created_at, "updatedAt":p.updated_at,
        "version":p.version, "resourceCount":p.resources.len(), "role":role, "pinned":pinned,
    })
}

fn list(s: &State, r: &Request) -> Result<Value> {
    fields(&r.query, &["state", "q"])?;
    let state = match r.query.get("state") {
        None => Some(false),
        Some(v) if v == "active" => Some(false),
        Some(v) if v == "archived" => Some(true),
        Some(v) if v == "all" => None,
        _ => return Err(invalid("state must be active, archived or all")),
    };
    let query = match r.query.get("q") {
        None => String::new(),
        Some(Value::String(q)) if q.len() <= 1024 => q.trim().to_lowercase(),
        _ => return Err(invalid("q must be a string up to 1024 bytes")),
    };
    let mut matches = Vec::new();
    for p in s.extra.projects.records.values() {
        let Some(role) = p.role(r.principal()) else {
            continue;
        };
        if state.is_some_and(|archived| p.archived != archived) {
            continue;
        }
        if !query.is_empty()
            && ![&p.name, &p.description, &p.instructions]
                .iter()
                .any(|v| v.to_lowercase().contains(&query))
            && !p
                .resources
                .iter()
                .any(|item| resources::matches(s, r, item, &query))
        {
            continue;
        }
        matches.push((p, role, pinned(s, r, &p.id)));
    }
    matches.sort_by(|(a, _, ap), (b, _, bp)| {
        bp.cmp(ap)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    let projects: Vec<_> = matches
        .into_iter()
        .map(|(p, role, pin)| summary(p, role, pin))
        .collect();
    Ok(json!({"projects":projects}))
}

fn find<'a>(s: &'a State, r: &Request, id: &str) -> Result<(&'a Project, ProjectRole)> {
    let p = s.extra.projects.records.get(id).ok_or_else(missing)?;
    Ok((p, p.role(r.principal()).ok_or_else(missing)?))
}

fn show(s: &State, r: &Request, id: &str) -> Result<Value> {
    let (p, role) = find(s, r, id)?;
    let mut view = summary(p, role, pinned(s, r, id));
    view["instructions"] = json!(p.instructions);
    view["members"] = json!(p.members);
    view["resources"] = Value::Array(
        p.resources
            .iter()
            .map(|item| resources::view(s, r, item))
            .collect(),
    );
    Ok(json!({"project":view}))
}

fn member(p: &mut Project, body: &Value) -> Result<Option<String>> {
    fields(body, &["principal", "role"])?;
    let who = string(body, "principal")?;
    if who == p.owner
        || who.is_empty()
        || who.len() > 512
        || who.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(invalid("supply a principal other than the owner"));
    }
    let role = match string(body, "role")? {
        "viewer" => ProjectRole::Viewer,
        "editor" => ProjectRole::Editor,
        "remove" => {
            p.members.remove(who);
            return Ok(Some(who.into()));
        }
        _ => return Err(invalid("role must be viewer, editor or remove")),
    };
    p.members.insert(who.into(), role);
    Ok(None)
}

fn unpin(s: &mut State, principal: &str, id: &str) {
    let pins = &mut s.extra.projects.pins;
    if let Some(ids) = pins.get_mut(principal) {
        ids.remove(id);
        if ids.is_empty() {
            pins.remove(principal);
        }
    }
}

fn check_version(current: &Project, version: Option<&Value>) -> Result<()> {
    if let Some(version) = version {
        let expected = version
            .as_u64()
            .ok_or_else(|| invalid("expected an integer version"))?;
        if expected != current.version {
            return Err(Error::new(
                409,
                "project_conflict",
                "project changed, reload before editing",
            )
            .with(json!({"projectId":current.id,"version":current.version})));
        }
    }
    Ok(())
}

// Both records are validated before either changes. The surrounding store
// transaction persists the two new revisions as a single snapshot.
fn move_resource(s: &mut State, r: &Request, id: &str, rid: &str, body: &Value) -> Result<Value> {
    fields(body, &["destination", "destinationVersion"])?;
    let destination = string(body, "destination")?;
    if destination == id {
        return Err(invalid("choose another project"));
    }
    let (target, role) = find(s, r, destination)?;
    if role == ProjectRole::Viewer {
        return Err(forbidden());
    }
    if target.archived {
        return Err(Error::new(
            409,
            "project_archived",
            "restore the destination before moving resources",
        ));
    }
    check_version(target, body.get("destinationVersion"))?;
    let mut source = s.extra.projects.records[id].clone();
    let mut target = target.clone();
    resources::transfer(s, r, &mut source, &mut target, rid)?;
    let time = now();
    for mut project in [source, target] {
        project.version += 1;
        project.updated_at.clone_from(&time);
        s.extra.projects.records.insert(project.id.clone(), project);
    }
    let mut out = show(s, r, id)?;
    out["destination"] = json!(destination);
    out["resourceId"] = json!(rid);
    Ok(out)
}

fn write(s: &mut State, r: &Request, id: &str, action: &[&str]) -> Result<Value> {
    let (current, role) = find(s, r, id)?;
    let personal = matches!(action, ["pin" | "unpin"]);
    let manage = matches!(action, ["archive" | "restore" | "members"]);
    if !personal && (role == ProjectRole::Viewer || manage && role != ProjectRole::Owner) {
        return Err(forbidden());
    }
    if current.archived && !manage && !personal {
        return Err(Error::new(
            409,
            "project_archived",
            "restore the project before editing",
        ));
    }
    let mut body = r.body.clone();
    let obj = body
        .as_object_mut()
        .ok_or_else(|| invalid("expected an object"))?;
    check_version(current, obj.get("ifVersion"))?;
    obj.remove("ifVersion");
    if let ["resources", rid, "move"] = action {
        return move_resource(s, r, id, rid, &body);
    }
    if personal {
        fields(&body, &[])?;
        if action == ["pin"] {
            s.extra
                .projects
                .pins
                .entry(r.principal().into())
                .or_default()
                .insert(id.into());
        } else {
            unpin(s, r.principal(), id);
        }
        return show(s, r, id);
    }

    // Build a candidate before changing either the shared record or the pins.
    let mut p = current.clone();
    let mut removed = None;
    let mut added = None;
    match action {
        [] => edit(&mut p, &body)?,
        ["archive" | "restore"] => {
            fields(&body, &[])?;
            p.archived = action == ["archive"];
        }
        ["members"] => removed = member(&mut p, &body)?,
        ["resources", rest @ ..] => added = resources::write(s, r, &mut p, rest, body)?,
        _ => return Err(missing()),
    }
    if &p != current {
        p.version += 1;
        p.updated_at = now();
        s.extra.projects.records.insert(id.into(), p);
        if let Some(removed) = removed {
            unpin(s, &removed, id);
        }
    }
    let mut response = show(s, r, id)?;
    if let Some(id) = added {
        response["resourceId"] = json!(id);
    }
    Ok(response)
}

/// Projects sit outside the channel tree. A channel-scoped credential must
/// not gain access to all of its principal's private projects.
pub fn handle(s: &mut State, r: &Request) -> Result<Value> {
    if r.principal().is_empty()
        || !allowed(s, r, "*", "read")
        || r.method == "POST" && !allowed(s, r, "*", "post")
    {
        return Err(forbidden());
    }
    let path: Vec<_> = r.path.trim_matches('/').split('/').collect();
    match (r.method.as_str(), path.as_slice()) {
        ("GET", ["projects"]) => list(s, r),
        ("POST", ["projects"]) => create(s, r),
        ("GET", ["projects", id]) => show(s, r, id),
        ("POST", ["projects", id, action @ ..]) => write(s, r, id, action),
        _ => Err(missing()),
    }
}
