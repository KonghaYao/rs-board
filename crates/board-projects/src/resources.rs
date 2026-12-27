use super::{fields, invalid, name};
use board_access::allowed;
use board_core::{Error, Project, ProjectResource, Request, ResourceKind, Result, State, decode};
use board_messages::attachment_readable;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    kind: ResourceKind,
    #[serde(default)]
    name: String,
    value: String,
    #[serde(default)]
    globs: Vec<String>,
}

// Check both existence and current access, even for project owners. Do not
// persist the source's title or text. Unavailable entries remain detachable.
fn title<'a>(s: &'a State, r: &Request, item: &'a ProjectResource) -> Option<&'a str> {
    let source = match item.kind {
        ResourceKind::Thread => {
            let m = s.messages.get(&item.value)?;
            if !m.is_root() || m.deleted || !allowed(s, r, &m.channel, "read") {
                return None;
            }
            m.text
                .lines()
                .next()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or(&m.id)
        }
        ResourceKind::Attachment => {
            let file = s.attachments.get(&item.value)?;
            if !attachment_readable(s, r, &item.value) {
                return None;
            }
            &file.name
        }
        ResourceKind::Unavailable => return None,
        _ => &item.name,
    };
    Some(if item.name.is_empty() {
        source
    } else {
        &item.name
    })
}

pub(super) fn view(s: &State, r: &Request, item: &ProjectResource) -> Value {
    let Some(title) = title(s, r, item) else {
        return json!({"id":item.id,"kind":"unavailable","name":"","value":"","globs":[]});
    };
    let mut value = json!(item);
    if matches!(item.kind, ResourceKind::Thread | ResourceKind::Attachment) {
        value["customName"] = json!(item.name);
    }
    if item.kind == ResourceKind::Attachment {
        value["sourceName"] = json!(s.attachments[&item.value].name);
    }
    if item.name.is_empty() {
        value["name"] = json!(title.chars().take(160).collect::<String>());
    }
    value
}

pub(super) fn matches(s: &State, r: &Request, item: &ProjectResource, query: &str) -> bool {
    title(s, r, item).is_some_and(|title| {
        title
            .chars()
            .take(160)
            .collect::<String>()
            .to_lowercase()
            .contains(query)
            || item.value.to_lowercase().contains(query)
            || (item.kind == ResourceKind::Attachment
                && s.attachments[&item.value]
                    .name
                    .to_lowercase()
                    .contains(query))
            || item.globs.iter().any(|v| v.to_lowercase().contains(query))
    })
}

fn source_missing() -> Error {
    Error::new(
        404,
        "source_not_found",
        "readable thread root or attachment not found",
    )
}

fn parse(s: &State, r: &Request, id: String, body: Value) -> Result<ProjectResource> {
    let Input {
        kind,
        name: label,
        mut value,
        globs,
    } = decode(body)?;
    if value.trim().is_empty() || value.contains('\0') || value.len() > 256 * 1024 {
        return Err(invalid(
            "resource value must be nonempty and at most 256 KiB without NUL",
        ));
    }
    if !globs.is_empty() && kind != ResourceKind::Rule {
        return Err(invalid("only rules can have globs"));
    }
    if globs.len() > 32
        || globs
            .iter()
            .any(|p| p.trim().is_empty() || p.len() > 512 || p.chars().any(char::is_control))
    {
        return Err(invalid(
            "use up to 32 single-line globs of at most 512 bytes each",
        ));
    }
    let reference = matches!(kind, ResourceKind::Thread | ResourceKind::Attachment);
    let name = if reference && label.is_empty() {
        label
    } else {
        name(&label)?
    };
    match kind {
        ResourceKind::Link => {
            if value.len() > 8192
                || value
                    .chars()
                    .any(|ch| ch.is_control() || ch.is_whitespace())
                || !url::Url::parse(&value).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.has_host()
                        && url.username().is_empty()
                        && url.password().is_none()
                })
            {
                return Err(invalid(
                    "use an HTTP(S) URL without credentials, up to 8192 bytes",
                ));
            }
        }
        ResourceKind::Thread => {
            value = board_messages::lookup(s, &value)
                .ok_or_else(source_missing)?
                .id
                .clone();
        }
        ResourceKind::Unavailable => return Err(invalid("unavailable is a read-only placeholder")),
        _ => {}
    }
    let item = ProjectResource {
        id,
        custom_name: None,
        source_name: None,
        kind,
        name,
        value,
        globs,
    };
    title(s, r, &item).ok_or_else(source_missing)?;
    Ok(item)
}

pub(super) fn write(
    s: &State,
    r: &Request,
    p: &mut Project,
    path: &[&str],
    body: Value,
) -> Result<Option<String>> {
    let items = &mut p.resources;
    let position = |id: &str| {
        items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| Error::new(404, "resource_not_found", "project resource not found"))
    };
    let (index, id) = match path {
        [] => (None, format!("res_{}", Uuid::new_v4().simple())),
        [id] => (Some(position(id)?), id.to_string()),
        [id, "remove"] => {
            fields(&body, &[])?;
            let index = position(id)?;
            items.remove(index);
            return Ok(None);
        }
        _ => return Err(super::missing()),
    };
    let item = parse(s, r, id.clone(), body)?;
    check_capacity(items, &item, index.is_none())?;
    if let Some(i) = index {
        items[i] = item;
        Ok(None)
    } else {
        items.push(item);
        Ok(Some(id))
    }
}

fn check_capacity(items: &[ProjectResource], item: &ProjectResource, adding: bool) -> Result<()> {
    let id = &item.id;
    if matches!(item.kind, ResourceKind::Thread | ResourceKind::Attachment)
        && items
            .iter()
            .any(|v| &v.id != id && v.kind == item.kind && v.value == item.value)
    {
        return Err(Error::new(
            409,
            "duplicate_resource",
            "already linked in this project",
        ));
    }
    // Board stores the snapshot inline. Larger knowledge belongs in attachments.
    let size = |v: &ProjectResource| {
        v.name.len() + v.value.len() + v.globs.iter().map(String::len).sum::<usize>()
    };
    let existing = items
        .iter()
        .filter(|v| &v.id != id)
        .map(size)
        .sum::<usize>();
    if (adding && items.len() >= 512) || existing + size(item) > 2 * 1024 * 1024 {
        return Err(Error::new(
            413,
            "project_full",
            "a project holds 512 resources and 2 MiB of inline data",
        ));
    }
    Ok(())
}

pub(super) fn transfer(
    s: &State,
    r: &Request,
    from: &mut Project,
    to: &mut Project,
    id: &str,
) -> Result<()> {
    let i = from
        .resources
        .iter()
        .position(|v| v.id == id)
        .ok_or_else(|| Error::new(404, "resource_not_found", "project resource not found"))?;
    let item = &from.resources[i];
    // A project editor might not be allowed to see a linked source.
    title(s, r, item).ok_or_else(source_missing)?;
    check_capacity(&to.resources, item, true)?;
    to.resources.push(from.resources.remove(i));
    Ok(())
}
