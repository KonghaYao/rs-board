//! Typed access to a host backend without making the regular client generic.
use super::{Board, bad, internal};
use board_core::{Error, Request, Result, State};
use board_store::{Backend, EmbeddedStore};
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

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

    /// Execute local commands and host writes in a single backend transaction.
    /// Return an error to roll back. Any command failure also aborts the whole
    /// transaction, even if the callback catches the error.
    ///
    /// Call on a blocking thread. The board is locked throughout the callback:
    /// use only the provided handles, never a client or another transaction
    /// on the same board. The host is responsible for authenticating callers.
    pub fn transact<T>(
        &self,
        run: impl for<'tx> FnOnce(&mut Commands<'_>, B::Host<'tx>) -> Result<T>,
    ) -> Result<T> {
        // Turn a host panic into a rollback before unwinding past the store
        // and backend locks. Preserve the original payload for the caller.
        let mut panic = None;
        let committed = self.store.apply_commands(|state, host| {
            let mut commands = Commands {
                board: &self.board,
                state,
                changed: false,
                status: Status::Ready,
            };
            let result = catch_unwind(AssertUnwindSafe(|| run(&mut commands, host))).map_err(
                |payload| {
                    panic = Some(payload);
                    internal("host transaction panicked")
                },
            )??;
            commands.check()?;
            Ok((result, commands.changed))
        });
        if let Some(payload) = panic {
            resume_unwind(payload);
        }
        Ok(self.board.publish(committed?))
    }
}

enum Status {
    Ready,
    Running,
    Failed(Error),
}

/// Local command executor borrowed for the duration of [`EmbeddedBoard::transact`].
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
    use board_store::{BoardTx, ChangeSet, StoredBoard};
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
    #[derive(Default)]
    struct RejectCommit {
        staged: bool,
    }

    impl BoardTx for RejectCommit {
        fn revision(&mut self) -> Result<u64> {
            Ok(1)
        }

        fn load(&mut self) -> Result<StoredBoard> {
            let mut state = State::default();
            let schedule = Request::new("POST", "/schedules")
                .with_body(json!({"channel":"work","text":"due now","in":"0s"}));
            board_messages::handle(&mut state, &schedule)?;
            Ok(StoredBoard {
                snapshot: serde_json::to_vec(&state).map_err(internal)?,
                ..StoredBoard::default()
            })
        }

        fn stage(&mut self, expected: u64, changes: ChangeSet) -> Result<u64> {
            assert!(!changes.events.is_empty());
            self.staged = true;
            Ok(expected + 1)
        }
    }

    impl Backend for RejectCommit {
        type Host<'tx> = ();

        fn transaction<T>(
            &mut self,
            run: impl for<'tx> FnOnce(&'tx mut dyn BoardTx, Self::Host<'tx>) -> Result<T>,
        ) -> Result<T> {
            run(self, ())?;
            assert!(std::mem::take(&mut self.staged));
            Err(internal("injected commit failure"))
        }
    }

    #[test]
    fn failed_background_and_embedded_writes_do_not_notify() {
        let embedded = EmbeddedBoard::new(RejectCommit::default());
        let board = embedded.local();
        let notify = board.changed.notified();
        tokio::pin!(notify);
        assert!(!notify.as_mut().enable());
        let error = board.background_step().unwrap_err();
        assert_eq!(error.message, "injected commit failure");
        assert!(!notify.as_mut().enable());
        let error = embedded
            .transact(|commands, ()| commands.execute(&Request::new("GET", "/events")))
            .unwrap_err();
        assert_eq!(error.message, "injected commit failure");
        assert!(!notify.as_mut().enable());
    }
}
