//! These exercise the embedded API even when the binary and server are omitted.
use board_cli::{ClaimStore, MemoryClaims, Session, VbOptions, VbResult};
use board_client::Board;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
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

async fn headers(listener: &TcpListener) -> (TcpStream, String) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
    }
    (reader.into_inner(), request.to_ascii_lowercase())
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
