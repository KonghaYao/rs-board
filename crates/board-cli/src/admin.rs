//! Discovery, directories, access control, schemas and connected sources.
use super::*;
use anyhow::bail;
mod grants;
mod sources;

pub async fn dispatch(a: &Args, api: &Api) -> Result<()> {
    match a.cmd.as_str() {
        "whoami" => whoami(a, api).await,
        "actors" | "channels" => directory(a, api).await,
        "grants" => grants::run(a, api).await,
        "schemas" => schemas(a, api).await,
        "sources" | "sync" | "syncs" => sources::run(a, api).await,
        _ => bail!("Unknown command {}", a.cmd),
    }
}

async fn whoami(a: &Args, api: &Api) -> Result<()> {
    let (mut doc, _) = tokio::try_join!(api.get("/me", &[]), api.get("/", &[]))?;
    doc["board"] = json!(api.base);
    doc["source"] = json!(api.source);
    let mut rows = vec![vec!["board".into(), api.base.clone()]];
    if let Some(source) = api.source {
        rows.push(vec!["source".into(), source.into()])
    }
    if let Some(ts) = doc["expiresAt"].as_str() {
        let n = (render::left(ts) + 30000).max(0) / 60000;
        rows.push(vec![
            "token".into(),
            format!("expires in {}h {}m", n / 60, n % 60),
        ])
    }
    if let Some(map) = doc["can"].as_object() {
        let permissions = render::table(
            map.iter()
                .map(|(key, p)| {
                    let mut v = grants::joined(p, " ");
                    if v.split_whitespace().any(|w| w == "manage") || p == "all" {
                        v = "all".into()
                    }
                    if v.is_empty() {
                        v = "nothing".into()
                    }
                    vec![key.clone(), v]
                })
                .collect(),
        );
        if permissions.is_empty() {
            rows.push(vec!["can".into(), "nothing".into()])
        } else if permissions != "*  all" {
            for (i, row) in permissions.lines().enumerate() {
                rows.push(vec![if i == 0 { "can" } else { "" }.into(), row.into()])
            }
        }
    }
    let text = format!(
        "{} ({})\n{}",
        render::actor(&doc),
        str_at(&doc, "actor"),
        render::table(rows)
    );
    a.output(doc, text);
    Ok(())
}

async fn directory(a: &Args, api: &Api) -> Result<()> {
    let name = a.arg(0).unwrap_or_default();
    if a.sub == "rename" {
        let to = &a.pos[1];
        let v = api
            .post("/channels/rename", json!({"from":name,"to":to}))
            .await?;
        a.output(
            json!({"channel":v["channel"],"outcome":"renamed"}),
            format!("renamed {name} to {to}"),
        );
        return Ok(());
    }
    if a.sub == "create" {
        let grants = if a.has("private") {
            grants::private(api, name).await?
        } else {
            vec![]
        };
        let v = api.post("/channels", json!({"path":name})).await?;
        let created = v["created"] == true;
        let mut doc =
            json!({"channel":v["channel"],"outcome":if created{"created"}else{"unchanged"}});
        let mut text = if created {
            format!("created {name}")
        } else {
            format!("{name} already exists")
        };
        if !grants.is_empty() {
            text = format!("created channel {name}");
            for g in &grants {
                text.push_str(&format!("\ncreated {}", grants::cells(g).join("  ")))
            }
            doc["grants"] = json!(grants);
        }
        a.output(doc, text);
        return Ok(());
    }
    let key = a.cmd.as_str();
    if let Some(limit) = a.get("limit") {
        ensure!(
            limit.parse::<u64>().is_ok_and(|n| (1..=500).contains(&n)) && !limit.starts_with('0'),
            "--limit takes 1 to 500 {key}, and {limit} isn't one."
        )
    }
    let mut q = query(a, &["limit", "after"]);
    let prefix = if key == "actors" {
        name.trim_start_matches('@')
    } else {
        name
    };
    if !prefix.is_empty() {
        q.push(("prefix".into(), prefix.into()))
    }
    let doc = api.get(&format!("/{key}"), &q).await?;
    let mut list = items(&doc, key).to_vec();
    let mut rows = Vec::new();
    if list.is_empty() {
        rows.push(if prefix.is_empty() && !a.has("after") {
            format!("no {key} yet")
        } else {
            format!(
                "no {key}{}{}",
                if !prefix.is_empty() {
                    format!(" under {prefix}")
                } else {
                    String::new()
                },
                if a.has("after") {
                    " after that page"
                } else {
                    ""
                }
            )
        })
    } else if key == "actors" {
        for p in list {
            rows.push(format!(
                "@{}  {}  {}",
                str_at(&p, "handle"),
                render::actor(&p),
                str_at(&p, "id")
            ))
        }
    } else {
        list.sort_by(|x, y| str_at(x, "path").cmp(str_at(y, "path")));
        let mut group = "";
        for c in &list {
            let path = str_at(c, "path");
            let folder = path.rfind('/').map(|i| &path[..=i]).unwrap_or_default();
            if folder != group {
                if !folder.is_empty() {
                    rows.push(folder.into())
                }
                group = folder
            }
            let mut text = if folder.is_empty() {
                path.to_owned()
            } else {
                format!("  {path}")
            };
            if let (Some(t), Some(m)) = (c["threads"].as_u64(), c["messages"].as_u64()) {
                text.push_str(&format!(
                    "  {t} thread{} · {m} message{}",
                    if t == 1 { "" } else { "s" },
                    if m == 1 { "" } else { "s" }
                ));
                if let Some(last) = c["lastIndex"].as_str() {
                    text.push_str(&format!(" · last #{last}"))
                } else if let Some(last) = c["lastIndex"].as_u64().filter(|n| *n != 0) {
                    text.push_str(&format!(" · last #{last}"))
                }
            }
            rows.push(text)
        }
    }
    if let Some(next) = doc["next"].as_str() {
        rows.push(format!(
            "\n(more not shown: {})",
            render::rerun(a, "after", next)
        ))
    }
    a.output(json!({(key):doc[key],"next":doc["next"]}), rows.join("\n"));
    Ok(())
}

async fn schemas(a: &Args, api: &Api) -> Result<()> {
    let Some(id) = a.arg(0) else {
        let doc = api.get("/schemas", &[]).await?;
        let rows = items(&doc, "schemas")
            .iter()
            .map(|s| {
                vec![
                    str_at(s, "id").into(),
                    s["at"]
                        .as_str()
                        .map(render::ago)
                        .unwrap_or_else(|| "built in".into()),
                    str_at(s, "description")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                ]
            })
            .collect();
        let text = render::table(rows)
            .lines()
            .map(|line| render::fit(line, 80))
            .collect::<Vec<_>>()
            .join("\n");
        a.output(json!({"schemas":doc["schemas"]}), text);
        return Ok(());
    };
    let Some((name, version)) = id.rsplit_once('@').and_then(|(name, v)| {
        v.parse::<u64>()
            .ok()
            .filter(|&n| {
                (1..=99999).contains(&n)
                    && !v.starts_with('0')
                    && v.bytes().all(|b| b.is_ascii_digit())
                    && name.len() <= 80
                    && name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                    })
            })
            .map(|n| (name, n))
    }) else {
        bail!("{id} doesn't name a schema. One is name@version, like sandbox@1.")
    };
    if a.sub == "inspect" {
        let doc = api.get(&format!("/schemas/{}", component(id)), &[]).await?;
        let s = &doc["schema"];
        let text = format!(
            "{}\n\n    {}",
            format!("{id}  {}", str_at(s, "description")).trim_end(),
            serde_json::to_string_pretty(&s["schema"])?.replace('\n', "\n    ")
        );
        a.output(json!({"schema":s}), text)
    } else {
        let schema: Value = match (a.get("data"), a.get("file")) {
            (Some(v), None) => serde_json::from_str(v).map_err(|_| {
                let mut f = Fault::new(
                    "invalid_json",
                    format!("--data takes the JSON itself, and {v} isn't JSON."),
                    2,
                );
                f.doc["hint"] = json!("A file, or - for stdin, goes in --file");
                f
            })?,
            (None, Some(path)) => {
                serde_json::from_str(&read_input(a, path).await?).map_err(|_| {
                    let source = if path == "-" { "stdin" } else { path };
                    Fault::new("invalid_json", format!("{source} isn't JSON."), 2)
                })?
            }
            (None, None) => {
                bail!("Missing its JSON Schema: --file <path>, - for stdin, or --data <json>.")
            }
            _ => bail!("--file and --data both give the JSON Schema: pass one."),
        };
        ensure!(
            schema.is_object(),
            "A schema is a JSON object: {{\"type\":\"object\", …}}."
        );
        let mut body = json!({"name":name,"version":version,"schema":schema});
        a.copy_fields(&mut body, &["description"]);
        let doc = api.post("/schemas", body).await?;
        let created = doc["created"] == true;
        a.output(
            json!({"schema":doc["schema"],"outcome":if created{"created"}else{"unchanged"}}),
            if created {
                format!("created {id}")
            } else {
                format!("{id} is already registered")
            },
        );
    }
    Ok(())
}

fn on_board<'a>(a: &'a Args, mut args: Vec<&'a str>) -> Vec<&'a str> {
    for key in ["url", "as", "name"] {
        if let Some(value) = a.get(key) {
            let flag = match key {
                "url" => "--url",
                "as" => "--as",
                _ => "--name",
            };
            args.extend([flag, value])
        }
    }
    args
}

/// Attach the operation and the next useful command to board errors.
pub fn failure(a: &Args, f: &Fault) -> Option<Fault> {
    let e = &f.doc["data"]["error"];
    let code = e["code"].as_str()?;
    let detail = str_at(e, "message");
    let name = a.arg(0).unwrap_or_default();
    let make = |message: String, exit| Fault::new(code, message, exit);
    let with_detail = |message: String, exit| {
        let mut out = make(message, exit);
        out.doc["details"] = json!([detail]);
        out
    };
    let see = |out: Fault, cmd: &'static str| {
        out.next(&format!("See the {cmd}"), &on_board(a, vec!["vb", cmd]))
    };
    Some(match (a.cmd.as_str(), a.sub.as_str(), code) {
        ("channels", "rename", "channel_not_found") => see(
            make(format!("Couldn't find channel {name}."), 1),
            "channels",
        ),
        ("channels", "rename", "channel_exists") => see(
            make(
                format!("Can't rename {name}. {} is a channel already.", a.arg(1)?),
                1,
            ),
            "channels",
        ),
        ("channels", "rename", "channel_granted") => {
            let mut out = with_detail(format!("Can't rename {name}."), 1);
            if let Some(hint) = e["hint"].as_str() {
                out.doc["details"] = json!([detail, hint])
            }
            see(out, "grants")
        }
        ("channels", "rename", "invalid_request" | "bad_request") => {
            with_detail(format!("Can't rename {name}."), 2)
        }
        ("schemas", _, "schema_not_found") => make(format!("Couldn't find schema {name}."), 1),
        ("schemas", "create", "schema_immutable") => {
            with_detail(format!("Can't register schema {name}."), 1).next(
                "See what it's registered as",
                &["vb", "schemas", "inspect", name],
            )
        }
        ("schemas", "create", "invalid_schema" | "reserved_schema" | "too_many_schemas") => {
            with_detail(format!("Can't register schema {name}."), f.exit)
        }
        ("grants", _, "grant_not_found") => make(format!("Couldn't find grant {name}."), 1),
        (
            "grants",
            verb,
            "grant_lockout" | "invalid_grant" | "not_in_grant" | "grant_empty" | "invalid_request",
        ) => {
            let action = if verb == "create" {
                if a.has("file") {
                    "create the grants".to_owned()
                } else {
                    "create the grant".to_owned()
                }
            } else {
                format!("{verb} grant {name}")
            };
            if code == "grant_lockout" {
                let mut out = with_detail(format!("Can't {action}: it would lock you out."), 1);
                let mut hint = None;
                if verb != "create" {
                    hint = Some(
                        "Keep manage there first, with another grant that names you".to_owned(),
                    )
                } else if a.has("file") {
                    hint=Some("Keep manage there yourself: add a grant to the file that names you, with all there".to_owned())
                } else {
                    let patterns = a
                        .all("can")
                        .into_iter()
                        .flat_map(|v| v.split(';'))
                        .filter_map(|v| v.split_once('='))
                        .map(|(p, _)| format!("{}=all", p.trim()))
                        .collect::<Vec<_>>()
                        .join(";");
                    let principal = str_at(&f.doc, "principal");
                    let mut argv = vec!["vb", "grants", "create"];
                    if let Some((_, user)) = principal.split_once(":user:") {
                        argv.extend(["--user", user])
                    } else if principal.starts_with("github:repo:")
                        && let Some(repo) = f.doc["handle"].as_str().filter(|repo| {
                            repo.split_once('/').is_some_and(|(a, b)| {
                                !a.is_empty()
                                    && !b.is_empty()
                                    && !b.contains('/')
                                    && !repo.contains(char::is_whitespace)
                            })
                        })
                    {
                        argv.extend(["--github", repo])
                    } else if let Some((_, app)) = principal.split_once(":app:") {
                        argv.extend(["--app", app])
                    } else if let Some((project, environment)) = principal
                        .split_once(":project:")
                        .and_then(|(_, v)| v.split_once(':'))
                    {
                        argv.extend(["--project", project, "--environment", environment])
                    } else {
                        hint = Some(format!(
                            "Keep manage there yourself first, with a grant that names you: --can '{patterns}'"
                        ))
                    }
                    if hint.is_none() {
                        argv.extend(["--can", &patterns]);
                        if let Some(url) = a.get("url") {
                            argv.extend(["--url", url])
                        }
                        out = out.next("Keep manage there yourself first", &argv);
                    }
                }
                if let Some(hint) = hint {
                    out.doc["hint"] = json!(hint);
                }
                let mut again = vec!["vb"];
                again.extend(a.raw.iter().map(String::as_str));
                again.push("--lock-me-out");
                out.next(
                    match verb {
                        "create" => "Make it anyway",
                        "revoke" => "Revoke it anyway",
                        _ => "Update it anyway",
                    },
                    &again,
                )
            } else {
                with_detail(format!("Can't {action}."), 2)
            }
        }
        ("inbox", _, "not_in_inbox") => {
            let profile = a.profile();
            let whose = profile.map_or_else(|| "your".into(), |v| format!("{v}'s"));
            let msg = id(name);
            make(format!("#{msg} isn't in {whose} inbox."), 1)
                .next("Add it", &on_board(a, vec!["vb", "inbox", "add", msg]))
        }
        _ => return None,
    })
}
