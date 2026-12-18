//! An application can bind one board to a storage implementation of its own.
//! The SDK owns the snapshot format, command processing and committed cache.
use super::{Candidate, Driver, Store, encode, io, refresh};
use board_core::{Error, Event, Result, State};
use std::sync::{Arc, Mutex};

/// Storage for one logical board. An implementation can scope all its queries
/// to one project while sharing a database with other backend instances.
///
/// Calls are synchronous and serialized per instance. The backend must also
/// coordinate independent instances accessing the same durable records.
pub trait Backend: Send + 'static {
    /// A host-defined handle borrowing the same transaction as [`BoardTx`].
    /// Use `()` when only the SDK writes data.
    type Host<'tx>
    where
        Self: 'tx;

    /// Lock a consistent view, call `run` once and commit only on success.
    /// Return its value only after durable commit. Roll back on errors or
    /// unwinding. Do not retry the callback or skip a host-only commit when
    /// [`BoardTx::stage`] was not called.
    fn transaction<T>(
        &mut self,
        run: impl for<'tx> FnOnce(&'tx mut dyn BoardTx, Self::Host<'tx>) -> Result<T>,
    ) -> Result<T>;

    /// Attachment storage is optional. Keys are scoped to this backend.
    fn put(&mut self, _key: &str, _bytes: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    fn get(&mut self, _key: &str) -> Result<Vec<u8>> {
        Err(unsupported())
    }
}

fn unsupported() -> Error {
    Error::new(
        501,
        "attachments_unsupported",
        "backend does not support attachments",
    )
}

/// The SDK's view of a transaction. Only [`Backend::transaction`] may commit.
pub trait BoardTx {
    /// Monotonic per board. Must change on every durable board write.
    fn revision(&mut self) -> Result<u64>;

    /// Read the snapshot and the entire ordered log at this revision.
    fn load(&mut self) -> Result<StoredBoard>;

    /// Compare the revision with `expected`, replace the snapshot and append
    /// the event suffix. Fail on conflict. Return a strictly newer revision.
    fn stage(&mut self, expected: u64, changes: ChangeSet) -> Result<u64>;
}

/// Opaque snapshot and complete event log for a board. For an uninitialized
/// board return [`StoredBoard::default`]. Persist the bytes without editing.
#[derive(Clone)]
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

/// New snapshot and only the events appended by this transaction.
pub struct ChangeSet {
    pub snapshot: Vec<u8>,
    pub events: Vec<(u64, Vec<u8>)>,
}

impl StoredBoard {
    fn decode(self) -> Result<State> {
        let mut state: State = serde_json::from_slice(&self.snapshot).map_err(io)?;
        if !state.events.is_empty() || state.seq != self.events.len() as u64 {
            return Err(io("snapshot and event log disagree"));
        }
        for (seq, data) in self.events {
            let event: Event = serde_json::from_slice(&data).map_err(io)?;
            if seq != state.events.len() as u64 + 1 || !super::event_matches(&event, seq) {
                return Err(io("invalid board event sequence"));
            }
            state.events.push(event);
        }
        Ok(state)
    }
}

impl ChangeSet {
    fn encode_delta(state: &mut State, added: &[Event]) -> Result<Self> {
        let snapshot = encode(state)?;
        let events = added
            .iter()
            .map(|event| {
                Ok((
                    event.cursor.parse().map_err(io)?,
                    serde_json::to_vec(event).map_err(io)?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self { snapshot, events })
    }
}

struct Binding<B> {
    backend: B,
    revision: Option<u64>,
    state: State,
}

/// Typed handle for embedding. The ordinary [`Store`] view and all clones
/// share this handle's cache and lock.
pub struct EmbeddedStore<B: Backend>(Arc<Mutex<Binding<B>>>);

impl<B: Backend> Clone for EmbeddedStore<B> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<B: Backend> EmbeddedStore<B> {
    pub fn new(backend: B) -> Self {
        Self(Arc::new(Mutex::new(Binding {
            backend,
            revision: None,
            state: State::default(),
        })))
    }

    pub fn local(&self) -> Store {
        Store(Arc::new(self.clone()))
    }

    /// Internal board-server path. Only trusted commands that append via
    /// State::emit may use it. Do not pass raw state to host callbacks.
    #[doc(hidden)]
    pub fn apply_commands<T>(
        &self,
        run: impl for<'tx> FnOnce(&mut State, B::Host<'tx>) -> Result<T>,
    ) -> Result<T> {
        let mut binding = self.0.lock().map_err(io)?;
        let Binding {
            backend,
            revision,
            state,
        } = &mut *binding;
        let mut pending = None;
        let result = backend.transaction(|db, host| {
            let current = db.revision()?;
            if revision.is_some_and(|last| current < last) {
                return Err(io("board revision moved backwards"));
            }
            if *revision != Some(current) {
                refresh(state, db.load()?.decode()?);
                *revision = Some(current);
            }
            let candidate = pending.insert(Candidate::new(state));
            let output = run(&mut candidate.next, host)?;
            let mut updated = current;
            candidate.stage(|next, events| {
                updated = db.stage(current, ChangeSet::encode_delta(next, events)?)?;
                if updated <= current {
                    return Err(io("backend did not advance board revision"));
                }
                Ok(())
            })?;
            Ok((output, updated))
        });
        // On error retain the last confirmed snapshot. Every call checks the
        // durable revision, so a lost commit response forces a reload on retry
        // while a rejected command need not replay the entire log.
        let (output, updated) = result?;
        pending
            .ok_or_else(|| io("backend skipped transaction"))?
            .publish();
        *revision = Some(updated);
        Ok(output)
    }
}

impl<B: Backend> Driver for EmbeddedStore<B> {
    fn apply(&self, run: super::Apply<'_>) -> Result<()> {
        self.apply_commands(|state, _| run(state))
    }

    fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.0.lock().map_err(io)?.backend.put(key, bytes)
    }

    fn get(&self, key: &str) -> Result<Vec<u8>> {
        self.0.lock().map_err(io)?.backend.get(key)
    }
}
