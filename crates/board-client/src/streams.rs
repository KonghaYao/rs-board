//! Cancellable event feeds. Dropping the stream closes the active HTTP request.
use super::*;
use crate::operations::query_string;
use futures_util::{Stream, StreamExt};
use tokio::time::{Instant, sleep};

fn permanent(cause: &anyhow::Error) -> bool {
    cause
        .downcast_ref::<board_core::Error>()
        .is_some_and(|err| err.status == 501 || (400..500).contains(&err.status))
}
fn backoff(n: u32) -> Duration {
    Duration::from_millis((500u64 << n.min(6)).min(30_000))
}

#[derive(Default)]
struct Event {
    kind: String,
    data: Vec<String>,
    id: Option<String>,
}
impl Event {
    fn push(&mut self, line: &[u8]) -> Option<Self> {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return Some(std::mem::take(self));
        }
        let (key, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match key {
            "event" => self.kind = value.into(),
            "data" => self.data.push(value.into()),
            "id" if !value.contains('\0') => self.id = Some(value.into()),
            _ => (),
        }
        None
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
        mut filter: Value,
    ) -> impl Stream<Item = Result<Value>> + Send + 'static {
        let board = self.clone();
        async_stream::try_stream! {
            let mut failures=0;
            loop {
                let endpoint=format!("{path}?{}",query_string(&filter));
                let response=board.request(Method::GET,&endpoint).header("accept","text/event-stream").send().await;
                let response=match response {
                    Ok(resp) if resp.status().is_success()=>resp,
                    Ok(resp)=>{
                        let status=resp.status();
                        if status.is_client_error() || status.as_u16()==501 {decode(resp).await?;}
                        sleep(backoff(failures)).await;
                        failures+=1;
                        continue;
                    }
                    Err(_)=>{
                        sleep(backoff(failures)).await;
                        failures+=1;
                        continue;
                    }
                };
                if !response.headers().get("content-type").and_then(|v|v.to_str().ok()).is_some_and(|v|v.contains("text/event-stream")) {
                    Err(board_core::Error::new(501,"no_stream","the board did not return an event stream"))?;
                }
                let mut incoming=response.bytes_stream();
                let mut line=Vec::new();
                let mut event=Event::default();
                while let Some(Ok(bytes))=incoming.next().await {
                    for part in bytes.split_inclusive(|v|*v==b'\n'){
                        line.extend_from_slice(part);
                        if !line.ends_with(b"\n") {continue;}
                        let item=event.push(&line);
                        line.clear();
                        if let Some(item)=item{
                            if let Some(id)=item.id {
                                filter["after"]=json!(id);
                                if let Some(map)=filter.as_object_mut(){map.remove("last");}
                            }
                            if item.kind==kind && !item.data.is_empty() {
                                failures=0;
                                let row:Value=serde_json::from_str(&item.data.join("\n"))?;
                                yield row;
                            }
                        }
                    }
                }
                sleep(backoff(failures)).await;
                failures+=1;
            }
        }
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
                    let pause = backoff(failures);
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
    #[test]
    fn multiline_and_cursor_only() {
        let mut frame = Event::default();
        for line in [
            "event: board\r\n",
            "data: one\r\n",
            "data: two\r\n",
            ": ping\n",
        ] {
            assert!(frame.push(line.as_bytes()).is_none());
        }
        assert_eq!(frame.push(b"\r\n").unwrap().data, ["one", "two"]);
        frame.push(b"id: 42\n");
        let item = frame.push(b"\n").unwrap();
        assert_eq!(item.id.as_deref(), Some("42"));
        assert!(item.data.is_empty());
    }
}
