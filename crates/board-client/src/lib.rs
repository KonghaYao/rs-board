//! HTTP handle for a single board. Credentials are scoped to the configured board.
mod watchers;
pub use watchers::Watchers;
mod chunks;
mod directory;
mod tasks;
pub use tasks::poll_claim;
mod operations;
mod streams;
use anyhow::{Context, Result};
pub use chunks::ChunkError;
use reqwest::{Method, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{env, path::PathBuf, time::Duration};

pub fn config_dir() -> Result<PathBuf> {
    let home = env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .or_else(|| env::var_os("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .context("Cannot find the board config directory")?;
    Ok(home.join("board"))
}
/// Look up a bearer issued by the local server or already cached for this exact URL.
/// This is offline. No external login or token exchange is performed.
pub fn local_token(url: &str) -> Option<String> {
    serve_token(url).or_else(|| cached_token(url))
}
pub fn cached_token(url: &str) -> Option<String> {
    let url = url.trim_end_matches('/');
    let file = config_dir().ok()?.join("tokens").join(format!(
        "{}.json",
        &hex::encode(Sha256::digest(url.as_bytes()))[..32]
    ));
    let saved: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    if saved["expiresAt"].as_i64()? <= board_core::millis() + 300_000 {
        return None;
    }
    Some(saved["token"].as_str()?.to_owned())
}
pub fn serve_token(url: &str) -> Option<String> {
    let url = url.trim_end_matches('/');
    if !matches!(
        url::Url::parse(url).ok()?.host_str(),
        Some("127.0.0.1" | "[::1]" | "localhost")
    ) {
        return None;
    }
    let file = config_dir().ok()?.join("local").join(format!(
        "{}.json",
        &hex::encode(Sha256::digest(url.as_bytes()))[..32]
    ));
    let saved: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    if saved["url"] != url {
        return None;
    }
    Some(saved["token"].as_str()?.to_owned())
}
#[derive(Clone)]
pub struct Board {
    base: String,
    token: Option<String>,
    profile: Option<String>,
    can: Option<String>,
    client: reqwest::Client,
}
/// A post can use either a file returned by upload() or just its ID.
fn attachment_ids(fields: &mut Value, omit_empty: bool) {
    if let Some(files) = fields.get_mut("attachments").and_then(Value::as_array_mut) {
        if omit_empty && files.is_empty() {
            fields.as_object_mut().unwrap().remove("attachments");
        } else {
            for file in files {
                if file.is_object() {
                    *file = file["id"].take();
                }
            }
        }
    }
}

fn written(mut response: Value, key: &str) -> Value {
    let mut result = response[key].take();
    if response["mentions"].is_array() && result.is_object() {
        result["mentions"] = response["mentions"].take();
    }
    result
}
impl Board {
    pub fn from_env() -> Result<Self> {
        let url =
            env::var("BOARD_URL").unwrap_or_else(|_| "http://127.0.0.1:4100/api/board".into());
        let token = env::var("BOARD_TOKEN").ok().or_else(|| local_token(&url));
        let mut handle = Self::new(&url, token)?;
        handle.profile = env::var("BOARD_PROFILE").ok();
        Ok(handle)
    }
    pub fn new(url: &str, token: Option<String>) -> Result<Self> {
        url::Url::parse(url)?;
        Ok(Self {
            base: url.trim_end_matches('/').into(),
            token,
            profile: None,
            can: None,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }
    pub fn as_profile(&self, profile: &str) -> Self {
        let mut b = self.clone();
        b.profile = Some(profile.into());
        b
    }
    pub fn with_can(&self, scope: &str) -> Self {
        let mut b = self.clone();
        b.can = Some(scope.into());
        b
    }
    pub fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        // Discovery uses the exact API root. A relative endpoint always
        // starts a path segment, even if the caller omitted its first slash.
        let separator = if path.is_empty() || path.starts_with(['/', '?']) {
            ""
        } else {
            "/"
        };
        let mut r = self
            .client
            .request(method, format!("{}{separator}{path}", self.base));
        if let Some(t) = &self.token {
            r = r.bearer_auth(t)
        }
        if let Some(profile) = &self.profile {
            r = r.header("x-board-profile", profile)
        }
        if let Some(scope) = &self.can {
            r = r.header("x-board-can", scope)
        }
        r
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        decode(self.request(Method::GET, path).send().await?).await
    }
    pub async fn send(&self, path: &str, data: Value) -> Result<Value> {
        decode(self.request(Method::POST, path).json(&data).send().await?).await
    }
    pub async fn post(&self, channel: &str, text: &str) -> Result<Value> {
        self.post_with(json!({"channel":channel,"text":text})).await
    }
    pub async fn post_with(&self, mut fields: Value) -> Result<Value> {
        attachment_ids(&mut fields, true);
        Ok(written(self.send("/messages", fields).await?, "message"))
    }
    pub async fn reply_with(&self, id: &str, mut fields: Value) -> Result<Value> {
        fields["re"] = json!(id);
        self.post_with(fields).await
    }
    pub async fn reply(&self, id: &str, text: &str) -> Result<Value> {
        self.post_with(json!({"re":id,"text":text})).await
    }
    pub async fn thread(&self, id: &str) -> Result<Value> {
        self.get(&format!("/messages/{}", part(id))).await
    }
    pub async fn channel(&self, name: &str) -> Result<Value> {
        self.get(&format!("/messages?channel={}", part(name))).await
    }
    pub async fn tasks(&self, channel: &str) -> Result<Value> {
        self.get(&format!("/tasks?channel={}", part(channel))).await
    }
    pub async fn create_task(&self, channel: &str, text: &str) -> Result<Value> {
        Ok(written(
            self.create_task_with(json!({"channel":channel,"text":text}))
                .await?,
            "task",
        ))
    }
    pub async fn claim(&self, id: &str) -> Result<Claim> {
        self.claim_with(id, json!({})).await
    }
    pub async fn events(&self, after: &str, wait: Duration) -> Result<Value> {
        self.get(&format!(
            "/events?after={}&wait={}",
            part(after),
            wait.as_secs_f64()
        ))
        .await
    }
    pub async fn upload(&self, name: &str, media: &str, bytes: Vec<u8>) -> Result<Value> {
        let r = self
            .request(Method::POST, "/attachments")
            .header("content-type", media)
            .header("x-board-filename", part(name))
            .body(bytes)
            .send()
            .await?;
        Ok(decode(r).await?["attachment"].take())
    }
    pub async fn download(&self, id: &str) -> Result<Vec<u8>> {
        let response = self
            .request(Method::GET, &format!("/attachments/{}", part(id)))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(response_error(response).await);
        }
        Ok(response.bytes().await?.to_vec())
    }
}
pub use tasks::Claim;
fn part(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
async fn decode(r: Response) -> Result<Value> {
    if !r.status().is_success() {
        return Err(response_error(r).await);
    }
    Ok(r.json().await?)
}

// Attachment downloads return bytes on success but use the same board error
// envelope as JSON commands on failure.
async fn response_error(r: Response) -> anyhow::Error {
    let status = r.status();
    let mut data: Value = match r.json().await {
        Ok(data) => data,
        // A proxy or Axum's body limit can return plain text before
        // the attachment endpoint has a chance to build its JSON error.
        Err(_) if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE => {
            return board_core::Error::new(413, "too_large", "request body too large").into();
        }
        Err(err) => return err.into(),
    };
    let error = data["error"].take();
    board_core::Error::new(
        status.as_u16(),
        error["code"].as_str().unwrap_or("request_failed"),
        error["message"].as_str().unwrap_or("Request failed"),
    )
    .with(error)
    .into()
}

#[cfg(test)]
mod requests {
    use super::*;

    #[test]
    fn discovery_and_relative_paths_preserve_the_api_root() -> Result<()> {
        let host = Board::new("https://board.example", Some("test".into()))?;
        let api = Board::new("https://board.example/api/board/", None)?;
        for (client, path, expected) in [
            (&host, "messages", "/messages"),
            (&host, "/messages", "/messages"),
            (&api, "", "/api/board"),
            (&api, "?v=2", "/api/board"),
            (&api, "events", "/api/board/events"),
        ] {
            let request = client.request(Method::GET, path).build()?;
            assert_eq!(request.url().host_str(), Some("board.example"));
            assert_eq!(request.url().path(), expected);
        }
        Ok(())
    }
}
