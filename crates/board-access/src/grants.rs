//! Access follows the most specific pattern. Only the closest principals tied on
//! that pattern contribute permissions. A scope then intersects the result.
use crate::{forbidden, invalid, items, missing};
use board_core::{Error, Request, Result, State, now};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
mod facts;
pub use facts::{explain_grants, grant_access};
mod principals;
use principals::{caller, level, named, principals};

const PERMISSIONS: [&str; 6] = ["read", "post", "react", "label", "sync", "manage"];
const ALL: u8 = 63;
const MANAGE: u8 = 32;
const LEVELS: [&str; 3] = ["principal", "group", "everyone"];

fn bad(message: impl Into<String>) -> Error {
    Error::new(400, "invalid_grant", message)
}
fn bad_can(message: impl Into<String>) -> Error {
    Error::new(400, "invalid_can", message)
}

pub(super) static INITIAL: LazyLock<Vec<Value>> = LazyLock::new(|| {
    vec![
        json!({"id":"g1","principals":[{"kind":"all-users"}],"can":{"*":"all"},"by":null,"at":null,"capped":false}),
        json!({"id":"g2","principals":[{"kind":"all-projects","environments":["production","preview","development"]}],"can":{"*":["read","post","react","label","sync"]},"by":null,"at":null,"capped":false}),
        json!({"id":"g3","principals":[{"kind":"all-apps"}],"can":{"*":["read","post","react","label"]},"by":null,"at":null,"capped":false}),
    ]
});
fn grants(s: &State) -> &[Value] {
    s.extra["access"]["grants"]
        .as_array()
        .map_or(&INITIAL, Vec::as_slice)
}

pub(crate) fn channel(c: &str) -> bool {
    c.len() <= 2048
        && c.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        })
}

fn check_pattern(p: &str) -> Result<()> {
    if p == "*" || channel(p.strip_suffix('/').unwrap_or(p)) {
        return Ok(());
    }
    let before = p.split('*').next().unwrap_or("").trim_end_matches('/');
    let hint = if p.contains('*') && channel(before) {
        format!("write {before}/ for {before} and its subtree")
    } else {
        "write *, a channel, or a channel and its subtree (feedback/)".into()
    };
    Err(bad_can(format!("invalid channel pattern {p}: {hint}")))
}

pub(crate) fn covers(pattern: &str, path: &str) -> bool {
    pattern == "*"
        || pattern == path
        || pattern
            .strip_suffix('/')
            .is_some_and(|base| path == base || path.starts_with(pattern))
}

fn bit(action: &str) -> u8 {
    PERMISSIONS
        .iter()
        .position(|&s| s == action)
        .map_or(0, |n| 1 << n)
}
fn written(v: &Value) -> u8 {
    if v == "all" {
        return ALL;
    }
    items(v)
        .iter()
        .filter_map(Value::as_str)
        .fold(0, |mask, p| mask | bit(p))
}
fn expanded(v: &Value) -> u8 {
    let mut mask = written(v);
    if mask & MANAGE != 0 {
        return ALL;
    }
    if mask & (bit("react") | bit("label") | bit("sync")) != 0 {
        mask |= bit("read")
    }
    mask
}
fn permissions(mask: u8) -> Vec<&'static str> {
    PERMISSIONS
        .into_iter()
        .filter(|p| mask & bit(p) != 0)
        .collect()
}

pub fn parse_can(header: &str) -> Result<Value> {
    if header.chars().count() > 4000 {
        return Err(bad_can("x-board-can is longer than 4000 characters"));
    }
    let mut out = json!({});
    for entry in header.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let (pattern, list) = entry.split_once('=').ok_or_else(|| {
            bad_can(format!(
                "x-board-can entry {entry} needs =: write pattern=permissions, like dev/=read,post"
            ))
        })?;
        let (pattern, list) = (pattern.trim(), list.trim());
        if out.get(pattern).is_some() {
            return Err(bad_can(format!("x-board-can lists {pattern} twice")));
        }
        check_pattern(pattern)?;
        out[pattern] = match list {
            "" => json!([]),
            "all" => json!("all"),
            _ => {
                let mut names = vec![];
                for p in list.split(',').map(str::trim) {
                    if bit(p) == 0 {
                        return Err(bad_can(format!(
                            "x-board-can: unknown permission {p}: use {}, or all",
                            PERMISSIONS.join(", ")
                        )));
                    }
                    names.push(p);
                }
                json!(names)
            }
        };
    }
    if out == json!({}) {
        return Err(bad_can(
            "x-board-can is empty: write pattern=permissions, like dev/=read,post",
        ));
    }
    Ok(out)
}

fn written_can(can: &Value) -> Result<Value> {
    let entries = can
        .as_object()
        .ok_or_else(|| bad("a grant's can is a map from channel pattern to permissions"))?;
    if !(1..=64).contains(&entries.len()) {
        return Err(bad("a grant's can names 1 to 64 channel patterns"));
    }
    let mut value = json!({});
    for (p, grant) in entries {
        if p.is_empty() || p.encode_utf16().count() > 2049 {
            return Err(invalid("a channel pattern is at most 2049 characters"));
        }
        check_pattern(p).map_err(|e| bad(e.message))?;
        if grant == "all" {
            value[p] = json!("all");
            continue;
        }
        let names = grant.as_array().ok_or_else(|| {
            bad(format!(
                "{p} takes 'all' or a list of permissions: {}",
                PERMISSIONS.join(", ")
            ))
        })?;
        for name in names {
            if !name.as_str().is_some_and(|s| bit(s) != 0) {
                return Err(bad(format!(
                    "unknown permission {name} at {p}: use {}, or all",
                    PERMISSIONS.join(", ")
                )));
            }
        }
        value[p] = json!(permissions(written(grant)))
    }
    Ok(value)
}

#[derive(Default)]
struct Rule<'a> {
    level: usize,
    mask: u8,
    rows: Vec<&'a Value>,
}
type Rules<'a> = BTreeMap<&'a str, Rule<'a>>;

fn best(row: &Value, who: &Value) -> Option<usize> {
    items(&row["principals"])
        .iter()
        .filter_map(|p| level(p, who))
        .min()
}
fn rules<'a>(rows: &'a [Value], who: &Value, own: bool) -> Rules<'a> {
    compile(rows, who, own, |row| best(row, who)).unwrap_or_default()
}
fn compile<'a>(
    rows: &'a [Value],
    who: &Value,
    own: bool,
    rank_of: impl Fn(&Value) -> Option<usize>,
) -> Option<Rules<'a>> {
    let mut out = Rules::new();
    let mut admitted = who["kind"] == "user" && who["member"] != false;
    for row in rows {
        let Some(rank) = rank_of(row) else { continue };
        if rank < 2 {
            admitted = true
        } else if own {
            continue;
        }
        for (pattern, grant) in row["can"].as_object().into_iter().flatten() {
            let rule = out.entry(pattern.as_str()).or_insert_with(|| Rule {
                level: rank,
                ..Rule::default()
            });
            if rank < rule.level {
                *rule = Rule {
                    level: rank,
                    ..Rule::default()
                }
            }
            if rank == rule.level {
                rule.mask |= expanded(grant);
                rule.rows.push(row)
            }
        }
    }
    admitted.then_some(out)
}

fn specificity(p: &str) -> usize {
    if p == "*" {
        0
    } else if p.ends_with('/') {
        p.len()
    } else {
        usize::MAX
    }
}
fn at(rules: &Rules<'_>, path: &str) -> u8 {
    rules
        .iter()
        .filter(|(p, _)| covers(p, path))
        .max_by_key(|(p, _)| specificity(p))
        .map_or(0, |(_, rule)| rule.mask)
}
fn narrowed(r: &Request) -> Result<Option<Value>> {
    r.headers["x-board-can"].as_str().map(parse_can).transpose()
}
fn scope(can: Option<&Value>, path: &str) -> u8 {
    let Some(can) = can else { return ALL };
    can.as_object()
        .into_iter()
        .flatten()
        .filter(|(p, _)| covers(p, path))
        .max_by_key(|(p, _)| specificity(p))
        .map_or(0, |(_, v)| expanded(v))
}

pub fn allowed(s: &State, r: &Request, channel: &str, action: &str) -> bool {
    let Ok(can) = narrowed(r) else { return false };
    let mask = scope(can.as_ref(), channel);
    if mask & bit(action) == 0 {
        return false;
    }
    if r.principal().starts_with("board:") {
        return true;
    }
    at(&rules(grants(s), &caller(r), false), channel) & bit(action) != 0
}

pub fn summary(s: &State, r: &Request) -> Value {
    let Ok(can) = narrowed(r) else {
        return json!({});
    };
    let rules = rules(grants(s), &caller(r), false);
    canonical(
        &[rules],
        can.as_ref(),
        ALL,
        r.principal().starts_with("board:"),
    )
}
fn canonical(variants: &[Rules<'_>], can: Option<&Value>, cap: u8, full: bool) -> Value {
    let mut paths: BTreeSet<_> = variants
        .iter()
        .flat_map(|rules| rules.keys().copied())
        .collect();
    if full {
        paths.insert("*");
    }
    if let Some(object) = can.and_then(Value::as_object) {
        paths.extend(object.keys().map(String::as_str))
    }
    let effective = |p: &str| {
        scope(can, p)
            & cap
            & if full {
                ALL
            } else {
                variants.iter().fold(0, |bits, rules| bits | at(rules, p))
            }
    };
    let mut out = json!({});
    for &p in &paths {
        let parent = paths
            .iter()
            .copied()
            .filter(|&q| p != q && covers(q, p))
            .max_by_key(|q| specificity(q));
        if effective(p) != parent.map_or(0, effective) {
            out[p] = json!(permissions(effective(p)))
        }
    }
    out
}

fn explain(s: &State, r: &Request) -> Result<Value> {
    let path = r
        .q("channel")
        .filter(|s| channel(s))
        .ok_or_else(|| invalid("invalid channel path"))?;
    let list = lists(s, r)?;
    let other = named(r)?;
    if other.is_some() && !list {
        return Err(forbidden("need manage at * to explain another principal"));
    }
    let mut can = narrowed(r)?;
    if other.is_some() {
        can = None
    }
    let who = other.unwrap_or_else(|| caller(r));
    let rules = if who["kind"] == "app" {
        Rules::new()
    } else {
        rules(grants(s), &who, false)
    };
    let result = facts::decision(&rules, path, can.as_ref(), ALL, list);
    Ok(
        json!({"channel":path,"pattern":result["pattern"],"over":result["over"],"level":result["level"],"grants":result["grants"],"capped":null,"can":result["permissions"]}),
    )
}

fn lists(s: &State, r: &Request) -> Result<bool> {
    Ok(allowed(s, r, "*", "manage") || r.admin && scope(narrowed(r)?.as_ref(), "*") & MANAGE != 0)
}

fn keys(row: &Value) -> impl Iterator<Item = &str> {
    row["can"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(p, _)| p.as_str())
}

fn judge(
    before: &[Value],
    after: &[Value],
    r: &Request,
    patterns: &BTreeSet<String>,
    widens: bool,
    check_lockout: bool,
) -> Result<()> {
    let scope_map = narrowed(r)?;
    if r.admin && scope_map.is_none() {
        return Ok(());
    }
    let who = caller(r);
    let current = rules(before, &who, false);
    let own = rules(before, &who, true);
    let mask = |rights: &Rules<'_>, path: &str| {
        scope(scope_map.as_ref(), path) & if r.admin { ALL } else { at(rights, path) }
    };
    let mut spots: BTreeSet<_> = patterns.iter().map(String::as_str).collect();
    spots.extend(current.keys().chain(own.keys()).copied());
    if let Some(scope) = scope_map.as_ref().and_then(Value::as_object) {
        spots.extend(scope.keys().map(String::as_str))
    }
    let everyone: Vec<_> = after
        .iter()
        .filter(|row| {
            items(&row["principals"])
                .iter()
                .any(|p| p["kind"] == "everyone")
        })
        .collect();
    spots.extend(everyone.iter().flat_map(|row| keys(row)));
    let stored = r
        .path
        .strip_prefix("/grants/")
        .and_then(|s| s.split_once('/'));
    let hidden = stored.filter(|_| mask(&current, "*") & MANAGE == 0);
    let unreachable = |p: &str| {
        if let Some((id, action)) = hidden {
            forbidden(format!("this token can't {action} {id}"))
        } else {
            forbidden(format!(
                "this grant reaches {p}, where you can't manage grants"
            ))
        }
    };
    for p in patterns {
        if mask(&current, p) & MANAGE == 0 || mask(&own, p) & MANAGE == 0 {
            return Err(unreachable(p));
        }
        for spot in &spots {
            if covers(p, spot) && mask(&own, spot) & MANAGE == 0 {
                return Err(unreachable(spot));
            }
        }
    }
    if widens && !everyone.is_empty() {
        let mut all = Rules::new();
        for row in everyone {
            for pattern in keys(row) {
                all.entry(pattern).or_default().mask |= expanded(&row["can"][pattern])
            }
        }
        for spot in &spots {
            let gives = at(&all, spot) & !mask(&current, spot);
            if let Some(permission) = permissions(gives).first() {
                return Err(forbidden(format!(
                    "you can't let anyone in: everyone gets {permission} in {spot}, which you can't"
                )));
            }
        }
    }
    if check_lockout && !r.admin && r.body["lockMeOut"] != true {
        let new = rules(after, &who, false);
        let own = rules(after, &who, true);
        for p in patterns {
            if mask(&new, p) & MANAGE == 0 || mask(&own, p) & MANAGE == 0 {
                let action = match stored {
                    Some((id, "update")) => format!("updating {id}"),
                    Some((id, "revoke")) => format!("revoking {id}"),
                    _ => "this grant".into(),
                };
                let place = if hidden.is_some() {
                    "where it reaches".to_owned()
                } else {
                    format!("in {p}")
                };
                return Err(Error::new(409,"grant_lockout",format!("{action} would leave you unable to manage grants {place}"))
                    .with(json!({"hint":"Name yourself with manage there, in a grant made before it or in the same write. Or send lockMeOut to go ahead: only someone who still manages grants there could change it then."})));
            }
        }
    }
    Ok(())
}

pub(super) fn handle(s: &mut State, r: &Request) -> Result<Value> {
    let before = grants(s);
    if r.method == "GET" {
        return match r.path.as_str() {
            "/grants" if lists(s, r)? => Ok(json!({"grants":before})),
            "/grants" => Err(forbidden(
                "this token can't list grants: it needs manage at *",
            )),
            "/grants/explain" => explain(s, r),
            _ => Err(missing()),
        };
    }
    if r.method != "POST" {
        return Err(missing());
    }
    let b = &r.body;
    if b.get("lockMeOut").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid("lockMeOut is a boolean"));
    }
    let mut after = before.to_vec();
    let mut next = s.extra["access"]["nextGrant"].as_u64().unwrap_or(4);
    let mut touched = BTreeSet::<String>::new();
    let mut widens = true;
    let mut issuer_added = false;
    let stamp = now();
    let answer = match r.path.as_str() {
        "/grants" | "/grants/batch" => {
            let batch = r.path.ends_with("batch");
            if batch {
                crate::fields(b, &["grants", "lockMeOut"])?
            }
            let specs = if batch {
                b["grants"]
                    .as_array()
                    .map(Vec::as_slice)
                    .ok_or_else(|| invalid("expected grants"))?
            } else {
                std::slice::from_ref(b)
            };
            if !(1..=16).contains(&specs.len()) {
                return Err(invalid("a batch makes 1 to 16 grants"));
            }
            for spec in specs {
                crate::fields(
                    spec,
                    if batch {
                        &["principals", "can"]
                    } else {
                        &["principals", "can", "lockMeOut"]
                    },
                )?;
                let people = principals(&spec["principals"], &Value::Null, None, r.logins)?;
                let can = written_can(&spec["can"])?;
                issuer_added |= items(&people).iter().any(|p| p["kind"] == "oidc");
                let row = json!({"id":format!("g{next}"),"principals":people,"can":can,"by":r.actor(),"at":stamp,"capped":false});
                touched.extend(keys(&row).map(String::from));
                after.push(row);
                next += 1;
            }
            if batch {
                json!({"grants":&after[before.len()..]})
            } else {
                json!({"grant":after.last()})
            }
        }
        path => {
            let (id, action) = path
                .strip_prefix("/grants/")
                .and_then(|s| s.split_once('/'))
                .ok_or_else(missing)?;
            if !matches!(action, "revoke" | "update") {
                return Err(missing());
            }
            crate::fields(
                b,
                if action == "revoke" {
                    &["lockMeOut"]
                } else {
                    &["lockMeOut", "add", "remove", "can"]
                },
            )?;
            let Some(index) = before.iter().position(|g| g["id"] == id) else {
                if !lists(s, r)? {
                    return Err(forbidden(format!("this token can't {action} {id}")));
                }
                if action == "revoke" {
                    return Ok(json!({"revoked":false}));
                }
                return Err(Error::new(
                    404,
                    "grant_not_found",
                    format!("grant not found: {id}"),
                ));
            };
            let old = &before[index];
            touched.extend(keys(old).map(String::from));
            if action == "revoke" {
                after.remove(index);
                widens = false;
                json!({"revoked":true})
            } else {
                judge(before, before, r, &touched, false, false)?;
                if ["add", "remove", "can"].iter().all(|&k| b.get(k).is_none()) {
                    return Err(invalid("name principals to add or remove, or a can"));
                }
                let row = &mut after[index];
                row["principals"] = principals(&b["add"], &b["remove"], Some(old), r.logins)?;
                if let Some(can) = b.get("can") {
                    row["can"] = written_can(can)?
                }
                widens = b.get("add").is_some() || b.get("can").is_some();
                issuer_added = items(&b["add"]).iter().any(|p| p["kind"] == "oidc");
                row["at"] = json!(stamp);
                row["by"] = json!(r.actor());
                touched.extend(keys(row).map(String::from));
                json!({"grant":row})
            }
        }
    };
    if issuer_added {
        principals::issuer_names(&after)?
    }
    judge(before, &after, r, &touched, widens, true)?;
    if issuer_added {
        judge(
            before,
            &after,
            r,
            &BTreeSet::from(["*".to_owned()]),
            true,
            false,
        )?
    }
    s.extra["access"]["grants"] = Value::Array(after);
    s.extra["access"]["nextGrant"] = json!(next);
    Ok(answer)
}

fn folders(path: &str) -> Vec<String> {
    let mut result = vec![format!("{path}/")];
    result.extend(
        path.rmatch_indices('/')
            .map(|(index, _)| path[..=index].to_owned()),
    );
    result
}

/// Move the lines that decide this channel, preserving a folder's rules for
/// siblings. Call before mutating the channel map.
pub fn rename_by(s: &mut State, r: &Request, from: &str, to: &str) -> Result<()> {
    if from == to {
        return Ok(());
    }
    let rows = grants(s);
    let names = |p: &str| rows.iter().any(|g| g["can"].get(p).is_some());
    let same = |p: &str, q: &str| {
        rows.iter()
            .all(|g| g["can"].get(p).map(expanded) == g["can"].get(q).map(expanded))
    };
    let refused = |why: &str| {
        Error::new(
            409,
            "channel_granted",
            format!("can't rename {from} to {to}: {why}"),
        )
    };
    let left: Vec<_> = folders(from)
        .into_iter()
        .filter(|p| !covers(p, to) && names(p))
        .collect();
    let nearest = left.first().map(String::as_str);
    if left.len() > 1
        && !rows.iter().any(|g| {
            g["can"].get(&left[0]).is_some()
                && items(&g["principals"])
                    .iter()
                    .any(|p| p["kind"] == "everyone")
        })
    {
        return Err(refused("more than one folder grants access"));
    }
    if !names(from) && nearest.is_none() {
        return Ok(());
    }
    let there = names(to);
    if there && !same(from, to) {
        return Err(refused("another grant names the new channel"));
    }
    let slot = format!("{to}/");
    let old_slot = format!("{from}/");
    let deciding = folders(to).into_iter().find(|p| names(p));
    let carry = nearest.is_some_and(|p| !deciding.is_some_and(|q| same(p, &q)));
    if carry && names(&slot) {
        return Err(refused("another grant uses the new folder"));
    }
    if carry && s.channels.keys().any(|ch| ch.starts_with(&slot)) {
        return Err(Error::new(
            409,
            "channel_granted",
            format!("a channel is under {slot} already, which the grants of {from} would reach"),
        )
        .with(json!({"hint":format!("Rename {from} to a path with no channel under it.")})));
    }
    let remove = nearest == Some(old_slot.as_str())
        && !s.channels.keys().any(|ch| ch.starts_with(&old_slot));
    let mut next = rows.to_vec();
    let mut patterns = BTreeSet::new();
    let stamp = now();
    for row in &mut next {
        let can = row["can"].as_object_mut().unwrap();
        let mut changed = false;
        if can.contains_key(from) {
            if !there {
                can.insert(to.into(), can[from].clone());
                patterns.insert(to.to_owned());
            }
            changed = true;
            patterns.insert(from.to_owned());
        }
        if let Some(p) = nearest
            && carry
            && can.contains_key(p)
        {
            can.insert(slot.clone(), can[p].clone());
            patterns.insert(slot.clone());
            changed = true;
        }
        if can.len() > 64 {
            return Err(refused("the grant has no room for another pattern"));
        }
        can.remove(from);
        if remove && can.remove(&old_slot).is_some() {
            patterns.insert(old_slot.clone());
            changed = true
        }
        if changed {
            row["by"] = json!(r.actor());
            row["at"] = json!(stamp)
        }
    }
    judge(rows, &next, r, &patterns, false, false)?;
    s.extra["access"]["grants"] = Value::Array(next);
    Ok(())
}

pub fn rename(s: &mut State, from: &str, to: &str) -> Result<()> {
    rename_by(s, &Request::default(), from, to)
}
