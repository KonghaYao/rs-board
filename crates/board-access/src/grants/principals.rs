use super::{bad, invalid, items};
use board_core::{Error, Request, Result};
use serde_json::{Value, json};
use url::Url;

const ENVIRONMENTS: [&str; 3] = ["production", "preview", "development"];
fn env_order(env: &str) -> usize {
    ENVIRONMENTS.iter().position(|&s| s == env).unwrap_or(3)
}
fn environments(input: &Value, group: bool) -> Result<Value> {
    let mut values = Vec::new();
    for item in items(input) {
        let env = item
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("invalid project environment"))?;
        if group && !ENVIRONMENTS.contains(&env) {
            return Err(bad(
                "all-projects names production, preview, or development",
            ));
        }
        values.push(env)
    }
    values.sort_by(|a, b| env_order(a).cmp(&env_order(b)).then(a.cmp(b)));
    values.dedup();
    if values.is_empty() || !input.is_array() {
        return Err(bad(
            "a project names the environments its deployments get in from, like ['production']",
        ));
    }
    Ok(json!(values))
}

fn workflow(name: &str) -> String {
    if name.contains('/') {
        name.to_owned()
    } else {
        format!(".github/workflows/{name}")
    }
}
fn project_id(name: &str) -> bool {
    name.strip_prefix("prj_")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}
fn prefix(s: &str) -> Option<&str> {
    s.strip_suffix('*')
        .filter(|p| p.ends_with([':', '/']) && !p.contains('*') && p.len() > 1)
}

fn oidc(input: &Value, remove: bool) -> Result<Value> {
    let issuer = input["issuer"].as_str().unwrap_or("");
    let url = Url::parse(issuer).map_err(|_| bad("an oidc principal's issuer is an https URL"))?;
    if url.scheme() != "https"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(bad(
            "an oidc principal's issuer is an https URL with no query or credentials",
        ));
    }
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    if !host.contains('.')
        || host.starts_with('[')
        || host.parse::<std::net::Ipv4Addr>().is_ok()
        || [
            ".localhost",
            ".local",
            ".internal",
            ".home",
            ".lan",
            ".corp",
            ".intranet",
        ]
        .iter()
        .any(|s| host.ends_with(s))
    {
        return Err(bad("an oidc principal's issuer is on the internet"));
    }
    if issuer == "https://token.actions.githubusercontent.com" {
        return Err(bad(
            "name GitHub Actions runs as a github principal, not as an oidc issuer",
        ));
    }
    let mut p = json!({"kind":"oidc","issuer":issuer,"claims":{}});
    if let Some(aud) = input.get("audience") {
        p["audience"] = aud.clone()
    }
    if !remove && input["claims"].get("sub").is_none() {
        return Err(bad(format!(
            "name a sub for {issuer}, like project_path:acme/api:*: it signs tokens for everyone it serves, and only a sub says whose a token is"
        )));
    }
    if input["claims"].as_object().is_some_and(|m| m.len() > 32) {
        return Err(bad("an oidc principal names at most 32 claims"));
    }
    for (claim, values) in input["claims"].as_object().into_iter().flatten() {
        let mut sorted = vec![];
        for value in items(values) {
            let s = value
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| bad(format!("claim {claim} has no value to match")))?;
            if !remove && claim == "sub" && s.contains('*') && prefix(s).is_none() {
                if s == "*" {
                    return Err(bad(format!(
                        "sub * is everyone {issuer} serves: name a sub, or how one starts, like project_path:acme/api:*"
                    )));
                }
                return Err(bad(format!(
                    "a sub's * goes last, right after a : or a /, like project_path:acme/api:*, got {s}"
                )));
            }
            sorted.push(s)
        }
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() > 32 || sorted.iter().any(|s| s.encode_utf16().count() > 1000) {
            return Err(bad(format!(
                "claim {claim} lists at most 32 values of up to 1000 characters"
            )));
        }
        p["claims"][claim] = match sorted.len() {
            0 => return Err(bad(format!("claim {claim} has no value to match"))),
            1 => json!(sorted[0]),
            _ => json!(sorted),
        }
    }
    Ok(p)
}

fn valid_id(name: &str) -> bool {
    valid_name(name) && name.len() <= 200 && name.as_bytes()[0].is_ascii_alphanumeric()
}

fn valid_login(login: &str) -> bool {
    login.split_once('@').is_some_and(|(person, host)| {
        valid_id(person)
            && person.len() <= 64
            && valid_id(host)
            && host.len() <= 128
            && !host.contains('_')
    })
}

fn principal(input: &Value, remove: bool, logins: bool) -> Result<Value> {
    let kind = input["kind"].as_str().unwrap_or_default();
    crate::fields(
        input,
        match kind {
            "user" => &["kind", "email", "userId"],
            "project" => &["kind", "project", "environments"],
            "github" => &["kind", "repository", "event", "branch", "workflow"],
            "oidc" => &["kind", "issuer", "claims", "audience"],
            "app" => &["kind", "app"],
            "all-projects" => &["kind", "environments"],
            "everyone" | "all-users" | "all-apps" => &["kind"],
            _ => return Err(invalid("unknown principal kind")),
        },
    )?;
    let field = |key: &str| input[key].as_str().unwrap_or_default();
    Ok(match kind {
        "user" => {
            let id = field("userId");
            let email = input["email"].as_str();
            if email.is_some() && input.get("userId").is_some() {
                return Err(bad("a user is its email or its userId, not both"));
            }
            if let Some(address) = email
                && !logins
            {
                return Err(bad(format!(
                    "this board can't look up {address}: it verifies tokens itself, so name the user by ID, {{ kind: 'user', userId }}"
                )));
            }
            if let Some(login) = email.or_else(|| (logins && id.contains('@')).then_some(id)) {
                let login = login.to_ascii_lowercase();
                if !valid_login(&login) {
                    return Err(bad(format!(
                        "a user here is the login they're known by, like ada@example.com, got {login}"
                    )));
                }
                return Ok(json!({"kind":kind,"userId":login,"email":null}));
            }
            if !valid_id(id) {
                return Err(bad("a user is its userId, letters, numbers, and ._-"));
            }
            json!({"kind":kind,"userId":id,"email":null})
        }
        "project" | "all-projects" => {
            let mut p = json!({"kind":kind});
            if kind == "project" {
                let id = field("project");
                if !project_id(id) {
                    return Err(bad("name a project by ID, prj_…"));
                }
                p = json!({"kind":kind,"projectId":id,"name":null,"teamId":null})
            }
            if !remove {
                p["environments"] = environments(&input["environments"], kind == "all-projects")?
            }
            p
        }
        "app" => {
            let id = field("app");
            if !valid_id(id) {
                return Err(bad("an app is its client ID, letters, numbers, and ._-"));
            }
            json!({"kind":kind,"clientId":id,"name":null})
        }
        "github" => {
            let repo = field("repository");
            if !repo
                .split_once('/')
                .is_some_and(|(o, n)| valid_name(o) && valid_name(n))
            {
                return Err(bad("a github principal's repository is owner/name"));
            }
            let mut p = json!({"kind":kind,"repository":repo,"repositoryId":null});
            if let Some(name) = input["workflow"].as_str() {
                p["workflow"] = json!(workflow(name))
            }
            if let Some(name) = input["branch"].as_str() {
                p["branch"] = json!(name.strip_prefix("refs/heads/").unwrap_or(name))
            }
            if let Some(name) = input["event"].as_str() {
                p["event"] = json!(name)
            }
            p
        }
        "oidc" => oidc(input, remove)?,
        "all-users" | "all-apps" | "everyone" => json!({"kind":kind}),
        _ => return Err(bad("unknown principal kind")),
    })
}

fn matches(p: &Value, target: &Value) -> bool {
    p["kind"] == target["kind"]
        && match p["kind"].as_str().unwrap_or_default() {
            "project" => p["projectId"] == target["projectId"],
            "all-projects" => true,
            "github" => {
                p["repository"] == target["repository"]
                    && ["workflow", "branch", "event"]
                        .iter()
                        .all(|&k| p[k].is_null() || p[k] == target[k])
            }
            _ => p == target,
        }
}

pub(super) fn principals(
    adding: &Value,
    removing: &Value,
    old: Option<&Value>,
    logins: bool,
) -> Result<Value> {
    let updating = old.is_some();
    let mut out = old
        .map(|row| items(&row["principals"]).to_vec())
        .unwrap_or_default();
    for v in [adding, removing] {
        if !v.is_null() && (!v.is_array() || !(1..=32).contains(&items(v).len())) {
            return Err(invalid("a grant names 1 to 32 principals"));
        }
    }
    for input in items(removing) {
        let remove = principal(input, true, logins)?;
        let len = out.len();
        out.retain(|p| !matches(&remove, p));
        if out.len() == len {
            return Err(Error::new(
                400,
                "not_in_grant",
                "this grant doesn't name that principal",
            ));
        }
    }
    for input in items(adding) {
        let p = principal(input, false, logins)?;
        if out.contains(&p) {
            continue;
        }
        if updating
            && p["environments"].is_array()
            && let Some(existing) = out.iter_mut().find(|other| matches(&p, other))
        {
            let envs: Vec<_> = items(&existing["environments"])
                .iter()
                .chain(items(&p["environments"]))
                .collect();
            existing["environments"] = environments(&json!(envs), false)?;
        } else {
            out.push(p)
        }
    }
    if out.is_empty() && updating {
        return Err(Error::new(
            400,
            "grant_empty",
            "that leaves the grant naming no one: revoke it instead",
        ));
    }
    if !(1..=32).contains(&out.len()) {
        return Err(bad("a grant names 1 to 32 principals"));
    }
    Ok(Value::Array(out))
}

pub(super) fn caller(r: &Request) -> Value {
    let id = r.principal();
    if let Some(repo) = id.strip_prefix("github:repo:") {
        return json!({"kind":"github","repository":repo,"every":true});
    }
    if let Some((project, environment)) = id
        .split_once(":project:")
        .and_then(|(_, p)| p.split_once(':'))
    {
        return json!({"kind":"project","projectId":project,"environment":environment});
    }
    json!({"kind":"user","userId":id.rsplit(':').next()})
}

pub(super) fn named(r: &Request) -> Result<Option<Value>> {
    if ["user", "project", "github", "oidc", "app"]
        .iter()
        .filter(|&k| r.q(k).is_some())
        .count()
        > 1
    {
        return Err(invalid("name one principal"));
    }
    if r.q("project").is_none() && r.q("environment").is_some() {
        return Err(invalid("environment goes with project"));
    }
    if r.q("github").is_none()
        && ["branch", "workflow", "event"]
            .iter()
            .any(|k| r.q(k).is_some())
    {
        return Err(invalid("workflow, branch, and event go with github"));
    }
    if r.q("oidc").is_none() && ["claim", "audience"].iter().any(|k| r.q(k).is_some()) {
        return Err(invalid("claim and audience go with oidc"));
    }
    Ok(Some(if let Some(user) = r.q("user") {
        if user.contains('@') {
            if !r.logins {
                return Err(invalid(format!(
                    "this board can't look up {user}: it verifies tokens itself, so name the user by ID"
                )));
            }
            json!({"kind":"user","userId":user.to_ascii_lowercase()})
        } else {
            json!({"kind":"user","userId":user})
        }
    } else if let Some(project) = r.q("project") {
        if !project_id(project) {
            return Err(invalid("name the project by ID, prj_…"));
        }
        json!({"kind":"project","projectId":project,"environment":r.q("environment").unwrap_or("production")})
    } else if let Some(repo) = r.q("github") {
        json!({"kind":"github","repository":repo,"workflow":r.q("workflow").map(workflow),"branch":r.q("branch").unwrap_or("main"),"event":r.q("event")})
    } else if let Some(issuer) = r.q("oidc") {
        let mut claims = json!({});
        for pair in items(&r.query["claim"]) {
            let (key, value) = pair
                .as_str()
                .and_then(|p| p.split_once('='))
                .filter(|(key, _)| !key.is_empty())
                .ok_or_else(|| invalid("a claim is name=value"))?;
            claims[key] = json!(value);
        }
        json!({"kind":"oidc","issuer":issuer,"claims":claims,"audience":r.q("audience")})
    } else if r.q("app").is_some() {
        json!({"kind":"app"})
    } else {
        return Ok(None);
    }))
}

pub(super) fn level(p: &Value, who: &Value) -> Option<usize> {
    let kind = p["kind"].as_str()?;
    if kind == "everyone" {
        return Some(2);
    }
    if kind == "all-apps" && who["kind"] == "app" && who["teamApp"] == true {
        return Some(1);
    }
    if kind == "all-users" && who["kind"] == "user" && who["member"] != false {
        return Some(1);
    }
    if kind == "all-projects"
        && who["kind"] == "project"
        && who["teamProject"] == true
        && items(&p["environments"]).contains(&who["environment"])
    {
        return Some(1);
    }
    if who["kind"] != kind {
        return None;
    }
    match kind {
        "user" => p["userId"] == who["userId"],
        "app" => p["clientId"] == who["clientId"],
        "project" => {
            p["projectId"] == who["projectId"]
                && (p["teamId"].is_null()
                    || who["teamId"].is_null()
                    || p["teamId"] == who["teamId"])
                && items(&p["environments"]).contains(&who["environment"])
        }
        "github" => {
            let repo = if p["repositoryId"].is_null() {
                p["repository"] == who["repository"]
            } else {
                p["repositoryId"] == who["repositoryId"]
            };
            let workflow = p["workflow"].as_str().is_none_or(|name| {
                if let Some(reference) = who["ref"].as_str() {
                    who["workflowRef"]
                        == format!(
                            "{}/{name}@{reference}",
                            who["repository"].as_str().unwrap_or_default()
                        )
                } else {
                    p["workflow"] == who["workflow"]
                }
            });
            let branch = p["branch"].as_str().is_none_or(|branch| {
                if who["ref"].is_string() {
                    who["ref"] == format!("refs/heads/{branch}")
                } else {
                    p["branch"] == who["branch"]
                }
            });
            let event = p["event"].is_null() || p["event"] == who["event"];
            repo && (who["every"] == true || workflow && branch && event)
        }
        "oidc" => {
            p["issuer"] == who["issuer"]
                && (who["audience"].is_null() || p["audience"] == who["audience"])
                && who["audiences"]
                    .as_array()
                    .is_none_or(|set| set.contains(&p["audience"]))
                && p["claims"].as_object()?.iter().all(|(k, v)| {
                    if who["every"] == true && k != "sub" && p["claims"].get("sub").is_some() {
                        return true;
                    }
                    let Some(value) = who["claims"].get(k) else {
                        return false;
                    };
                    let raw;
                    let got = if let Some(s) = value.as_str() {
                        s
                    } else {
                        raw = value.to_string();
                        &raw
                    };
                    items(v).iter().filter_map(Value::as_str).any(|s| {
                        s == got
                            || k == "sub" && prefix(s).is_some_and(|start| got.starts_with(start))
                    })
                })
        }
        _ => false,
    }
    .then_some(0)
}

pub(super) fn issuer_names(rows: &[Value]) -> Result<()> {
    let mut issuers = std::collections::BTreeMap::new();
    for issuer in rows
        .iter()
        .flat_map(|g| items(&g["principals"]))
        .filter_map(|p| p["issuer"].as_str())
    {
        let Ok(url) = Url::parse(issuer) else {
            continue;
        };
        let name = url[url::Position::BeforeHost..url::Position::AfterPath]
            .trim_end_matches('/')
            .to_owned();
        if let Some(previous) = issuers.insert(name, issuer)
            && previous != issuer
        {
            return Err(bad(format!(
                "issuers {previous} and {issuer} name the same principals: use {previous}"
            )));
        }
    }
    Ok(())
}
