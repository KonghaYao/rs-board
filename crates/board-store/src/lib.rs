//! A transaction locks one board, then commits its materialized view and new events together.
//! The event log is append-only. Values handed to a failed transaction never become visible.
mod backend;
mod legacy;
#[doc(hidden)]
pub use backend::EmbeddedStore;
pub use backend::{Backend, BoardTx, ChangeSet, StoredBoard};
use board_core::{Error, Event, Result, State};
#[cfg(feature = "postgres")]
use postgres::{Client, NoTls, types::Json};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
fn io(e: impl std::fmt::Display) -> Error {
    Error::new(500, "no_store", e.to_string())
}

enum Builtin {
    Memory(HashMap<String, Vec<u8>>),
    Sqlite {
        db: Connection,
        files: PathBuf,
        revision: i64,
    },
    #[cfg(feature = "postgres")]
    Pg {
        db: Option<Client>,
        revision: i64,
    },
}
// postgres::Client owns its own runtime. A final handle can be dropped by
// an async HTTP worker, so finish the connection on a blocking thread.
#[cfg(feature = "postgres")]
impl Drop for Builtin {
    fn drop(&mut self) {
        if let Self::Pg { db, .. } = self
            && let Some(client) = db.take()
        {
            let _ = std::thread::spawn(move || drop(client)).join();
        }
    }
}

struct Inner {
    backend: Builtin,
    state: State,
}
#[derive(Clone)]
pub struct Store(Arc<dyn Driver>);

// Keep the host transaction type out of clients and the HTTP server.
type Apply<'a> = Box<dyn FnOnce(&mut State) -> Result<()> + 'a>;
trait Driver: Send + Sync {
    fn cache_matches(&self, _check: &dyn Fn(&State) -> bool) -> Result<bool> {
        Ok(false)
    }
    fn apply(&self, run: Apply<'_>) -> Result<()>;
    fn put(&self, key: &str, bytes: &[u8]) -> Result<()>;
    fn get(&self, key: &str) -> Result<Vec<u8>>;
}

const SQLITE: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL, body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq INTEGER PRIMARY KEY, body BLOB NOT NULL);
INSERT OR IGNORE INTO board_state VALUES (1,0,x'7b7d');
"#;
#[cfg(feature = "postgres")]
const POSTGRES: &str = r#"
CREATE TABLE IF NOT EXISTS board_state (id INT PRIMARY KEY, revision BIGINT NOT NULL, body JSONB NOT NULL);
CREATE TABLE IF NOT EXISTS board_events (seq BIGINT PRIMARY KEY, body JSONB NOT NULL);
CREATE TABLE IF NOT EXISTS board_files (id TEXT PRIMARY KEY, body BYTEA NOT NULL);
INSERT INTO board_state VALUES (1,0,'{}') ON CONFLICT DO NOTHING;
"#;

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
// Move the immutable log prefix into a draft instead of cloning it. Keep
// the old snapshot available until the backend has confirmed its commit.
struct Candidate<'a> {
    base: &'a mut State,
    next: State,
    prefix: usize,
    published: bool,
}

impl<'a> Candidate<'a> {
    fn new(base: &'a mut State) -> Self {
        let events = std::mem::take(&mut base.events);
        let prefix = events.len();
        let mut next = base.clone();
        next.events = events;
        Self {
            base,
            next,
            prefix,
            published: false,
        }
    }

    fn stage(&mut self, write: impl FnOnce(&mut State, &[Event]) -> Result<()>) -> Result<()> {
        let log = std::mem::take(&mut self.next.events);
        let result = if log.len() < self.prefix
            || self.next.seq != log.len() as u64
            || log[self.prefix..]
                .iter()
                .enumerate()
                .any(|(i, event)| !event_matches(event, (self.prefix + i + 1) as u64))
        {
            Err(io("invalid board event sequence"))
        } else if log.len() != self.prefix || self.next != *self.base {
            write(&mut self.next, &log[self.prefix..])
        } else {
            Ok(())
        };
        self.next.events = log;
        result
    }

    fn publish(mut self) {
        *self.base = std::mem::take(&mut self.next);
        self.published = true;
    }
}

impl Drop for Candidate<'_> {
    fn drop(&mut self) {
        if !self.published {
            self.next.events.truncate(self.prefix);
            self.base.events = std::mem::take(&mut self.next.events);
        }
    }
}

fn update<T>(
    state: &mut State,
    apply: impl FnOnce(&mut State) -> Result<T>,
    commit: impl FnOnce(&mut State, &[Event]) -> Result<()>,
) -> Result<T> {
    let mut candidate = Candidate::new(state);
    let output = apply(&mut candidate.next)?;
    candidate.stage(commit)?;
    candidate.publish();
    Ok(output)
}

fn refresh(state: &mut State, mut current: State) {
    if let Some(typing) = state.extra.messages.get_mut("typing") {
        current.extra.messages["typing"] = typing.take();
    }
    *state = current;
}

fn event_matches(event: &Event, seq: u64) -> bool {
    event.id == event.cursor && event.cursor == seq.to_string()
}

fn sequence(event: &Event) -> Result<i64> {
    event.cursor.parse().map_err(io)
}

// SQLite may return BUSY immediately when two new connections race to
// switch journal modes. Retry only this idempotent setup step, never commands.
fn enable_wal(db: &Connection) -> Result<()> {
    let mut delays = [5, 10, 20, 40, 80, 160, 320].into_iter();
    loop {
        match db.execute_batch("PRAGMA journal_mode=WAL;") {
            Ok(()) => return Ok(()),
            Err(error) => match (error.sqlite_error_code(), delays.next()) {
                (Some(rusqlite::ErrorCode::DatabaseBusy), Some(ms)) => {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                _ => return Err(io(error)),
            },
        }
    }
}

// The snapshot is mutable, but committed events are append-only. Another
// process changing the revision should not force decoding the whole log again.
fn sqlite_refresh(db: &Connection, state: &mut State) -> Result<()> {
    let body: Vec<u8> = db
        .query_row("SELECT body FROM board_state WHERE id=1", [], |r| r.get(0))
        .map_err(io)?;
    let mut next: State = serde_json::from_slice(&body).map_err(io)?;
    if !next.events.is_empty() {
        return Err(io("snapshot contains board events"));
    }
    let mut stmt = db
        .prepare_cached("SELECT seq, body FROM board_events WHERE seq > ?1 ORDER BY seq")
        .map_err(io)?;
    let mut rows = stmt.query([state.seq]).map_err(io)?;
    let mut expected = state.seq;
    while let Some(row) = rows.next().map_err(io)? {
        let seq: u64 = row.get(0).map_err(io)?;
        let event: Event =
            serde_json::from_slice(&row.get::<_, Vec<u8>>(1).map_err(io)?).map_err(io)?;
        expected += 1;
        if seq != expected || !event_matches(&event, expected) {
            return Err(io("invalid board event sequence"));
        }
        next.events.push(event);
    }
    if expected != next.seq {
        return Err(io("incomplete board event log"));
    }
    // Do not take the cached prefix until every fallible read has succeeded.
    state.events.append(&mut next.events);
    next.events = std::mem::take(&mut state.events);
    refresh(state, next);
    Ok(())
}
impl Store {
    fn from_backend(backend: Builtin) -> Self {
        Self(Arc::new(Mutex::new(Inner {
            backend,
            state: State::default(),
        })))
    }
    pub fn memory() -> Self {
        Self::from_backend(Builtin::Memory(HashMap::new()))
    }
    pub fn sqlite(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir).map_err(io)?;
        if dir.join("board.db").exists() && !dir.join("local.db").exists() {
            for suffix in ["", "-wal", "-shm"] {
                let old = dir.join(format!("board.db{suffix}"));
                if old.exists() {
                    std::fs::rename(old, dir.join(format!("local.db{suffix}"))).map_err(io)?;
                }
            }
            if dir.join("attachments").exists() && !dir.join("local").exists() {
                std::fs::rename(dir.join("attachments"), dir.join("local")).map_err(io)?;
            }
        }
        let mut db = Connection::open(dir.join("local.db")).map_err(io)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(io)?;
        enable_wal(&db)?;
        db.execute_batch(SQLITE).map_err(io)?;
        legacy::import(&mut db, &dir.join("local/board/attachments"))?;
        Ok(Self::from_backend(Builtin::Sqlite {
            db,
            files: dir.join("local/board/attachments"),
            revision: -1,
        }))
    }
    /// Use from a blocking thread, as for SQLite.
    #[cfg(feature = "postgres")]
    pub fn postgres(url: &str) -> Result<Self> {
        let mut db = Client::connect(url, NoTls).map_err(io)?;
        // Two applications may connect to an empty schema together. Even
        // CREATE TABLE IF NOT EXISTS can race on the catalog's type name.
        // Serialize only schema setup, releasing the lock at transaction end.
        let mut setup = db.transaction().map_err(io)?;
        setup
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtext('rs-board:setup'), hashtext(current_schema()))",
                &[],
            )
            .map_err(io)?;
        setup.batch_execute(POSTGRES).map_err(io)?;
        setup.commit().map_err(io)?;
        Ok(Self::from_backend(Builtin::Pg {
            db: Some(db),
            revision: -1,
        }))
    }
    /// Read-only hint for idle server polls. A true result only applies at
    /// the instant of this check. Writes must still use a transaction.
    #[doc(hidden)]
    pub fn cache_matches(&self, check: impl Fn(&State) -> bool) -> Result<bool> {
        self.0.cache_matches(&check)
    }

    /// Raw state access. Existing events are immutable. Use State::emit to
    /// append new records. Normal SDK commands avoid copying this prefix.
    pub fn transaction<T>(&self, apply: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        self.apply_commands(|state| {
            let prefix = state.events.clone();
            let result = apply(state);
            if !state.events.starts_with(&prefix) {
                state.events = prefix;
                return result.and(Err(io("cannot edit committed events")));
            }
            result
        })
    }

    /// Internal board-server path for commands that only append via State::emit.
    #[doc(hidden)]
    pub fn apply_commands<T>(&self, apply: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut output = None;
        self.0.apply(Box::new(|state| {
            output = Some(apply(state)?);
            Ok(())
        }))?;
        output.ok_or_else(|| io("store skipped transaction"))
    }
    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.0.put(key, bytes)
    }
    pub fn get(&self, key: &str) -> Result<Vec<u8>> {
        self.0.get(key)
    }
}

fn sqlite_revision(db: &Connection) -> Result<i64> {
    db.prepare_cached("SELECT revision FROM board_state WHERE id=1")
        .and_then(|mut query| query.query_row([], |r| r.get(0)))
        .map_err(io)
}

impl Driver for Mutex<Inner> {
    fn cache_matches(&self, check: &dyn Fn(&State) -> bool) -> Result<bool> {
        let inner = self.lock().map_err(io)?;
        let Builtin::Sqlite { db, revision, .. } = &inner.backend else {
            return Ok(false);
        };
        Ok(*revision >= 0 && *revision == sqlite_revision(db)? && check(&inner.state))
    }

    fn apply(&self, apply: Apply<'_>) -> Result<()> {
        let mut inner = self.lock().map_err(io)?;
        let Inner { backend, state } = &mut *inner;
        match backend {
            Builtin::Memory(_) => update(state, apply, |_, _| Ok(())),
            Builtin::Sqlite { db, revision, .. } => {
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(io)?;
                let current = sqlite_revision(&tx)?;
                if *revision != current {
                    sqlite_refresh(&tx, state)?;
                    *revision = current;
                }
                update(state, apply, |next, events| {
                    tx.execute(
                        "UPDATE board_state SET revision=revision+1,body=? WHERE id=1",
                        [encode(next)?],
                    )
                    .map_err(io)?;
                    {
                        let mut insert = tx
                            .prepare_cached("INSERT INTO board_events VALUES (?1,?2)")
                            .map_err(io)?;
                        for e in events {
                            insert
                                .execute(params![sequence(e)?, serde_json::to_vec(e).map_err(io)?])
                                .map_err(io)?;
                        }
                    }
                    tx.commit().map_err(io)?;
                    *revision = current + 1;
                    Ok(())
                })
            }
            #[cfg(feature = "postgres")]
            Builtin::Pg { db, revision } => {
                let mut tx = db.as_mut().unwrap().transaction().map_err(io)?;
                let current: i64 = tx
                    .query_one(
                        "SELECT revision FROM board_state WHERE id=1 FOR UPDATE",
                        &[],
                    )
                    .map_err(io)?
                    .get(0);
                if *revision != current {
                    let Json(mut loaded): Json<State> = tx
                        .query_one("SELECT body FROM board_state WHERE id=1", &[])
                        .map_err(io)?
                        .try_get(0)
                        .map_err(io)?;
                    for row in tx
                        .query("SELECT body FROM board_events ORDER BY seq", &[])
                        .map_err(io)?
                    {
                        let Json(event): Json<Event> = row.try_get(0).map_err(io)?;
                        loaded.events.push(event);
                    }
                    refresh(state, loaded);
                    *revision = current;
                }
                update(state, apply, |next, events| {
                    persistent(next, |snapshot| {
                        tx.execute(
                            "UPDATE board_state SET revision=revision+1,body=$1 WHERE id=1",
                            &[&Json(snapshot)],
                        )
                        .map_err(io)
                    })?;
                    for e in events {
                        tx.execute(
                            "INSERT INTO board_events VALUES ($1,$2)",
                            &[&sequence(e)?, &Json(e)],
                        )
                        .map_err(io)?;
                    }
                    tx.commit().map_err(io)?;
                    *revision = current + 1;
                    Ok(())
                })
            }
        }
    }
    fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let mut db = self.lock().map_err(io)?;
        match &mut db.backend {
            Builtin::Memory(files) => {
                files.insert(key.into(), bytes.into());
            }
            Builtin::Sqlite { files, .. } => {
                std::fs::create_dir_all(&files).map_err(io)?;
                std::fs::write(files.join(key), bytes).map_err(io)?;
            }
            #[cfg(feature = "postgres")]
            Builtin::Pg { db, .. } => {
                db.as_mut()
                    .unwrap()
                    .execute("INSERT INTO board_files VALUES($1,$2)", &[&key, &bytes])
                    .map_err(io)?;
            }
        }
        Ok(())
    }
    fn get(&self, key: &str) -> Result<Vec<u8>> {
        let mut db = self.lock().map_err(io)?;
        let bytes = match &mut db.backend {
            Builtin::Memory(files) => files.get(key).cloned(),
            Builtin::Sqlite { files, .. } => std::fs::read(files.join(key)).ok(),
            #[cfg(feature = "postgres")]
            Builtin::Pg { db, .. } => db
                .as_mut()
                .unwrap()
                .query_opt("SELECT body FROM board_files WHERE id=$1", &[&key])
                .map_err(io)?
                .map(|r| r.get(0)),
        };
        bytes.ok_or_else(|| Error::new(404, "attachment_not_found", "attachment not found"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn exercise(store: Store) {
        let failed: Result<()> = store.transaction(|s| {
            s.emit("message.posted", json!({}), None);
            Err(Error::new(409, "conflict", "abort"))
        });
        assert!(failed.is_err());
        store
            .transaction(|s| {
                assert_eq!(s.seq, 0);
                s.emit("message.posted", json!({}), None);
                Ok(())
            })
            .unwrap();
        store.put("a", b"upload").unwrap();
        assert_eq!(store.get("a").unwrap(), b"upload");
    }
    #[test]
    fn rollback() {
        exercise(Store::memory())
    }
    #[test]
    fn reopened() {
        let d = tempfile::tempdir().unwrap();
        let other = Store::sqlite(d.path()).unwrap();
        exercise(Store::sqlite(d.path()).unwrap());
        other
            .transaction(|s| {
                assert_eq!(s.events.len(), 1);
                assert_eq!(s.seq, 1);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            Store::sqlite(d.path()).unwrap().get("a").unwrap(),
            b"upload"
        );
    }
    #[test]
    fn typing_expires_with_the_process() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::sqlite(d.path()).unwrap();
        a.transaction(|s| {
            s.extra.messages["typing"] = json!([1]);
            Ok(())
        })
        .unwrap();
        let b = Store::sqlite(d.path()).unwrap();
        b.transaction(|s| {
            assert!(s.extra.messages["typing"].is_null());
            s.emit("write", json!({}), None);
            Ok(())
        })
        .unwrap();
        a.transaction(|s| {
            assert_eq!(s.extra.messages["typing"], json!([1]));
            assert_eq!(s.events.len(), 1);
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn rollback_keeps_committed_prefix() {
        let a = Store::memory();
        exercise(a.clone());
        let f: Result<()> = a.transaction(|s| {
            s.emit("write", json!({}), None);
            Err(io("rollback"))
        });
        assert!(f.is_err());
        a.transaction(|s| {
            assert_eq!(s.events.len(), 1);
            assert_eq!(s.seq, 1);
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn raw_edits_cannot_damage_committed_history() {
        let store = Store::memory();
        exercise(store.clone());
        for edit in 0..4 {
            let result = store.transaction(|s| {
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
            });
            assert!(result.is_err());
            store
                .transaction(|s| {
                    assert_eq!((s.seq, s.events.len()), (1, 1));
                    assert_eq!(s.events[0].id, "1");
                    Ok(())
                })
                .unwrap();
        }
    }

    #[test]
    fn external_commits_keep_cached_prefix_and_only_add_complete_suffixes() {
        let dir = tempfile::tempdir().unwrap();
        let reader = Store::sqlite(dir.path()).unwrap();
        let writer = Store::sqlite(dir.path()).unwrap();
        let append = |n| {
            writer
                .transaction(|s| {
                    for _ in 0..n {
                        s.emit("write", json!({}), None);
                    }
                    Ok(())
                })
                .unwrap();
        };
        assert!(!reader.cache_matches(|_| true).unwrap());
        append(10);
        let first = reader
            .apply_commands(|s| Ok(s.events[0].cursor.as_ptr()))
            .unwrap();
        assert!(reader.cache_matches(|s| s.seq == 10).unwrap());
        append(2);
        assert!(!reader.cache_matches(|_| true).unwrap());
        // Simulate an incomplete external commit. A failed reload must not
        // publish the first of the two new rows into the committed cache.
        let db = Connection::open(dir.path().join("local.db")).unwrap();
        db.execute("UPDATE board_events SET seq=13 WHERE seq=12", [])
            .unwrap();
        assert!(reader.apply_commands(|_| Ok(())).is_err());
        db.execute("UPDATE board_events SET seq=12 WHERE seq=13", [])
            .unwrap();
        reader
            .apply_commands(|s| {
                assert_eq!(s.events[0].cursor.as_ptr(), first);
                assert_eq!((s.seq, s.events.len()), (12, 12));
                assert!(
                    s.events
                        .iter()
                        .enumerate()
                        .all(|(i, event)| event_matches(event, i as u64 + 1))
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn simultaneous_first_open() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    barrier.wait();
                    let db = Store::sqlite(dir.path()).unwrap();
                    db.transaction(|state| {
                        state.emit("write", json!({}), None);
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        Store::sqlite(dir.path())
            .unwrap()
            .transaction(|state| {
                assert_eq!(state.seq, 8);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn writers() {
        let d = tempfile::tempdir().unwrap();
        let a = Store::sqlite(d.path()).unwrap();
        let b = Store::sqlite(d.path()).unwrap();
        let writers = [a.clone(), b].map(|db| {
            std::thread::spawn(move || {
                for _ in 0..15 {
                    db.transaction(|s| {
                        s.emit("write", json!({}), None);
                        Ok(())
                    })
                    .unwrap()
                }
            })
        });
        for w in writers {
            w.join().unwrap();
        }
        a.transaction(|s| {
            assert_eq!(s.seq, 30);
            assert_eq!(s.events.len(), 30);
            Ok(())
        })
        .unwrap();
    }
}
