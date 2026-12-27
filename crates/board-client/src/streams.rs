//! Cancellable event feeds. Dropping the stream closes the active HTTP request.
use super::*;
use crate::operations::query_string;
use backon::BackoffBuilder;
use eventsource_stream::Eventsource;
use futures_util::{Stream, StreamExt, stream};
use std::pin::Pin;
use tokio::time::{Instant, sleep};

fn permanent(cause: &anyhow::Error) -> bool {
    cause
        .downcast_ref::<board_core::Error>()
        .is_some_and(|err| err.status == 501 || (400..500).contains(&err.status))
}

fn exponential_delay(min: Duration, failures: u32) -> Duration {
    let mut backoff = backon::ExponentialBuilder::new()
        .with_min_delay(min)
        .with_factor(2.0)
        .with_max_delay(Duration::from_secs(30))
        .without_max_times()
        .build();
    backoff
        .nth(failures.min(32) as usize)
        .unwrap_or(Duration::from_secs(30))
}

/// Shared exponential retry delay: 500ms, doubling, capped at 30 seconds.
pub fn backoff_delay(failures: u32) -> Duration {
    exponential_delay(Duration::from_millis(500), failures)
}

/// Fixed spacing for polling a board that answers long polls immediately.
pub fn poll_pause() -> Duration {
    exponential_delay(Duration::from_millis(100), 0)
}

type Source = Pin<
    Box<
        dyn Stream<
                Item = std::result::Result<
                    eventsource_stream::Event,
                    eventsource_stream::EventStreamError<reqwest::Error>,
                >,
            > + Send,
    >,
>;
type SeenIds = std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>;

// eventsource-stream intentionally does not dispatch frames without data, so
// it drops cursor-only `id:` frames on the floor. Track complete frame ids
// from the raw stream to preserve Last-Event-ID across reconnects.
struct TrackedIds<S> {
    inner: Pin<Box<S>>,
    line: Vec<u8>,
    pending: Option<String>,
    skip_lf: bool,
    seen: SeenIds,
}

impl<S> TrackedIds<S> {
    fn new(inner: S, seen: SeenIds) -> Self {
        Self {
            inner: Box::pin(inner),
            line: Vec::new(),
            pending: None,
            skip_lf: false,
            seen,
        }
    }
    fn finish_line(&mut self) {
        let raw = std::mem::take(&mut self.line);
        if raw.is_empty() {
            if let Some(id) = self.pending.take() {
                self.seen.lock().unwrap().push_back(id);
            }
            return;
        }
        let Some(value) = raw.strip_prefix(b"id") else {
            return;
        };
        let value = if let Some(value) = value.strip_prefix(b":") {
            value.strip_prefix(b" ").unwrap_or(value)
        } else {
            return;
        };
        if value.contains(&0) {
            return;
        }
        if let Ok(id) = std::str::from_utf8(value)
            && !id.is_empty()
        {
            self.pending = Some(id.to_owned());
        }
    }
}

impl<S, B, E> TrackedIds<S>
where
    S: Stream<Item = std::result::Result<B, E>>,
    B: AsRef<[u8]>,
{
    fn observe(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.finish_line();
                    self.skip_lf = true;
                }
                b'\n' => self.finish_line(),
                _ => self.line.push(byte),
            }
        }
    }
}

impl<S, B, E> Stream for TrackedIds<S>
where
    S: Stream<Item = std::result::Result<B, E>>,
    B: AsRef<[u8]>,
{
    type Item = std::result::Result<B, E>;
    fn poll_next(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.as_mut().poll_next(cx) {
            std::task::Poll::Ready(Some(Ok(chunk))) => {
                this.observe(chunk.as_ref());
                std::task::Poll::Ready(Some(Ok(chunk)))
            }
            other => other,
        }
    }
}

struct Listening {
    events: Source,
    ids: SeenIds,
}

enum Phase {
    Connect,
    Listening(Listening),
    Backoff(Duration),
    Done,
}

struct Feed {
    board: Board,
    path: &'static str,
    kind: &'static str,
    filter: Value,
    failures: u32,
    phase: Phase,
}

impl Feed {
    fn retry_later(&mut self) {
        let pause = backoff_delay(self.failures);
        self.failures = self.failures.saturating_add(1);
        self.phase = Phase::Backoff(pause);
    }
    fn set_after(&mut self, id: &str) {
        self.filter["after"] = json!(id);
        if let Some(map) = self.filter.as_object_mut() {
            map.remove("last");
        }
    }
    fn consume_ids(&mut self, seen: &SeenIds, id: &str) {
        let mut seen = seen.lock().unwrap();
        while let Some(next) = seen.pop_front() {
            if next == id {
                break;
            }
        }
        drop(seen);
        if !id.is_empty() {
            self.set_after(id);
        }
    }
    fn flush_ids(&mut self, seen: &SeenIds) {
        let last = seen.lock().unwrap().drain(..).next_back();
        if let Some(id) = last {
            self.set_after(&id);
        }
    }
}

impl Board {
    pub fn subscribe(&self, filter: Value) -> impl Stream<Item = Result<Value>> + Send + 'static {
        self.stream("/events", "board", filter)
    }
    pub fn subscribe_inbox(
        &self,
        filter: Value,
    ) -> impl Stream<Item = Result<Value>> + Send + 'static {
        self.stream("/me/inbox/events", "inbox", filter)
    }
    fn stream(
        &self,
        path: &'static str,
        kind: &'static str,
        filter: Value,
    ) -> impl Stream<Item = Result<Value>> + Send + 'static {
        let feed = Feed {
            board: self.clone(),
            path,
            kind,
            filter,
            failures: 0,
            phase: Phase::Connect,
        };
        stream::unfold(feed, |mut feed| async move {
            loop {
                match std::mem::replace(&mut feed.phase, Phase::Done) {
                    Phase::Done => return None,
                    Phase::Backoff(pause) => {
                        sleep(pause).await;
                        feed.phase = Phase::Connect;
                    }
                    Phase::Connect => {
                        let endpoint = format!("{}?{}", feed.path, query_string(&feed.filter));
                        let response = feed
                            .board
                            .request(Method::GET, &endpoint)
                            .header("accept", "text/event-stream")
                            .send()
                            .await;
                        let response = match response {
                            Ok(resp) if resp.status().is_success() => resp,
                            Ok(resp) => {
                                let status = resp.status();
                                if (status.is_client_error() || status.as_u16() == 501)
                                    && let Err(err) = decode(resp).await
                                {
                                    return Some((Err(err), feed));
                                }
                                feed.retry_later();
                                continue;
                            }
                            Err(_) => {
                                feed.retry_later();
                                continue;
                            }
                        };
                        if !response
                            .headers()
                            .get("content-type")
                            .and_then(|v| v.to_str().ok())
                            .is_some_and(|v| v.contains("text/event-stream"))
                        {
                            let err: anyhow::Error = board_core::Error::new(
                                501,
                                "no_stream",
                                "the board did not return an event stream",
                            )
                            .into();
                            return Some((Err(err), feed));
                        }
                        let ids: SeenIds = Default::default();
                        let events = TrackedIds::new(response.bytes_stream(), ids.clone())
                            .eventsource()
                            .boxed();
                        feed.phase = Phase::Listening(Listening { events, ids });
                    }
                    Phase::Listening(Listening { mut events, ids }) => match events.next().await {
                        Some(Ok(event)) => {
                            if !event.id.is_empty() {
                                feed.consume_ids(&ids, &event.id);
                            }
                            if event.event != feed.kind {
                                feed.phase = Phase::Listening(Listening { events, ids });
                                continue;
                            }
                            feed.failures = 0;
                            let row = match serde_json::from_str::<Value>(&event.data) {
                                Ok(row) => row,
                                Err(err) => return Some((Err(err.into()), feed)),
                            };
                            feed.phase = Phase::Listening(Listening { events, ids });
                            return Some((Ok(row), feed));
                        }
                        Some(Err(_)) | None => {
                            feed.flush_ids(&ids);
                            feed.retry_later();
                        }
                    },
                }
            }
        })
    }

    pub async fn wait(&self, filter: Value, timeout: Duration) -> Result<Option<Value>> {
        self.wait_for("/events", filter, timeout).await
    }
    pub async fn wait_inbox(&self, filter: Value, timeout: Duration) -> Result<Option<Value>> {
        self.wait_for("/me/inbox/events", filter, timeout).await
    }
    async fn wait_for(
        &self,
        path: &str,
        mut filter: Value,
        timeout: Duration,
    ) -> Result<Option<Value>> {
        let deadline = Instant::now() + timeout;
        let mut failures = 0;
        while Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            filter["wait"] = json!(left.as_secs().clamp(1, 25));
            match tokio::time::timeout_at(deadline, self.query(path, filter.clone())).await {
                Err(_) => break,
                Ok(Ok(page)) => {
                    if let Some(first) = page["events"].as_array().and_then(|rows| rows.first()) {
                        return Ok(Some(first.clone()));
                    }
                    filter["after"] = page["cursor"].clone();
                    failures = 0;
                }
                Ok(Err(e)) => {
                    let pause = backoff_delay(failures);
                    if permanent(&e) || Instant::now() + pause >= deadline {
                        return Err(e);
                    }
                    sleep(pause).await;
                    failures += 1;
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn shared_backoff_matches_exponential_steps() {
        assert_eq!(backoff_delay(0), Duration::from_millis(500));
        assert_eq!(backoff_delay(1), Duration::from_secs(1));
        assert_eq!(backoff_delay(2), Duration::from_secs(2));
        assert_eq!(backoff_delay(5), Duration::from_secs(16));
        assert_eq!(backoff_delay(6), Duration::from_secs(30));
        assert_eq!(backoff_delay(100), Duration::from_secs(30));
        assert_eq!(poll_pause(), Duration::from_millis(100));
    }

    fn http_reply(status: &str, content_type: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn sse_reply(body: &str) -> Vec<u8> {
        http_reply("200 OK", "text/event-stream", body)
    }

    struct Mock {
        board: Board,
        seen: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Mock {
        async fn start(responses: Vec<Vec<u8>>) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let url = format!("http://{}/api/board", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            let task = tokio::spawn(async move {
                for response in responses {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut chunk).await.unwrap();
                        if n == 0 {
                            break;
                        }
                        request.extend_from_slice(&chunk[..n]);
                    }
                    log.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&request).into_owned());
                    socket.write_all(&response).await.unwrap();
                    socket.shutdown().await.unwrap();
                }
            });
            Self {
                board: Board::new(&url, Some("test".into())).unwrap(),
                seen,
                task,
            }
        }

        fn path(&self, index: usize) -> String {
            let seen = self.seen.lock().unwrap();
            seen[index]
                .lines()
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn subscribe_uses_multiline_data_comments_ids_and_event_filter() {
        let body = concat!(
            ": connected\n\n",
            ": ping\n\n",
            "event: inbox\n",
            "id: 10\n",
            "data: {\"cursor\":\"10\"}\n\n",
            "event: board\n",
            "id: 11\n",
            "data: {\"cursor\":\"11\",\n",
            "data: \"message\":{\"text\":\"hello\"}}\n\n",
        );
        let mock = Mock::start(vec![sse_reply(body)]).await;
        let mut stream = Box::pin(mock.board.subscribe(json!({"channel":"dev"})));
        let row = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(row["cursor"], "11");
        assert_eq!(row["message"]["text"], "hello");
        let seen = mock.seen.lock().unwrap();
        assert!(seen[0].contains("accept: text/event-stream"), "{}", seen[0]);
        assert!(seen[0].starts_with("GET /api/board/events?"));
        assert!(seen[0].contains("channel=dev"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stream_advances_after_and_removes_last_before_reconnecting() {
        let first = sse_reply("event: board\nid: 7\ndata: {\"n\":1}\n\n");
        let second = sse_reply("event: board\nid: 8\ndata: {\"n\":2}\n\n");
        let mock = Mock::start(vec![first, second]).await;
        let mut stream = Box::pin(
            mock.board
                .subscribe(json!({"channel":"dev","last":"legacy"})),
        );
        let one = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(one, json!({"n":1}));
        assert!(mock.path(0).contains("last=legacy"));
        let two = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(two, json!({"n":2}));
        let second_path = mock.path(1);
        assert!(second_path.contains("after=7"), "{second_path}");
        assert!(second_path.contains("channel=dev"), "{second_path}");
        assert!(!second_path.contains("last="), "{second_path}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn transient_failures_back_off_and_only_matching_events_reset_them() {
        let filtered = sse_reply("event: inbox\nid: 5\ndata: {\"n\":5}\n\n");
        let first_match = sse_reply("event: board\nid: 6\ndata: {\"n\":6}\n\n");
        let second_match = sse_reply("event: board\nid: 7\ndata: {\"n\":7}\n\n");
        let mock = Mock::start(vec![
            http_reply("500 Internal Server Error", "application/json", "{}"),
            filtered,
            first_match,
            second_match,
        ])
        .await;
        let start = Instant::now();
        let mut stream = Box::pin(mock.board.subscribe(json!({})));
        let first = tokio::time::timeout(Duration::from_secs(4), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first, json!({"n":6}));
        // 500ms for the transient failure, then 1s because the non-matching
        // event did not reset the failure count.
        assert!(
            start.elapsed() >= Duration::from_millis(1400),
            "non-matching events must not reset failures: {:?}",
            start.elapsed()
        );
        let reset = Instant::now();
        let second = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(second, json!({"n":7}));
        assert!(
            reset.elapsed() >= Duration::from_millis(450),
            "matching events still back off before reconnecting: {:?}",
            reset.elapsed()
        );
        assert!(
            reset.elapsed() < Duration::from_millis(1500),
            "matching event should reset failures to the 500ms step, got {:?}",
            reset.elapsed()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn permanent_client_errors_stop_without_retrying() {
        for (status, code) in [
            ("429 Too Many Requests", "ratelimited"),
            ("501 Not Implemented", "unsupported"),
        ] {
            let body = format!("{{\"error\":{{\"code\":\"{code}\",\"message\":\"stop\"}}}}");
            let mock = Mock::start(vec![http_reply(status, "application/json", &body)]).await;
            let mut stream = Box::pin(mock.board.subscribe(json!({})));
            let err = tokio::time::timeout(Duration::from_secs(2), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            let error = err.downcast_ref::<board_core::Error>().unwrap();
            assert_eq!(error.status, status[..3].parse::<u16>().unwrap());
            assert_eq!(error.code, code);
            assert_eq!(mock.seen.lock().unwrap().len(), 1);
            let next = tokio::time::timeout(Duration::from_millis(200), stream.next()).await;
            assert!(matches!(next, Ok(None)), "stream must end after {status}");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cursor_only_frame_advances_after_before_reconnecting() {
        let first = sse_reply(": connected\n\nid: 41\n\n");
        let second = sse_reply("event: board\nid: 42\ndata: {\"n\":42}\n\n");
        let mock = Mock::start(vec![first, second]).await;
        let mut stream = Box::pin(mock.board.subscribe(json!({"channel":"dev"})));
        let row = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(row, json!({"n":42}));
        let second_path = mock.path(1);
        assert!(second_path.contains("after=41"), "{second_path}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wait_stops_on_plain_text_client_errors() {
        for status in [
            "401 Unauthorized",
            "429 Too Many Requests",
            "501 Not Implemented",
        ] {
            let plain = http_reply(status, "text/plain", "no");
            let mock = Mock::start(vec![plain.clone(), plain]).await;
            let err = mock
                .board
                .wait(json!({}), Duration::from_millis(900))
                .await
                .unwrap_err();
            let error = err.downcast_ref::<board_core::Error>().unwrap();
            assert_eq!(error.status, status[..3].parse::<u16>().unwrap());
            assert_eq!(mock.seen.lock().unwrap().len(), 1, "{status}");
        }
    }
}
