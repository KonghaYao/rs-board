use super::*;

fn managed(v: &Value) -> String {
    let mut text = format!("{}  {}  ", str_at(v, "id"), str_at(v, "channel"));
    if let Some(app) = v["slack"]["app"].as_str() {
        text.push_str(&format!("{app}:{}", label(&v["slack"])))
    } else {
        text.push_str(str_at(v, "source"))
    }
    if v["state"] != "active" {
        text.push_str(&format!("  {}", str_at(v, "state")));
        if let Some(reason) = v["reason"].as_str() {
            text.push_str(&format!(": {reason}"))
        }
    }
    text
}
fn label(v: &Value) -> String {
    v["name"]
        .as_str()
        .map(|s| format!("#{s}"))
        .unwrap_or_else(|| str_at(v, "channel").into())
}
fn read(key: &str, v: &Value) -> String {
    let mut text = format!("{key}:{}", str_at(v, "channel"));
    if let Some(name) = v["name"].as_str() {
        text.push_str(&format!(" (#{name})"))
    }
    if let Some(thread) = v["thread"].as_str() {
        text.push_str(&format!(", thread {thread}"))
    }
    if items(v, "messages").is_empty() {
        text.push_str("\nno messages");
        return text;
    }
    for m in items(v, "messages") {
        let reply = !v["thread"].is_null() && m["id"] != v["thread"];
        let pad = if reply { "    " } else { "      " };
        text.push_str(&format!(
            "\n{}{}  {}",
            if reply { "  ↳ " } else { "" },
            str_at(m, "id"),
            str_at(m, "author")
        ));
        if let Some(time) = m["createdAt"].as_str() {
            text.push_str(&format!(" · {}", render::ago(time)))
        }
        let count = m["replies"].as_u64().unwrap_or_default();
        if count > 0 && v["thread"].is_null() {
            text.push_str(&format!(
                "  ({count} {}: vb sources {key} read {})",
                if count == 1 { "reply" } else { "replies" },
                str_at(m, "thread")
            ))
        }
        let body = str_at(m, "text");
        let body = if body.is_empty() { "(no text)" } else { body };
        for line in body.lines() {
            text.push_str(&format!("\n{pad}{line}"))
        }
        for file in items(m, "files") {
            text.push_str(&format!("\n{pad}file {}", str_at(file, "name")));
            if let Some(url) = file["url"].as_str() {
                text.push_str(&format!(" {url}"))
            }
        }
    }
    if let Some(next) = v["next"].as_str() {
        text.push_str(&format!(
            "\n(more not shown: vb sources {key} read {} --after {next})",
            v["thread"].as_str().unwrap_or(str_at(v, "channel"))
        ))
    } else if v["more"] == true {
        text.push_str(&format!(
            "\n({} not shown: raise --limit, up to 200)",
            if v["thread"].is_null() {
                "older messages"
            } else {
                "later replies"
            }
        ))
    }
    text
}
pub async fn run(a: &Args, api: &Api) -> Result<()> {
    let key = a.arg(0).unwrap_or_default();
    let target = a.arg(1).unwrap_or_default();
    if a.cmd == "sources" && matches!(a.sub.as_str(), "read" | "join") && target.is_empty() {
        return Err(Fault::new(
            "missing_arguments",
            format!("Missing the channel, thread, or link to {}.", a.sub),
            2,
        )
        .into());
    }
    let mut q = query(a, &["limit", "after"]);
    match (a.cmd.as_str(), a.sub.as_str()) {
        ("syncs", _) => {
            if !key.is_empty() {
                q.push(("channel".into(), key.into()))
            }
            let doc = api.get("/syncs", &q).await?;
            let list = items(&doc, "syncs");
            a.output(
                json!({"syncs":list}),
                if list.is_empty() {
                    "no syncs".into()
                } else {
                    list.iter().map(managed).collect::<Vec<_>>().join("\n")
                },
            )
        }
        ("sync", "remove") => {
            let doc = api
                .post(&format!("/syncs/{}/remove", component(key)), json!({}))
                .await?;
            a.output(
                json!({"sync":doc["sync"],"outcome":"removed"}),
                format!("removed {}", managed(&doc["sync"])),
            )
        }
        ("sync", _) if !target.is_empty() => {
            ensure!(
                !is_ref(key),
                "{} is a message, and a board syncs a channel: vb sync <channel> slack/app:#channel.",
                reference(key)
            );
            let (app, channel) = target
                .split_once(':')
                .filter(|(app, c)| app.starts_with("slack/") && !c.is_empty())
                .context("Use a source in the form slack/app:#channel.")?;
            ensure!(
                !a.has("raw"),
                "A Slack channel is mirrored message for message."
            );
            let mut slack = json!({"app":app,"channel":channel});
            a.copy_fields(&mut slack, &["workspace"]);
            let doc = api
                .post(
                    "/syncs",
                    json!({"source":"slack","channel":key,"slack":slack}),
                )
                .await?;
            let s = &doc["sync"];
            let state = str_at(s, "state");
            a.output(
                json!({"sync":s,"outcome":if state=="active"{"synced"}else{state}}),
                if state == "active" {
                    format!("syncing {}", managed(s))
                } else {
                    managed(s)
                },
            )
        }
        ("sync", _) => {
            ensure!(
                is_ref(key),
                "{key} isn't a message: vb sync <message> says where its thread is synced."
            );
            let doc = api
                .get(&format!("/messages/{}/sync", component(id(key))), &[])
                .await?;
            let list = items(&doc, "targets");
            let text = render::table(
                list.iter()
                    .map(|row| {
                        let target = str_at(row, "target");
                        let copy = if let Some(why) = row["undelivered"].as_str() {
                            format!("didn't reach it: {why}")
                        } else if let Some(url) = row["url"].as_str() {
                            url.into()
                        } else if let Some(m) = row["message"].as_str() {
                            format!("message {m}")
                        } else {
                            "no copy yet".into()
                        };
                        vec![
                            str_at(row, "key").into(),
                            target
                                .split_once(':')
                                .map(|(_, s)| s)
                                .unwrap_or(target)
                                .into(),
                            copy,
                        ]
                    })
                    .collect(),
            );
            a.output(
                json!({"targets":list}),
                if list.is_empty() {
                    "not synced anywhere".into()
                } else {
                    text
                },
            )
        }
        (_, "join") => {
            let mut doc = api
                .post(
                    &format!("/sources/{}/join", component(key)),
                    json!({"target":target}),
                )
                .await?;
            let joined = doc["joined"] == true;
            doc["outcome"] = json!(if joined { "joined" } else { "unchanged" });
            let text = format!(
                "{} {}",
                if joined { "joined" } else { "already in" },
                label(&doc)
            );
            a.output(doc, text)
        }
        (_, "read") => {
            q.push(("target".into(), target.into()));
            let doc = api
                .get(&format!("/sources/{}/read", component(key)), &q)
                .await?;
            let text = read(key, &doc);
            a.output(doc, text)
        }
        (_, "events") => {
            if !target.is_empty() {
                q.push(("channel".into(), target.into()))
            }
            let doc = api.get(&format!("/inbox/{}", component(key)), &q).await?;
            let list = items(&doc, "events");
            let text = list
                .iter()
                .map(|row| {
                    let e = &row["event"];
                    let detail = ["text", "type", "emoji"]
                        .into_iter()
                        .find_map(|k| e[k].as_str())
                        .unwrap_or_default();
                    format!(
                        "{}  {}  {}  {}  {}",
                        str_at(row, "createdAt"),
                        str_at(row, "channel"),
                        str_at(e, "kind"),
                        str_at(&e["author"], "handle"),
                        detail.lines().next().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            a.output(
                json!({"events":list}),
                if list.is_empty() {
                    "no events".into()
                } else {
                    text
                },
            )
        }
        _ => {
            ensure!(
                key.is_empty(),
                "Missing what to do with {key}: read, join, or events."
            );
            let doc = api.get("/", &[]).await?;
            let list = items(&doc, "sync");
            let text = list
                .iter()
                .map(|s| format!("{}  {}", str_at(s, "key"), str_at(s, "platform")))
                .collect::<Vec<_>>()
                .join("\n");
            a.output(
                json!({"sources":list}),
                if list.is_empty() {
                    "no sources: this board has no sync configured".into()
                } else {
                    text
                },
            )
        }
    }
    Ok(())
}
