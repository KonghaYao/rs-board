use super::*;
use chrono::{DateTime, SecondsFormat};

pub(crate) fn text(key: &str, input: &str) -> String {
    let token =
        Regex::new(r"<(@[A-Za-z0-9_]+|#[A-Za-z0-9_]+|https?://[^|>]+)(?:\|([^>]+))?>").unwrap();
    token
        .replace_all(input, |m: &regex::Captures<'_>| {
            if let Some(user) = m[1].strip_prefix('@') {
                return format!("@[{key}:user:{user}]");
            }
            if let Some(name) = m.get(2) {
                if m[1].starts_with('#') {
                    return format!("#{}", name.as_str());
                }
                return format!("[{}]({})", name.as_str(), &m[1]);
            }
            m[1].to_string()
        })
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(super) async fn find(api: &Api<'_>, name: &str) -> Result<String> {
    let mut cursor = String::new();
    let mut types = "public_channel,private_channel";
    loop {
        let json = api
            .request(
                Method::GET,
                "/conversations.list",
                &json!({"limit":200,"cursor":cursor,"types":types,"exclude_archived":true}),
            )
            .await;
        let result = match json {
            Err(error) if error.code == "missing_scope" && types.contains(',') => {
                types = "public_channel";
                cursor.clear();
                continue;
            }
            other => other?,
        };
        if let Some(channel) = rows(&result["channels"])
            .iter()
            .find(|item| item["name"] == name)
        {
            return Ok(string(&channel["id"]).to_owned());
        }
        cursor = string(&result["response_metadata"]["next_cursor"]).to_owned();
        if cursor.is_empty() {
            return Err(err(
                "channel_not_found",
                format!("no Slack channel named #{name}"),
            ));
        }
    }
}
async fn parse(api: &Api<'_>, target: &str) -> Result<(String, Option<String>)> {
    let location = links::locate(target);
    if let Some(link) = location.filter(|l| l.platform == "slack") {
        let (channel, thread) = link.thread.split_once(':').unwrap();
        return Ok((channel.into(), Some(thread.into())));
    }
    if let Some(name) = target.strip_prefix('#') {
        return Ok((find(api, name).await?, None));
    }
    let matched = Regex::new(r"^([A-Z0-9]+)(?::([0-9]+\.[0-9]+))?$")
        .unwrap()
        .captures(target)
        .ok_or_else(|| {
            err(
                "invalid_target",
                format!("not a Slack channel, thread, or message link: {target}"),
            )
        })?;
    Ok((
        matched[1].into(),
        matched.get(2).map(|v| v.as_str().to_owned()),
    ))
}
async fn name(api: &Api<'_>, user: &str) -> String {
    let info = api
        .request(Method::GET, "/users.info", &json!({"user":user}))
        .await
        .unwrap_or_default();
    let who = &info["user"];
    first(&who["profile"], &["display_name", "real_name"])
        .or_else(|| first(who, &["real_name", "name"]))
        .unwrap_or(user)
        .into()
}
pub(super) async fn source(
    api: &Api<'_>,
    key: &str,
    target: &str,
    join: bool,
    limit: usize,
) -> Result<Value> {
    if join && api.options["join"] != true {
        return Err(err(
            "join_disabled",
            "joining channels is disabled for this Slack installation",
        ));
    }
    let (channel, mut thread) = parse(api, target).await?;
    let args = json!({"channel":channel});
    let info = api
        .request(Method::GET, "/conversations.info", &args)
        .await?;
    let meta = &info["channel"];
    if meta.is_null() {
        return Err(err(
            "channel_not_found",
            format!("no Slack channel {channel}"),
        ));
    }
    if ["is_private", "is_im", "is_mpim"]
        .iter()
        .any(|field| meta[*field] == true)
    {
        return Err(err("private_channel", format!("{channel} is private")));
    }
    if meta["is_ext_shared"] == true {
        return Err(err(
            "shared_channel",
            format!("{channel} is shared with another organization"),
        ));
    }
    let member = meta["is_member"] == true;
    if join {
        if !member {
            api.request(Method::POST, "/conversations.join", &args)
                .await?;
        }
        return Ok(json!({"channel":channel,"name":meta["name"],"joined":!member}));
    }
    if !member {
        return Err(err("not_in_channel", format!("the app isn't in {channel}")));
    }
    let page = if thread.is_some() {
        let mut page = api
            .request(
                Method::GET,
                "/conversations.replies",
                &json!({"channel":channel,"ts":thread,"limit":limit}),
            )
            .await?;
        if let Some(root) = page["messages"][0]["thread_ts"]
            .as_str()
            .filter(|t| Some(*t) != thread.as_deref())
        {
            thread = Some(root.to_string());
            page = api
                .request(
                    Method::GET,
                    "/conversations.replies",
                    &json!({"channel":channel,"ts":thread,"limit":limit}),
                )
                .await?;
        }
        page
    } else {
        let mut page = api
            .request(
                Method::GET,
                "/conversations.history",
                &json!({"channel":channel,"limit":limit}),
            )
            .await?;
        if let Some(items) = page["messages"].as_array_mut() {
            items.reverse()
        }
        page
    };
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let items = rows(&page["messages"]);
    let mut messages = Vec::new();
    for m in items.iter().take(limit) {
        let Some(ts) = m["ts"].as_str() else { continue };
        let created = ts
            .parse::<f64>()
            .ok()
            .and_then(|s| DateTime::from_timestamp_millis((s * 1000.) as i64))
            .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true));
        let root = m["thread_ts"].as_str().unwrap_or(ts);
        let author: String = if let Some(user) = m["user"].as_str() {
            if let Some(existing) = names.get(user) {
                existing.clone()
            } else {
                let fetched = name(api, user).await;
                names.insert(user.to_owned(), fetched.clone());
                fetched
            }
        } else {
            m["username"]
                .as_str()
                .or_else(|| m["bot_profile"]["name"].as_str())
                .unwrap_or("someone")
                .to_owned()
        };
        let files:Vec<_>=rows(&m["files"]).iter().take(20).map(|f|json!({"name":first(f,&["name","title"]).unwrap_or("file"),"url":f["permalink"]})).collect();
        let body: String = text(key, string(&m["text"])).chars().take(10000).collect();
        messages.push(json!({"id":ts,"thread":format!("{channel}:{root}"),"author":author,"text":body,"createdAt":created,"replies":m["reply_count"].as_u64().unwrap_or_default(),"files":files}));
    }
    Ok(
        json!({"channel":channel,"name":meta["name"],"thread":thread,"messages":messages,"more":page["has_more"]==true||items.len()>limit}),
    )
}
pub(super) async fn send(api: &Api<'_>, job: &Value, rendered: &str) -> Result<Value> {
    let key = required(job, "key")?;
    let target = required(job, "place")?;
    let mut location = target.split(':').skip(1);
    let raw = location
        .next()
        .ok_or_else(|| bad("missing Slack channel"))?;
    let channel = match raw.strip_prefix('#') {
        Some(name) => find(api, name).await?,
        None => raw.to_owned(),
    };
    let thread = location.next();
    let ts = &job["copy"]["message"];
    let actor = &job["message"]["author"];
    let operation = required(job, "event")?;
    let pattern = Regex::new(&format!(r"@\[{}:user:([A-Za-z0-9]+)\]", regex::escape(key))).unwrap();
    let message = pattern.replace_all(rendered, "<@$1>");
    let (path, args) = match operation {
        "message.posted" => {
            let mut args = json!({"channel":channel,"text":message,"unfurl_links":false});
            if let Some(parent) = thread {
                args["thread_ts"] = json!(parent)
            }
            if api.options["asBot"] != true {
                if let Some(name) = actor["name"].as_str() {
                    args["username"] = json!(name)
                }
                if let Some(icon) = actor["avatar"].as_str() {
                    args["icon_url"] = json!(icon)
                }
            }
            ("/chat.postMessage", args)
        }
        "message.edited" => (
            "/chat.update",
            json!({"channel":channel,"ts":ts,"text":message}),
        ),
        "message.deleted" => ("/chat.delete", json!({"channel":channel,"ts":ts})),
        "reaction.added" | "reaction.removed" => (
            if operation == "reaction.added" {
                "/reactions.add"
            } else {
                "/reactions.remove"
            },
            json!({"channel":channel,"timestamp":ts,"name":job["emoji"]}),
        ),
        _ => return Err(bad("unknown Slack operation")),
    };
    let posted = match api.request(Method::POST, path, &args).await {
        Err(e) if matches!(e.code.as_str(), "already_reacted" | "no_reaction") => {
            return Ok(json!({}));
        }
        result => result?,
    };
    if operation == "message.deleted" {
        for file in rows(&job["copy"]["files"]) {
            let _ = api
                .request(Method::POST, "/files.delete", &json!({"file":file}))
                .await;
        }
    }
    if operation != "message.posted" {
        return Ok(json!({}));
    }
    let id = required(&posted, "ts")?;
    Ok(json!({"thread":format!("{key}:{channel}:{}",thread.unwrap_or(id)),"message":id}))
}
