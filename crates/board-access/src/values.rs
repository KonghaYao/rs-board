//! Structural JSON Schema dialect used by Board message blocks.
use chrono::NaiveDate;
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;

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

fn matches_type(name: &Value, v: &Value) -> bool {
    match name.as_str() {
        Some("integer") => integer(v),
        Some("number") => v.is_number(),
        Some("object") => v.is_object(),
        Some("array") => v.is_array(),
        Some("string") => v.is_string(),
        Some("boolean") => v.is_boolean(),
        Some("null") => v.is_null(),
        _ => false,
    }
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

fn same(a: &Value, b: &Value) -> bool {
    if a.is_number() && b.is_number() {
        return a.as_f64() == b.as_f64();
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(u, v)| same(u, v))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|b| same(v, b)))
        }
        _ => a == b,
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
/// Check a parsed block against a registered definition.
pub fn check_value(schema: &Value, v: &Value) -> Result<(), String> {
    check_at(schema, v, "")
}
fn check_at(s: &Value, v: &Value, path: &str) -> Result<(), String> {
    let it = if path.is_empty() { "it" } else { path };
    let field = |name: &str| {
        if path.is_empty() {
            name.to_string()
        } else {
            format!("{path}.{name}")
        }
    };
    if s == false {
        return Err(format!("{it} isn't allowed"));
    }
    if let Some(t) = s.get("type")
        && !matches_type(t, v)
        && !list(t).iter().any(|u| matches_type(u, v))
    {
        return Err(format!("{it} must be {}", type_name(t)));
    }
    if let Some(c) = s.get("const")
        && !same(c, v)
    {
        return Err(format!("{it} must be {}", shown(c)));
    }
    if let Some(group) = s["enum"].as_array()
        && !group.iter().any(|p| same(p, v))
    {
        return Err(format!("{it} must be {}", choices(group)));
    }
    if let Some(text) = v.as_str() {
        let len = text.chars().count() as f64;
        if s["minLength"].as_f64().is_some_and(|n| len < n) {
            return Err(format!(
                "{it} must be at least {} characters",
                s["minLength"]
            ));
        }
        if s["maxLength"].as_f64().is_some_and(|n| len > n) {
            return Err(format!(
                "{it} must be at most {} characters",
                s["maxLength"]
            ));
        }
        if let Some(f) = s["format"].as_str()
            && !valid_format(f, text)
        {
            return Err(format!(
                "{it} must be {} {f}",
                if f.starts_with(['a', 'e', 'i', 'u']) {
                    "an"
                } else {
                    "a"
                }
            ));
        }
        if let Some(p) = s["pattern"].as_str()
            && !Regex::new(p).is_ok_and(|re| re.is_match(text))
        {
            return Err(format!("{it} must match {p}"));
        }
    }
    if let Some(n) = v.as_f64() {
        for (key, description, bad) in [
            (
                "minimum",
                "at least",
                s["minimum"].as_f64().is_some_and(|x| n < x),
            ),
            (
                "maximum",
                "at most",
                s["maximum"].as_f64().is_some_and(|x| n > x),
            ),
            (
                "exclusiveMinimum",
                "above",
                s["exclusiveMinimum"].as_f64().is_some_and(|x| n <= x),
            ),
            (
                "exclusiveMaximum",
                "below",
                s["exclusiveMaximum"].as_f64().is_some_and(|x| n >= x),
            ),
            (
                "multipleOf",
                "a multiple of",
                s["multipleOf"]
                    .as_f64()
                    .is_some_and(|x| (n / x).fract() != 0.),
            ),
        ] {
            if bad {
                return Err(format!("{it} must be {description} {}", s[key]));
            }
        }
    }
    if let Some(items) = v.as_array() {
        let size = items.len() as f64;
        if s["minItems"].as_f64().is_some_and(|n| size < n) {
            return Err(format!("{it} must have at least {} items", s["minItems"]));
        }
        if s["maxItems"].as_f64().is_some_and(|n| size > n) {
            return Err(format!("{it} must have at most {} items", s["maxItems"]));
        }
        if let Some(spec) = s.get("items") {
            for (i, item) in items.iter().enumerate() {
                check_at(
                    if spec.is_array() { &spec[i] } else { spec },
                    item,
                    &format!("{path}[{i}]"),
                )?;
            }
        }
    }
    if let Some(obj) = v.as_object() {
        for k in list(&s["required"]).iter().filter_map(Value::as_str) {
            if !obj.contains_key(k) {
                return Err(format!("{} is missing", field(k)));
            }
        }
        for (k, u) in obj {
            if let Some(spec) = s["properties"].get(k) {
                check_at(spec, u, &field(k))?;
            } else if let Some(extra) = s.get("additionalProperties") {
                if extra == false {
                    return Err(format!("{} isn't one of its fields", field(k)));
                }
                check_at(extra, u, &field(k))?;
            }
        }
    }
    for part in list(&s["allOf"]) {
        check_at(part, v, path)?;
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(parts) = s[key].as_array() {
            let mut count = 0;
            let mut problems = vec![];
            for part in parts {
                match check_at(part, v, path) {
                    Ok(()) => count += 1,
                    Err(problem) if problems.len() < 4 && !problems.contains(&problem) => {
                        problems.push(problem)
                    }
                    Err(_) => {}
                }
            }
            if count == 0 {
                if parts.len() == 1 {
                    return Err(problems.pop().unwrap());
                }
                return Err(format!(
                    "{it} matches none of the {} it can be: {}",
                    parts.len(),
                    problems.join("; ")
                ));
            }
            if key == "oneOf" && count > 1 {
                return Err(format!(
                    "{it} matches {count} of the {} it can be, and must match one",
                    parts.len()
                ));
            }
        }
    }
    if s.get("not").is_some_and(|p| check_at(p, v, path).is_ok()) {
        return Err(format!("{it} matches what it must not"));
    }
    Ok(())
}
