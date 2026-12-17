//! Exercise real request serialization against a loopback provider, never a
//! live third-party API. Responses are consumed in order.
use board_core::{Request, State};
use board_sync::{deliver, handle};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread::{JoinHandle, spawn};
use std::time::Duration;

type Calls = Vec<(String, Value)>;

fn serve(responses: Vec<Value>) -> (String, JoinHandle<Calls>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}", server.local_addr().unwrap());
    let address = api.clone();
    let worker = spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(&mut stream);
            let mut request = String::new();
            input.read_line(&mut request).unwrap();
            let mut size = 0usize;
            let mut authorized = false;
            loop {
                let mut header = String::new();
                input.read_line(&mut header).unwrap();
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
            input.read_exact(&mut body).unwrap();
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
            let data = response.to_string().replace("PROVIDER", &address);
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).unwrap()
        }
        requests
    });
    (api, worker)
}

fn configured(platform: &str, api: &str) -> State {
    let mut s = State::default();
    s.extra.providers = json!({"work":{"platform":platform,"token":"testing","api":api}});
    s
}

#[test]
fn slack_source_resolves_names_orders_history_and_names_users_once() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"channels":[{"name":"team","id":"C1"}]}),
        json!({"ok":true,"channel":{"id":"C1","name":"team","is_member":true}}),
        json!({"ok":true,"messages":[
            {"ts":"2.000001","text":"latest","user":"U1"},
            {"ts":"1.000001","text":"ping <@U2>","user":"U1","reply_count":2,"files":[{"name":"pic.jpg","permalink":"https://example.invalid/file"}]}
        ],"has_more":true}),
        json!({"ok":true,"user":{"id":"U1","real_name":"Ada Lovelace"}}),
    ]);
    let mut s = configured("slack", &api);
    let answer = handle(
        &mut s,
        &Request::new("GET", "/sources/work/read?target=%23team&limit=2"),
    )
    .unwrap();
    assert_eq!(answer["messages"][0]["author"], "Ada Lovelace");
    assert_eq!(answer["messages"][0]["text"], "ping @[work:user:U2]");
    assert_eq!(answer["messages"][0]["thread"], "C1:1.000001");
    assert_eq!(answer["messages"][0]["replies"], 2);
    assert_eq!(answer["messages"][0]["files"][0]["name"], "pic.jpg");
    assert_eq!(answer["more"], true);
    assert!(s.messages.is_empty());
    let requests = worker.join().unwrap();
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

#[test]
fn slack_reads_never_join_and_join_reports_existing_membership() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"channel":{"id":"C1","is_member":false}}),
        json!({"ok":true,"channel":{"id":"C1","is_member":false}}),
        json!({"ok":true}),
        json!({"ok":true,"channel":{"id":"C1","is_member":true}}),
    ]);
    let mut s = configured("slack", &api);
    let join = Request::new("POST", "/sources/work/join").with_body(json!({"target":"C1"}));
    assert_eq!(handle(&mut s, &join).unwrap_err().code, "join_disabled");
    s.extra.providers["work"]["join"] = json!(true);
    assert_eq!(
        handle(&mut s, &Request::new("GET", "/sources/work/read?target=C1"))
            .unwrap_err()
            .code,
        "not_in_channel"
    );
    assert_eq!(handle(&mut s, &join).unwrap()["joined"], true);
    assert_eq!(handle(&mut s, &join).unwrap()["joined"], false);
    assert_eq!(
        worker.join().unwrap()[2],
        ("POST /conversations.join".into(), json!({"channel":"C1"}))
    );
}

#[test]
fn direct_slack_and_github_calls_preserve_reply_location() {
    let (api, worker) = serve(vec![
        json!({"ok":true,"ts":"2.0001"}),
        json!({"id":45}),
        json!({"id":46}),
        json!({"id":47}),
    ]);
    let mut job = json!({"event":"message.posted","key":"chat","platform":"slack","place":"chat:C1:1.0001",
        "options":{"token":"testing","api":api},"message":{"text":"ping @[chat:user:U2]","author":{"name":"Ada"}}});
    assert_eq!(
        deliver(&job).unwrap(),
        json!({"thread":"chat:C1:1.0001","message":"2.0001"})
    );
    job["platform"] = json!("github");
    job["key"] = json!("git");
    job["place"] = json!("git:org/repo:10:rc:41");
    job["message"]["text"] = json!("looks good");
    let sent = deliver(&job).unwrap();
    assert_eq!(
        sent,
        json!({"thread":"git:org/repo:10:rc:41","message":"45"})
    );
    job["copy"] = sent;
    job["event"] = json!("message.edited");
    deliver(&job).unwrap();
    job["event"] = json!("reaction.added");
    job["emoji"] = json!("heart");
    deliver(&job).unwrap();
    let requests = worker.join().unwrap();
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
#[test]
fn linear_pages_comments_oldest_first_and_plain_returns_the_timeline_cursor() {
    let (api, worker) = serve(vec![
        json!({"data":{"issue":{"identifier":"ENG-8","title":"Reproduce","url":"https://example.invalid/ENG-8","comments":{"nodes":[{"id":"b","createdAt":"2026-01-02","body":"second"},{"id":"a","createdAt":"2026-01-01","body":"first"}],"pageInfo":{"hasNextPage":false}}}}}),
        json!({"data":{"threadByRef":{"id":"th_1","ref":"T-1","title":"Customer","timelineEntries":{"edges":[{"node":{"id":"e","timestamp":{"iso8601":"2026-12-01"},"entry":{"chat":"Hi"}}}],"pageInfo":{"hasNextPage":true,"endCursor":"cursor"}}}}}),
    ]);
    let mut linear = configured("linear", &api);
    let result = handle(
        &mut linear,
        &Request::new("GET", "/sources/work/read?target=ENG-8&limit=1"),
    )
    .unwrap();
    assert_eq!(result["messages"][0]["replies"], 2);
    assert_eq!(result["messages"][1]["text"], "first");
    assert_eq!(result["next"], "1");
    let mut plain = configured("plain", &api);
    plain.extra.providers["work"]["workspaceId"] = json!("w_1");
    let result = handle(
        &mut plain,
        &Request::new("GET", "/sources/work/read?target=T-1"),
    )
    .unwrap();
    assert_eq!(result["messages"][1]["text"], "Hi");
    assert_eq!(result["next"], "cursor");
    let requests = worker.join().unwrap();
    assert_eq!(requests[0].1["variables"]["id"], "ENG-8");
    assert_eq!(requests[1].1["variables"]["ref"], "T-1");
}

#[test]
fn slack_attachment_upload_has_its_own_lease_and_never_reposts_the_message() {
    use board_sync::{deliver_with_files, lease, observe, settle};
    let (api, worker) = serve(vec![
        json!({"ok":true,"ts":"10.001"}),
        json!({"ok":true,"upload_url":"PROVIDER/upload","file_id":"F007"}),
        json!({"ok":true}),
        json!({"ok":true,"files":[{"id":"F007"}]}),
    ]);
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
    settle(
        &mut s,
        &text,
        deliver_with_files(&text, |_| panic!("unexpected early file read")),
    )
    .unwrap();
    let files = lease(&mut s).unwrap();
    assert_eq!(files["event"], "files");
    let uploaded = deliver_with_files(&files, |id| {
        assert_eq!(id, key);
        Ok(b"trace".to_vec())
    });
    settle(&mut s, &files, uploaded).unwrap();
    assert!(lease(&mut s).is_none());
    let calls = worker.join().unwrap();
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
#[test]
fn slack_download_normalizes_dotfile_and_typing_uses_the_received_thread() {
    use board_sync::{Typing, Webhook};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let (api, worker) = serve(vec![
        json!({"ok":true,"user":{"id":"U1","name":"ada","real_name":"Ada Lovelace"}}),
        json!({"body":"example"}),
        json!({"ok":true}),
    ]);
    let mut s = configured("slack", &api);
    s.extra.providers["work"]["channels"] = json!({"C1":"chat"});
    s.extra.providers["work"]["secret"] = json!("callback");
    let mut incoming=Request::new("POST","/webhooks/work").with_body(json!({
        "event_id":"test-1","event":{"type":"message","channel":"C1","user":"U1","ts":"1.0001","text":"",
        "files":[{"id":"F3","name":".file.json","mimetype":"application/json","url_private":format!("{api}/file")}]}
    }));
    let time = board_core::millis() / 1000;
    incoming.raw = serde_json::to_vec(&incoming.body).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(b"callback").unwrap();
    mac.update(format!("v0:{time}:").as_bytes());
    mac.update(&incoming.raw);
    incoming.headers = json!({"x-slack-request-timestamp":time.to_string(),"x-slack-signature":format!("v0={}",hex::encode(mac.finalize().into_bytes()))});
    let mut pending = Webhook::read(&s, &incoming, "work").unwrap();
    let mut stored = String::new();
    pending
        .prepare(|id, data| {
            assert_eq!(data, br#"{"body":"example"}"#);
            stored = id.into();
            Ok(())
        })
        .unwrap();
    pending.apply(&mut s).unwrap();
    let mut duplicate = Webhook::read(&s, &incoming, "work").unwrap();
    duplicate
        .prepare(|_, _| panic!("duplicate attachment"))
        .unwrap();
    duplicate.apply(&mut s).unwrap();
    assert_eq!(s.attachments[&stored].name, "file.json");
    let msg = s.messages.values().next().unwrap();
    assert_eq!(msg.attachments[0].id, stored);
    assert_eq!(msg.author.as_ref().unwrap().name, "Ada Lovelace");
    let path = format!("/messages/{}/typing", msg.id);
    let typing = Request::new("POST", &path).with_body(json!({"status":"running tests…"}));
    assert_eq!(
        Typing::new(&s, &typing).send(),
        json!({"targets":["work:C1:1.0001"]})
    );
    let calls = worker.join().unwrap();
    assert_eq!(calls[1].0, "GET /file");
    assert_eq!(
        calls[2].1,
        json!({"channel_id":"C1","thread_ts":"1.0001","status":"running tests…"})
    );
}
