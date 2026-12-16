//! Black-box protocol verification. All checks make real HTTP calls. The catalog
//! records only group and name; every result comes from the board under test.
use anyhow::{Context, Result, bail, ensure};
use board_client::Board;
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
};
use tokio::time::{Duration, sleep};
use uuid::Uuid;
mod access;
mod messages;
mod other;
mod sync;
mod tasks;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[derive(Clone)]
struct Ctx {
    board: Board,
    headers: BTreeMap<String, String>,
    channel: String,
    label: String,
    labels: Value,
    me: Value,
    discovery: Value,
    start: String,
    posted: Arc<Mutex<Vec<String>>>,
}

impl Ctx {
    fn header(&self, key: &str, value: &str) -> Self {
        let mut copy = self.clone();
        copy.headers.insert(key.into(), value.into());
        copy
    }
    fn can(&self, scope: &str) -> Self {
        Self {
            board: self.board.with_can(scope),
            ..self.clone()
        }
    }
    fn profile(&self, name: &str) -> Self {
        Self {
            board: self.board.as_profile(name),
            ..self.clone()
        }
    }
    fn request(&self, method: &str, path: &str) -> RequestBuilder {
        let method = if method == "POST" {
            Method::POST
        } else {
            Method::GET
        };
        let mut req = self
            .board
            .request(method, path)
            .timeout(Duration::from_secs(35));
        for (key, value) in &self.headers {
            req = req.header(key, value);
        }
        req
    }
    fn track(&self, id: &str) {
        if !id.is_empty() {
            self.posted.lock().unwrap().push(id.into());
        }
    }
    async fn send(&self, path: &str, body: Value) -> Result<(u16, Value)> {
        let request = if body.is_null() {
            self.request("GET", path)
        } else {
            self.request("POST", path).json(&body)
        };
        let response = request
            .send()
            .await
            .with_context(|| format!("request to {path}"))?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await?;
        let answer = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .with_context(|| format!("{path} returned HTTP {status}, expected JSON"))?
        };
        if (200..300).contains(&status) && !body.is_null() {
            match path {
                "/messages" => self.track(text(&answer["message"]["id"])),
                "/tasks" if body.get("re").is_none() => self.track(text(&answer["task"]["id"])),
                "/tasks/batch" => {
                    for root in rows(&answer["tasks"]) {
                        self.track(text(&root["id"]));
                    }
                }
                _ => {}
            }
        }
        Ok((status, answer))
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.post(path, Value::Null).await
    }
    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        let (status, v) = self.send(path, body).await?;
        ensure!(
            (200..300).contains(&status),
            "HTTP {status} {} on {path}: {}",
            text(&v["error"]["code"]),
            text(&v["error"]["message"])
        );
        Ok(v)
    }
    async fn expect(&self, path: &str, body: Value, status: u16, code: &str) -> Result<()> {
        let (got, v) = self.send(path, body).await?;
        let actual = text(&v["error"]["code"]);
        ensure!(
            got == status && (code.is_empty() || code == actual),
            "{path}: expected {status} {code}, got {got} {actual}"
        );
        Ok(())
    }
    async fn root(&self, message: &str) -> Result<String> {
        let got = self
            .post(
                "/messages",
                json!({"channel":self.channel,"labels":self.labels,"noSync":true,"text":message}),
            )
            .await?;
        Ok(got["message"]["id"]
            .as_str()
            .context("post lacks a message ID")?
            .to_owned())
    }
    async fn reply(&self, id: &str, message: &str) -> Result<String> {
        let got = self
            .post(
                "/messages",
                json!({"re":id,"labels":self.labels,"noSync":true,"text":message}),
            )
            .await?;
        Ok(got["message"]["id"]
            .as_str()
            .context("reply lacks a message ID")?
            .to_owned())
    }
    async fn read(&self, id: &str) -> Result<Value> {
        let mut thread = self.get(&format!("/messages/{}", enc(id))).await?;
        ensure!(thread["message"]["id"] == id, "expected message {id}");
        Ok(thread["message"].take())
    }

    // Delete only roots and replies actually created in this run, in reverse
    // order. Duplicates may occur after an idempotent retry or a raced write.
    async fn cleanup(&self) {
        let posted = std::mem::take(&mut *self.posted.lock().unwrap());
        let mut ids: HashSet<String> = posted.iter().cloned().collect();
        // A task that became ready can leave an inbox item even after its
        // thread is removed. Clean up the two readers used for the checks.
        for reader in [self.clone(), self.profile("conformance")] {
            if let Ok(page) = reader.get("/me/inbox?limit=500").await {
                for entry in rows(&page["items"]) {
                    let thread = text(&entry["thread"]);
                    if entry.get("message") == Some(&Value::Null) && ids.contains(thread) {
                        let _ = reader.post("/me/inbox/remove", json!({"id":thread})).await;
                    }
                }
            }
        }
        for id in posted.into_iter().rev() {
            if ids.remove(&id) {
                let _ = self
                    .post(&format!("/messages/{}/delete", enc(&id)), json!({}))
                    .await;
            }
        }
    }
}

async fn check(c: &Ctx, i: usize) -> Result<()> {
    match i {
        1 => ensure!(
            c.discovery["url"].is_string()
                && c.discovery["audience"].is_string()
                && c.discovery["sync"].is_array(),
            "discovery should have url, audience, and sync"
        ),
        2..=55 => return Box::pin(messages::check(c, i)).await,
        56..=82 => return Box::pin(tasks::check(c, i)).await,
        97..=102 | 123..=125 => return Box::pin(other::check(c, i)).await,
        83..=96 | 103..=122 => return Box::pin(access::check(c, i)).await,
        126..=137 => return Box::pin(sync::check(c, i)).await,
        _ => bail!("unknown protocol check {i}"),
    }
    Ok(())
}

fn record(mut entry: Value, result: Result<()>) -> Value {
    let group = text(&entry["group"]);
    if let Err(error) = result {
        let detail = format!("{error:#}");
        let optional = matches!(
            group,
            "search"
                | "schedules"
                | "tasks"
                | "inbox"
                | "typing"
                | "grants"
                | "schemas"
                | "attachments"
        );
        let skipped = detail
            .strip_prefix("skip: ")
            .map(str::to_owned)
            .or_else(|| {
                (detail.starts_with("HTTP 501 ") && optional).then(|| {
                    let message = detail
                        .split_once(": ")
                        .map_or(detail.as_str(), |(_, msg)| msg);
                    format!("not kept here: {message}")
                })
            })
            .or_else(|| {
                (group == "grants" && detail.starts_with("HTTP 400 unsupported_principal "))
                    .then(|| "this board takes no GitHub or OIDC principals in a grant".to_owned())
            });
        entry["status"] = json!(if skipped.is_some() {
            "skipped"
        } else {
            "failed"
        });
        entry["detail"] = json!(skipped.unwrap_or(detail));
    } else {
        entry["status"] = json!("passed");
    }
    entry
}

/// Run all checks under a channel, without credential discovery or a service dependency.
pub async fn run_in(url: &str, token: Option<String>, channel: &str) -> Result<Value> {
    run_for(&Board::new(url, token)?, channel).await
}

/// Probe through the caller's configured handle, including its profile and scope.
pub async fn run_for(board: &Board, channel: &str) -> Result<Value> {
    let url = board.url();
    let specs: Vec<Value> = serde_json::from_str(include_str!("checks.json"))?;
    let mut checks = Vec::with_capacity(specs.len());
    let label = Uuid::new_v4().simple().to_string()[..8].to_owned();
    let mut ctx = Ctx {
        board: board.clone(),
        channel: channel.into(),
        headers: BTreeMap::new(),
        me: Value::Null,
        discovery: Value::Null,
        labels: json!({"conformance":label}),
        label,
        start: String::new(),
        posted: Arc::new(Mutex::new(Vec::new())),
    };
    let first = match ctx.get("").await {
        Ok(answer) => {
            ctx.discovery = answer;
            check(&ctx, 1).await
        }
        Err(e) => Err(e),
    };
    checks.push(record(specs[0].clone(), first));
    if checks[0]["status"] != "passed" {
        return Ok(json!({"url":url,"checks":checks,"ok":false}));
    }
    ctx.me = ctx.get("/me").await?;
    let head = ctx
        .get(&format!("/messages?channel={}&limit=1", enc(channel)))
        .await?;
    ctx.start = text(&head["cursor"]).to_owned();
    for (n, spec) in specs.into_iter().enumerate().skip(1) {
        let result = check(&ctx, n + 1).await;
        checks.push(record(spec, result));
    }
    ctx.cleanup().await;
    let ok = checks.iter().all(|c| c["status"] != "failed");
    Ok(json!({"url":ctx.discovery["url"],"checks":checks,"ok":ok}))
}

pub async fn run(url: &str, token: Option<String>) -> Result<Value> {
    run_in(url, token, "conformance").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn the_catalog_contains_names_and_groups_only() {
        let entries: Vec<Value> = serde_json::from_str(include_str!("checks.json")).unwrap();
        assert_eq!(entries.len(), 137);
        let mut seen = HashSet::new();
        for row in &entries {
            assert_eq!(row.as_object().unwrap().len(), 2);
            let name = row["name"].as_str().unwrap();
            let group = row["group"].as_str().unwrap();
            assert!(!name.is_empty() && !group.is_empty() && seen.insert((group, name)));
        }
    }

    #[test]
    fn only_optional_features_may_be_skipped_by_a_501() {
        let unsupported = || {
            Err(anyhow::anyhow!(
                "HTTP 501 no_scheduler on /schedules: this board has no scheduler"
            ))
        };
        let result = record(json!({"group":"schedules"}), unsupported());
        assert_eq!(result["status"], "skipped");
        assert_eq!(
            result["detail"],
            "not kept here: this board has no scheduler"
        );
        assert_eq!(
            record(json!({"group":"core"}), unsupported())["status"],
            "failed"
        );
        assert_eq!(
            record(
                json!({"group":"tasks"}),
                Err(anyhow::anyhow!(
                    "HTTP 500 internal on /tasks: service failure"
                ))
            )["status"],
            "failed"
        );
    }

    #[tokio::test]
    async fn invalid_discovery_fails_before_the_first_write() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/board", server.local_addr().unwrap());
        let responder = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let request = BufReader::new(&stream)
                .lines()
                .map_while(std::result::Result::ok)
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>();
            assert_eq!(request[0], "GET /api/board HTTP/1.1");
            for header in [
                "authorization: Bearer check-token",
                "x-board-profile: qa",
                "x-board-can: read",
            ] {
                assert!(request.iter().any(|line| line == header));
            }
            let body = r#"{"audience":"incomplete"}"#;
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let board = Board::new(&url, Some("check-token".to_owned()))
            .unwrap()
            .as_profile("qa")
            .with_can("read");
        let report = run_for(&board, "probe").await.unwrap();
        responder.join().unwrap();
        assert_eq!(report["url"], url);
        assert_eq!(report["ok"], false);
        assert_eq!(rows(&report["checks"]).len(), 1);
        assert_eq!(report["checks"][0]["status"], "failed");
        assert!(text(&report["checks"][0]["detail"]).contains("discovery"));
    }
}
