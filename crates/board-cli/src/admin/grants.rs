use super::*;

const PERMISSIONS: [&str; 6] = ["read", "post", "react", "label", "sync", "manage"];

pub fn joined(a: &Value, sep: &str) -> String {
    a.as_array()
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(sep)
        })
        .unwrap_or_default()
}

fn describe(p: &Value) -> String {
    let kind = str_at(p, "kind");
    let mut text = format!("--{kind}");
    let value = match kind {
        "user" => ["email", "userId"],
        "app" => ["name", "clientId"],
        "project" => ["name", "projectId"],
        "github" => ["repository", "repository"],
        "oidc" => ["issuer", "issuer"],
        _ => ["", ""],
    };
    if let Some(v) = value.iter().find_map(|&k| p[k].as_str()) {
        text.push_str(&format!(" {v}"))
    }
    if p["environments"].is_array() {
        text.push_str(&format!(
            " --environment {}",
            joined(&p["environments"], ",")
        ))
    }
    for (key, flag) in [
        ("workflow", "workflow"),
        ("branch", "git-branch"),
        ("event", "event"),
        ("audience", "audience"),
    ] {
        if let Some(v) = p[key].as_str() {
            let value = if key == "workflow" {
                v.trim_start_matches(".github/workflows/")
            } else {
                v
            };
            text.push_str(&format!(" --{flag} {value}"))
        }
    }
    if let Some(claims) = p["claims"].as_object() {
        for (key, values) in claims {
            for value in values
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(values))
            {
                text.push_str(&format!(
                    " --claim {key}={}",
                    value.as_str().unwrap_or_default()
                ))
            }
        }
    }
    text
}
fn words(v: &Value) -> String {
    if v == "all" {
        "all".into()
    } else if v.as_array().is_some_and(Vec::is_empty) {
        "none".into()
    } else {
        joined(v, ",")
    }
}
pub fn cells(g: &Value) -> Vec<String> {
    let subjects = items(g, "principals")
        .iter()
        .map(describe)
        .collect::<Vec<_>>()
        .join(" ");
    let mut permissions = String::new();
    if let Some(can) = g["can"].as_object() {
        if can.len() == 1 && can.contains_key("*") {
            let v = &can["*"];
            permissions = if v == "all"
                || v.as_array()
                    .is_some_and(|a| a.iter().any(|p| p == "manage"))
            {
                if g["capped"] == true {
                    "everything your role allows".into()
                } else {
                    "everything".into()
                }
            } else if words(v) == "none" {
                "nothing".into()
            } else {
                joined(v, " ")
            }
        } else {
            permissions = can
                .iter()
                .map(|(pattern, v)| format!("{pattern}={}", words(v)))
                .collect::<Vec<_>>()
                .join(" ")
        }
    }
    vec![str_at(g, "id").into(), subjects, permissions]
}
fn environments(p: &mut Value) {
    if matches!(str_at(p, "kind"), "project" | "all-projects") && p["environments"].is_null() {
        p["environments"] = json!(["production"])
    }
}
fn principals(a: &Args) -> Result<Vec<(&str, Value)>> {
    let mut subjects = Vec::<(&str, Value)>::new();
    for (flag, value) in &a.flags {
        let (kind, group) = if let Some(k) = flag.strip_prefix("remove-") {
            (k, "remove")
        } else if let Some(k) = flag.strip_prefix("add-") {
            (k, "add")
        } else {
            (flag.as_str(), "principals")
        };
        if matches!(
            kind,
            "user"
                | "github"
                | "oidc"
                | "app"
                | "project"
                | "everyone"
                | "all-apps"
                | "all-users"
                | "all-projects"
        ) {
            if a.sub == "update" && group == "principals" {
                bail!(
                    "grants update adds and removes principals: --add-{kind} or --remove-{kind}, not --{kind}."
                )
            }
            if a.sub != "update" && group != "principals" {
                bail!(
                    "--{flag} is for grants update: grants {} names principals as --{kind}.",
                    a.sub
                )
            }
            if a.sub == "explain"
                && matches!(kind, "all-apps" | "all-users" | "all-projects" | "everyone")
            {
                bail!(
                    "explain asks about someone: --user, --project, --github, --oidc, or --app, not --{kind}."
                )
            }
        }
        let p = match kind {
            "user" if value.contains('@') => json!({"kind":kind,"email":value}),
            "user" => json!({"kind":kind,"userId":value}),
            "github" => {
                ensure!(
                    value.parse::<u64>().is_ok()
                        || value.split_once('/').is_some_and(|(x, y)| !x.is_empty()
                            && !y.is_empty()
                            && !y.contains('/')
                            && !value.contains(char::is_whitespace)),
                    "--{flag} takes owner/repo or the repository's ID, like acme/web or 700001: got {value}."
                );
                json!({"kind":kind,"repository":value})
            }
            "oidc" => json!({"kind":kind,"issuer":value,"claims":{}}),
            "app" | "project" => json!({"kind":kind,(kind):value}),
            "all-projects" | "all-apps" | "all-users" | "everyone" => json!({"kind":kind}),
            "environment" | "workflow" | "event" | "git-branch" | "claim" | "audience" => {
                let fits = match kind {
                    "environment" => "--project or --all-projects",
                    "claim" | "audience" => "--oidc",
                    _ => "--github",
                };
                let Some((group, subject)) = subjects.last_mut() else {
                    bail!("--{flag} goes after the {fits} it's for.")
                };
                let last = str_at(subject, "kind");
                let current = match last {
                    "github" => format!("--github {}", str_at(subject, "repository")),
                    "oidc" => format!("--oidc {}", str_at(subject, "issuer")),
                    "project" => format!("--project {}", str_at(subject, "project")),
                    _ => describe(subject),
                };
                ensure!(
                    fits.split(" or ").any(|f| &f[2..] == last),
                    "--{flag} is for {fits}, not {}.",
                    current
                );
                match kind {
                    "environment" => {
                        if *group == "remove" {
                            let project = str_at(subject, "project");
                            let mut how =
                                vec!["vb", "grants", "update", a.arg(0).unwrap_or_default()];
                            let remove = format!("--remove-{last}");
                            let add = format!("--add-{last}");
                            how.push(&remove);
                            if !project.is_empty() {
                                how.push(project);
                            }
                            how.push(&add);
                            if !project.is_empty() {
                                how.push(project);
                            }
                            how.extend(["--environment", "<ENVIRONMENTS>"]);
                            let what = format!("{remove} {project}");
                            return Err(Fault::new("invalid_arguments",format!("{} removes it whatever its environments, so it takes no --environment.",what.trim_end()),2)
                                .next("Remove it and add it back with the environments it keeps",&how).into());
                        }
                        let mut list = items(subject, "environments").to_vec();
                        for env in value.split(',').map(str::trim) {
                            ensure!(
                                !env.is_empty(),
                                "--environment takes environments, comma-separated, like production,preview: got {value:?}."
                            );
                            if !list.iter().any(|s| s == env) {
                                list.push(json!(env))
                            }
                        }
                        subject["environments"] = json!(list);
                    }
                    "claim" => {
                        let Some((name, v)) = value.split_once('=').filter(|(k, _)| !k.is_empty())
                        else {
                            bail!("--claim takes name=value, like project_id=42: got {value:?}.")
                        };
                        let target = &mut subject["claims"][name];
                        if target.is_null() {
                            *target = json!(v)
                        } else if let Some(list) = target.as_array_mut() {
                            list.push(json!(v))
                        } else {
                            *target = json!([target, v])
                        }
                    }
                    _ => {
                        let name = if kind == "git-branch" { "branch" } else { kind };
                        ensure!(
                            subject[name].is_null(),
                            "{} takes one --{flag}: name the {} again for another.",
                            current,
                            if name == "audience" {
                                "issuer"
                            } else {
                                "repository"
                            }
                        );
                        ensure!(
                            name != "audience" || !value.is_empty(),
                            "--audience takes what the issuer's tokens are made out to, like api://board: got {value:?}."
                        );
                        subject[name] = json!(value)
                    }
                }
                continue;
            }
            _ => continue,
        };
        subjects.push((group, p));
    }
    for (group, p) in &mut subjects {
        if *group != "remove" {
            environments(p)
        }
    }
    Ok(subjects)
}

fn can_flags(a: &Args) -> Result<Value> {
    let mut can = json!({});
    for entry in a
        .all("can")
        .iter()
        .flat_map(|s| s.split(';'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some((p, v)) = entry.split_once('=').filter(|(p, _)| !p.is_empty()) else {
            bail!("--can takes pattern=permissions, like ci/=read,post: got {entry:?}.")
        };
        let p = p.trim();
        ensure!(
            can[p].is_null(),
            "--can names {p} twice: say it once, with every permission it gives."
        );
        let list = v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        for &word in &list {
            ensure!(
                PERMISSIONS.contains(&word) || matches!(word, "all" | "none"),
                "--can: {word} isn't a permission. Permissions are {}, all, or none.",
                PERMISSIONS.join(", ")
            );
            ensure!(
                list.len() == 1 || !matches!(word, "all" | "none"),
                "--can: {word} is {}, so it goes alone: {p}={word}.",
                if word == "all" {
                    "every permission"
                } else {
                    "no permissions"
                }
            )
        }
        can[p] = match list.as_slice() {
            ["all"] => json!("all"),
            ["none"] => json!([]),
            _ => json!(list),
        };
    }
    Ok(can)
}

async fn explain(a: &Args, api: &Api, subjects: &[(&str, Value)]) -> Result<()> {
    ensure!(
        subjects.len() <= 1,
        "explain asks about one principal at a time."
    );
    let channel = &a.pos[0];
    let mut q = query(
        a,
        &[
            "user", "project", "github", "app", "oidc", "claim", "workflow", "audience", "event",
        ],
    );
    q.push(("channel".into(), channel.clone()));
    if let Some(branch) = a.get("git-branch") {
        q.push(("branch".into(), branch.into()))
    }
    let mut whom = "you".to_string();
    let mut kind = "";
    if let Some((_, p)) = subjects.first() {
        kind = str_at(p, "kind");
        whom = a.get(kind).unwrap_or("you").into();
        if kind == "project" {
            let env = p["environments"][0].as_str().unwrap_or("production");
            ensure!(
                items(p, "environments").len() == 1,
                "explain asks about one environment at a time: --environment {env}."
            );
            q.push(("environment".into(), env.into()));
            whom.push_str(&format!(" in {env}"))
        }
        if let Some(claims) = p["claims"].as_object() {
            for (name, v) in claims {
                ensure!(
                    !v.is_array(),
                    "explain asks about one token: give --claim {name} once."
                )
            }
        }
    }
    let v = api.get("/grants/explain", &q).await?;
    let mut given = if items(&v, "can").len() == PERMISSIONS.len() {
        "all".to_owned()
    } else {
        words(&v["can"])
    };
    if let Some(cap) = v["capped"].as_str() {
        given.push_str(&format!(", capped by the {cap} role"))
    }
    let text = if v["pattern"].is_null() || v["level"].is_null() {
        if items(&v, "can").is_empty() {
            format!("Nothing lets {whom} into {channel}.")
        } else {
            format!("The board lets {whom} in itself, outside its grants: {given}.")
        }
    } else {
        let over = joined(&v["over"], ", ");
        let wins = format!(
            "{} wins{}.",
            str_at(&v, "pattern"),
            if over.is_empty() {
                "".into()
            } else {
                format!(" over {over}")
            }
        );
        let flag = match str_at(&v, "level") {
            "everyone" => "everyone",
            "group" if kind == "user" => "all-users",
            "group" if kind == "project" => "all-projects",
            "group" if kind == "app" => "all-apps",
            _ if kind.is_empty() => str_at(&v["grants"][0]["principals"][0], "kind"),
            _ => kind,
        };
        let at = if flag.is_empty() {
            String::new()
        } else {
            format!(" (--{flag})")
        };
        let list = items(&v, "grants")
            .iter()
            .map(|g| format!("{}{at}", str_at(g, "id")))
            .collect::<Vec<_>>();
        let which = if list.is_empty() {
            format!(
                "{} you can't list",
                if flag.is_empty() {
                    "one".into()
                } else {
                    format!("a --{flag} grant")
                }
            )
        } else {
            list.join(", ")
        };
        format!(
            "{wins} Closest grant{} for {whom}: {which}: {given}.",
            if list.len() > 1 { "s" } else { "" }
        )
    };
    a.output(json!({"explanation":v}), text);
    Ok(())
}

pub async fn run(a: &Args, api: &Api) -> Result<()> {
    if let Err(mut error) = execute(a, api).await {
        if let Some(f) = error.downcast_mut::<Fault>()
            && f.doc["data"]["error"]["code"] == "grant_lockout"
            && let Ok(who) = api.get("/me", &[]).await
        {
            f.doc["principal"] = who["principal"].clone();
            f.doc["handle"] = who["handle"].clone();
        }
        return Err(error);
    }
    Ok(())
}

async fn execute(a: &Args, api: &Api) -> Result<()> {
    let mut body = json!({});
    if a.has("lock-me-out") {
        body["lockMeOut"] = json!(true)
    }
    let id = a.arg(0).unwrap_or_default();
    let path = match a.sub.as_str() {
        "create" => "/grants".to_owned(),
        "update" => format!("/grants/{}/update", component(id)),
        "explain" => return explain(a, api, &principals(a)?).await,
        "revoke" => {
            let v = api
                .post(&format!("/grants/{}/revoke", component(id)), body)
                .await?;
            let revoked = v["revoked"] == true;
            a.output(
                json!({"grant":id,"outcome":if revoked{"revoked"}else{"unchanged"}}),
                if revoked {
                    format!("revoked {id}")
                } else {
                    format!("{id} is already gone")
                },
            );
            return Ok(());
        }
        _ => {
            let doc = api.get("/grants", &[]).await?;
            let list = items(&doc, "grants");
            a.output(
                json!({"grants":list}),
                if list.is_empty() {
                    "no grants".into()
                } else {
                    render::table(list.iter().map(cells).collect())
                },
            );
            return Ok(());
        }
    };
    let subjects = principals(a)?;
    if let Some(path) = a.get("file") {
        ensure!(
            subjects.is_empty() && !a.has("can"),
            "--file holds the grants: each one in it names its own principals and can, so it goes without theirs."
        );
        let source = if path == "-" { "stdin" } else { path };
        let data = read_input(a, path).await?;
        let value: Value = serde_json::from_str(&data)
            .map_err(|_| Fault::new("invalid_json", format!("{source} isn't JSON."), 2))?;
        let Value::Array(mut grants) = value else {
            bail!("{source} isn't an array of grants.")
        };
        if grants.is_empty() {
            bail!(
                "{source} holds no grants. It's a JSON array of them: [{{\"principals\": [{{\"kind\": \"everyone\"}}], \"can\": {{\"ci/\": [\"read\"]}}}}]."
            )
        }
        ensure!(
            grants.len() <= 16,
            "{source} holds {} grants, and one write makes 16 at most.",
            grants.len()
        );
        for g in &mut grants {
            if let Some(list) = g.get_mut("principals").and_then(Value::as_array_mut) {
                for p in list {
                    environments(p)
                }
            }
            if let Some(can) = g.get_mut("can").and_then(Value::as_object_mut) {
                for (_, v) in can.iter_mut() {
                    if v == "none" {
                        *v = json!([])
                    }
                }
            }
        }
        body["grants"] = json!(grants);
        let doc = api.post("/grants/batch", body).await?;
        let list = items(&doc, "grants");
        let rows = list
            .iter()
            .map(|g| format!("created {}", cells(g).join("  ")))
            .collect::<Vec<_>>()
            .join("\n");
        a.output(json!({"grants":list,"outcome":"created"}), rows);
        return Ok(());
    }
    if a.sub == "create" {
        if subjects.is_empty() {
            return Err(Fault::new("missing_arguments","A grant names whom it lets in: --user, --project, --github, --oidc, --all-users, --all-projects, or --everyone.",2).into());
        }
        if can_flags(a)? == json!({}) {
            return Err(Fault::new("missing_arguments","A grant says what it lets them do: --can pattern=permissions, like --can 'ci/=read,post'.",2).into());
        }
    } else if subjects.is_empty() && !a.has("can") {
        return Err(Fault::new("missing_arguments",format!("grants update {id} changes nothing: add or remove a principal (--add-user, --remove-project, …), or give --can."),2).into());
    }
    for key in ["principals", "add", "remove"] {
        let values = subjects
            .iter()
            .filter_map(|(group, v)| (*group == key).then_some(v))
            .collect::<Vec<_>>();
        if !values.is_empty() {
            body[key] = json!(values)
        }
    }
    if a.has("can") {
        body["can"] = can_flags(a)?
    }
    let doc = api.post(&path, body).await?;
    let outcome = if a.sub == "create" {
        "created"
    } else {
        "updated"
    };
    let g = &doc["grant"];
    a.output(
        json!({"grant":g,"outcome":outcome}),
        format!("{outcome} {}", cells(g).join("  ")),
    );
    Ok(())
}

/// Recheck after each write, removing only our own grants if another grant
/// appeared or one of our grants was changed concurrently.
pub async fn private(api: &Api, path: &str) -> Result<Vec<Value>> {
    let me = api.get("/me", &[]).await?;
    let principal = str_at(&me, "principal");
    let creator = if let Some((_, user)) = principal.split_once(":user:") {
        json!({"kind":"user","userId":user})
    } else if let Some((project, env)) = principal
        .split_once(":project:")
        .and_then(|(_, s)| s.split_once(':'))
    {
        json!({"kind":"project","project":project,"environments":[env]})
    } else {
        return Err(Fault::new("no_own_principal",format!("A private channel lets its creator in, as a person or a project's deployment, and {principal} is neither, so {path} wasn't made."),1).into());
    };
    let pattern = format!("{path}/");
    let mut made = vec![];
    for stage in 0..=2 {
        let grants = api.get("/grants", &[]).await?;
        let others = items(&grants, "grants")
            .iter()
            .filter(|g| {
                g["can"]
                    .as_object()
                    .is_some_and(|can| can.keys().any(|k| k == path || k.starts_with(&pattern)))
                    && !made.iter().any(|ours: &Value| {
                        ours["id"] == g["id"]
                            && ours["can"] == g["can"]
                            && ours["principals"] == g["principals"]
                    })
            })
            .map(|g| str_at(g, "id"))
            .collect::<Vec<_>>();
        if !others.is_empty() {
            for ours in made.iter().rev() {
                let revoke = format!("/grants/{}/revoke", component(str_at(ours, "id")));
                if let Err(e) = api.post(&revoke, json!({})).await {
                    if error_code(&e) != "grant_lockout" {
                        return Err(e);
                    }
                    api.post(&revoke, json!({"lockMeOut":true})).await?;
                }
            }
            let mut f = Fault::new(
                "channel_granted",
                format!(
                    "{} already grant{} in {path}, so a private {path} wouldn't be yours alone: nothing was made.",
                    others.join(" and "),
                    if others.len() == 1 { "s" } else { "" }
                ),
                1,
            );
            f.doc["hint"] = json!(if others.len() == 1 {
                format!("Revoke it first with vb grants revoke {}.", others[0])
            } else {
                "Revoke them first, each with vb grants revoke <id>.".into()
            });
            return Err(f.into());
        }
        if stage == 0 {
            for prefix in [path, &pattern] {
                let list = api
                    .get(
                        "/channels",
                        &[
                            ("prefix".into(), prefix.into()),
                            ("limit".into(), "1".into()),
                        ],
                    )
                    .await?;
                for c in items(&list, "channels") {
                    let found = str_at(c, "path");
                    if found == path || found.starts_with(&pattern) {
                        return Err(Fault::new("channel_exists",if found==path{format!("{path} is a channel already, so it stays as it is.")}else{format!("{found} is a channel already, and a private {path} would close it too, so nothing was made.")},1).into());
                    }
                }
            }
        }
        if stage < 2 {
            let body = if stage == 0 {
                json!({"principals":[creator],"can":{(&pattern):"all"}})
            } else {
                json!({"principals":[{"kind":"everyone"}],"can":{(&pattern):[]}})
            };
            made.push(api.post("/grants", body).await?["grant"].clone())
        }
    }
    Ok(made)
}
