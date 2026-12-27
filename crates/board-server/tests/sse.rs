//! Raw SSE protocol checks: headers, comments, event fields and cursor-only ids.
use board_server::{Board, local_router};
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpListener;

async fn start(board: Board) -> anyhow::Result<(String, String)> {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/api/board", socket.local_addr()?);
    let (app, token) = local_router(board, &url, "editor");
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Ok((url, token))
}

async fn read_frames<S, B>(
    stream: &mut S,
    buffer: &mut String,
    count: usize,
) -> anyhow::Result<Vec<String>>
where
    S: Stream<Item = reqwest::Result<B>> + Unpin,
    B: AsRef<[u8]>,
{
    loop {
        let complete: Vec<String> = buffer
            .split("\n\n")
            .filter(|frame| !frame.is_empty())
            .map(str::to_owned)
            .collect();
        if complete.len() >= count {
            return Ok(complete);
        }
        let chunk = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await?
            .ok_or_else(|| anyhow::anyhow!("stream ended early: {buffer:?}"))??;
        buffer.push_str(std::str::from_utf8(chunk.as_ref())?);
    }
}

fn field<'a>(frame: &'a str, name: &str) -> Option<&'a str> {
    frame.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == name).then(|| value.strip_prefix(' ').unwrap_or(value))
    })
}

#[tokio::test]
async fn sse_uses_standard_frames_and_resumes_from_last_event_id() -> anyhow::Result<()> {
    let board = Board::memory();
    let (url, token) = start(board.clone()).await?;
    board.post("feed", "hello").await?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let response = http
        .get(format!("{url}/events?after=0&channel=feed"))
        .header("authorization", format!("Bearer {token}"))
        .header("accept", "text/event-stream")
        .send()
        .await?;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-cache");
    let mut stream = Box::pin(response.bytes_stream());
    let mut buffer = String::new();
    let frames = read_frames(&mut stream, &mut buffer, 2).await?;
    assert_eq!(frames[0], ": connected");
    let event = frames[1].clone();
    let id = field(&event, "id").expect("event id").to_owned();
    assert_eq!(field(&event, "event"), Some("board"));
    let data: Value = serde_json::from_str(field(&event, "data").expect("event data"))?;
    assert_eq!(data["message"]["text"], "hello");
    assert_eq!(data["cursor"], id);
    drop(stream);

    board.post("feed", "second").await?;
    let resumed = http
        .get(format!("{url}/events?channel=feed"))
        .header("authorization", format!("Bearer {token}"))
        .header("accept", "text/event-stream")
        .header("last-event-id", &id)
        .send()
        .await?;
    let mut stream = Box::pin(resumed.bytes_stream());
    let mut buffer = String::new();
    let frames = read_frames(&mut stream, &mut buffer, 2).await?;
    assert_eq!(frames[0], ": connected");
    let event = frames[1].clone();
    let data: Value = serde_json::from_str(field(&event, "data").expect("event data"))?;
    assert_eq!(data["message"]["text"], "second");
    assert_ne!(data["cursor"], json!(id));
    Ok(())
}

#[tokio::test]
async fn sse_cursor_only_frame_carries_only_an_id() -> anyhow::Result<()> {
    let board = Board::memory();
    let (url, token) = start(board.clone()).await?;
    board.post("feed", "hello").await?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    // No `after`: the first page is empty and only advances Last-Event-ID.
    let response = http
        .get(format!("{url}/events?channel=feed"))
        .header("authorization", format!("Bearer {token}"))
        .header("accept", "text/event-stream")
        .send()
        .await?;
    let mut stream = Box::pin(response.bytes_stream());
    let mut buffer = String::new();
    let frames = read_frames(&mut stream, &mut buffer, 2).await?;
    assert_eq!(frames[0], ": connected");
    let lines: Vec<&str> = frames[1].lines().collect();
    assert_eq!(lines.len(), 1, "expected an id-only frame: {frames:?}");
    let cursor = lines[0].strip_prefix("id: ").expect("id line");
    assert!(
        cursor.parse::<u64>().is_ok(),
        "cursor should be a board sequence: {cursor:?}"
    );
    assert_eq!(field(&frames[1], "event"), None);
    assert_eq!(field(&frames[1], "data"), None);
    Ok(())
}
