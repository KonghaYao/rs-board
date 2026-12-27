//! A transaction locks one board, then commits its materialized view and new events together.
//! The event log is append-only. Values handed to a failed transaction never become visible.
//!
//! Built-in drivers use SQLx 0.9.1 with default features disabled:
//!
//! - [`Store::sqlite`] keeps one single-connection pool per store in
//!   `<dir>/local.db` with WAL, `synchronous=NORMAL`, a 5 second
//!   `busy_timeout` and `BEGIN IMMEDIATE` write transactions. Existing
//!   `board_state`/`board_events` files open directly; no migrations are
//!   generated and `_sqlx_migrations` is never created. Attachment bytes live
//!   under `<dir>/local/board/attachments/<id>` and are written atomically.
//! - [`Store::postgres`] (feature `postgres`) uses JSONB for board state and
//!   events, BYTEA for attachments, transaction-level advisory locks while
//!   initializing the schema, and `SELECT ... FOR UPDATE` for board writes.
//!   SQLx's PostgreSQL driver is built without TLS features; the existing
//!   tables are reused without migrations.
//!
//! Both built-in backends store attachments write-once: duplicate keys return
//! `409 attachment_exists`, missing keys return `404 attachment_not_found`, and
//! invalid ids return `400 invalid_attachment_id`.
mod backend;
mod files;
#[cfg(feature = "postgres")]
mod postgres;
mod sqlite;

#[doc(hidden)]
pub use backend::EmbeddedStore;
pub use backend::{Backend, BoardTx, ChangeSet, EmbeddedTransaction, StoredBoard};
use board_core::{Error, Event, Result, State};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::Mutex;

fn io(e: impl std::fmt::Display) -> Error {
    Error::new(500, "no_store", e.to_string())
}

fn revision_conflict() -> Error {
    Error::new(409, "revision_conflict", "board revision conflict")
}

fn attachment_not_found() -> Error {
    Error::new(404, "attachment_not_found", "attachment not found")
}

fn attachment_exists() -> Error {
    Error::new(409, "attachment_exists", "attachment already exists")
}

fn invalid_attachment_id() -> Error {
    Error::new(400, "invalid_attachment_id", "invalid attachment id")
}

/// Attachment keys are single path segments naming an id, never a path.
fn attachment_id(key: &str) -> Result<&str> {
    use std::path::Component;
    let mut parts = Path::new(key).components();
    let single = matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none();
    let forbidden = key.is_empty()
        || key == "."
        || key == ".."
        || key.contains('/')
        || key.contains('\\')
        || key.contains('\0');
    if single && !forbidden {
        Ok(key)
    } else {
        Err(invalid_attachment_id())
    }
}

// A typing lease is local to the running process. Serialize the same
// snapshot directly to SQLite bytes or a PostgreSQL JSONB parameter.
fn persistent<T>(state: &mut State, write: impl FnOnce(&State) -> Result<T>) -> Result<T> {
    let typing = state.extra.messages.get_mut("typing").map(Value::take);
    let output = write(state);
    if let Some(value) = typing {
        state.extra.messages["typing"] = value;
    }
    output
}

fn encode(state: &mut State) -> Result<Vec<u8>> {
    persistent(state, |snapshot| serde_json::to_vec(snapshot).map_err(io))
}

fn decode_snapshot(bytes: &[u8]) -> Result<State> {
    let state: State = serde_json::from_slice(bytes).map_err(io)?;
    if !state.events.is_empty() {
        return Err(io("snapshot contains board events"));
    }
    Ok(state)
}

fn preserve_typing(cached: &State, loaded: &mut State) {
    if let Some(typing) = cached.extra.messages.get("typing") {
        loaded.extra.messages["typing"] = typing.clone();
    }
}

fn refresh(state: &mut State, mut current: State) {
    if let Some(typing) = state.extra.messages.get_mut("typing") {
        current.extra.messages["typing"] = typing.take();
    }
    *state = current;
}

/// Install a snapshot plus the validated suffix of new events.
///
/// All validation happens before mutating `state`, so a failed refresh never
/// publishes a partial suffix into the cache.
fn merge_refresh(
    state: &mut State,
    mut next: State,
    suffix: impl IntoIterator<Item = (u64, Event)>,
) -> Result<()> {
    let mut expected = state.seq;
    for (seq, event) in suffix {
        expected = expected
            .checked_add(1)
            .ok_or_else(|| io("board event sequence overflow"))?;
        if seq != expected || !event_matches(&event, expected) {
            return Err(io("invalid board event sequence"));
        }
        next.events.push(event);
    }
    if expected != next.seq {
        return Err(io("incomplete board event log"));
    }
    // Do not take the cached prefix until every fallible read/check has succeeded.
    state.events.append(&mut next.events);
    next.events = std::mem::take(&mut state.events);
    refresh(state, next);
    Ok(())
}

// A pristine copy of the committed log prefix. The working state still moves
// the prefix instead of cloning it, so this guard is what restores the
// published cache when a transaction fails or unwinds, and what rejects edits
// to committed events before commit.
struct CommittedPrefix {
    base: Vec<Event>,
    refreshed: Vec<Event>,
}

impl CommittedPrefix {
    fn new(events: &[Event]) -> Self {
        Self {
            base: events.to_vec(),
            refreshed: Vec::new(),
        }
    }

    fn base_len(&self) -> usize {
        self.base.len()
    }

    fn prefix_len(&self) -> usize {
        self.base.len() + self.refreshed.len()
    }

    fn refresh(&mut self, events: &[Event]) -> Result<()> {
        if events.len() < self.base.len() || events[..self.base.len()] != self.base[..] {
            return Err(io("cannot edit committed events"));
        }
        self.refreshed = events[self.base.len()..].to_vec();
        Ok(())
    }

    fn matches(&self, events: &[Event]) -> bool {
        let prefix = self.prefix_len();
        events.len() >= prefix
            && events[..self.base.len()] == self.base[..]
            && events[self.base.len()..prefix] == self.refreshed[..]
    }

    fn restore(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.base)
    }
}

struct Candidate<'a> {
    base: &'a mut State,
    next: State,
    /// Snapshot after an external refresh, before local edits.
    checkpoint: Option<State>,
    committed: CommittedPrefix,
    published: bool,
}

impl<'a> Candidate<'a> {
    fn new(base: &'a mut State) -> Self {
        let events = std::mem::take(&mut base.events);
        let committed = CommittedPrefix::new(&events);
        let mut next = base.clone();
        next.events = events;
        Self {
            base,
            next,
            checkpoint: None,
            committed,
            published: false,
        }
    }

    /// Mark the current `next` state as reloaded from the backend.
    fn refreshed(&mut self) -> Result<()> {
        self.committed.refresh(&self.next.events)?;
        let events = std::mem::take(&mut self.next.events);
        self.checkpoint = Some(self.next.clone());
        self.next.events = events;
        Ok(())
    }

    fn changed(&mut self) -> Result<bool> {
        let baseline: &State = self.checkpoint.as_ref().unwrap_or(&*self.base);
        staged_changed(baseline, &mut self.next, &self.committed)
    }

    fn changes(&mut self) -> Result<Option<ChangeSet>> {
        let baseline: &State = self.checkpoint.as_ref().unwrap_or(&*self.base);
        staged_changes(baseline, &mut self.next, &self.committed)
    }

    fn publish(mut self) {
        *self.base = std::mem::take(&mut self.next);
        self.published = true;
    }
}

impl Drop for Candidate<'_> {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        let keep = self.committed.base_len();
        self.next.events.truncate(keep);
        if self.next.events == self.committed.base {
            self.base.events = std::mem::take(&mut self.next.events);
        } else {
            self.base.events = self.committed.restore();
        }
    }
}

fn staged_changed(baseline: &State, next: &mut State, committed: &CommittedPrefix) -> Result<bool> {
    let log = std::mem::take(&mut next.events);
    let result = (|| {
        if !committed.matches(&log) {
            return Err(io("cannot edit committed events"));
        }
        let prefix = committed.prefix_len();
        if next.seq != log.len() as u64
            || log[prefix..]
                .iter()
                .enumerate()
                .any(|(i, event)| !event_matches(event, (prefix + i + 1) as u64))
        {
            return Err(io("invalid board event sequence"));
        }
        Ok(log.len() != prefix || next != baseline)
    })();
    next.events = log;
    result
}

fn staged_changes(
    baseline: &State,
    next: &mut State,
    committed: &CommittedPrefix,
) -> Result<Option<ChangeSet>> {
    if !staged_changed(baseline, next, committed)? {
        return Ok(None);
    }
    let log = std::mem::take(&mut next.events);
    let result = ChangeSet::encode_delta(next, &log[committed.prefix_len()..]);
    next.events = log;
    result.map(Some)
}

fn event_matches(event: &Event, seq: u64) -> bool {
    event.id == event.cursor && event.cursor == seq.to_string()
}

fn sequence(event: &Event) -> Result<i64> {
    event.cursor.parse().map_err(io)
}

#[derive(Default)]
pub(crate) struct Cached {
    pub(crate) revision: Option<u64>,
    pub(crate) state: State,
}

#[derive(Clone)]
pub struct Store(Arc<dyn Driver>);

// Keep the host transaction type out of clients and the HTTP server.
pub(crate) type Apply<'a> = Box<dyn FnOnce(&mut State) -> Result<()> + Send + 'a>;
pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub(crate) trait Driver: Send + Sync {
    fn cache_matches<'a>(
        &'a self,
        _check: &'a (dyn Fn(&State) -> bool + Send + Sync),
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn apply<'a>(&'a self, run: Apply<'a>) -> BoxFuture<'a, ()>;
    fn put<'a>(&'a self, key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, ()>;
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Vec<u8>>;
}

impl Store {
    pub(crate) fn from_driver(driver: Arc<dyn Driver>) -> Self {
        Self(driver)
    }

    /// Create a store whose state and attachments live only in memory.
    pub fn memory() -> Self {
        Self::from_driver(Arc::new(MemoryStore::new()))
    }

    /// Open or create the SQLite store under `dir` asynchronously.
    ///
    /// The database file is `<dir>/local.db` and attachments are stored under
    /// `<dir>/local/board/attachments`. Schema setup is idempotent and reuses
    /// existing tables without creating migration metadata.
    pub async fn sqlite(dir: impl AsRef<Path> + Send) -> Result<Self> {
        let store = sqlite::SqliteStore::open(dir.as_ref()).await?;
        Ok(Self::from_driver(Arc::new(store)))
    }

    /// Connect to a PostgreSQL store asynchronously.
    ///
    /// The existing `board_state`, `board_events` and `board_files` tables are
    /// created when missing (under a transaction-level advisory lock) and
    /// reused otherwise. The driver does not enable TLS and does not create
    /// migration metadata.
    #[cfg(feature = "postgres")]
    pub async fn postgres(url: &str) -> Result<Self> {
        let store = postgres::PgStore::open(url).await?;
        Ok(Self::from_driver(Arc::new(store)))
    }

    #[doc(hidden)]
    pub async fn cache_matches(
        &self,
        check: impl Fn(&State) -> bool + Send + Sync,
    ) -> Result<bool> {
        self.0.cache_matches(&check).await
    }

    /// Run `apply` against the current state in one serialized transaction.
    ///
    /// The closure runs synchronously without external I/O; committed events
    /// cannot be edited or removed. A returned error rolls the transaction
    /// back and leaves the cached state unchanged.
    pub async fn transaction<T: Send>(
        &self,
        apply: impl FnOnce(&mut State) -> Result<T> + Send,
    ) -> Result<T> {
        self.apply_commands(apply).await
    }

    #[doc(hidden)]
    pub async fn apply_commands<T: Send>(
        &self,
        apply: impl FnOnce(&mut State) -> Result<T> + Send,
    ) -> Result<T> {
        let mut output = None;
        self.0
            .apply(Box::new(|state| {
                output = Some(apply(state)?);
                Ok(())
            }))
            .await?;
        output.ok_or_else(|| io("store skipped transaction"))
    }

    /// Persist attachment bytes under `key`.
    ///
    /// Keys are attachment ids (single path segments). Storage is write-once:
    /// putting an existing key returns a `409 attachment_exists` error on every
    /// built-in backend. Bytes become visible only after they are durably
    /// written.
    pub async fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let key = attachment_id(key)?;
        self.0.put(key, bytes).await
    }

    /// Read attachment bytes stored under `key`.
    ///
    /// A missing attachment returns `404 attachment_not_found`.
    pub async fn get(&self, key: &str) -> Result<Vec<u8>> {
        let key = attachment_id(key)?;
        self.0.get(key).await
    }
}

struct MemoryStore {
    state: Mutex<State>,
    files: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryStore {
    fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            files: Mutex::new(HashMap::new()),
        }
    }
}

impl Driver for MemoryStore {
    fn apply<'a>(&'a self, apply: Apply<'a>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let mut candidate = Candidate::new(&mut state);
            apply(&mut candidate.next)?;
            let _ = candidate.changed()?;
            candidate.publish();
            Ok(())
        })
    }

    fn put<'a>(&'a self, key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut files = self.files.lock().await;
            if files.contains_key(key) {
                return Err(attachment_exists());
            }
            files.insert(key.to_owned(), bytes.to_vec());
            Ok(())
        })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Vec<u8>> {
        Box::pin(async move { files_get(self, key).await })
    }
}

async fn files_get(store: &MemoryStore, key: &str) -> Result<Vec<u8>> {
    store
        .files
        .lock()
        .await
        .get(key)
        .cloned()
        .ok_or_else(attachment_not_found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    const OLD_SQLITE: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
INSERT OR IGNORE INTO board_state VALUES (1,0,x'7b7d');
"#;

    async fn emit_write(store: &Store) {
        store
            .transaction(|s| {
                s.emit("write", json!({}), None);
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn exercise(store: Store) {
        let failed: Result<()> = store
            .transaction(|s| {
                s.emit("message.posted", json!({}), None);
                Err(Error::new(409, "conflict", "abort"))
            })
            .await;
        assert!(failed.is_err());
        store
            .transaction(|s| {
                assert_eq!(s.seq, 0);
                s.emit("message.posted", json!({}), None);
                Ok(())
            })
            .await
            .unwrap();
        store.put("a", b"upload").await.unwrap();
        assert_eq!(store.get("a").await.unwrap(), b"upload");
    }

    #[tokio::test]
    async fn rollback() {
        exercise(Store::memory()).await;
    }

    #[tokio::test]
    async fn reopened() {
        let d = tempfile::tempdir().unwrap();
        let other = Store::sqlite(d.path()).await.unwrap();
        exercise(Store::sqlite(d.path()).await.unwrap()).await;
        other
            .transaction(|s| {
                assert_eq!(s.events.len(), 1);
                assert_eq!(s.seq, 1);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            Store::sqlite(d.path())
                .await
                .unwrap()
                .get("a")
                .await
                .unwrap(),
            b"upload"
        );
    }

    #[tokio::test]
    async fn typing_expires_with_the_process() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::sqlite(d.path()).await.unwrap();
        a.transaction(|s| {
            s.extra.messages["typing"] = json!([1]);
            Ok(())
        })
        .await
        .unwrap();
        let b = Store::sqlite(d.path()).await.unwrap();
        b.transaction(|s| {
            assert!(s.extra.messages["typing"].is_null());
            s.emit("write", json!({}), None);
            Ok(())
        })
        .await
        .unwrap();
        a.transaction(|s| {
            assert_eq!(s.extra.messages["typing"], json!([1]));
            assert_eq!(s.events.len(), 1);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rollback_keeps_committed_prefix() {
        let a = Store::memory();
        exercise(a.clone()).await;
        let f: Result<()> = a
            .transaction(|s| {
                s.emit("write", json!({}), None);
                Err(io("rollback"))
            })
            .await;
        assert!(f.is_err());
        a.transaction(|s| {
            assert_eq!(s.events.len(), 1);
            assert_eq!(s.seq, 1);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn raw_edits_cannot_damage_committed_history() {
        let store = Store::memory();
        exercise(store.clone()).await;
        for edit in 0..4 {
            let result: Result<()> = store
                .transaction(move |s| {
                    match edit {
                        0 => s.events.clear(),
                        1 => s.events[0].id.clear(),
                        2 => s.seq += 1,
                        _ => {
                            s.emit("write", json!({}), None);
                            s.events[1].cursor = "99".into();
                        }
                    }
                    Ok(())
                })
                .await;
            assert!(result.is_err());
            store
                .transaction(|s| {
                    assert_eq!((s.seq, s.events.len()), (1, 1));
                    assert_eq!(s.events[0].id, "1");
                    Ok(())
                })
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn panic_during_transaction_keeps_cache_unchanged() {
        let store = Store::memory();
        emit_write(&store).await;
        let panicking = store.clone();
        let outcome = tokio::spawn(async move {
            let _: Result<()> = panicking
                .transaction(|s| -> Result<()> {
                    s.emit("write", json!({}), None);
                    panic!("boom");
                })
                .await;
        })
        .await;
        assert!(outcome.is_err());
        store
            .transaction(|s| {
                assert_eq!((s.seq, s.events.len()), (1, 1));
                assert_eq!(s.events[0].cursor, "1");
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn failed_transaction_restores_tampered_committed_prefix() {
        let store = Store::memory();
        emit_write(&store).await;

        let panicking = store.clone();
        let outcome = tokio::spawn(async move {
            let _: Result<()> = panicking
                .transaction(|s| -> Result<()> {
                    s.events[0].id = "TAMPERED".into();
                    s.events[0].cursor = "TAMPERED".into();
                    panic!("boom-tamper");
                })
                .await;
        })
        .await;
        assert!(outcome.is_err());

        let failed: Result<()> = store
            .apply_commands(|s| {
                s.events[0].id = "ERR-TAMPERED".into();
                Err(Error::new(409, "conflict", "abort"))
            })
            .await;
        assert_eq!(failed.unwrap_err().code, "conflict");

        let rejected: Result<()> = store
            .apply_commands(|s| {
                s.events[0].cursor = "OK-TAMPERED".into();
                Ok(())
            })
            .await;
        assert!(
            rejected
                .unwrap_err()
                .message
                .contains("cannot edit committed events")
        );

        store
            .transaction(|s| {
                assert_eq!((s.seq, s.events.len()), (1, 1));
                assert_eq!(s.events[0].id, "1");
                assert_eq!(s.events[0].cursor, "1");
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn sqlite_tampered_prefix_keeps_cache_and_database_in_sync() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::sqlite(dir.path()).await.unwrap();
        emit_write(&store).await;

        let panicking = store.clone();
        let outcome = tokio::spawn(async move {
            let _: Result<()> = panicking
                .transaction(|s| -> Result<()> {
                    s.events[0].id = "SQLITE-TAMPERED".into();
                    s.events[0].cursor = "SQLITE-TAMPERED".into();
                    panic!("boom-sqlite");
                })
                .await;
        })
        .await;
        assert!(outcome.is_err());

        let failed: Result<()> = store
            .apply_commands(|s| {
                s.events[0].id = "ERR-TAMPERED".into();
                Err(Error::new(409, "conflict", "abort"))
            })
            .await;
        assert_eq!(failed.unwrap_err().code, "conflict");

        store
            .transaction(|s| {
                assert_eq!((s.seq, s.events.len()), (1, 1));
                assert_eq!(
                    (s.events[0].id.as_str(), s.events[0].cursor.as_str()),
                    ("1", "1")
                );
                Ok(())
            })
            .await
            .unwrap();
        emit_write(&store).await;
        let fresh = Store::sqlite(dir.path()).await.unwrap();
        fresh
            .transaction(|s| {
                assert_eq!(
                    s.events
                        .iter()
                        .map(|event| event.cursor.as_str())
                        .collect::<Vec<_>>(),
                    vec!["1", "2"]
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn old_schema_and_hand_built_json_are_readable_and_appendable() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("local.db");
        let options = SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::raw_sql(OLD_SQLITE).execute(&pool).await.unwrap();

        let mut old = State::default();
        old.emit("write", json!({}), None);
        old.emit("write", json!({}), None);
        let mut snapshot = old.clone();
        let events = std::mem::take(&mut snapshot.events);
        let body = serde_json::to_vec(&snapshot).unwrap();
        sqlx::query("UPDATE board_state SET body=?1 WHERE id=1")
            .bind(body.as_slice())
            .execute(&pool)
            .await
            .unwrap();
        for event in &events {
            let seq: i64 = event.cursor.parse().unwrap();
            let body = serde_json::to_vec(event).unwrap();
            sqlx::query("INSERT INTO board_events (seq, body) VALUES (?1, ?2)")
                .bind(seq)
                .bind(body.as_slice())
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;

        let store = Store::sqlite(dir.path()).await.unwrap();
        store
            .transaction(|s| {
                assert_eq!(s.seq, 2);
                assert_eq!(s.events.len(), 2);
                s.emit("write", json!({}), None);
                Ok(())
            })
            .await
            .unwrap();
        store
            .transaction(|s| {
                assert_eq!(s.seq, 3);
                assert_eq!(s.events.len(), 3);
                Ok(())
            })
            .await
            .unwrap();

        let options = SqliteConnectOptions::new().filename(&db_path);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let migrations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(migrations, 0);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM board_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 3);
    }

    async fn append(writer: &Store, n: usize) {
        writer
            .transaction(move |s| {
                for _ in 0..n {
                    s.emit("write", json!({}), None);
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn external_commits_keep_cached_prefix_and_only_add_complete_suffixes() {
        let dir = tempfile::tempdir().unwrap();
        let reader = Store::sqlite(dir.path()).await.unwrap();
        let writer = Store::sqlite(dir.path()).await.unwrap();
        assert!(!reader.cache_matches(|_| true).await.unwrap());
        append(&writer, 10).await;
        let first = reader
            .apply_commands(|s| Ok(s.events[0].cursor.as_ptr() as usize))
            .await
            .unwrap();
        assert!(reader.cache_matches(|s| s.seq == 10).await.unwrap());
        append(&writer, 2).await;
        assert!(!reader.cache_matches(|_| true).await.unwrap());

        let options = SqliteConnectOptions::new().filename(dir.path().join("local.db"));
        let external = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("UPDATE board_events SET seq=13 WHERE seq=12")
            .execute(&external)
            .await
            .unwrap();
        assert!(reader.apply_commands(|_| Ok(())).await.is_err());
        sqlx::query("UPDATE board_events SET seq=12 WHERE seq=13")
            .execute(&external)
            .await
            .unwrap();
        external.close().await;
        reader
            .apply_commands(|s| {
                assert_eq!(s.events[0].cursor.as_ptr() as usize, first);
                assert_eq!((s.seq, s.events.len()), (12, 12));
                assert!(
                    s.events
                        .iter()
                        .enumerate()
                        .all(|(i, event)| event_matches(event, i as u64 + 1))
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn simultaneous_first_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let barrier = Arc::new(tokio::sync::Barrier::new(8));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let path = path.clone();
            let barrier = barrier.clone();
            tasks.spawn(async move {
                barrier.wait().await;
                let db = Store::sqlite(&path).await.unwrap();
                db.transaction(|state| {
                    state.emit("write", json!({}), None);
                    Ok(())
                })
                .await
                .unwrap();
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        Store::sqlite(&path)
            .await
            .unwrap()
            .transaction(|state| {
                assert_eq!(state.seq, 8);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn writers() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::sqlite(d.path()).await.unwrap();
        let b = Store::sqlite(d.path()).await.unwrap();
        let mut tasks = Vec::new();
        for db in [a.clone(), b] {
            tasks.push(tokio::spawn(async move {
                for _ in 0..15 {
                    db.transaction(|s| {
                        s.emit("write", json!({}), None);
                        Ok(())
                    })
                    .await
                    .unwrap();
                }
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        a.transaction(|s| {
            assert_eq!(s.seq, 30);
            assert_eq!(s.events.len(), 30);
            Ok(())
        })
        .await
        .unwrap();
    }
}
