//! Direct provider transports. All provider calls use the configured installation's
//! credentials. A source read never adds a sync entry or creates a board message.
use super::*;
use regex::Regex;
use reqwest::{Client, Method};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

const RETRY_AFTER_MAX_MS: u64 = 5 * 60 * 1000;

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
fn retry_after_ms(response: &reqwest::Response) -> Option<i64> {
    let raw = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    let millis = if let Ok(seconds) = raw.parse::<u64>() {
        seconds.saturating_mul(1000)
    } else {
        let when = httpdate::parse_http_date(raw).ok()?;
        when.duration_since(std::time::SystemTime::now())
            .map(|delay| delay.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0)
    };
    Some(millis.min(RETRY_AFTER_MAX_MS) as i64)
}
fn with_retry_after(error: Error, retry_after: Option<i64>) -> Error {
    match retry_after {
        Some(ms) => error.with(json!({"retryAfterMs": ms})),
        None => error,
    }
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
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()
                .map_err(network)?,
        })
    }
    async fn request(&self, method: Method, path: &str, params: &Value) -> Result<Value> {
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
        let response = request.send().await.map_err(network)?;
        let status = response.status();
        let retry_after = retry_after_ms(&response);
        if status.as_u16() == 429 {
            return Err(with_retry_after(
                err("ratelimited", "rate limited"),
                retry_after,
            ));
        }
        if status.as_u16() == 204 {
            return Ok(json!({}));
        }
        let value: Value = response.json().await.map_err(network)?;
        if let Some(error) = value["error"].as_str() {
            return Err(err(error, format!("{}: {error}", self.platform)));
        }
        if !status.is_success() || !rows(&value["errors"]).is_empty() {
            let reason = first(&value, &["message"])
                .or_else(|| value["errors"][0]["message"].as_str())
                .unwrap_or("provider error");
            return Err(with_retry_after(
                err("platform_error", format!("{}: {reason}", self.platform)),
                retry_after,
            ));
        }
        Ok(value)
    }
    async fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let mut result = self
            .request(
                Method::POST,
                "",
                &json!({"query":query,"variables":variables}),
            )
            .await?;
        Ok(result["data"].take())
    }
}
pub async fn source(key: &str, options: &Value, r: &Request) -> Result<Value> {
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
        ("slack", _) => slack::source(&api, key, target, join, limit).await,
        ("linear", false) => linear::read(&api, target, limit, r.q("after")).await,
        ("plain", false) => plain::read(&api, key, target, limit, r.q("after")).await,
        _ => Err(err(
            "unsupported",
            format!(
                "{platform} can't {} on demand",
                if join { "join channels" } else { "be read" }
            ),
        )),
    }
}

pub(crate) async fn send(job: &Value) -> Result<Value> {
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
        "slack" => slack::send(&api, job, &rendered).await,
        "github" => github::send(&api, job, &rendered).await,
        "linear" => linear::send(&api, job, &rendered).await,
        "plain" => Err(err("unsupported", "Plain is read only")),
        platform => Err(err(
            "unsupported",
            format!("unsupported provider {platform}"),
        )),
    }
}
pub(crate) use slack::text as slack_text;

/// Resolve names used by inbox reads and configured Slack routes.
pub(crate) async fn channel(key: &str, options: &Value, input: &str) -> Result<String> {
    let platform = options["platform"].as_str().unwrap_or(key);
    let input = input.strip_prefix(&format!("{key}:")).unwrap_or(input);
    if platform == "slack"
        && let Some(name) = input.strip_prefix('#')
    {
        let api = Api::new(platform, options)?;
        let found = slack::find(&api, name).await?;
        return Ok(format!("{key}:{found}"));
    }
    channel_local_normalized(key, platform, input)
}
/// Resolve channels that need no provider lookup. Provider names are resolved
/// before the write transaction, so the sync route never issues HTTP.
pub(crate) fn channel_local(key: &str, options: &Value, input: &str) -> Result<String> {
    let platform = options["platform"].as_str().unwrap_or(key);
    let input = input.strip_prefix(&format!("{key}:")).unwrap_or(input);
    channel_local_normalized(key, platform, input)
}
fn channel_local_normalized(key: &str, platform: &str, input: &str) -> Result<String> {
    if platform == "slack" && input.starts_with('#') {
        return Err(err(
            "invalid_target",
            "Slack channel names must be resolved before applying",
        ));
    }
    let name = match platform {
        "linear" => input.to_uppercase(),
        _ => input.to_owned(),
    };
    Ok(format!("{key}:{name}"))
}
/// Resolve a synced message's URL. Slack permalinks need a live provider
/// lookup; other platforms derive their links locally.
pub(crate) async fn permalink(options: &Value, copy: &Value) -> Option<String> {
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
        .await
        .ok()?;
    result["permalink"].as_str().map(str::to_owned)
}
/// Pure URL generation from local receipts, used when no network is allowed.
pub(crate) fn permalink_local(options: &Value, copy: &Value) -> Option<String> {
    let mut pieces = copy["thread"].as_str()?.split(':');
    let key = pieces.next()?;
    let platform = options["platform"].as_str().unwrap_or(key);
    if platform == "slack" {
        return None;
    }
    links::url(platform, copy)
}

pub(crate) async fn typing(options: &Value, place: &str, status: Option<&str>) -> Result<()> {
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
        )
        .await?;
    }
    Ok(())
}

async fn person(api: &Api<'_>, key: &str, id: &str) -> Option<Value> {
    let info = api
        .request(Method::GET, "/users.info", &json!({"user":id}))
        .await
        .ok()?;
    let who = &info["user"];
    let profile = &who["profile"];
    let name = first(profile, &["display_name", "real_name"])
        .or_else(|| first(who, &["real_name", "name"]))?;
    let avatar = first(profile, &["image_192", "image_72", "image_48"]);
    Some(
        json!({"id":format!("{key}:user:{id}"),"name":name,"handle":first(who,&["name"]).unwrap_or(name),"avatar":avatar,"isBot":who["is_bot"]==true}),
    )
}

/// Slack supplies user IDs on its event stream. An installation that can look
/// them up describes both the author and users mentioned in the message.
pub(crate) async fn enrich(key: &str, platform: &str, options: &Value, event: &mut Value) {
    if platform != "slack" || setting(options, "token").is_none() {
        return;
    }
    let Ok(api) = Api::new(platform, options) else {
        return;
    };
    let author = (event["author"]["isBot"] != true)
        .then(|| {
            string(&event["author"]["id"])
                .rsplit(':')
                .next()
                .map(str::to_owned)
        })
        .flatten();
    if let Some(id) = author
        && let Some(actor) = person(&api, key, &id).await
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
        .map(|m| m[1].to_owned())
        .collect();
    let mut resolved = Vec::new();
    for id in mentioned {
        if let Some(actor) = person(&api, key, &id).await {
            resolved.push(actor);
        }
    }
    if !resolved.is_empty() {
        event["mentioned"] = json!(resolved)
    }
}
