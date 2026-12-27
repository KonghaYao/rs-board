use super::{
    Apply, BoxFuture, CommittedPrefix, Driver, State, io, preserve_typing, staged_changes,
};
use board_core::{Error, Event, Result};
use tokio::sync::{Mutex, OwnedMutexGuard};

const UNSUPPORTED: &str = "attachments_unsupported";

fn unsupported() -> Error {
    Error::new(501, UNSUPPORTED, "backend does not support attachments")
}

/// Durable storage used by an [`EmbeddedStore`].
///
/// A backend owns the SQL transactions into which board database work is
/// folded. `begin` returns an explicit [`BoardTx`]; `put`/`get` handle
/// attachment bytes independently of the board transaction.
pub trait Backend: Send + Sync + 'static {
    /// Database transaction type shared with board code through
    /// [`BoardTx::host`].
    type Tx: BoardTx;

    /// Start a transaction and return its handle.
    fn begin(&self) -> impl Future<Output = Result<Self::Tx>> + Send;

    /// Persist attachment bytes under `key`.
    ///
    /// `key` has already been validated as a single path segment. Storage is
    /// write-once: an existing key must fail with a duplicate error (the
    /// built-in backends return `409 attachment_exists`) instead of
    /// overwriting, and bytes become visible only after a durable write.
    fn put(&self, key: &str, bytes: &[u8]) -> impl Future<Output = Result<()>> + Send {
        async move {
            let _ = (key, bytes);
            Err(unsupported())
        }
    }

    /// Read attachment bytes stored under `key`.
    fn get(&self, key: &str) -> impl Future<Output = Result<Vec<u8>>> + Send {
        async move {
            let _ = key;
            Err(unsupported())
        }
    }
}

/// One explicit database transaction owned by a [`Backend`].
///
/// A board transaction holds the backend transaction between `begin` and
/// `commit` (or rollback/drop). `host` exposes the backend connection driver
/// so host SQL runs on the same transaction as board changes. Board code via
/// `stage` must not touch `board_state` or `board_events`.
pub trait BoardTx: Send {
    /// Database driver handle pointing at this same transaction/connection.
    type Host<'a>: Send
    where
        Self: 'a;

    /// Borrow the backend driver for this transaction.
    fn host(&mut self) -> &mut Self::Host<'_>;

    /// Current board revision stored in the backend.
    fn revision(&mut self) -> impl Future<Output = Result<u64>> + Send;

    /// Load the full board snapshot and event log.
    fn load(&mut self) -> impl Future<Output = Result<StoredBoard>> + Send;

    /// Durably stage board changes without committing the transaction.
    ///
    /// `expected` is the revision observed when the transaction began. The
    /// backend compares it with the current locked revision (CAS) and returns
    /// the strictly larger new revision. `stage` does not commit.
    fn stage(
        &mut self,
        expected: u64,
        changes: ChangeSet,
    ) -> impl Future<Output = Result<u64>> + Send;

    /// Commit the transaction and return only after durability is established.
    fn commit(self) -> impl Future<Output = Result<()>> + Send;

    /// Roll back explicitly. Dropping an uncommitted transaction must also
    /// roll it back; implementations must not block in `Drop`.
    fn rollback(self) -> impl Future<Output = ()> + Send
    where
        Self: Sized,
    {
        async move {
            drop(self);
        }
    }
}

/// Full board state as stored by a backend.
#[derive(Clone, Debug)]
pub struct StoredBoard {
    pub snapshot: Vec<u8>,
    pub events: Vec<(u64, Vec<u8>)>,
}

impl Default for StoredBoard {
    fn default() -> Self {
        Self {
            snapshot: b"{}".to_vec(),
            events: Vec::new(),
        }
    }
}

impl StoredBoard {
    pub(crate) fn decode(self) -> Result<State> {
        let mut state: State = serde_json::from_slice(&self.snapshot).map_err(io)?;
        if !state.events.is_empty() || state.seq != self.events.len() as u64 {
            return Err(io("snapshot and event log disagree"));
        }
        for (seq, body) in self.events {
            let event: Event = serde_json::from_slice(&body).map_err(io)?;
            let expected = state.events.len() as u64 + 1;
            if seq != expected || !super::event_matches(&event, expected) {
                return Err(io("invalid board event sequence"));
            }
            state.events.push(event);
        }
        state.seq = state.events.len() as u64;
        Ok(state)
    }
}

/// Board changes staged atomically by a [`BoardTx`].
#[derive(Clone, Debug)]
pub struct ChangeSet {
    /// Snapshot JSON with `events` empty, matching the existing storage format.
    pub snapshot: Vec<u8>,
    /// New events as `(sequence, event JSON bytes)`.
    pub events: Vec<(u64, Vec<u8>)>,
}

impl ChangeSet {
    pub(crate) fn encode_delta(state: &mut State, added: &[Event]) -> Result<Self> {
        let snapshot = super::encode(state)?;
        let mut events = Vec::with_capacity(added.len());
        for event in added {
            events.push((
                u64::try_from(super::sequence(event)?).map_err(io)?,
                serde_json::to_vec(event).map_err(io)?,
            ));
        }
        Ok(Self { snapshot, events })
    }
}

struct Binding {
    revision: Option<u64>,
    state: State,
}

/// A backend plus the process-local board cache.
///
/// Clones share the same backend and cache. Each transaction holds the cache
/// lock from begin until commit/rollback/drop, so only one transaction (and
/// therefore one host connection) touches this board at a time.
pub struct EmbeddedStore<B: Backend> {
    backend: std::sync::Arc<B>,
    cache: std::sync::Arc<Mutex<Binding>>,
}

impl<B: Backend> Clone for EmbeddedStore<B> {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend.clone(),
            cache: self.cache.clone(),
        }
    }
}

impl<B: Backend> EmbeddedStore<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend: std::sync::Arc::new(backend),
            cache: std::sync::Arc::new(Mutex::new(Binding {
                revision: None,
                state: State::default(),
            })),
        }
    }

    /// Build a [`Store`] backed by this embedded store.
    pub fn local(&self) -> super::Store {
        super::Store::from_driver(std::sync::Arc::new(self.clone()))
    }

    /// Begin a guarded board transaction.
    ///
    /// The returned transaction owns the board cache lock and one backend
    /// transaction. Host SQL, board commands and commit are serialized through
    /// it; dropping it without committing rolls the backend transaction back
    /// and leaves the cache untouched.
    pub async fn begin(&self) -> Result<EmbeddedTransaction<B>> {
        let binding = self.cache.clone().lock_owned().await;
        let mut tx = self.backend.begin().await?;
        let started: Result<(u64, State)> = async {
            let current = tx.revision().await?;
            if binding.revision.is_some_and(|last| current < last) {
                return Err(io("board revision moved backwards"));
            }
            let mut loaded = tx.load().await?.decode()?;
            preserve_typing(&binding.state, &mut loaded);
            Ok((current, loaded))
        }
        .await;
        let (current, mut base) = match started {
            Ok(value) => value,
            Err(err) => {
                let _ = tx.rollback().await;
                return Err(err);
            }
        };
        let events = std::mem::take(&mut base.events);
        let committed = CommittedPrefix::new(&events);
        let mut working = base.clone();
        working.events = events;
        Ok(EmbeddedTransaction {
            tx: Some(tx),
            cache: binding,
            base,
            working,
            committed,
            current,
            poisoned: None,
        })
    }

    #[doc(hidden)]
    pub async fn apply_commands<T: Send>(
        &self,
        run: impl FnOnce(&mut State) -> Result<T> + Send,
    ) -> Result<T> {
        let mut tx = self.begin().await?;
        match tx.commands(run) {
            Ok(output) => {
                tx.commit().await?;
                Ok(output)
            }
            Err(err) => {
                tx.rollback().await;
                Err(err)
            }
        }
    }
}

impl<B: Backend> Driver for EmbeddedStore<B> {
    fn apply<'a>(&'a self, apply: Apply<'a>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut tx = self.begin().await?;
            match tx.commands(apply) {
                Ok(()) => tx.commit().await,
                Err(err) => {
                    tx.rollback().await;
                    Err(err)
                }
            }
        })
    }

    fn put<'a>(&'a self, key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.backend.put(key, bytes).await })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Vec<u8>> {
        Box::pin(async move { self.backend.get(key).await })
    }
}

/// Explicit transaction guard returned by [`EmbeddedStore::begin`].
///
/// Field order matters: the backend transaction is dropped (initiating
/// rollback) before the cache guard is released.
pub struct EmbeddedTransaction<B: Backend> {
    tx: Option<B::Tx>,
    cache: OwnedMutexGuard<Binding>,
    base: State,
    working: State,
    committed: CommittedPrefix,
    current: u64,
    poisoned: Option<Error>,
}

impl<B: Backend> EmbeddedTransaction<B> {
    /// Borrow the backend driver for host SQL on this transaction.
    pub fn host(&mut self) -> &mut <B::Tx as BoardTx>::Host<'_> {
        self.tx
            .as_mut()
            .expect("board transaction is already finished")
            .host()
    }

    /// Run board commands synchronously against the pending board state.
    ///
    /// A command error or panic poisons the transaction: it can no longer
    /// commit. A panic is rethrown with its original payload; the poisoned
    /// guard rolls back when committed, explicitly rolled back, or dropped.
    pub fn commands<T>(&mut self, run: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        if let Some(err) = &self.poisoned {
            return Err(err.clone());
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut self.working))) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => {
                self.poisoned = Some(err.clone());
                Err(err)
            }
            Err(payload) => {
                self.poisoned = Some(io("board transaction panicked"));
                std::panic::resume_unwind(payload);
            }
        }
    }

    /// Roll back the backend transaction and discard pending board changes.
    pub async fn rollback(mut self) {
        self.abort().await;
    }

    /// Commit the backend transaction, then publish pending board changes to
    /// the local cache only after the commit succeeds.
    pub async fn commit(mut self) -> Result<()> {
        if let Some(err) = self.poisoned.take() {
            self.abort().await;
            return Err(err);
        }
        let changes = match staged_changes(&self.base, &mut self.working, &self.committed) {
            Ok(changes) => changes,
            Err(err) => {
                self.abort().await;
                return Err(err);
            }
        };
        let mut updated = None;
        if let Some(changes) = changes {
            let staged = match self
                .tx
                .as_mut()
                .expect("board transaction is already finished")
                .stage(self.current, changes)
                .await
            {
                Ok(next) => next,
                Err(err) => {
                    self.abort().await;
                    return Err(err);
                }
            };
            if staged <= self.current {
                self.abort().await;
                return Err(io("backend did not advance board revision"));
            }
            updated = Some(staged);
        }
        let tx = self
            .tx
            .take()
            .expect("board transaction is already finished");
        match tx.commit().await {
            Ok(()) => {
                self.cache.state = std::mem::take(&mut self.working);
                self.cache.revision = Some(updated.unwrap_or(self.current));
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    async fn abort(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.rollback().await;
        }
    }
}
