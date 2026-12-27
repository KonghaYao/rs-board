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
use std::{
    env,
    path::{Path, PathBuf},
    time::Duration,
};
pub use streams::{backoff_delay, poll_pause};
use tokio::fs as disk;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(120);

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
fn token_digest(url: &str) -> String {
    hex::encode(Sha256::digest(url.as_bytes()))[..32].to_owned()
}
async fn cached_token_from(dir: &Path, url: &str) -> Option<String> {
    let url = url.trim_end_matches('/');
    let file = dir
        .join("tokens")
        .join(format!("{}.json", token_digest(url)));
    let saved: Value = serde_json::from_slice(&disk::read(file).await.ok()?).ok()?;
    if saved["expiresAt"].as_i64()? <= board_core::millis() + 300_000 {
        return None;
    }
    Some(saved["token"].as_str()?.to_owned())
}
async fn serve_token_from(dir: &Path, url: &str) -> Option<String> {
    let url = url.trim_end_matches('/');
    if !matches!(
        url::Url::parse(url).ok()?.host_str(),
        Some("127.0.0.1" | "[::1]" | "localhost")
    ) {
        return None;
    }
    let file = dir
        .join("local")
        .join(format!("{}.json", token_digest(url)));
    let saved: Value = serde_json::from_slice(&disk::read(file).await.ok()?).ok()?;
    if saved["url"] != url {
        return None;
    }
    Some(saved["token"].as_str()?.to_owned())
}
async fn local_token_from(dir: &Path, url: &str) -> Option<String> {
    match serve_token_from(dir, url).await {
        Some(token) => Some(token),
        None => cached_token_from(dir, url).await,
    }
}
/// Look up a bearer issued by the local server or already cached for this exact URL.
/// This is offline. No external login or token exchange is performed.
///
/// Performs asynchronous file reads under the board config directory; missing,
/// unreadable or malformed files yield `None`.
pub async fn local_token(url: &str) -> Option<String> {
    local_token_from(&config_dir().ok()?, url).await
}
/// Look up a cached bearer for this exact URL, ignoring tokens within 300 seconds of expiry.
pub async fn cached_token(url: &str) -> Option<String> {
    cached_token_from(&config_dir().ok()?, url).await
}
/// Look up the bearer written by a local `vb serve`, limited to loopback URLs.
pub async fn serve_token(url: &str) -> Option<String> {
    serve_token_from(&config_dir().ok()?, url).await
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
    /// Build a handle from `BOARD_URL`, `BOARD_PROFILE` and `BOARD_TOKEN`.
    ///
    /// `BOARD_TOKEN` takes precedence. Without it, a local `vb serve` token
    /// (loopback URLs only) or a cached token with at least 300 seconds left
    /// is read asynchronously from the board config directory.
    pub async fn from_env() -> Result<Self> {
        let url =
            env::var("BOARD_URL").unwrap_or_else(|_| "http://127.0.0.1:4100/api/board".into());
        let token = match env::var("BOARD_TOKEN") {
            Ok(token) => Some(token),
            Err(_) => local_token(&url).await,
        };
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
                .connect_timeout(CONNECT_TIMEOUT)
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
    fn timed(&self, method: Method, path: &str, timeout: Duration) -> reqwest::RequestBuilder {
        self.request(method, path).timeout(timeout)
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        decode(
            self.timed(Method::GET, path, REQUEST_TIMEOUT)
                .send()
                .await?,
        )
        .await
    }
    pub async fn send(&self, path: &str, data: Value) -> Result<Value> {
        decode(
            self.timed(Method::POST, path, REQUEST_TIMEOUT)
                .json(&data)
                .send()
                .await?,
        )
        .await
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
            .timed(Method::POST, "/attachments", TRANSFER_TIMEOUT)
            .header("content-type", media)
            .header("x-board-filename", part(name))
            .body(bytes)
            .send()
            .await?;
        Ok(decode(r).await?["attachment"].take())
    }
    pub async fn download(&self, id: &str) -> Result<Vec<u8>> {
        let response = self
            .timed(
                Method::GET,
                &format!("/attachments/{}", part(id)),
                TRANSFER_TIMEOUT,
            )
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
    let body = match r.text().await {
        Ok(body) => body,
        Err(err) => return err.into(),
    };
    let mut data: Value = match serde_json::from_str(&body) {
        Ok(data) => data,
        // A proxy or Axum's body limit can return plain text before
        // the attachment endpoint has a chance to build its JSON error.
        Err(_) if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE => {
            return board_core::Error::new(413, "too_large", "request body too large").into();
        }
        // Preserve the HTTP status so retry decisions see client errors even
        // when an intermediary answers with a plain text body.
        Err(_) => {
            return board_core::Error::new(
                status.as_u16(),
                "request_failed",
                status.canonical_reason().unwrap_or("Request failed"),
            )
            .into();
        }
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

    #[test]
    fn non_streaming_requests_time_out_but_streams_keep_no_total_timeout() -> Result<()> {
        let board = Board::new("https://board.example/api/board", None)?;
        let stream = board.request(Method::GET, "events").build()?;
        assert_eq!(stream.timeout(), None);
        let json = board
            .timed(Method::GET, "/messages", REQUEST_TIMEOUT)
            .build()?;
        assert_eq!(json.timeout(), Some(&REQUEST_TIMEOUT));
        let upload = board
            .timed(Method::POST, "/attachments", TRANSFER_TIMEOUT)
            .build()?;
        assert_eq!(upload.timeout(), Some(&TRANSFER_TIMEOUT));
        Ok(())
    }
}

#[cfg(test)]
mod tokens {
    use super::*;
    use std::time::Duration;

    async fn write_json(path: &Path, value: &Value) {
        if let Some(parent) = path.parent() {
            disk::create_dir_all(parent).await.unwrap();
        }
        disk::write(path, serde_json::to_vec(value).unwrap())
            .await
            .unwrap();
    }

    fn cached_path(dir: &Path, url: &str) -> PathBuf {
        dir.join("tokens")
            .join(format!("{}.json", token_digest(url.trim_end_matches('/'))))
    }

    fn served_path(dir: &Path, url: &str) -> PathBuf {
        dir.join("local")
            .join(format!("{}.json", token_digest(url.trim_end_matches('/'))))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cached_tokens_validate_expiry_and_shape() {
        let dir = tempfile::tempdir().unwrap();
        let url = "http://127.0.0.1:4100/api/board/";
        let path = cached_path(dir.path(), url);
        assert_eq!(cached_token_from(dir.path(), url).await, None);

        let now = board_core::millis();
        write_json(&path, &json!({"token":"live","expiresAt": now + 900_000})).await;
        let token =
            tokio::time::timeout(Duration::from_secs(1), cached_token_from(dir.path(), url))
                .await
                .unwrap();
        assert_eq!(token.as_deref(), Some("live"));

        // The 300 second safety margin rejects tokens that are about to expire.
        write_json(
            &path,
            &json!({"token":"expiring","expiresAt": now + 299_000}),
        )
        .await;
        assert_eq!(cached_token_from(dir.path(), url).await, None);
        write_json(&path, &json!({"token":"expired","expiresAt": now - 1})).await;
        assert_eq!(cached_token_from(dir.path(), url).await, None);

        for value in [
            json!({"expiresAt": now + 900_000}),
            json!({"token": 7, "expiresAt": now + 900_000}),
            json!({"token": "missing expiry"}),
        ] {
            write_json(&path, &value).await;
            assert_eq!(cached_token_from(dir.path(), url).await, None);
        }

        // Malformed JSON is treated the same as a missing file.
        disk::write(&path, b"{not json").await.unwrap();
        assert_eq!(cached_token_from(dir.path(), url).await, None);
        disk::remove_file(&path).await.unwrap();
        assert_eq!(cached_token_from(dir.path(), url).await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn serve_tokens_only_match_loopback_and_their_url() {
        let dir = tempfile::tempdir().unwrap();
        for url in [
            "http://127.0.0.1:4100/api/board",
            "http://localhost:4100/api/board/",
            "http://[::1]:4100/api/board",
        ] {
            let trimmed = url.trim_end_matches('/');
            let path = served_path(dir.path(), url);
            write_json(&path, &json!({"url": trimmed, "token": "local"})).await;
            let token =
                tokio::time::timeout(Duration::from_secs(1), serve_token_from(dir.path(), url))
                    .await
                    .unwrap();
            assert_eq!(token.as_deref(), Some("local"), "{url}");
            disk::remove_file(&path).await.unwrap();
        }
        let remote = "https://board.example/api/board";
        let path = served_path(dir.path(), remote);
        write_json(&path, &json!({"url": remote, "token": "remote"})).await;
        assert_eq!(serve_token_from(dir.path(), remote).await, None);

        let local = "http://127.0.0.1:4100/api/board";
        let path = served_path(dir.path(), local);
        write_json(
            &path,
            &json!({"url": "http://127.0.0.1:4100/other", "token": "wrong"}),
        )
        .await;
        assert_eq!(serve_token_from(dir.path(), local).await, None);
        disk::write(&path, b"broken").await.unwrap();
        assert_eq!(serve_token_from(dir.path(), local).await, None);
        disk::remove_file(&path).await.unwrap();
        assert_eq!(serve_token_from(dir.path(), local).await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_token_prefers_served_credentials_then_cache() {
        let dir = tempfile::tempdir().unwrap();
        let url = "http://127.0.0.1:4100/api/board";
        let now = board_core::millis();
        write_json(
            &cached_path(dir.path(), url),
            &json!({"token":"cached","expiresAt": now + 900_000}),
        )
        .await;
        assert_eq!(
            local_token_from(dir.path(), url).await.as_deref(),
            Some("cached")
        );
        write_json(
            &served_path(dir.path(), url),
            &json!({"url": url, "token": "served"}),
        )
        .await;
        assert_eq!(
            local_token_from(dir.path(), url).await.as_deref(),
            Some("served")
        );

        // Non-loopback URLs never use the local server token.
        let remote = "https://board.example/api/board";
        write_json(
            &cached_path(dir.path(), remote),
            &json!({"token":"remote-cached","expiresAt": now + 900_000}),
        )
        .await;
        write_json(
            &served_path(dir.path(), remote),
            &json!({"url": remote, "token": "remote-served"}),
        )
        .await;
        assert_eq!(
            local_token_from(dir.path(), remote).await.as_deref(),
            Some("remote-cached")
        );
    }

    struct EnvGuard(Vec<(String, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn set(values: &[(&str, Option<&str>)]) -> Self {
            let mut saved = Vec::new();
            for (key, value) in values {
                saved.push(((*key).to_owned(), env::var_os(key)));
                match value {
                    Some(value) => unsafe { env::set_var(key, value) },
                    None => unsafe { env::remove_var(key) },
                }
            }
            Self(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => unsafe { env::set_var(&key, value) },
                    None => unsafe { env::remove_var(&key) },
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn public_token_lookup_and_from_env_use_async_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("board");
        let url = "http://127.0.0.1:4100/api/board";
        let now = board_core::millis();
        write_json(
            &served_path(&config, url),
            &json!({"url": url, "token": "served"}),
        )
        .await;
        write_json(
            &cached_path(&config, url),
            &json!({"token": "cached", "expiresAt": now + 900_000}),
        )
        .await;
        let _guard = EnvGuard::set(&[
            ("BOARD_URL", Some(url)),
            ("XDG_CONFIG_HOME", Some(dir.path().to_str().unwrap())),
            ("BOARD_TOKEN", None),
        ]);
        assert_eq!(serve_token(url).await.as_deref(), Some("served"));
        assert_eq!(local_token(url).await.as_deref(), Some("served"));
        assert_eq!(cached_token(url).await.as_deref(), Some("cached"));
        let board = Board::from_env().await.unwrap();
        assert_eq!(board.base, url);
        assert_eq!(board.token.as_deref(), Some("served"));

        disk::remove_file(served_path(&config, url)).await.unwrap();
        assert_eq!(local_token(url).await.as_deref(), Some("cached"));

        // An explicit environment token wins without touching credential files.
        disk::remove_dir_all(&config).await.unwrap();
        let _explicit = EnvGuard::set(&[("BOARD_TOKEN", Some("explicit"))]);
        let board = Board::from_env().await.unwrap();
        assert_eq!(board.token.as_deref(), Some("explicit"));
    }
}
