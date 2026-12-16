//! Direct provider transports. All provider calls use the configured installation's
//! credentials. A source read never adds a sync entry or creates a board message.
use super::*;
use regex::Regex;
use reqwest::{Method, blocking::Client};
use unicode_normalization::UnicodeNormalization;

mod files;
mod github;
pub(crate) use files::{prepare_files, upload};
mod linear;
mod plain;
mod slack;

pub(crate) fn slug(input: &str) -> String {
    let input: String = input
        .nfkd()
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .collect();
    let clean = Regex::new(r"[^a-z0-9_.-]+").unwrap();
    clean
        .replace_all(&input.to_lowercase(), "-")
        .trim_start_matches(['-', '_', '.'])
        .trim_end_matches('-')
        .to_owned()
}

pub(super) fn setting(options: &Value, key: &str) -> Option<String> {
    options[format!("{key}Env")]
        .as_str()
        .and_then(|var| std::env::var(var).ok())
        .or_else(|| options[key].as_str().map(str::to_string))
}
fn err(code: &str, why: impl Into<String>) -> Error {
    let status = match code {
        "unsupported" | "invalid_target" => 400,
        "channel_not_found" => 404,
        "ratelimited" => 429,
        "no_client"
        | "list_failed"
        | "internal_error"
        | "fatal_error"
        | "service_unavailable"
        | "request_timeout"
        | "platform_error" => 502,
        _ => 403,
    };
    Error::new(status, code, why)
}
fn network(e: reqwest::Error) -> Error {
    err(
        if e.is_timeout() {
            "request_timeout"
        } else {
            "platform_error"
        },
        e.without_url().to_string(),
    )
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn id(v: &Value) -> String {
    v.as_str()
        .map(str::to_string)
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .unwrap_or_default()
}
fn first<'a>(row: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| row[*k].as_str().filter(|s| !s.trim().is_empty()))
}
fn rows(input: &Value) -> &[Value] {
    input.as_array().map(Vec::as_slice).unwrap_or_default()
}

struct Api<'a> {
    platform: &'a str,
    options: &'a Value,
    client: Client,
}
impl<'a> Api<'a> {
    fn new(platform: &'a str, options: &'a Value) -> Result<Self> {
        Ok(Self {
            platform,
            options,
            client: Client::builder()
                .user_agent("board-rs")
                .build()
                .map_err(network)?,
        })
    }
    fn request(&self, method: Method, path: &str, params: &Value) -> Result<Value> {
        let base = self.options["api"].as_str().unwrap_or(match self.platform {
            "slack" => "https://slack.com/api",
            "github" => "https://api.github.com",
            "linear" => "https://api.linear.app/graphql",
            "plain" => "https://core-api.uk.plain.com/graphql/v1",
            _ => return Err(err("unsupported", "unknown provider")),
        });
        let token = setting(self.options, "token").ok_or_else(|| {
            err(
                "no_client",
                format!("no {} client configured", self.platform),
            )
        })?;
        let mut request = self.client.request(
            method.clone(),
            format!("{}{path}", base.trim_end_matches('/')),
        );
        request = if self.platform == "linear" && !token.starts_with("lin_oauth_") {
            request.header("authorization", token)
        } else {
            request.bearer_auth(token)
        };
        if method == Method::GET {
            request = request.query(params)
        } else if !params.is_null() {
            request = request.json(params)
        }
        let response = request.send().map_err(network)?;
        let status = response.status();
        if status.as_u16() == 429 {
            return Err(err("ratelimited", "rate limited"));
        }
        if status.as_u16() == 204 {
            return Ok(json!({}));
        }
        let value: Value = response.json().map_err(network)?;
        if let Some(error) = value["error"].as_str() {
            return Err(err(error, format!("{}: {error}", self.platform)));
        }
        if !status.is_success() || !rows(&value["errors"]).is_empty() {
            let reason = first(&value, &["message"])
                .or_else(|| value["errors"][0]["message"].as_str())
                .unwrap_or("provider error");
            return Err(err(
                "platform_error",
                format!("{}: {reason}", self.platform),
            ));
        }
        Ok(value)
    }
    fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let mut result = self.request(
            Method::POST,
            "",
            &json!({"query":query,"variables":variables}),
        )?;
        Ok(result["data"].take())
    }
}
pub fn source(key: &str, options: &Value, r: &Request) -> Result<Value> {
    let platform = options["platform"].as_str().unwrap_or(key);
    let join = r.method == "POST";
    let target = if join {
        required(&r.body, "target")?
    } else {
        required(&r.query, "target")?
    };
    let limit = r
        .q("limit")
        .unwrap_or("50")
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=200).contains(n))
        .ok_or_else(|| bad("limit must be 1 to 200"))?;
    let api = Api::new(platform, options)?;
    match (platform, join) {
        ("slack", _) => slack::source(&api, key, target, join, limit),
        ("linear", false) => linear::read(&api, target, limit, r.q("after")),
        ("plain", false) => plain::read(&api, key, target, limit, r.q("after")),
        _ => Err(err(
            "unsupported",
            format!(
                "{platform} can't {} on demand",
                if join { "join channels" } else { "be read" }
            ),
        )),
    }
}

pub(crate) fn send(job: &Value) -> Result<Value> {
    let options = &job["options"];
    let api = Api::new(required(job, "platform")?, options)?;
    let msg = &job["message"];
    let name =
        first(&msg["author"], &["name", "handle"]).unwrap_or_else(|| string(&msg["by"]["actor"]));
    let text = string(&msg["text"]);
    let mut rendered = if api.platform == "slack" && options["asBot"] != true {
        String::from(text)
    } else {
        let sep = if ["#", "- ", "> ", "```"]
            .iter()
            .any(|pre| text.starts_with(pre))
        {
            "\n"
        } else {
            " "
        };
        format!("**{name}**:{sep}{text}")
    };
    if api.platform != "slack"
        || job["noteFiles"] == true
        || job["copy"].get("files").is_some_and(Value::is_null)
    {
        for (n, file) in rows(&msg["attachments"]).iter().enumerate() {
            if n == 0 {
                rendered.push('\n')
            }
            rendered.push_str(&format!(
                "\n📎 {} ({}, on the board: #{})",
                string(&file["name"]),
                files::size(file["size"].as_u64().unwrap_or_default()),
                string(&msg["id"])
            ));
        }
    } else if text.trim().is_empty() {
        rendered = rows(&msg["attachments"])
            .iter()
            .map(|file| string(&file["name"]))
            .collect::<Vec<_>>()
            .join(", ");
    }
    match api.platform {
        "slack" => slack::send(&api, job, &rendered),
        "github" => github::send(&api, job, &rendered),
        "linear" => linear::send(&api, job, &rendered),
        "plain" => Err(err("unsupported", "Plain is read only")),
        platform => Err(err(
            "unsupported",
            format!("unsupported provider {platform}"),
        )),
    }
}
pub(crate) use slack::text as slack_text;

/// Resolve names used by inbox reads and configured Slack routes.
pub(crate) fn channel(key: &str, options: &Value, input: &str) -> Result<String> {
    let platform = options["platform"].as_str().unwrap_or(key);
    let input = input.strip_prefix(&format!("{key}:")).unwrap_or(input);
    let name = match (platform, input.strip_prefix('#')) {
        ("slack", Some(name)) => slack::find(&Api::new(platform, options)?, name)?,
        ("linear", _) => input.to_uppercase(),
        _ => input.to_owned(),
    };
    Ok(format!("{key}:{name}"))
}
pub(crate) fn permalink(options: &Value, copy: &Value) -> Option<String> {
    let mut pieces = copy["thread"].as_str()?.split(':');
    let key = pieces.next()?;
    let platform = options["platform"].as_str().unwrap_or(key);
    if platform != "slack" {
        return links::url(platform, copy);
    }
    let channel = pieces.next()?;
    let ts = copy["message"].as_str()?;
    let result = Api::new(platform, options)
        .ok()?
        .request(
            Method::GET,
            "/chat.getPermalink",
            &json!({"channel":channel,"message_ts":ts}),
        )
        .ok()?;
    result["permalink"].as_str().map(str::to_owned)
}

pub(crate) fn typing(options: &Value, place: &str, status: Option<&str>) -> Result<()> {
    let mut pieces = place.split(':');
    let platform = options["platform"]
        .as_str()
        .unwrap_or_else(|| pieces.next().unwrap_or_default());
    if platform == "slack" {
        let mut parts = place.split(':').skip(1);
        let channel = parts.next().ok_or_else(|| bad("missing channel"))?;
        let thread = parts.next().ok_or_else(|| bad("missing thread"))?;
        let api = Api::new(platform, options)?;
        api.request(
            Method::POST,
            "/assistant.threads.setStatus",
            &json!({"channel_id":channel,"thread_ts":thread,"status":status.unwrap_or("Typing…")}),
        )?;
    }
    Ok(())
}

/// Slack supplies user IDs on its event stream. An installation that can look
/// them up describes both the author and users mentioned in the message.
pub(crate) fn enrich(key: &str, platform: &str, options: &Value, event: &mut Value) {
    if platform != "slack" || setting(options, "token").is_none() {
        return;
    }
    let Ok(api) = Api::new(platform, options) else {
        return;
    };
    let person = |id: &str| -> Option<Value> {
        let info = api
            .request(Method::GET, "/users.info", &json!({"user":id}))
            .ok()?;
        let who = &info["user"];
        let profile = &who["profile"];
        let name = first(profile, &["display_name", "real_name"])
            .or_else(|| first(who, &["real_name", "name"]))?;
        let avatar = first(profile, &["image_192", "image_72", "image_48"]);
        Some(
            json!({"id":format!("{key}:user:{id}"),"name":name,"handle":first(who,&["name"]).unwrap_or(name),"avatar":avatar,"isBot":who["is_bot"]==true}),
        )
    };
    if event["author"]["isBot"] != true
        && let Some(id) = string(&event["author"]["id"]).rsplit(':').next()
        && let Some(actor) = person(id)
    {
        event["author"] = actor;
    }
    let pattern = Regex::new(&format!(
        r"@\[{}:user:([A-Za-z0-9_]+)\]",
        regex::escape(key)
    ))
    .unwrap();
    let mut users = std::collections::BTreeSet::new();
    let mentioned: Vec<_> = pattern
        .captures_iter(string(&event["text"]))
        .filter(|m| users.insert(m[1].to_owned()))
        .take(50)
        .filter_map(|m| person(&m[1]))
        .collect();
    if !mentioned.is_empty() {
        event["mentioned"] = json!(mentioned)
    }
}
