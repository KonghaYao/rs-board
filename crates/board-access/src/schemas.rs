use crate::markdown::{fence_marker, parser_source};
use crate::{allowed, check_definition, check_value, forbidden, invalid, items, missing};
use board_core::{Error, Request, Result, State, now};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use serde_json::{Value, json};
use std::{ops::Range, sync::LazyLock};

static BUILT_INS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let sha = json!({"type":"string","pattern":"^(?:[0-9a-f]{40}|[0-9a-f]{64})$","description":"Full lowercase commit SHA"});
    vec![
        json!({"id":"git-commit@1","name":"git-commit","version":1,"description":"A Git commit, by its full SHA and the first line of its message.","schema":{"type":"object","additionalProperties":false,"required":["sha","title"],"properties":{"sha":sha,"title":{"type":"string","minLength":1,"maxLength":1024}}},"builtIn":true,"by":null,"at":null}),
        json!({"id":"vercel-deployment@1","name":"vercel-deployment","version":1,"description":"A Vercel deployment, by its URL and optionally the commit it was built from.","schema":{"type":"object","additionalProperties":false,"required":["url"],"properties":{"url":{"type":"string","format":"uri","pattern":"^https://","maxLength":2048},"gitSha":sha}},"builtIn":true,"by":null,"at":null}),
    ]
});
fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.len() <= 80
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}
fn parse_id(id: &str) -> Option<(&str, u64)> {
    let (name, ver) = id.split_once('@')?;
    if !valid_name(name)
        || ver.starts_with('0')
        || ver.len() > 5
        || !ver.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((name, ver.parse().ok()?))
}
fn find<'a>(s: &'a State, id: &str) -> Option<&'a Value> {
    BUILT_INS
        .iter()
        .find(|v| v["id"] == id)
        .or_else(|| s.extra.access["schemas"].get(id))
}

pub(super) fn handle(s: &mut State, r: &Request) -> Result<Value> {
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/schemas") => {
            let mut registered: Vec<_> = s.extra.access["schemas"]
                .as_object()
                .into_iter()
                .flat_map(|o| o.values())
                .collect();
            registered.sort_by_key(|v| (v["name"].as_str(), v["version"].as_u64()));
            let all: Vec<_> = BUILT_INS.iter().chain(registered).collect();
            Ok(json!({"schemas":all}))
        }
        ("GET", path) if path.starts_with("/schemas/") => {
            let id = &path["/schemas/".len()..];
            if parse_id(id).is_none() {
                return Err(Error::new(
                    400,
                    "invalid_schema_id",
                    format!("{id} doesn't name a schema: one is name@version, like sandbox@1"),
                ));
            }
            let row = find(s, id).ok_or_else(|| {
                Error::new(404, "schema_not_found", format!("schema not found: {id}"))
            })?;
            Ok(json!({"schema":row}))
        }
        ("POST", "/schemas") => {
            if !allowed(s, r, "*", "manage") {
                return Err(forbidden(
                    "this token can't register schemas: it needs manage at *",
                ));
            }
            let body = &r.body;
            if body.as_object().is_none_or(|m| {
                m.keys()
                    .any(|k| !matches!(k.as_str(), "name" | "version" | "description" | "schema"))
            }) {
                return Err(invalid(
                    "a schema takes name, version, description and schema",
                ));
            }
            let name=body["name"].as_str().filter(|n|valid_name(n)).ok_or_else(||invalid("name: a schema name is up to 80 lowercase letters, numbers, and ._-, starting with a letter"))?;
            let version = body["version"]
                .as_u64()
                .filter(|v| (1..=99999).contains(v))
                .ok_or_else(|| {
                    invalid("version: a schema version is an integer from 1 to 99,999")
                })?;
            let description = &body["description"];
            if body.get("description").is_some()
                && description.as_str().is_none_or(|d| {
                    d.is_empty() || d.encode_utf16().count() > 2000 || d.contains('\0')
                })
            {
                return Err(invalid(
                    "description: a schema description is at most 2,000 characters",
                ));
            }
            if BUILT_INS.iter().any(|v| v["name"] == name) {
                return Err(Error::new(
                    409,
                    "reserved_schema",
                    format!("{name} is a built-in schema: register yours under another name"),
                ));
            }
            let id = format!("{name}@{version}");
            check_definition(&body["schema"]).map_err(|e| Error::new(400, "invalid_schema", e))?;
            if let Some(row) = find(s, &id) {
                let differs = if body["schema"] != row["schema"] {
                    "definition"
                } else if *description != row["description"] {
                    "description"
                } else {
                    return Ok(json!({"schema":row,"created":false}));
                };
                return Err(Error::new(
                    409,
                    "schema_immutable",
                    format!(
                        "{id} is registered with another {differs}, and a version never changes: register a new version"
                    ),
                ));
            }
            let rows = &mut s.extra.access["schemas"];
            if rows.as_object().is_some_and(|m| m.len() >= 500) {
                return Err(Error::new(
                    400,
                    "too_many_schemas",
                    "a board registers at most 500 schema versions",
                ));
            }
            rows[&id] = json!({"id":id,"name":name,"version":version,"description":description,"schema":body["schema"],"builtIn":false,"by":r.actor(),"at":now()});
            Ok(json!({"schema":rows[&id],"created":true}))
        }
        _ => Err(missing()),
    }
}

fn block_error(message: impl Into<String>) -> Error {
    Error::new(400, "invalid_block", message)
}
fn validate(s: &State, id: &str, value: &Value) -> Result<()> {
    if !value.is_object() {
        return Err(block_error(format!("the {id} block isn't a JSON object")));
    }
    let def = find(s, id).ok_or_else(|| {
        Error::new(
            400,
            "schema_not_found",
            format!("the {id} block names a schema this board doesn't have"),
        )
    })?;
    check_value(&def["schema"], value)
        .map_err(|e| block_error(format!("the {id} block doesn't match its schema: {e}")))
}
pub fn validate_data(s: &State, data: &Value) -> Result<()> {
    for block in items(data) {
        let id = format!(
            "{}@{}",
            block["schema"].as_str().unwrap_or_default(),
            block["version"]
        );
        if parse_id(&id).is_none() {
            return Err(block_error("expected schema, version and data"));
        }
        validate(s, &id, &block["data"])?;
    }
    Ok(())
}

fn fenced_record<'a>(text: &'a str, range: &Range<usize>) -> Option<(&'a str, &'a str, bool)> {
    let fenced = &text[range.clone()];
    let (opening, body) = fenced.split_once('\n').unwrap_or((fenced, ""));
    let marker = fence_marker(opening)?;
    let id = opening[marker.len()..]
        .trim()
        .strip_prefix("json#")?
        .split_whitespace()
        .next()
        .unwrap_or("");

    // 事件也会在 EOF 结束；只有原文末行符合围栏规则时，才算显式闭合。
    let (source, last) = body.rsplit_once('\n').unwrap_or(("", body));
    let rest = last.trim_start_matches(' ');
    let closed = opening.len() < fenced.len()
        && last.len() - rest.len() <= 3
        && fence_marker(rest).is_some_and(|closing| {
            closing.starts_with(marker) && rest[closing.len()..].trim().is_empty()
        });
    Some((id, if closed { source } else { body }, closed))
}

fn found_block(id: &str, source: &str, start: usize, end: usize, closed: bool) -> Value {
    let mut out = json!({"id":id,"source":source,"start":start,"end":end});
    let named = parse_id(id);
    if let Some((name, version)) = named {
        out["name"] = json!(name);
        out["version"] = json!(version);
    }
    if !closed {
        out["problem"] = json!(format!("the {id} block's fence never closes"));
    } else if named.is_none() {
        out["problem"] = json!(format!(
            "{} names no schema: one is name@version, like sandbox@1",
            if id.is_empty() { "json#" } else { id }
        ));
    } else {
        match serde_json::from_str::<Value>(source) {
            Ok(data) if data.is_object() => out["data"] = data,
            Ok(_) => out["problem"] = json!(format!("the {id} block isn't a JSON object")),
            Err(_) => out["problem"] = json!(format!("the {id} block isn't JSON")),
        }
    }
    out
}

/// Find the message's own fences. A list or quote can contain a displayed
/// example of a block. A container's fence closes with that container.
/// Wire offsets count UTF-16 code units, matching Board's text indexes.
pub fn find_blocks(text: &str) -> Vec<Value> {
    if !text.contains("json#") {
        return vec![];
    }
    let input = parser_source(text);
    let (mut depth, mut byte_end, mut wire_end) = (0, 0, 0);
    let mut out = vec![];
    for (event, range) in Parser::new(&input).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0
                    && matches!(&tag, Tag::CodeBlock(CodeBlockKind::Fenced(_)))
                    && let Some((id, source, closed)) = fenced_record(text, &range)
                {
                    // 事件从第一个围栏字符开始，而 Board 的 start 包含行首缩进。
                    let line_start = text[byte_end..range.start]
                        .rfind('\n')
                        .map_or(byte_end, |i| byte_end + i + 1);
                    let start = wire_end + text[byte_end..line_start].encode_utf16().count();
                    wire_end = start + text[line_start..range.end].encode_utf16().count();
                    byte_end = range.end;
                    out.push(found_block(id, source, start, wire_end, closed));
                }
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }
    out
}

/// Carry only well-formed data blocks in a read view.
pub fn blocks_in(text: &str) -> Vec<Value> {
    find_blocks(text)
        .into_iter()
        .filter_map(|found| {
            found
                .get("data")
                .map(|data| json!({"schema":found["name"],"version":found["version"],"data":data}))
        })
        .collect()
}

/// Validate all referenced versions before a write. An invalid block anywhere
/// in the message refuses the entire write.
pub fn blocks(s: &State, text: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    for mut found in find_blocks(text) {
        if let Some(problem) = found["problem"].as_str() {
            return Err(block_error(problem));
        }
        let id = found["id"].as_str().unwrap();
        validate(s, id, &found["data"])?;
        let data = found["data"].take();
        out.push(json!({"schema":found["name"],"version":found["version"],"data":data}));
    }
    Ok(out)
}

/// Write a fenced JSON object in the same form that the parser accepts.
pub fn block(id: &str, data: &Value) -> Result<String> {
    if parse_id(id).is_none() {
        return Err(block_error(format!(
            "{id} names no schema: one is name@version, like sandbox@1"
        )));
    }
    if !data.is_object() {
        return Err(block_error(format!("the {id} block isn't a JSON object")));
    }
    Ok(format!(
        "```json#{id}\n{}\n```",
        serde_json::to_string_pretty(data).unwrap()
    ))
}
