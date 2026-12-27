//! These exercise the embedded API even when the binary and server are omitted.
use board_cli::{Session, VbOptions, VbResult};
use board_client::Board;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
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
async fn conformance_opens_the_provided_board_before_running_checks() {
    let (listener, session) = fixture().await;
    let serve = async {
        let (mut socket, request) = headers(&listener).await;
        assert!(request.starts_with("get /api/board/me "));
        assert!(request.contains("\r\nauthorization: bearer test-credential\r\n"));
        assert!(request.contains("\r\nx-board-profile: triage\r\n"));
        assert!(request.contains("\r\nx-board-can: dev=read,post\r\n"));
        let body = json!({"error":{"code":"unauthorized","message":"test rejection"}}).to_string();
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    };
    let check = session.vb(["conformance", "--json"], Default::default());
    let (_, got) = timeout(LIMIT, async { tokio::join!(serve, check) })
        .await
        .unwrap();
    let doc = error(&got, 1);
    assert_eq!(doc["reason"], "login_required");
    assert_eq!(doc["data"]["error"]["status"], 401);
    assert!(doc["hint"].as_str().unwrap().contains("board handle"));
    assert!(!got.stderr.contains("test-credential"));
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
async fn project_text_uses_the_embedded_input_provider() {
    let (listener, session) = fixture().await;
    let args = [
        "projects", "add", "proj_1", "Design", "--note", "-", "--json",
    ];
    let unavailable = session.vb(args, VbOptions::default()).await;
    assert_eq!(error(&unavailable, 2)["reason"], "not_available");
    let input = "First line\nSecond line";
    let serve = async {
        let (mut socket, headers) = headers(&listener).await;
        assert!(headers.starts_with("post /api/board/projects/proj_1/resources "));
        assert!(headers.contains("\r\nx-board-can: dev=read,post\r\n"));
        let size = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap();
        let mut sent = vec![0; size.parse().unwrap()];
        socket.read_exact(&mut sent).await.unwrap();
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent, json!({"name":"Design","kind":"note","value":input}));
        let body = json!({"resourceId":"res_1","project":{"id":"proj_1"}}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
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
