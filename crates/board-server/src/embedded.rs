//! Typed access to a host backend without making the regular client generic.
use super::{Board, bad, internal};
use board_core::{Error, Request, Result, State};
use board_store::{Backend, BoardTx, EmbeddedStore};
use serde_json::Value;

/// One board bound to one backend. Clones and [`Self::local`] share the same
/// store, state cache and notification channel. Start at most one background
/// worker on the local handle.
pub struct EmbeddedBoard<B: Backend> {
    board: Board,
    store: EmbeddedStore<B>,
}

impl<B: Backend> Clone for EmbeddedBoard<B> {
    fn clone(&self) -> Self {
        Self {
            board: self.board.clone(),
            store: self.store.clone(),
        }
    }
}

impl<B: Backend> EmbeddedBoard<B> {
    pub fn new(backend: B) -> Self {
        let store = EmbeddedStore::new(backend);
        let board = Board::new(store.local());
        Self { board, store }
    }

    /// Use this handle with normal clients, the router, or the background worker.
    pub fn local(&self) -> Board {
        self.board.clone()
    }

    /// Begin a guarded transaction that shares one backend transaction between
    /// host SQL and local board commands. Dropping the guard rolls back;
    /// [`BoardTransaction::commit`] publishes board changes only after the
    /// backend commits. The host is responsible for authenticating callers and
    /// must await only database work while holding the guard, never HTTP,
    /// attachment or other external I/O.
    pub async fn begin(&self) -> Result<BoardTransaction<'_, B>> {
        let tx = self.store.begin().await?;
        Ok(BoardTransaction {
            board: &self.board,
            tx,
            changed: false,
        })
    }
}

/// Guard returned by [`EmbeddedBoard::begin`].
pub struct BoardTransaction<'a, B: Backend> {
    board: &'a Board,
    tx: board_store::EmbeddedTransaction<B>,
    changed: bool,
}

impl<B: Backend> BoardTransaction<'_, B> {
    /// Borrow the backend driver for host SQL on this transaction.
    pub fn host(&mut self) -> &mut <B::Tx as BoardTx>::Host<'_> {
        self.tx.host()
    }

    /// Execute local board commands synchronously against the transaction's
    /// candidate state. A command or closure error poisons the guard so it
    /// cannot commit; a panic rolls back and resumes the original payload.
    pub fn commands<T>(&mut self, run: impl FnOnce(&mut Commands<'_>) -> Result<T>) -> Result<T> {
        let Self { board, tx, changed } = self;
        let board: &Board = board;
        let mut state_changed = *changed;
        let result = tx.commands(|state| {
            let mut commands = Commands {
                board,
                state,
                changed: false,
                status: Status::Ready,
            };
            let result = run(&mut commands);
            commands.check()?;
            let result = result?;
            state_changed |= commands.changed;
            Ok(result)
        })?;
        *changed = state_changed;
        Ok(result)
    }

    /// Commit host SQL and pending board changes, then notify local readers.
    pub async fn commit(self) -> Result<()> {
        let Self { board, tx, changed } = self;
        tx.commit().await?;
        if changed {
            board.changed.notify_waiters();
        }
        Ok(())
    }

    /// Roll back the backend transaction and discard pending board changes.
    pub async fn rollback(self) {
        self.tx.rollback().await;
    }
}

enum Status {
    Ready,
    Running,
    Failed(Error),
}

/// Local command executor borrowed from [`BoardTransaction::commands`].
pub struct Commands<'a> {
    board: &'a Board,
    state: &'a mut State,
    changed: bool,
    status: Status,
}

impl Commands<'_> {
    fn check(&self) -> Result<()> {
        match &self.status {
            Status::Ready => Ok(()),
            // A host might have caught a panic inside the command.
            Status::Running => Err(internal("board command did not finish")),
            Status::Failed(err) => Err(err.clone()),
        }
    }

    /// Execute a trusted local request against the transaction's candidate state.
    /// The request supplies its own identity and permissions. Earlier successful
    /// commands are visible here. Long polls, binary transfers, provider calls
    /// and typing broadcasts must use [`Board`] outside this transaction.
    pub fn execute(&mut self, request: &Request) -> Result<Value> {
        self.check()?;
        self.status = Status::Running;
        let board = self.board;
        let result = Board::apply_command(self.state, request, |state| {
            validate(request)?;
            let mut value = board.route(state, request)?;
            board_messages::project(state, request, &mut value);
            Ok(value)
        });
        match result {
            Ok((value, changed)) => {
                self.status = Status::Ready;
                self.changed |= changed;
                Ok(value)
            }
            Err(err) => {
                self.status = Status::Failed(err.clone());
                Err(err)
            }
        }
    }
}

// Only admit routes that are complete without the external I/O phases in
// Board::execute. In particular, some message subroutes contact providers.
fn validate(request: &Request) -> Result<()> {
    if request
        .query
        .get("wait")
        .is_some_and(|value| value.as_str().and_then(|v| v.parse::<f64>().ok()) != Some(0.0))
        || request
            .body
            .get("wait")
            .is_some_and(|value| value.as_f64() != Some(0.0))
    {
        return Err(bad("a board transaction cannot wait"));
    }
    let path = request.path.trim_end_matches('/');
    match path.split('/').nth(1) {
        Some("messages") if !path.ends_with("/sync") && !path.ends_with("/typing") => Ok(()),
        Some(
            "projects" | "tasks" | "watchers" | "events" | "me" | "channels" | "actors" | "threads"
            | "posts" | "schedules" | "grants" | "schemas",
        ) => Ok(()),
        _ => Err(bad("unsupported route in a board transaction")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use board_store::{ChangeSet, StoredBoard};
    use serde_json::json;

    #[test]
    fn reject_external_io_and_waiting_before_routing() {
        for request in [
            Request::new("POST", "/webhooks/provider"),
            Request::new("GET", "/attachments/id"),
            Request::new("GET", "/sources/provider/read"),
            Request::new("GET", "/messages/1/sync"),
            Request::new("POST", "/messages/1/typing"),
            Request::new("GET", "/watchers/matches?wait=1"),
            Request::new("POST", "/tasks/claim").with_body(json!({"wait":1})),
        ] {
            assert!(validate(&request).is_err());
        }
        assert!(validate(&Request::new("GET", "/events?wait=0")).is_ok());
    }

    // A due post emits an event in the candidate state. Fail only after the
    // candidate was staged, so this exercises the exact notification boundary.
    struct RejectCommit;

    struct RejectCommitTx {
        staged: bool,
        host: (),
    }

    impl board_store::BoardTx for RejectCommitTx {
        type Host<'a>
            = ()
        where
            Self: 'a;

        fn host(&mut self) -> &mut () {
            &mut self.host
        }

        async fn revision(&mut self) -> Result<u64> {
            Ok(1)
        }

        async fn load(&mut self) -> Result<StoredBoard> {
            let mut state = State::default();
            let schedule = Request::new("POST", "/schedules")
                .with_body(json!({"channel":"work","text":"due now","in":"0s"}));
            board_messages::handle(&mut state, &schedule)?;
            Ok(StoredBoard {
                snapshot: serde_json::to_vec(&state).map_err(internal)?,
                ..StoredBoard::default()
            })
        }

        async fn stage(&mut self, expected: u64, changes: ChangeSet) -> Result<u64> {
            assert!(!changes.events.is_empty());
            self.staged = true;
            Ok(expected + 1)
        }

        async fn commit(self) -> Result<()> {
            assert!(self.staged);
            Err(internal("injected commit failure"))
        }
    }

    impl Backend for RejectCommit {
        type Tx = RejectCommitTx;

        async fn begin(&self) -> Result<Self::Tx> {
            Ok(RejectCommitTx {
                staged: false,
                host: (),
            })
        }
    }

    #[tokio::test]
    async fn failed_background_and_embedded_writes_do_not_notify() {
        let embedded = EmbeddedBoard::new(RejectCommit);
        let board = embedded.local();
        let notify = board.changed.notified();
        tokio::pin!(notify);
        assert!(!notify.as_mut().enable());
        let error = board.background_step().await.unwrap_err();
        assert_eq!(error.message, "injected commit failure");
        assert!(!notify.as_mut().enable());
        let mut tx = embedded.begin().await.unwrap();
        tx.commands(|commands| commands.execute(&Request::new("GET", "/events")))
            .unwrap();
        let error = tx.commit().await.unwrap_err();
        assert_eq!(error.message, "injected commit failure");
        assert!(!notify.as_mut().enable());
    }
}
