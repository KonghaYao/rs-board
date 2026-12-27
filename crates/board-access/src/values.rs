//! Structural JSON Schema dialect used by Board message blocks.
use chrono::NaiveDate;
use jsonschema::{Draft, Retrieve, Uri, ValidationError, error::ValidationErrorKind};
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, fmt::Write};

const TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];
const FORMATS: [&str; 9] = [
    "date-time",
    "date",
    "time",
    "email",
    "uri",
    "uuid",
    "hostname",
    "ipv4",
    "ipv6",
];

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn sub(v: &Value) -> bool {
    v.is_object() || v.is_boolean()
}
fn strings(v: &Value) -> bool {
    v.as_array().is_some_and(|items| {
        items.iter().all(Value::is_string)
            && items
                .iter()
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>()
                .len()
                == items.len()
    })
}
fn integer(v: &Value) -> bool {
    v.as_f64().is_some_and(|n| n.fract() == 0.)
}
fn keyword(k: &str, v: &Value) -> bool {
    match k {
        "$schema" | "title" | "description" => v.is_string(),
        "type" => {
            let valid = |v: &Value| v.as_str().is_some_and(|s| TYPES.contains(&s));
            valid(v) || (strings(v) && !list(v).is_empty() && list(v).iter().all(valid))
        }
        "properties" => v.as_object().is_some_and(|map| map.values().all(sub)),
        "required" => strings(v),
        "items" | "not" | "additionalProperties" => sub(v),
        "minLength" | "maxLength" | "minItems" | "maxItems" => {
            integer(v) && v.as_f64().unwrap() >= 0.
        }
        "minimum" | "maximum" | "exclusiveMaximum" | "exclusiveMinimum" => v.is_number(),
        "multipleOf" => v.as_f64().is_some_and(|n| n > 0.),
        "const" => true,
        "enum" => !list(v).is_empty(),
        "oneOf" | "allOf" | "anyOf" => !list(v).is_empty() && list(v).iter().all(sub),
        "format" => v.as_str().is_some_and(|s| FORMATS.contains(&s)),
        _ => false,
    }
}

#[derive(Copy, Clone, PartialEq)]
enum Node {
    Schema,
    Properties,
    Data,
}

/// Validate the definition at registration, including the original structural bounds.
pub fn check_definition(schema: &Value) -> Result<(), String> {
    if schema["type"] != "object" {
        return Err("a schema describes a JSON object: give it \"type\": \"object\"".into());
    }
    if schema.to_string().len() > 32768 {
        return Err("a schema is at most 32768 bytes of JSON".into());
    }
    let mut nodes = 0;
    let mut schemas = 0;
    let mut stack = vec![(schema, 0, Node::Schema, String::new())];
    while let Some((value, depth, node, path)) = stack.pop() {
        nodes += 1;
        if nodes > 512 || depth > 16 {
            return Err("a schema has at most 512 nodes and 16 levels".into());
        }
        if value.as_str().is_some_and(|s| s.contains('\0')) {
            return Err("a schema has a NUL character in its text".into());
        }
        if let Some(obj) = value.as_object() {
            if node == Node::Schema {
                schemas += 1;
            }
            if schemas > 64 {
                return Err("a schema has at most 64 subschemas".into());
            }
            for (name, child) in obj {
                if name.contains('\0') {
                    return Err("a schema has a NUL character in its text".into());
                }
                if node == Node::Schema && !keyword(name, child) {
                    let takes = match name.as_str() {
                        "$schema" | "title" | "description" => "a string",
                        "type" => {
                            "object, array, string, number, integer, boolean, or null, or a list of them"
                        }
                        "properties" => "an object of schemas, by property",
                        "required" => "a list of property names, each once",
                        "additionalProperties" => "a schema, or true or false",
                        "items" => "one schema for every item",
                        "minItems" | "maxItems" | "minLength" | "maxLength" => {
                            "a whole number, 0 or more"
                        }
                        "maximum" | "minimum" | "exclusiveMaximum" | "exclusiveMinimum" => {
                            "a number"
                        }
                        "multipleOf" => "a number above 0",
                        "enum" => "a list of at least one value",
                        "oneOf" | "anyOf" | "allOf" => "a list of at least one schema",
                        "not" => "a schema",
                        "format" => {
                            "one of date-time, date, time, email, uri, uuid, hostname, ipv4, ipv6"
                        }
                        _ => {
                            let location = if path.is_empty() {
                                String::new()
                            } else {
                                format!(" (at {path})")
                            };
                            return Err(format!(
                                "schemas don't take {name:?}{location}: no references, patterns, uniqueItems, or keywords of your own"
                            ));
                        }
                    };
                    let location = if path.is_empty() {
                        String::new()
                    } else {
                        format!(" at {path}")
                    };
                    return Err(format!("{name:?}{location} takes {takes}"));
                }
                let mode = match (node, name.as_str()) {
                    (Node::Data, _) | (Node::Schema, "enum" | "const") => Node::Data,
                    (Node::Schema, "properties") => Node::Properties,
                    _ => Node::Schema,
                };
                stack.push((child, depth + 1, mode, format!("{path}/{name}")));
            }
        } else if let Some(arr) = value.as_array() {
            for (i, v) in arr.iter().enumerate() {
                stack.push((v, depth + 1, node, format!("{path}/{i}")));
            }
        }
    }
    Ok(())
}

fn date(s: &str) -> bool {
    s.len() == 10 && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}
fn time(s: &str) -> bool {
    static TIME: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)^(?:(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]|23:59:60)(?:\.[0-9]+)?(?:z|[-+][0-9]{2}(?::?[0-9]{2})?)?$").unwrap()
    });
    TIME.is_match(s)
}
fn valid_format(format: &str, s: &str) -> bool {
    fn host(s: &str) -> bool {
        !s.is_empty()
            && s.len() <= 253
            && s.split('.').all(|p| {
                !p.is_empty()
                    && p.len() <= 63
                    && !p.starts_with('-')
                    && !p.ends_with('-')
                    && p.bytes().all(|c| c == b'-' || c.is_ascii_alphanumeric())
            })
    }
    match format {
        "date" => date(s),
        "time" => time(s),
        "date-time" => s
            .split_once(|c: char| c == 't' || c == 'T' || c.is_whitespace())
            .is_some_and(|(d, t)| date(d) && time(t)),
        "ipv4" => {
            s.split('.').count() == 4
                && s.split('.').all(|n| {
                    n.len() <= 3 && n.bytes().all(|c| c.is_ascii_digit()) && n.parse::<u8>().is_ok()
                })
        }
        "ipv6" => s.parse::<std::net::Ipv6Addr>().is_ok(),
        "uuid" => s
            .strip_prefix("urn:uuid:")
            .or_else(|| s.strip_prefix("URN:UUID:"))
            .unwrap_or(s)
            .split('-')
            .map(|a| {
                if a.bytes().all(|b| b.is_ascii_hexdigit()) {
                    a.len()
                } else {
                    0
                }
            })
            .eq([8, 4, 4, 4, 12]),
        "hostname" => host(s.strip_suffix('.').unwrap_or(s)),
        "email" => s.split_once('@').is_some_and(|(user, domain)| {
            domain.contains('.')
                && host(domain)
                && user.split('.').all(|p| {
                    !p.is_empty()
                        && p.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~-".contains(&b)
                        })
                })
        }),
        "uri" => s.split_once(':').is_some_and(|(scheme, rest)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(&c))
                && rest
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-~!$&'()*+,;=:@/[]%?#".contains(&c))
                && rest
                    .split('%')
                    .skip(1)
                    .all(|p| p.len() >= 2 && p.bytes().take(2).all(|b| b.is_ascii_hexdigit()))
        }),
        _ => true,
    }
}

fn shown(v: &Value) -> String {
    let raw = v.to_string();
    if raw.encode_utf16().count() > 40 {
        format!("{}…", raw.chars().take(39).collect::<String>())
    } else {
        raw
    }
}
fn choices(values: &[Value]) -> String {
    let mut shown: Vec<_> = values.iter().take(6).map(shown).collect();
    if values.len() > 6 {
        return format!("one of {}, …", shown.join(", "));
    }
    if values.len() <= 2 {
        return shown.join(" or ");
    }
    let last = shown.pop().unwrap();
    format!("{}, or {last}", shown.join(", "))
}
fn type_name(v: &Value) -> String {
    crate::items(v)
        .iter()
        .filter_map(Value::as_str)
        .map(|name| {
            if name == "null" {
                "null".into()
            } else if name.starts_with(['a', 'e', 'i', 'o']) {
                format!("an {name}")
            } else {
                format!("a {name}")
            }
        })
        .collect::<Vec<_>>()
        .join(" or ")
}
struct NoExternalSchemas;
impl Retrieve for NoExternalSchemas {
    fn retrieve(&self, _: &Uri<String>) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err("external schema retrieval is disabled".into())
    }
}

// 在 Board 方言中，$schema 只是注记。只从子 schema 移除它，不改动 const/enum 的字面值。
fn remove_draft_annotations(schema: &mut Value) {
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    obj.remove("$schema");
    if let Some(properties) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        properties.values_mut().for_each(remove_draft_annotations);
    }
    for key in ["items", "not", "additionalProperties"] {
        if let Some(child) = obj.get_mut(key) {
            remove_draft_annotations(child);
        }
    }
    for key in ["allOf", "anyOf", "oneOf"] {
        if let Some(parts) = obj.get_mut(key).and_then(Value::as_array_mut) {
            parts.iter_mut().for_each(remove_draft_annotations);
        }
    }
}

/// Check a parsed block against a registered definition.
pub fn check_value(schema: &Value, v: &Value) -> Result<(), String> {
    let mut options = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .with_retriever(NoExternalSchemas)
        .should_validate_formats(true);
    for format in FORMATS {
        options = options.with_format(format, move |s| valid_format(format, s));
    }
    let mut definition = schema.clone();
    remove_draft_annotations(&mut definition);
    let validator = options.build(&definition).map_err(|e| {
        let keyword = e.kind().keyword();
        format!("invalid schema at {} ({keyword})", e.instance_path())
    })?;
    if let Some(error) = first_error(schema, v, validator.iter_errors(v)) {
        return Err(error_message(schema, v, &error));
    }
    Ok(())
}

fn pointer_parts(pointer: &str) -> impl Iterator<Item = String> + '_ {
    pointer
        .strip_prefix('/')
        .into_iter()
        .flat_map(|path| path.split('/'))
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
}

fn field_path(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

fn position(obj: &Value, name: &str) -> usize {
    obj.as_object()
        .and_then(|map| map.keys().position(|key| key == name))
        .unwrap_or(usize::MAX)
}

fn extra_field<'a>(obj: &Value, unexpected: &'a [String]) -> &'a str {
    unexpected
        .iter()
        .min_by_key(|name| position(obj, name))
        .map_or("", String::as_str)
}

// 按 Board 原来的访问顺序选错：本层关键字、值中的字段/数组下标、allOf 各分支，再到其他组合。
// schema_path 区分同一值上的组合分支；instance_path 区分共用 schema 的 items 和附加字段。
fn error_order(schema: &Value, v: &Value, error: &ValidationError<'_>) -> Vec<(usize, usize)> {
    const KEYWORDS: [&str; 21] = [
        "type",
        "const",
        "enum",
        "minLength",
        "maxLength",
        "format",
        "pattern",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
        "minItems",
        "maxItems",
        "items",
        "required",
        "properties",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
    ];
    let mut spec = schema;
    let mut value = v;
    let mut instance = pointer_parts(error.instance_path().as_str());
    let mut path = pointer_parts(error.schema_path().as_str()).peekable();
    let mut order = Vec::new();
    while let Some(keyword) = path.next() {
        let stage = if keyword == "additionalProperties" {
            "properties"
        } else {
            &keyword
        };
        let rank = KEYWORDS
            .iter()
            .position(|key| *key == stage)
            .unwrap_or(KEYWORDS.len());
        spec = &spec[&keyword];
        let index = match keyword.as_str() {
            "items" => {
                let i = instance
                    .next()
                    .and_then(|part| part.parse::<usize>().ok())
                    .unwrap_or(0);
                value = &value[i];
                i
            }
            "properties" | "additionalProperties" => {
                if let ValidationErrorKind::AdditionalProperties { unexpected } = error.kind()
                    && path.peek().is_none()
                {
                    position(value, extra_field(value, unexpected))
                } else {
                    if keyword == "properties" {
                        path.next();
                    }
                    let name = instance.next().unwrap_or_default();
                    let i = position(value, &name);
                    value = &value[&name];
                    if keyword == "properties" {
                        spec = &spec[&name];
                    }
                    i
                }
            }
            "required" => match error.kind() {
                ValidationErrorKind::Required { property } => list(spec)
                    .iter()
                    .position(|name| name == property)
                    .unwrap_or(0),
                _ => 0,
            },
            "allOf" | "anyOf" | "oneOf" if path.peek().is_some() => {
                let i = path
                    .next()
                    .and_then(|part| part.parse::<usize>().ok())
                    .unwrap_or(0);
                spec = &spec[i];
                i
            }
            _ => 0,
        };
        order.push((rank, index));
    }
    order
}

fn first_error<'a, E: std::borrow::Borrow<ValidationError<'a>>>(
    schema: &Value,
    v: &Value,
    errors: impl IntoIterator<Item = E>,
) -> Option<E> {
    errors
        .into_iter()
        .map(|err| (error_order(schema, v, err.borrow()), err))
        .min_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, err)| err)
}

fn instance_location<'a>(v: &'a Value, pointer: &str) -> (&'a Value, String) {
    let mut value = v;
    let mut path = String::new();
    for part in pointer_parts(pointer) {
        if value.is_array() {
            write!(path, "[{part}]").unwrap();
            value = &value[part.parse::<usize>().unwrap()];
        } else {
            path = field_path(&path, &part);
            value = &value[&part];
        }
    }
    (value, path)
}

fn union_message(
    schema: &Value,
    v: &Value,
    it: &str,
    context: &[Vec<ValidationError<'_>>],
) -> String {
    let mut problems = Vec::new();
    for branch in context {
        if let Some(error) = first_error(schema, v, branch) {
            let message = error_message(schema, v, error);
            if !problems.contains(&message) {
                problems.push(message);
            }
        }
        if problems.len() == 4 {
            break;
        }
    }
    if context.len() == 1 && !problems.is_empty() {
        return problems.pop().unwrap();
    }
    format!(
        "{it} matches none of the {} it can be: {}",
        context.len(),
        problems.join("; ")
    )
}

fn error_message(schema: &Value, v: &Value, error: &ValidationError<'_>) -> String {
    use ValidationErrorKind::*;
    let (value, path) = instance_location(v, error.instance_path().as_str());
    let it = if path.is_empty() { "it" } else { &path };
    // 从原 schema 读取关键字，保留 type 数组顺序和数字的原有 JSON 显示形式（如 3.0）。
    let rule = schema
        .pointer(error.schema_path().as_str())
        .unwrap_or(&Value::Null);
    match error.kind() {
        FalseSchema => format!("{it} isn't allowed"),
        Type { .. } => format!("{it} must be {}", type_name(rule)),
        Constant { expected_value } => format!("{it} must be {}", shown(expected_value)),
        Enum { options } => format!("{it} must be {}", choices(list(options))),
        MinLength { .. } => format!("{it} must be at least {rule} characters"),
        MaxLength { .. } => format!("{it} must be at most {rule} characters"),
        Format { format } => {
            let article = if format.starts_with(['a', 'e', 'i', 'u']) {
                "an"
            } else {
                "a"
            };
            format!("{it} must be {article} {format}")
        }
        Pattern { pattern } => format!("{it} must match {pattern}"),
        Minimum { .. } => format!("{it} must be at least {rule}"),
        Maximum { .. } => format!("{it} must be at most {rule}"),
        ExclusiveMinimum { .. } => format!("{it} must be above {rule}"),
        ExclusiveMaximum { .. } => format!("{it} must be below {rule}"),
        MultipleOf { .. } => format!("{it} must be a multiple of {rule}"),
        MinItems { .. } => format!("{it} must have at least {rule} items"),
        MaxItems { .. } => format!("{it} must have at most {rule} items"),
        Required { property } => format!(
            "{} is missing",
            field_path(&path, property.as_str().unwrap_or_default())
        ),
        AdditionalProperties { unexpected } => format!(
            "{} isn't one of its fields",
            field_path(&path, extra_field(value, unexpected))
        ),
        AnyOf { context } | OneOfNotValid { context } => union_message(schema, v, it, context),
        OneOfMultipleValid { context } => {
            let count = context.iter().filter(|branch| branch.is_empty()).count();
            format!(
                "{it} matches {count} of the {} it can be, and must match one",
                context.len()
            )
        }
        Not { .. } => format!("{it} matches what it must not"),
        other => format!("{it} doesn't match its {} rule", other.keyword()),
    }
}
