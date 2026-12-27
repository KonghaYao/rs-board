//! These exercise the embedded API even when the binary and server are omitted.
use board_cli::{ClaimStore, MemoryClaims, Session, VbOptions, VbResult};
use board_client::Board;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Notify, watch},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(10);

async fn fixture() -> (TcpListener, Session) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/board", listener.local_addr().unwrap());
    let board = Board::new(&url, Some("test-credential".into()))
        .unwrap()
        .as_profile("triage")
        .with_can("dev=read,post");
    (listener, Session::new(board))
}

async fn headers(listener: &TcpListener) -> (BufReader<TcpStream>, String) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
    }
    (reader, request.to_ascii_lowercase())
}

fn error(out: &VbResult, expected: u8) -> Value {
    assert_eq!(out.code, expected, "{out:?}");
    assert!(out.stdout.is_empty());
    serde_json::from_str(&out.stderr).unwrap()
}
#[tokio::test]
async fn a_canceled_write_releases_the_queue_and_warns_about_ambiguous_results() {
    let (listener, session) = fixture().await;
    let (cancel, signal) = watch::channel(false);
    let write = session.vb(
        ["reply", "12", "in flight", "--json"],
        VbOptions {
            signal: Some(signal),
            ..Default::default()
        },
    );
    let stop = async {
        let (_pending, request) = headers(&listener).await;
        assert!(request.starts_with("post /api/board/messages "));
        cancel.send(true).unwrap();
        session.vb(["--version"], Default::default()).await
    };
    let (got, next) = timeout(LIMIT, async { tokio::join!(write, stop) })
        .await
        .unwrap();
    let doc = error(&got, 130);
    assert_eq!(doc["reason"], "canceled");
    assert!(doc["hint"].as_str().unwrap().contains("may have happened"));
    assert_eq!(next.code, 0);
    assert_eq!(next.text().trim(), env!("CARGO_PKG_VERSION"));
    assert!(next.stderr.is_empty());
}

#[tokio::test]
async fn a_short_response_is_never_saved_as_a_complete_file() {
    let (listener, session) = fixture().await;
    let serve = async {
        let (mut socket, request) = headers(&listener).await;
        assert!(request.starts_with("get /api/board/attachments/file123 "));
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1234\r\nConnection: close\r\n\r\nshort")
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    };
    let download = session.vb(
        ["download", "file123", "copy.bin", "--json"],
        VbOptions {
            write_file: Some(std::sync::Arc::new(|_, _, _| panic!("incomplete download"))),
            ..Default::default()
        },
    );
    let (_, got) = timeout(LIMIT, async { tokio::join!(serve, download) })
        .await
        .unwrap();
    assert_eq!(error(&got, 1)["reason"], "network_error");
}

#[tokio::test]
async fn refuses_only_the_canonical_command_and_handles_ambiguous_option_arity() {
    let (_listener, session) = fixture().await;
    let options = VbOptions {
        refuse: vec!["tail".into(), "delete".into()],
        ..Default::default()
    };
    for argv in [
        vec!["--as", "x", "tail", "dev"],
        vec!["--mentions", "tail", "dev"],
        vec!["--mentions", "@ada", "tail", "dev"],
    ] {
        let out = session.vb(argv, options.clone()).await;
        assert_eq!(out.code, 2);
        assert_eq!(out.stderr, "error: tail isn't available here.\n");
    }
    let moved = session
        .vb(["--claim", "delete", "tasks", "1"], options.clone())
        .await;
    assert_eq!(moved.code, 2);
    assert!(
        moved.stderr.contains("Put --claim after tasks."),
        "{moved:?}"
    );
    let help = session.vb(["read", "--text", "tail", "-h"], options).await;
    assert_eq!(help.code, 0);
    assert!(help.text().starts_with("usage: vb read"));
    let rejected = session
        .vb(
            ["read", "--url", "https://other.invalid", "--json"],
            Default::default(),
        )
        .await;
    assert_eq!(error(&rejected, 2)["reason"], "invalid_arguments");
}

#[tokio::test]
async fn cancellation_stops_during_an_async_file_read_and_releases_the_queue() {
    let (_listener, session) = fixture().await;
    let started = Arc::new(Notify::new());
    let signal_started = started.clone();
    let (cancel, signal) = watch::channel(false);
    let read = session.vb(
        ["post", "dev", "--file", "slow.txt", "--json"],
        VbOptions {
            read_file: Some(Arc::new(move |_| {
                let started = signal_started.clone();
                Box::pin(async move {
                    started.notify_one();
                    std::future::pending::<std::io::Result<Vec<u8>>>().await
                })
            })),
            signal: Some(signal),
            ..Default::default()
        },
    );
    let stop = async {
        started.notified().await;
        cancel.send(true).unwrap();
        session.vb(["--version"], Default::default()).await
    };
    let (got, next) = timeout(LIMIT, async { tokio::join!(read, stop) })
        .await
        .unwrap();
    let doc = error(&got, 130);
    assert_eq!(doc["reason"], "canceled");
    assert_eq!(next.code, 0);
    assert!(next.stderr.is_empty());
}

#[tokio::test]
async fn timeout_stops_during_an_async_file_write_and_releases_the_queue() {
    let (listener, session) = fixture().await;
    let serve = async {
        let (mut socket, request) = headers(&listener).await;
        assert!(request.starts_with("get /api/board/attachments/file123 "));
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
    };
    let started = Arc::new(Notify::new());
    let signal_started = started.clone();
    let download = session.vb(
        ["download", "file123", "copy.bin", "--json"],
        VbOptions {
            timeout: Some(Duration::from_millis(500)),
            write_file: Some(Arc::new(move |_, _, _| {
                let started = signal_started.clone();
                Box::pin(async move {
                    started.notify_one();
                    std::future::pending::<std::io::Result<()>>().await
                })
            })),
            ..Default::default()
        },
    );
    let (_, got, ()) = timeout(LIMIT, async {
        tokio::join!(serve, download, async {
            started.notified().await;
        })
    })
    .await
    .unwrap();
    let doc = error(&got, 1);
    assert_eq!(doc["reason"], "timeout");
    let next = timeout(LIMIT, session.vb(["--version"], Default::default()))
        .await
        .unwrap();
    assert_eq!(next.code, 0);
    assert!(next.stderr.is_empty());
}

#[tokio::test]
async fn memory_claims_expose_the_dyn_async_interface() {
    let store: Arc<dyn ClaimStore> = Arc::new(MemoryClaims::default());
    let claim = serde_json::json!({"token":"secret","epoch":1,"until":"2099-01-01T00:00:00Z"});
    assert!(store.get("http://b", "1", Some("dev")).await.is_none());
    let (a, b) = tokio::join!(
        store.put("http://b", "1", Some("dev"), &claim),
        store.put("http://b", "2", Some("DEV"), &claim),
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(
        store.get("http://b", "1", Some("DEV")).await,
        Some(claim.clone())
    );
    assert_eq!(
        store.get("http://b", "2", Some("dev")).await,
        Some(claim.clone())
    );
    assert!(store.get("http://b", "1", None).await.is_none());
    store.remove("http://b", "1", Some("dev")).await;
    assert!(store.get("http://b", "1", Some("dev")).await.is_none());
    assert!(store.get("http://b", "2", Some("dev")).await.is_some());
}

#[tokio::test]
async fn project_text_uses_the_embedded_input_provider() {
    let (listener, session) = fixture().await;
    let args = [
        "projects", "add", "proj_1", "Design", "--note", "-", "--json",
    ];
    let unavailable = session.vb(args, VbOptions::default()).await;
    assert_eq!(error(&unavailable, 2)["reason"], "not_available");
    let input = "First line\nSecond line";
    let serve = async {
        let (socket, sent) =
            project_request(&listener, "post /api/board/projects/proj_1/resources ").await;
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent, json!({"name":"Design","kind":"note","value":input}));
        respond(
            socket,
            "200 OK",
            json!({"resourceId":"res_1","project":{"id":"proj_1"}}),
        )
        .await;
    };
    let write = session.vb(
        args,
        VbOptions {
            stdin: Some(input.into()),
            ..Default::default()
        },
    );
    let (_, result) = timeout(LIMIT, async { tokio::join!(serve, write) })
        .await
        .unwrap();
    assert_eq!(result.code, 0, "{result:?}");
    let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(doc["resourceId"], "res_1");
}

async fn project_request(listener: &TcpListener, path: &str) -> (BufReader<TcpStream>, Vec<u8>) {
    let (mut socket, head) = headers(listener).await;
    assert!(head.starts_with(path), "{head}");
    assert!(head.contains("\r\nx-board-can: dev=read,post\r\n"));
    assert!(head.contains("\r\nx-board-profile: triage\r\n"));
    let size = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap_or("0");
    let mut body = vec![0; size.parse().unwrap()];
    socket.read_exact(&mut body).await.unwrap();
    (socket, body)
}

async fn respond(mut socket: BufReader<TcpStream>, status: &str, value: Value) {
    let body = value.to_string();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn project_upload_recovers_after_a_conflict_or_canceled_link() {
    for (cancel_link, json) in [(true, true), (false, true), (false, false)] {
        let (listener, session) = fixture().await;
        let (cancel, signal) = watch::channel(false);
        let serve = async {
            let (socket, _) = project_request(&listener, "get /api/board/projects/proj_1 ").await;
            let project = json!({"role":"editor", "archived":false, "version":1,"resources":[{"id":"res_1"}]});
            respond(socket, "200 OK", json!({"project":project})).await;
            let (socket, file) = project_request(&listener, "post /api/board/attachments ").await;
            assert_eq!(file, b"from callback");
            respond(socket, "201 Created", json!({"attachment":{"id":"file_1"}})).await;
            let (socket, body) = project_request(
                &listener,
                "post /api/board/projects/proj_1/resources/res_1 ",
            )
            .await;
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"ifVersion":1,"kind":"attachment","value":"file_1","name":"Release notes"})
            );
            if cancel_link {
                cancel.send(true).unwrap();
                cancel.closed().await;
            } else {
                respond(
                    socket,
                    "409 Conflict",
                    json!({"error":{"code":"project_conflict","message":"project changed"}}),
                )
                .await;
            }
        };
        let mut args = vec![
            "projects",
            "update",
            "proj_1",
            "res_1",
            "Release notes",
            "--attach",
            "notes.txt",
            "--if-version",
            "1",
        ];
        if json {
            args.push("--json");
        }
        let write = session.vb(
            args,
            VbOptions {
                signal: Some(signal),
                read_file: Some(Arc::new(|name| {
                    assert_eq!(name, "notes.txt");
                    Box::pin(async { Ok(b"from callback".to_vec()) })
                })),
                ..Default::default()
            },
        );
        let (_, out) = timeout(LIMIT, async { tokio::join!(serve, write) })
            .await
            .unwrap();
        if !json {
            assert_eq!(out.code, 1);
            assert!(out.stderr.contains("project changed"));
            assert!(out.stderr.contains("vb projects update proj_1 res_1 --attachment file_1 --if-version <VERSION> -- 'Release notes'"));
            continue;
        }
        let result = error(&out, if cancel_link { 130 } else { 1 });
        if cancel_link {
            assert_eq!(result["reason"], "canceled");
        } else {
            assert_eq!(result["reason"], "project_conflict");
            assert_eq!(result["data"]["error"]["status"], 409);
            assert_eq!(result["data"]["error"]["message"], "project changed");
        }
        assert_eq!(result["data"]["attachmentId"], "file_1");
        let next = result["next"].as_array().unwrap().last().unwrap();
        assert_eq!(
            next["argv"],
            json!([
                "vb",
                "projects",
                "update",
                "proj_1",
                "res_1",
                "--attachment",
                "file_1",
                "--if-version",
                "<VERSION>",
                "--",
                "Release notes"
            ])
        );
    }
}

#[tokio::test]
async fn project_upload_checks_access_before_reading_and_requires_a_provider() {
    for denied in [true, false] {
        let (listener, session) = fixture().await;
        let serve = async {
            let (socket, _) = project_request(&listener, "get /api/board/projects/proj_1 ").await;
            if denied {
                respond(
                    socket,
                    "403 Forbidden",
                    json!({"error":{"code":"forbidden","message":"scope"}}),
                )
                .await;
            } else {
                respond(
                    socket,
                    "200 OK",
                    json!({"project":{"role":"owner","archived":false}}),
                )
                .await;
            }
        };
        let mut options = VbOptions::default();
        if denied {
            options.read_file = Some(Arc::new(|_| panic!("read file despite denied access")));
        }
        let write = session.vb(
            [
                "projects",
                "add",
                "proj_1",
                "--attach",
                "Cargo.toml",
                "--json",
            ],
            options,
        );
        let (_, out) = timeout(LIMIT, async { tokio::join!(serve, write) })
            .await
            .unwrap();
        let result = error(&out, if denied { 1 } else { 2 });
        assert_eq!(
            result["reason"],
            if denied {
                "permission_denied"
            } else {
                "not_available"
            }
        );
        assert!(result["data"]["attachmentId"].is_null());
    }
}
