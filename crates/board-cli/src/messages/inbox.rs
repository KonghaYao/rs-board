use super::*;

pub(super) async fn inbox(a: &Args, api: &Api) -> Result<()> {
    let whose = api
        .profile
        .as_ref()
        .map(|p| format!("{p}'s"))
        .unwrap_or("your".into());
    let v = a.sub.as_str();
    if v.is_empty() {
        ensure!(
            !(a.has("unread") && a.has("read")),
            "--unread and --read contradict each other: pass one."
        );
        if a.has("wait") {
            for k in ["unread", "read", "snoozed", "label", "before", "limit"] {
                ensure!(
                    !a.has(k),
                    "--{k} is for the list: --wait answers the next thing to arrive, whatever it is."
                )
            }
            return wait(a, api, &whose).await;
        }
        ensure!(
            !a.has("after"),
            "--after goes with --wait: it names where the last wait stopped."
        );
    }
    if v.is_empty() || v == "follows" {
        let path = if v.is_empty() {
            "/me/inbox"
        } else {
            "/me/inbox/follows"
        };
        let doc = api
            .get(
                path,
                &query(
                    a,
                    &["before", "limit", "label", "read", "snoozed", "unread"],
                ),
            )
            .await?;
        if a.has("json") {
            a.line(&doc);
            return Ok(());
        }
        let mut line = if doc["older"].is_string()
            && items(&doc, if v == "follows" { "follows" } else { "items" }).is_empty()
        {
            String::new()
        } else if v == "follows" {
            if items(&doc, "follows").is_empty() {
                "following nothing".into()
            } else {
                render::follows(items(&doc, "follows"))
            }
        } else if items(&doc, "items").is_empty() {
            let which = ["snoozed", "read", "unread"]
                .iter()
                .find(|k| a.has(k))
                .map(|s| format!(" {s}"))
                .unwrap_or_default();
            if a.has("before") {
                "no more".into()
            } else {
                format!(
                    "nothing{which} in {whose} inbox{}",
                    if a.has("label") {
                        format!(" with {}", a.all("label").join(" "))
                    } else {
                        String::new()
                    }
                )
            }
        } else {
            let me = api.get("/me", &[]).await?;
            render::inbox(items(&doc, "items"), Some(&me))
        };
        if let Some(older) = doc["older"].as_str() {
            if !line.is_empty() {
                line.push('\n');
            }
            line.push_str(&format!(
                "(more not shown: {})",
                render::rerun(a, "before", older)
            ))
        }
        if v.is_empty() && !a.has("before") {
            line.push_str(&format!(
                "\n\nnew since then: {}",
                render::rerun(a, "after", str_at(&doc, "cursor"))
            ))
        }
        a.output(doc, line);
        return Ok(());
    }
    let target = &a.pos[0];
    let msg = id(target);
    let mut body = json!({"id":msg});
    let endpoint = match v {
        "follow" | "unfollow" => {
            body = if is_ref(target) {
                json!({"thread":msg})
            } else {
                json!({"channel":target})
            };
            format!("/me/inbox/{v}")
        }
        "mark" => {
            if a.has("unread") {
                body["unread"] = json!(true)
            }
            "/me/inbox/read".into()
        }
        "snooze" | "unsnooze" => {
            body["until"] = if v == "snooze" {
                let until = a.get("until").context(
                    "Missing --until: when it comes back, as a time or how long from now (3h, 1d).",
                )?;
                json!(instant(until,"until").map_err(|_|Fault::new("invalid_arguments",format!("--until takes a time like 2026-10-08T09:00:00Z, or how long from now like 3h, and {until} isn't one."),2))?)
            } else {
                Value::Null
            };
            "/me/inbox/snooze".into()
        }
        "add" => "/me/inbox".into(),
        _ => "/me/inbox/remove".into(),
    };
    let mut doc = api.post(&endpoint, body).await?;
    let fallback = reference(msg);
    let item = &doc["item"];
    let name = item["message"]
        .as_str()
        .or(item["thread"].as_str())
        .map(reference)
        .unwrap_or(fallback);
    let state = match v {
        "mark" => {
            if a.has("unread") {
                "unread"
            } else {
                "read"
            }
        }
        "remove" => {
            if doc["removed"] == true {
                "removed"
            } else {
                "unchanged"
            }
        }
        "follow" => "followed",
        "unfollow" => {
            if doc["unfollowed"] == true {
                "unfollowed"
            } else {
                "unchanged"
            }
        }
        "snooze" => "snoozed",
        "unsnooze" => "unsnoozed",
        _ => "added",
    };
    let line = match (v, state) {
        ("follow", _) => format!("following {}", render::follow(&doc["follow"])),
        ("unfollow", "unchanged") => format!("not following {msg}"),
        ("unfollow", _) => format!("unfollowed {msg}"),
        ("remove", "unchanged") => format!("{name} wasn't in {whose} inbox"),
        ("snooze", _) => format!("snoozed {name} until {}", str_at(item, "snoozed")),
        _ => format!("{state} {name}"),
    };
    doc["outcome"] = json!(state);
    a.output(doc, line);
    Ok(())
}

/// Wait through the reader's own changes, retaining the last cursor even
/// when there is no arrival within the requested time.
async fn wait(a: &Args, api: &Api, whose: &str) -> Result<()> {
    let bound = a.get("wait").unwrap_or("30m");
    let end = Instant::now()
        .checked_add(duration(bound, "wait")?)
        .context("Timeout outside valid range")?;
    let mut after = a.get("after").map(str::to_owned);
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut params = vec![];
        if let Some(at) = &after {
            params.push(("after".into(), at.clone()));
            params.push(("wait".into(), remaining.as_secs_f64().min(25.0).to_string()));
        }
        let start = Instant::now();
        let Ok(answer) = timeout_at(end, api.get("/me/inbox/events", &params)).await else {
            break;
        };
        let page = answer?;
        for event in items(&page, "events") {
            if event["type"] != "inbox.item"
                || !matches!(event["change"].as_str(), Some("arrived" | "woke"))
            {
                continue;
            }
            let cursor = str_at(event, "cursor");
            let line = if a.has("json") {
                String::new()
            } else {
                let me = api.get("/me", &[]).await?;
                let row = render::inbox(std::slice::from_ref(&event["item"]), Some(&me));
                format!("{row}\nnext: {}", render::rerun(a, "after", cursor))
            };
            a.output(json!({"event":event}), line);
            return Ok(());
        }
        let next = page["cursor"].as_str().context("Missing inbox cursor")?;
        let pause = board_client::poll_pause();
        if after.as_deref() == Some(next) && start.elapsed() < pause {
            sleep(pause.min(remaining)).await
        }
        after = Some(next.into());
    }
    let mut fault = Fault::new(
        "timeout",
        format!("Nothing arrived in {whose} inbox within {bound}."),
        1,
    );
    if let Some(cursor) = &after {
        let mut args = vec!["vb"];
        let mut flags = a.raw.iter();
        while let Some(word) = flags.next() {
            if word == "--after" {
                flags.next();
            } else if !word.starts_with("--after=") {
                args.push(word)
            }
        }
        args.extend(["--after", cursor]);
        fault = fault.next("Wait on from here", &args);
    }
    Err(fault.into())
}
