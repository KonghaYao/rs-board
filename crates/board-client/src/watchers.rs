//! Named asynchronous handlers for a board's registered tails.
use super::*;
use futures_util::{FutureExt, future::join_all};
use std::{collections::BTreeMap, pin::Pin};

type Handler =
    Box<dyn Fn(Board, Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> + Send + Sync>;

/// Register all handlers together. Adding a watcher replaces one of the same name.
/// Each handler gets a client acting as the watcher's own profile.
pub struct Watchers {
    board: Board,
    handlers: BTreeMap<String, (String, Handler)>,
}

impl Watchers {
    pub fn new(board: Board) -> Self {
        Self {
            board,
            handlers: BTreeMap::new(),
        }
    }
    pub fn watch<F, Fut>(&mut self, name: &str, tail: &str, run: F) -> &mut Self
    where
        F: Fn(Board, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.handlers.insert(
            name.into(),
            (tail.into(), Box::new(move |b, e| run(b, e).boxed())),
        );
        self
    }

    /// Replaces the watch and sync registration of this principal.
    pub async fn register(&self) -> Result<Value> {
        let mut watch = json!({});
        for (name, (tail, _)) in &self.handlers {
            watch[name] = json!({"tail":tail});
        }
        self.board.register(json!({"watch":watch})).await
    }

    /// Claim one page. The board leases at most one event per watcher and
    /// thread. Different threads can therefore run concurrently.
    pub async fn step(&self, wait: Duration) -> Result<usize> {
        let page = self.board.matches(json!({"wait":wait.as_secs()})).await?;
        let rows = page
            .as_array()
            .context("expected a list of watcher matches")?;
        let tasks = rows.iter().map(|item| async move {
            let name = item["watcher"]
                .as_str()
                .context("match without a watcher")?;
            let id = item["id"].as_str().context("match without an id")?;
            let mut ack = json!({"lease":item["lease"]});
            if let Some((_, run)) = self.handlers.get(name) {
                if let Err(err) = run(
                    self.board.as_profile(&name.to_ascii_lowercase()),
                    item["event"].clone(),
                )
                .await
                {
                    ack["error"] = json!(err.to_string());
                }
            } else {
                ack["skip"] = json!(true);
            }
            self.board.ack(id, ack).await
        });
        for result in join_all(tasks).await {
            result?;
        }
        Ok(rows.len())
    }

    /// Keep polling until the future is cancelled or transport fails.
    pub async fn run(&self) -> Result<()> {
        self.register().await?;
        loop {
            self.step(Duration::from_secs(25)).await?;
        }
    }
}
