//! Exercise real request serialization against a loopback provider, never a
//! live third-party API. Responses are consumed in order.
use board_core::{Error, Request, Result, State};
use board_sync::{
    Resolution, Typing, Webhook, apply_follow_up, deliver, deliver_with_files, handle, lease,
    observe, prepare_read, settle,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::BTreeMap;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

type Calls = Vec<(String, Value)>;

enum Body {
    Json(String),
    Raw(Vec<u8>),
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Body,
    headers: Vec<(&'static str, String)>,
}
impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: 200,
            content_type: "application/json",
            body: Body::Json(value.to_string()),
            headers: Vec::new(),
        }
    }
    fn status(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: Body::Json(value.to_string()),
            headers: Vec::new(),
        }
    }
    fn raw(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            content_type,
            body: Body::Raw(body.into()),
            headers: Vec::new(),
        }
    }
    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

async fn serve_replies(replies: Vec<Reply>) -> (String, JoinHandle<Calls>) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", server.local_addr().unwrap());
    let address = api.clone();
    let worker = tokio::spawn(async move {
        let mut requests = Vec::new();
        for reply in replies {
            let (stream, _) = server.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut input = BufReader::new(read_half);
            let mut request = String::new();
            input.read_line(&mut request).await.unwrap();
            let mut size = 0usize;
            let mut authorized = false;
            loop {
                let mut header = String::new();
                input.read_line(&mut header).await.unwrap();
                if header.trim().is_empty() {
                    break;
                }
                let (k, v) = header.split_once(':').unwrap();
                match k.to_ascii_lowercase().as_str() {
                    "content-length" => size = v.trim().parse().unwrap(),
                    "authorization" => {
                        authorized = matches!(v.trim(), "Bearer testing" | "testing")
                    }
                    _ => {}
                }
            }
            assert_eq!(authorized, !request.starts_with("POST /upload "));
            let mut body = vec![0; size];
            input.read_exact(&mut body).await.unwrap();
            let value = if size > 0 {
                serde_json::from_slice(&body)
                    .unwrap_or_else(|_| json!(String::from_utf8(body).unwrap()))
            } else {
                Value::Null
            };
            requests.push((
                request.trim_end().trim_end_matches(" HTTP/1.1").into(),
                value,
            ));
            let data = match reply.body {
                Body::Json(text) => text.replace("PROVIDER", &address).into_bytes(),
                Body::Raw(bytes) => bytes,
            };
            let reason = match reply.status {
                200 => "OK",
                204 => "No Content",
                404 => "Not Found",
                428 => "Precondition Required",
                429 => "Too Many Requests",
                500 => "Internal Server Error",
                _ => "Status",
            };
            let mut head = format!(
                "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
                reply.status,
                reply.content_type,
                data.len(),
            );
            for (name, value) in &reply.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("Connection: close\r\n\r\n");
            let _ = write_half.write_all(head.as_bytes()).await;
            let _ = write_half.write_all(&data).await;
            let _ = write_half.shutdown().await;
        }
        requests
    });
    (api, worker)
}

async fn serve(responses: Vec<Value>) -> (String, JoinHandle<Calls>) {
    serve_replies(responses.into_iter().map(Reply::json).collect()).await
}

fn configured(platform: &str, api: &str) -> State {
    let mut s = State::default();
    s.extra.providers = json!({"work":{"platform":platform,"token":"testing","api":api}});
    s
}

async fn resolve(s: &State, request: &Request) -> Result<Value> {
    let read = prepare_read(s, request)?
        .ok_or_else(|| Error::new(404, "not_found", "no provider read"))?;
    match read.resolve(request).await? {
        Resolution::Value(value) => Ok(value),
        Resolution::FollowUp(_) => panic!("expected a resolved value"),
    }
}

fn synced_state(
    platform: &str,
    api: &str,
    target: &str,
    thread: &str,
    message: &str,
) -> (State, String) {
    let mut s = configured(platform, api);
    let post =
        Request::new("POST", "/messages").with_body(json!({"channel":"chat","text":"hello"}));
    let msg = board_messages::post(&mut s, &post).unwrap();
    let id = msg["id"].as_str().unwrap().to_owned();
    let local = s.messages[&id].thread.clone();
    s.extra.sync["threads"][&local]["targets"] = json!([target]);
    s.extra.sync["threads"][&local]["external"] = json!({});
    s.extra.sync["copies"][&id][target] = json!({"thread":thread,"message":message});
    (s, id)
}

fn slack_signed(id: &str, event: Value) -> Request {
    let mut incoming =
        Request::new("POST", "/webhooks/work").with_body(json!({"event_id":id,"event":event}));
    incoming.raw = serde_json::to_vec(&incoming.body).unwrap();
    let time = board_core::millis() / 1000;
    let mut mac = Hmac::<Sha256>::new_from_slice(b"callback").unwrap();
    mac.update(format!("v0:{time}:").as_bytes());
    mac.update(&incoming.raw);
    incoming.headers = json!({
        "x-slack-request-timestamp":time.to_string(),
        "x-slack-signature":format!("v0={}",hex::encode(mac.finalize().into_bytes())),
    });
    incoming
}

#[tokio::test]
async fn slack_source_resolves_names_orders_history_and_names_users_once() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"channels":[{"name":"team","id":"C1"}]}),
        json!({"ok":true,"channel":{"id":"C1","name":"team","is_member":true}}),
        json!({"ok":true,"messages":[
            {"ts":"2.000001","text":"latest","user":"U1"},
            {"ts":"1.000001","text":"ping <@U2>","user":"U1","reply_count":2,"files":[{"name":"pic.jpg","permalink":"https://example.invalid/file"}]}
        ],"has_more":true}),
        json!({"ok":true,"user":{"id":"U1","real_name":"Ada Lovelace"}}),
    ])
    .await;
    let s = configured("slack", &api);
    let answer = resolve(
        &s,
        &Request::new("GET", "/sources/work/read?target=%23team&limit=2"),
    )
    .await
    .unwrap();
    assert_eq!(answer["messages"][0]["author"], "Ada Lovelace");
    assert_eq!(answer["messages"][0]["text"], "ping @[work:user:U2]");
    assert_eq!(answer["messages"][0]["thread"], "C1:1.000001");
    assert_eq!(answer["messages"][0]["replies"], 2);
    assert_eq!(answer["messages"][0]["files"][0]["name"], "pic.jpg");
    assert_eq!(answer["more"], true);
    assert!(s.messages.is_empty());
    let requests = worker.await.unwrap();
    for (index, path) in [
        "conversations.list",
        "conversations.info",
        "conversations.history",
        "users.info",
    ]
    .iter()
    .enumerate()
    {
        assert!(requests[index].0.starts_with(&format!("GET /{path}?")))
    }
}

#[tokio::test]
async fn slack_reads_never_join_and_join_reports_existing_membership() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"channel":{"id":"C1","is_member":false}}),
        json!({"ok":true,"channel":{"id":"C1","is_member":false}}),
        json!({"ok":true}),
        json!({"ok":true,"channel":{"id":"C1","is_member":true}}),
    ])
    .await;
    let mut s = configured("slack", &api);
    let join = Request::new("POST", "/sources/work/join").with_body(json!({"target":"C1"}));
    assert_eq!(resolve(&s, &join).await.unwrap_err().code, "join_disabled");
    s.extra.providers["work"]["join"] = json!(true);
    let read = Request::new("GET", "/sources/work/read?target=C1");
    assert_eq!(resolve(&s, &read).await.unwrap_err().code, "not_in_channel");
    assert_eq!(resolve(&s, &join).await.unwrap()["joined"], true);
    assert_eq!(resolve(&s, &join).await.unwrap()["joined"], false);
    assert_eq!(
        worker.await.unwrap()[2],
        ("POST /conversations.join".into(), json!({"channel":"C1"}))
    );
}

#[tokio::test]
async fn direct_slack_and_github_calls_preserve_reply_location() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"ts":"2.0001"}),
        json!({"id":45}),
        json!({"id":46}),
        json!({"id":47}),
    ])
    .await;
    let mut job = json!({"event":"message.posted","key":"chat","platform":"slack","place":"chat:C1:1.0001",
        "options":{"token":"testing","api":api},"message":{"text":"ping @[chat:user:U2]","author":{"name":"Ada"}}});
    assert_eq!(
        deliver(&job).await.unwrap(),
        json!({"thread":"chat:C1:1.0001","message":"2.0001"})
    );
    job["platform"] = json!("github");
    job["key"] = json!("git");
    job["place"] = json!("git:org/repo:10:rc:41");
    job["message"]["text"] = json!("looks good");
    let sent = deliver(&job).await.unwrap();
    assert_eq!(
        sent,
        json!({"thread":"git:org/repo:10:rc:41","message":"45"})
    );
    job["copy"] = sent;
    job["event"] = json!("message.edited");
    deliver(&job).await.unwrap();
    job["event"] = json!("reaction.added");
    job["emoji"] = json!("heart");
    deliver(&job).await.unwrap();
    let requests = worker.await.unwrap();
    assert_eq!(requests[0].0, "POST /chat.postMessage");
    assert_eq!(requests[0].1["thread_ts"], "1.0001");
    assert_eq!(requests[0].1["text"], "ping <@U2>");
    assert_eq!(
        requests[1].0,
        "POST /repos/org/repo/pulls/10/comments/41/replies"
    );
    assert_eq!(requests[1].1["body"], "**Ada**: looks good");
    assert_eq!(requests[2].0, "PATCH /repos/org/repo/pulls/comments/45");
    assert_eq!(
        requests[3],
        (
            "POST /repos/org/repo/pulls/comments/45/reactions".into(),
            json!({"content":"heart"})
        )
    );
}

#[tokio::test]
async fn linear_pages_comments_oldest_first_and_plain_returns_the_timeline_cursor() {
    let (api, worker) = serve(vec![
        json!({"data":{"issue":{"identifier":"ENG-8","title":"Reproduce","url":"https://example.invalid/ENG-8","comments":{"nodes":[{"id":"b","createdAt":"2026-01-02","body":"second"},{"id":"a","createdAt":"2026-01-01","body":"first"}],"pageInfo":{"hasNextPage":false}}}}}),
        json!({"data":{"threadByRef":{"id":"th_1","ref":"T-1","title":"Customer","timelineEntries":{"edges":[{"node":{"id":"e","timestamp":{"iso8601":"2026-12-01"},"entry":{"chat":"Hi"}}}],"pageInfo":{"hasNextPage":true,"endCursor":"cursor"}}}}}),
    ])
    .await;
    let linear = configured("linear", &api);
    let request = Request::new("GET", "/sources/work/read?target=ENG-8&limit=1");
    let result = resolve(&linear, &request).await.unwrap();
    assert_eq!(result["messages"][0]["replies"], 2);
    assert_eq!(result["messages"][1]["text"], "first");
    assert_eq!(result["next"], "1");
    let mut plain = configured("plain", &api);
    plain.extra.providers["work"]["workspaceId"] = json!("w_1");
    let request = Request::new("GET", "/sources/work/read?target=T-1");
    let result = resolve(&plain, &request).await.unwrap();
    assert_eq!(result["messages"][1]["text"], "Hi");
    assert_eq!(result["next"], "cursor");
    let requests = worker.await.unwrap();
    assert_eq!(requests[0].1["variables"]["id"], "ENG-8");
    assert_eq!(requests[1].1["variables"]["ref"], "T-1");
}

#[tokio::test]
async fn slack_attachment_upload_has_its_own_lease_and_never_reposts_the_message() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"ts":"10.001"}),
        json!({"ok":true,"upload_url":"PROVIDER/upload","file_id":"F007"}),
        json!({"ok":true}),
        json!({"ok":true,"files":[{"id":"F007"}]}),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    let key = "f_1";
    s.attachments.insert(
        key.into(),
        board_core::Attachment {
            id: key.into(),
            name: "run.log".into(),
            media_type: "text/plain".into(),
            size: 5,
            ..Default::default()
        },
    );
    s.extra.uploaded_by[key] = json!(Request::default().principal());
    let post = Request::new("POST", "/messages")
        .with_body(json!({"channel":"chat","text":"trace","attachments":[key]}));
    let msg = board_messages::post(&mut s, &post).unwrap();
    observe(&mut s, &post, 0).unwrap();
    let text = lease(&mut s).unwrap();
    let none = BTreeMap::new();
    let text_result = deliver_with_files(&text, &none).await;
    settle(&mut s, &text, text_result).unwrap();
    let files = lease(&mut s).unwrap();
    assert_eq!(files["event"], "files");
    assert_eq!(
        deliver_with_files(&files, &none).await.unwrap_err().status,
        400
    );
    let mut payload = BTreeMap::new();
    payload.insert(key.to_owned(), b"trace".to_vec());
    let uploaded = deliver_with_files(&files, &payload).await;
    settle(&mut s, &files, uploaded).unwrap();
    assert!(lease(&mut s).is_none());
    let calls = worker.await.unwrap();
    assert!(calls[1].0.contains("filename=run.log.txt"));
    assert_eq!(calls[2], ("POST /upload".into(), json!("trace")));
    assert_eq!(calls[3].1["thread_ts"], "10.001");
    assert_eq!(calls[3].1["files"][0]["title"], "run.log");
    let id = msg["id"].as_str().unwrap();
    assert_eq!(
        s.extra.sync["copies"][id]["work:C1"]["files"],
        json!(["F007"])
    );
}

#[tokio::test]
async fn slack_upload_429_retry_after_is_exposed_and_settled() {
    let (api, worker) = serve_replies(vec![
        Reply::json(json!({"ok":true,"upload_url":"PROVIDER/upload","file_id":"F007"})),
        Reply::status(429, json!({"ok":false})).header("Retry-After", "17"),
    ])
    .await;
    let job = json!({
        "event":"files","key":"work","platform":"slack","place":"work:C1:10.001","attempt":0,
        "lease":"lease-1",
        "options":{"token":"testing","api":api},
        "message":{"text":"trace","author":{"name":"Ada"},"attachments":[{"id":"f_1","name":"run.log","type":"text/plain"}]},
        "copy":{"thread":"work:C1:10.001","message":"10.001"}
    });
    let mut payload = BTreeMap::new();
    payload.insert("f_1".to_owned(), b"trace".to_vec());
    let error = deliver_with_files(&job, &payload).await.unwrap_err();
    assert_eq!(error.status, 429);
    assert_eq!(error.code, "ratelimited");
    assert_eq!(error.details.as_ref(), &json!({"retryAfterMs": 17000}));
    let calls = worker.await.unwrap();
    assert_eq!(calls[1].0, "POST /upload");

    let mut s = State::default();
    s.extra.sync = json!({"outbox":[{
        "lease":"lease-1","event":"files","id":"f_1","target":"work:C1","attempt":0,"until":0
    }]});
    settle(&mut s, &job, Err(error)).unwrap();
    let until = s.extra.sync["outbox"][0]["until"].as_i64().unwrap();
    let delay = until - board_core::millis();
    assert!((16_000..=17_000).contains(&delay), "delay={delay}");
}

#[tokio::test]
async fn deliver_with_files_degrades_to_an_edited_note_after_retries_are_exhausted() {
    let (api, worker) = serve(vec![
        json!({"ok":false,"error":"upload_failed"}),
        json!({"ok":true}),
    ])
    .await;
    let job = json!({
        "event":"files","key":"work","platform":"slack","place":"work:C1:10.001","attempt":4,
        "options":{"token":"testing","api":api},
        "message":{"text":"trace","author":{"name":"Ada"},"attachments":[{"id":"f_1","name":"run.log","type":"text/plain"}]},
        "copy":{"thread":"work:C1:10.001","message":"10.001"}
    });
    let mut payload = BTreeMap::new();
    payload.insert("f_1".to_owned(), b"trace".to_vec());
    assert_eq!(
        deliver_with_files(&job, &payload).await.unwrap(),
        Value::Null
    );
    let calls = worker.await.unwrap();
    assert!(calls[0].0.starts_with("GET /files.getUploadURLExternal?"));
    assert!(calls[0].0.contains("filename=run.log.txt"));
    assert_eq!(calls[1].0, "POST /chat.update");
    assert_eq!(calls[1].1["channel"], "C1");
    assert_eq!(calls[1].1["ts"], "10.001");
    assert!(calls[1].1["text"].as_str().unwrap().contains("run.log"));
}

#[tokio::test]
async fn slack_download_normalizes_dotfile_and_typing_uses_the_received_thread() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}}),
        json!({"body":"example"}),
        json!({"ok":true}),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let incoming = slack_signed(
        "test-1",
        json!({"type":"message","channel":"C1","user":"U1","ts":"1.0001","text":"",
        "files":[{"id":"F3","name":".file.json","mimetype":"application/json","url_private":format!("{api}/file")}]}),
    );
    let mut pending = Webhook::read(&s, &incoming, "work").unwrap();
    let before = s.clone();
    pending.prepare().await.unwrap();
    assert_eq!(s, before);
    assert_eq!(pending.files().len(), 1);
    let (stored, data) = pending.files().iter().next().unwrap();
    assert_eq!(data, br#"{"body":"example"}"#);
    let stored = stored.clone();
    pending.apply(&mut s).unwrap();
    let mut duplicate = Webhook::read(&s, &incoming, "work").unwrap();
    duplicate.prepare().await.unwrap();
    assert!(duplicate.files().is_empty());
    duplicate.apply(&mut s).unwrap();
    assert_eq!(s.attachments[&stored].name, "file.json");
    let msg = s.messages.values().next().unwrap();
    assert_eq!(msg.attachments[0].id, stored);
    assert_eq!(msg.author.as_ref().unwrap().name, "Ada Lovelace");
    let path = format!("/messages/{}/typing", msg.id);
    let typing = Request::new("POST", &path).with_body(json!({"status":"running tests…"}));
    assert_eq!(
        Typing::new(&s, &typing).send().await,
        json!({"targets":["work:C1:1.0001"]})
    );
    let calls = worker.await.unwrap();
    assert_eq!(calls[1].0, "GET /file");
    assert_eq!(
        calls[2].1,
        json!({"channel_id":"C1","thread_ts":"1.0001","status":"running tests…"})
    );
}

#[tokio::test]
async fn webhook_prepare_downloads_bytes_but_failed_store_writes_skip_apply() {
    let (api, worker) = serve_replies(vec![
        Reply::json(json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}})),
        Reply::raw(200, "application/octet-stream", b"hello".to_vec()),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let incoming = slack_signed(
        "stage-1",
        json!({"type":"message","channel":"C1","user":"U1","ts":"2.0001","text":"see file",
        "files":[{"id":"F5","name":"report.txt","size":5,"mimetype":"text/plain","url_private":format!("{api}/file")}]}),
    );
    let before = s.clone();
    let mut prepared = Webhook::read(&s, &incoming, "work").unwrap();
    prepared.prepare().await.unwrap();
    assert_eq!(s, before);
    assert!(s.messages.is_empty());
    assert!(s.attachments.is_empty());
    assert_eq!(prepared.files().len(), 1);
    assert_eq!(prepared.files().values().next().unwrap(), b"hello");
    // Simulate an attachment store write failing before the caller applies.
    let saved = prepared
        .files()
        .iter()
        .try_for_each(|(_, bytes)| -> Result<()> {
            assert_eq!(bytes, b"hello");
            Err(Error::new(
                507,
                "insufficient_storage",
                "attachment write failed",
            ))
        });
    assert!(saved.is_err());
    drop(prepared);
    assert_eq!(s, before);
    let calls = worker.await.unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, "GET /file");
}

#[tokio::test]
async fn webhook_prepare_resolves_named_slack_channels_before_apply() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"channels":[{"name":"team","id":"C1"}]}),
        json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}}),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"#team":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let incoming = slack_signed(
        "named-1",
        json!({"type":"message","channel":"C1","user":"U1","ts":"3.0001","text":"hello"}),
    );
    let mut webhook = Webhook::read(&s, &incoming, "work").unwrap();
    webhook.prepare().await.unwrap();
    assert!(s.messages.is_empty());
    webhook.apply(&mut s).unwrap();
    let msg = s.messages.values().next().unwrap();
    assert_eq!(msg.channel, "chat");
    let calls = worker.await.unwrap();
    assert!(calls[0].0.starts_with("GET /conversations.list?"));
    assert!(calls[1].0.starts_with("GET /users.info?"));
}

#[tokio::test]
async fn webhook_download_failures_become_notes_without_attachment_metadata() {
    let (api, worker) = serve_replies(vec![
        Reply::json(json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}})),
        Reply::raw(404, "application/json", b"{}".to_vec()),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let incoming = slack_signed(
        "bad-file-1",
        json!({"type":"message","channel":"C1","user":"U1","ts":"4.0001","text":"",
        "files":[{"id":"F6","name":"bad.txt","size":10,"mimetype":"text/plain","url_private":format!("{api}/bad")}]}),
    );
    let mut webhook = Webhook::read(&s, &incoming, "work").unwrap();
    webhook.prepare().await.unwrap();
    assert!(webhook.files().is_empty());
    webhook.apply(&mut s).unwrap();
    assert!(s.attachments.is_empty());
    let msg = s.messages.values().next().unwrap();
    assert!(msg.attachments.is_empty());
    assert!(msg.text.starts_with("📎 bad.txt (10 B) didn't come over: "));
    assert!(msg.text.contains("404"));
    worker.await.unwrap();
}

#[tokio::test]
async fn webhook_download_aborts_streams_over_25_mib_and_records_a_note() {
    let oversized = vec![b'x'; 25 * 1024 * 1024 + 1];
    let (api, worker) = serve_replies(vec![
        Reply::json(json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}})),
        Reply::raw(200, "application/octet-stream", oversized),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let incoming = slack_signed(
        "huge-file-1",
        json!({"type":"message","channel":"C1","user":"U1","ts":"5.0001","text":"",
        "files":[{"id":"F7","name":"huge.bin","mimetype":"application/octet-stream","url_private":format!("{api}/huge")}]}),
    );
    let mut webhook = Webhook::read(&s, &incoming, "work").unwrap();
    webhook.prepare().await.unwrap();
    assert!(webhook.files().is_empty());
    webhook.apply(&mut s).unwrap();
    assert!(s.attachments.is_empty());
    let msg = s.messages.values().next().unwrap();
    assert!(msg.attachments.is_empty());
    assert_eq!(msg.text, "📎 huge.bin didn't come over: over 25 MB");
    worker.await.unwrap();
}

#[tokio::test]
async fn provider_read_resolves_named_channel_into_a_local_follow_up() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"channels":[{"name":"team","id":"C1"}]}),
    ])
    .await;
    let mut s = configured("slack", &api);
    let seed = Request::new("POST", "/inbox/work").with_body(json!({"events":[
        {"id":"n1","event":{"kind":"message","channel":"work:C1","thread":"work:C1:1","subthread":null,"message":"1","text":"hi","author":{}}}
    ]}));
    handle(&mut s, &seed).unwrap();
    let request = Request::new("GET", "/inbox/work?channel=%23team");
    let read = prepare_read(&s, &request).unwrap().unwrap();
    let before = s.clone();
    let follow = match read.resolve(&request).await.unwrap() {
        Resolution::FollowUp(request) => request,
        Resolution::Value(_) => panic!("expected a follow-up request"),
    };
    assert_eq!(follow.method, "GET");
    assert_eq!(follow.path, "/inbox/work");
    assert_eq!(follow.query["channel"], json!("work:C1"));
    assert_eq!(s, before);
    let calls = worker.await.unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("GET /conversations.list?"));
    assert!(prepare_read(&s, &follow).unwrap().is_none());
    let mut committed = s.clone();
    let history = apply_follow_up(&mut committed, &follow).unwrap();
    assert_eq!(history["events"].as_array().unwrap().len(), 1);
    assert_eq!(history["events"][0]["channel"], "work:C1");
    assert_eq!(s, before);
}

#[tokio::test]
async fn provider_read_network_failure_leaves_state_untouched() {
    let (api, worker) = serve(vec![json!({"ok":true,"channels":[]})]).await;
    let mut s = configured("slack", &api);
    let seed = Request::new("POST", "/inbox/work").with_body(json!({"events":[
        {"id":"n1","event":{"kind":"message","channel":"work:C1","thread":"work:C1:1","subthread":null,"message":"1","text":"hi","author":{}}}
    ]}));
    handle(&mut s, &seed).unwrap();
    let request = Request::new("GET", "/inbox/work?channel=%23missing");
    assert_eq!(handle(&mut s, &request).unwrap_err().status, 501);
    let before = s.clone();
    let read = prepare_read(&s, &request).unwrap().unwrap();
    let error = match read.resolve(&request).await {
        Ok(_) => panic!("expected a resolution error"),
        Err(error) => error,
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "bad_request");
    assert!(error.message.contains("can't resolve inbox channel"));
    assert_eq!(s, before);
    assert_eq!(worker.await.unwrap().len(), 1);
}

#[tokio::test]
async fn synced_slack_targets_resolve_permalinks_through_chat_get_permalink() {
    let (api, worker) = serve(vec![json!({
        "ok":true,
        "permalink":"https://workspace.slack.com/archives/C1/p20001"
    })])
    .await;
    let (s, id) = synced_state("slack", &api, "work:C1", "work:C1:2.0001", "2.0001");
    let request = Request::new("GET", &format!("/messages/{id}/sync"));
    let answer = resolve(&s, &request).await.unwrap();
    assert_eq!(answer["targets"][0]["key"], "work");
    assert_eq!(answer["targets"][0]["thread"], "work:C1:2.0001");
    assert_eq!(
        answer["targets"][0]["url"],
        "https://workspace.slack.com/archives/C1/p20001"
    );
    let calls = worker.await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        "GET /chat.getPermalink?channel=C1&message_ts=2.0001"
    );
    assert!(calls[0].1.is_null());
}

#[tokio::test]
async fn synced_slack_permalink_failure_leaves_the_url_null() {
    let (api, worker) = serve(vec![json!({"ok":false,"error":"invalid_auth"})]).await;
    let (s, id) = synced_state("slack", &api, "work:C1", "work:C1:2.0001", "2.0001");
    let request = Request::new("GET", &format!("/messages/{id}/sync"));
    let answer = resolve(&s, &request).await.unwrap();
    assert_eq!(answer["targets"][0]["target"], "work:C1");
    assert_eq!(answer["targets"][0]["message"], "2.0001");
    assert!(answer["targets"][0]["url"].is_null());
    let calls = worker.await.unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("GET /chat.getPermalink?"));
}

#[tokio::test]
async fn synced_non_slack_targets_use_local_links_without_network_calls() {
    let (api, worker) = serve(vec![]).await;
    let (s, id) = synced_state("github", &api, "work:org/repo:12", "work:org/repo:12", "6");
    let request = Request::new("GET", &format!("/messages/{id}/sync"));
    let answer = resolve(&s, &request).await.unwrap();
    assert_eq!(
        answer["targets"][0]["url"],
        "https://github.com/org/repo/pull/12#issuecomment-6"
    );
    assert!(worker.await.unwrap().is_empty());
}

#[tokio::test]
async fn provider_status_mapping_keeps_429_204_and_428_behavior() {
    let (api, worker) = serve_replies(vec![Reply::status(429, json!({"ok":false}))]).await;
    let s = configured("slack", &api);
    let error = resolve(&s, &Request::new("GET", "/sources/work/read?target=C1"))
        .await
        .unwrap_err();
    assert_eq!(error.status, 429);
    assert_eq!(error.code, "ratelimited");
    assert_eq!(worker.await.unwrap().len(), 1);

    let (api, worker) = serve_replies(vec![Reply::raw(204, "application/json", Vec::new())]).await;
    let s = configured("slack", &api);
    let error = resolve(&s, &Request::new("GET", "/sources/work/read?target=C1"))
        .await
        .unwrap_err();
    assert_eq!(error.status, 404);
    assert_eq!(error.code, "channel_not_found");
    assert_eq!(worker.await.unwrap().len(), 1);

    let (api, worker) = serve_replies(vec![Reply::status(
        428,
        json!({"message":"precondition required"}),
    )])
    .await;
    let s = configured("slack", &api);
    let error = resolve(&s, &Request::new("GET", "/sources/work/read?target=C1"))
        .await
        .unwrap_err();
    assert_eq!(error.status, 502);
    assert_eq!(error.code, "platform_error");
    assert_eq!(error.message, "slack: precondition required");
    assert_eq!(worker.await.unwrap().len(), 1);
}

#[tokio::test]
async fn provider_429_retry_after_is_exposed_in_error_details() {
    let (api, worker) = serve_replies(vec![
        Reply::status(429, json!({"ok":false})).header("Retry-After", "1"),
    ])
    .await;
    let s = configured("slack", &api);
    let error = resolve(&s, &Request::new("GET", "/sources/work/read?target=C1"))
        .await
        .unwrap_err();
    assert_eq!(error.status, 429);
    assert_eq!(error.code, "ratelimited");
    assert_eq!(error.details.as_ref(), &json!({"retryAfterMs": 1000}));
    assert_eq!(worker.await.unwrap().len(), 1);

    let (api, worker) = serve_replies(vec![
        Reply::status(429, json!({"ok":false})).header("Retry-After", "999999"),
    ])
    .await;
    let s = configured("slack", &api);
    let error = resolve(&s, &Request::new("GET", "/sources/work/read?target=C1"))
        .await
        .unwrap_err();
    assert_eq!(error.details.as_ref(), &json!({"retryAfterMs": 300_000}));
    assert_eq!(worker.await.unwrap().len(), 1);

    let when = std::time::SystemTime::now() + std::time::Duration::from_secs(3);
    let (api, worker) = serve_replies(vec![
        Reply::status(429, json!({"ok":false}))
            .header("Retry-After", httpdate::fmt_http_date(when)),
    ])
    .await;
    let s = configured("slack", &api);
    let error = resolve(&s, &Request::new("GET", "/sources/work/read?target=C1"))
        .await
        .unwrap_err();
    let ms = error.details["retryAfterMs"].as_i64().unwrap();
    assert!((1500..=3000).contains(&ms), "retryAfterMs={ms}");
    assert_eq!(worker.await.unwrap().len(), 1);
}

#[tokio::test]
async fn rate_limited_delivery_settles_with_retry_after_delay() {
    let (api, worker) = serve_replies(vec![
        Reply::status(429, json!({"ok":false})).header("Retry-After", "1"),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    let post =
        Request::new("POST", "/messages").with_body(json!({"channel":"chat","text":"hello"}));
    board_messages::post(&mut s, &post).unwrap();
    observe(&mut s, &post, 0).unwrap();
    let job = lease(&mut s).unwrap();
    let error = deliver(&job).await.unwrap_err();
    assert_eq!(error.status, 429);
    assert_eq!(error.code, "ratelimited");
    assert_eq!(error.details["retryAfterMs"], 1000);
    let before = board_core::millis();
    settle(&mut s, &job, Err(error)).unwrap();
    let after = board_core::millis();
    let row = &s.extra.sync["outbox"][0];
    assert_eq!(row["attempt"], 1);
    assert!(row["lease"].is_null());
    let until = row["until"].as_i64().unwrap();
    assert!(
        until >= before + 1000 && until <= after + 1000,
        "until={until} before={before} after={after}"
    );
    assert_eq!(worker.await.unwrap().len(), 1);
}

#[tokio::test]
async fn typing_failure_and_failed_delivery_leave_committed_state_untouched() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}}),
        json!({"ok":false,"error":"invalid_auth"}),
    ])
    .await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let incoming = slack_signed(
        "typing-fail-1",
        json!({"type":"message","channel":"C1","user":"U1","ts":"6.0001","text":"hello"}),
    );
    let mut webhook = Webhook::read(&s, &incoming, "work").unwrap();
    webhook.prepare().await.unwrap();
    webhook.apply(&mut s).unwrap();
    let msg_id = s.messages.values().next().unwrap().id.clone();
    let before = s.clone();
    let typing = Request::new("POST", &format!("/messages/{msg_id}/typing"))
        .with_body(json!({"status":"working…"}));
    assert_eq!(Typing::new(&s, &typing).send().await, json!({"targets":[]}));
    assert_eq!(s, before);
    let calls = worker.await.unwrap();
    assert_eq!(calls[1].0, "POST /assistant.threads.setStatus");

    let (api, worker) = serve(vec![json!({"ok":false,"error":"invalid_auth"})]).await;
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    let post =
        Request::new("POST", "/messages").with_body(json!({"channel":"chat","text":"hello"}));
    board_messages::post(&mut s, &post).unwrap();
    observe(&mut s, &post, 0).unwrap();
    let job = lease(&mut s).unwrap();
    let messages = s.messages.clone();
    let events = s.events.clone();
    let copies = s.extra.sync["copies"].clone();
    let result = deliver(&job).await;
    let error = result.unwrap_err();
    assert_eq!(error.code, "invalid_auth");
    settle(&mut s, &job, Err(error)).unwrap();
    assert_eq!(s.messages, messages);
    assert_eq!(s.events, events);
    assert_eq!(s.extra.sync["copies"], copies);
    assert!(s.extra.sync["outbox"][0]["lease"].is_null());
    assert_eq!(s.extra.sync["outbox"][0]["attempt"], 1);
    let calls = worker.await.unwrap();
    assert_eq!(calls[0].0, "POST /chat.postMessage");
}
